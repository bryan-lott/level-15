//! SurrealDB 4 adapter (WebSocket): blob records, LIVE SELECT for the feed, a BM25 FULLTEXT
//! index for search, and `CONTAINS` over an indexed array for backlinks.
use crate::store::{Blob, Store};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use surrealdb::Surreal;
use surrealdb::engine::remote::ws::{Client, Ws};
use surrealdb::opt::auth::Database;
use surrealdb::types::{Bytes, SurrealValue};

pub struct Surr {
    db: Surreal<Client>,
}

#[derive(SurrealValue)]
struct BlobRow {
    bid: String,
    author: String,
    bytes: Bytes,
}

#[derive(SurrealValue)]
struct CardRow {
    card: String,
}

const SCHEMA: &str = "
DEFINE TABLE IF NOT EXISTS blob SCHEMALESS;
DEFINE INDEX IF NOT EXISTS blob_card ON blob FIELDS card;
DEFINE INDEX IF NOT EXISTS blob_bid ON blob FIELDS bid;
DEFINE TABLE IF NOT EXISTS idx SCHEMALESS;
DEFINE INDEX IF NOT EXISTS idx_card ON idx FIELDS card UNIQUE;
DEFINE ANALYZER IF NOT EXISTS en TOKENIZERS blank,class,punct FILTERS lowercase,ascii,snowball(english);
DEFINE INDEX IF NOT EXISTS idx_ft ON idx FIELDS text FULLTEXT ANALYZER en BM25;
DEFINE INDEX IF NOT EXISTS idx_links ON idx FIELDS links;
";

/// Credentials of a SurrealDB *database-level* user (never the root account). Supplied through
/// configuration only; there is deliberately no default. `Debug` redacts the password.
pub struct Credentials {
    username: String,
    password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Credentials {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Credentials {
            username: username.into(),
            password: password.into(),
        }
    }

    /// Reads `L15_SURREAL_USER` plus `L15_SURREAL_PASS` or `L15_SURREAL_PASS_FILE`.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Like [`from_env`](Self::from_env) with an injectable lookup. Errors name the missing
    /// variable, never a value.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        let username = non_empty("L15_SURREAL_USER").ok_or_else(|| {
            anyhow::anyhow!("L15_SURREAL_USER is not set (SurrealDB database user; see README)")
        })?;
        let password = match (
            non_empty("L15_SURREAL_PASS"),
            non_empty("L15_SURREAL_PASS_FILE"),
        ) {
            (Some(_), Some(_)) => {
                anyhow::bail!("set only one of L15_SURREAL_PASS and L15_SURREAL_PASS_FILE")
            }
            (Some(p), None) => p,
            (None, Some(path)) => std::fs::read_to_string(&path)
                .map_err(|e| {
                    anyhow::anyhow!("reading L15_SURREAL_PASS_FILE {path:?}: {}", e.kind())
                })?
                .trim_end_matches(['\n', '\r'])
                .to_string(),
            (None, None) => anyhow::bail!(
                "no SurrealDB password: set L15_SURREAL_PASS or L15_SURREAL_PASS_FILE (see README)"
            ),
        };
        if password.is_empty() {
            anyhow::bail!("SurrealDB password file is empty");
        }
        Ok(Credentials { username, password })
    }
}

impl Surr {
    /// Connects and signs in as a database user scoped to namespace/database `l15`.
    pub async fn connect(addr: &str, creds: &Credentials) -> Result<Self> {
        let db = Surreal::new::<Ws>(addr).await?;
        db.signin(Database {
            namespace: "l15".into(),
            database: "l15".into(),
            username: creds.username.clone(),
            password: creds.password.clone(),
        })
        .await
        .map_err(|_| anyhow::anyhow!("SurrealDB sign-in failed for user {:?}", creds.username))?;
        db.use_ns("l15").use_db("l15").await?;
        db.query(SCHEMA).await?.check()?;
        Ok(Surr { db })
    }
}

#[async_trait]
impl Store for Surr {
    fn name(&self) -> &'static str {
        "surreal"
    }
    async fn reset(&self) -> Result<()> {
        self.db.query("DELETE blob; DELETE idx;").await?.check()?;
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        let bid = uuid::Uuid::new_v4().simple().to_string();
        self.db
            .query("CREATE blob CONTENT { bid: $bid, card: $card, author: $author, bytes: $bytes } RETURN NONE")
            .bind(("bid", bid.clone()))
            .bind(("card", card.to_string()))
            .bind(("author", author.to_string()))
            .bind(("bytes", Bytes::from(bytes.to_vec())))
            .await?
            .check()?;
        Ok(bid)
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let mut r = self
            .db
            .query("SELECT bid, author, bytes FROM blob WHERE card = $card")
            .bind(("card", card.to_string()))
            .await?;
        let rows: Vec<BlobRow> = r.take(0)?;
        Ok(rows
            .into_iter()
            .map(|b| Blob {
                id: b.bid,
                author: b.author,
                bytes: b.bytes.to_vec(),
            })
            .collect())
    }
    async fn compact(
        &self,
        card: &str,
        author: &str,
        snapshot: &[u8],
        covered: &[String],
    ) -> Result<()> {
        self.append(card, author, snapshot).await?;
        self.db
            .query("DELETE blob WHERE bid IN $ids")
            .bind(("ids", covered.to_vec()))
            .await?
            .check()?;
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        self.db
            .query(
                "BEGIN; DELETE idx WHERE card = $card;
                 CREATE idx CONTENT { card: $card, title: $title, body: $body, text: $text, links: $links } RETURN NONE;
                 COMMIT;",
            )
            .bind(("card", card.to_string()))
            .bind(("title", title.to_string()))
            .bind(("body", body.to_string()))
            .bind(("text", format!("{title} {body}")))
            .bind(("links", links.to_vec()))
            .await?
            .check()?;
        Ok(())
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let words = crate::mem::words(query);
        if words.is_empty() {
            // List-all: same semantics as Mem, ordered by id.
            let mut r = self
                .db
                .query(format!("SELECT card FROM idx ORDER BY card LIMIT {limit}"))
                .await?;
            let rows: Vec<CardRow> = r.take(0)?;
            return Ok(rows.into_iter().map(|c| c.card).collect());
        }
        let mut r = self
            .db
            .query(format!(
                "SELECT card, search::score(0) AS s FROM idx WHERE text @0,AND@ $q ORDER BY s DESC LIMIT {limit}"
            ))
            .bind(("q", words.join(" ")))
            .await?;
        let rows: Vec<CardRow> = r.take(0)?;
        Ok(rows.into_iter().map(|c| c.card).collect())
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let mut r = self
            .db
            .query("SELECT card FROM idx WHERE links CONTAINS $c")
            .bind(("c", card.to_string()))
            .await?;
        let rows: Vec<CardRow> = r.take(0)?;
        Ok(rows.into_iter().map(|c| c.card).collect())
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        let mut r = self
            .db
            .query(format!(
                "SELECT card FROM blob WHERE card > $after GROUP BY card ORDER BY card LIMIT {limit}"
            ))
            .bind(("after", after.unwrap_or("").to_string()))
            .await?;
        let rows: Vec<CardRow> = r.take(0)?;
        Ok(rows.into_iter().map(|c| c.card).collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let stream = self
            .db
            .select::<Vec<serde_json::Value>>("blob")
            .live()
            .await?;
        Ok(stream
            .filter_map(
                |n: surrealdb::Result<surrealdb::Notification<serde_json::Value>>| async move {
                    match n {
                        Ok(n) => {
                            if format!("{:?}", n.action) != "Create" {
                                return None;
                            }
                            n.data
                                .get("card")
                                .and_then(|c| c.as_str())
                                .map(|c| Ok(c.to_string()))
                        }
                        Err(e) => Some(Err(anyhow::anyhow!(e.to_string()))),
                    }
                },
            )
            .boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn look(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn missing_user_fails_naming_variable() {
        let e = Credentials::from_lookup(look(&[("L15_SURREAL_PASS", "s3cret")])).unwrap_err();
        assert!(e.to_string().contains("L15_SURREAL_USER"));
        assert!(!e.to_string().contains("s3cret"));
    }

    #[test]
    fn missing_password_fails() {
        let e = Credentials::from_lookup(look(&[("L15_SURREAL_USER", "app")])).unwrap_err();
        assert!(e.to_string().contains("L15_SURREAL_PASS"));
    }

    #[test]
    fn empty_values_count_as_missing() {
        let r = Credentials::from_lookup(look(&[
            ("L15_SURREAL_USER", "app"),
            ("L15_SURREAL_PASS", ""),
        ]));
        assert!(r.is_err());
    }

    #[test]
    fn both_pass_sources_rejected() {
        let r = Credentials::from_lookup(look(&[
            ("L15_SURREAL_USER", "app"),
            ("L15_SURREAL_PASS", "a"),
            ("L15_SURREAL_PASS_FILE", "/x"),
        ]));
        assert!(r.is_err());
    }

    #[test]
    fn password_file_is_read_and_trimmed() {
        let p = std::env::temp_dir().join(format!("l15-pw-{}", std::process::id()));
        std::fs::write(&p, "filepw\n").unwrap();
        let c = Credentials::from_lookup(look(&[
            ("L15_SURREAL_USER", "app"),
            ("L15_SURREAL_PASS_FILE", p.to_str().unwrap()),
        ]))
        .unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(c.password, "filepw");
    }

    #[test]
    fn debug_redacts_password() {
        let c = Credentials::new("app", "hunter2");
        let shown = format!("{c:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        // Still useful for debugging: says who, and that a password is set.
        assert!(
            shown.contains("app") && shown.contains("<redacted>"),
            "{shown}"
        );
    }
}
