//! SurrealDB 4 adapter (WebSocket): blob records, LIVE SELECT for the feed, a BM25 FULLTEXT
//! index for search, and `CONTAINS` over an indexed array for backlinks.
use crate::store::{Blob, Related, Store, related_words};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use surrealdb::Surreal;
use surrealdb::engine::remote::ws::{Client, Ws};
use surrealdb::opt::auth::Database;
use surrealdb::types::{Action, Bytes, SurrealValue};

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

#[derive(SurrealValue)]
struct ScoreRow {
    card: String,
    s: f64,
}

const SCHEMA: &str = "
DEFINE TABLE IF NOT EXISTS blob SCHEMALESS;
DEFINE INDEX IF NOT EXISTS blob_card ON blob FIELDS card;
DEFINE INDEX IF NOT EXISTS blob_bid ON blob FIELDS bid;
DEFINE TABLE IF NOT EXISTS card SCHEMALESS;
DEFINE INDEX IF NOT EXISTS card_name ON card FIELDS name UNIQUE;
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
        // `card` (one record per card id, written by `append`) is what `list_cards` pages over.
        // Blobs written before it existed, or whose `card` row was lost, have no record. Fill in
        // the missing rows on every connect: `INSERT IGNORE` skips existing ids, so it is
        // idempotent and safe when two instances connect at once.
        db.query(
            "INSERT IGNORE INTO card (
                 SELECT type::record('card', card) AS id, card AS name FROM blob GROUP BY card
             );",
        )
        .await?
        .check()?;
        Ok(Surr { db })
    }
}

#[async_trait]
impl Store for Surr {
    fn name(&self) -> &'static str {
        "surreal"
    }
    async fn reset(&self) -> Result<()> {
        self.db
            .query("DELETE blob; DELETE card; DELETE idx;")
            .await?
            .check()?;
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        let bid = uuid::Uuid::new_v4().simple().to_string();
        self.db
            .query(
                "BEGIN;
                 UPSERT type::record('card', $card) SET name = $card RETURN NONE;
                 CREATE blob CONTENT { bid: $bid, card: $card, author: $author, bytes: $bytes } RETURN NONE;
                 COMMIT;",
            )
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
    async fn related(&self, text: &str, exclude: &str, limit: usize) -> Result<Vec<Related>> {
        let words = related_words(text);
        if words.is_empty() || limit == 0 {
            return Ok(vec![]);
        }
        let mut r = self
            .db
            .query(format!(
                "SELECT card, search::score(0) AS s FROM idx WHERE text @0,OR@ $q AND card != $ex ORDER BY s DESC, card LIMIT {limit}"
            ))
            .bind(("q", words.join(" ")))
            .bind(("ex", exclude.to_string()))
            .await?;
        let rows: Vec<ScoreRow> = r.take(0)?;
        Ok(rows
            .into_iter()
            .map(|c| Related {
                id: c.card,
                score: c.s,
            })
            .collect())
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
                "SELECT name AS card FROM card WHERE name > $after ORDER BY name LIMIT {limit}"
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
                        Ok(n) => feed_item(&n.action, &n.data),
                        Err(e) => Some(Err(anyhow::anyhow!(e.to_string()))),
                    }
                },
            )
            .boxed())
    }
}

/// What one live-query notification means for the change feed: the card id for a new blob, an
/// error when the live query itself died or broke (so the consumer resweeps), nothing otherwise.
fn feed_item(action: &Action, data: &serde_json::Value) -> Option<Result<String>> {
    match action {
        Action::Create => data
            .get("card")
            .and_then(|c| c.as_str())
            .map(|c| Ok(c.to_string())),
        Action::Killed | Action::Error => Some(Err(anyhow::anyhow!("live query {action}: {data}"))),
        Action::Update | Action::Delete => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    /// Needs the dev DB (L15_SURREAL, L15_SURREAL_USER, L15_SURREAL_PASS); skipped otherwise.
    #[tokio::test]
    async fn list_cards_backfills_blobs_that_predate_the_card_table() {
        let Ok(addr) = std::env::var("L15_SURREAL") else {
            eprintln!("skipped: L15_SURREAL unset");
            return;
        };
        let _lock = DB_LOCK.lock().await;
        let creds = Credentials::from_env().unwrap();
        let id = format!("backfill-{}", uuid::Uuid::new_v4().simple());
        let s = Surr::connect(&addr, &creds).await.unwrap();
        s.append(&id, "t", b"x").await.unwrap();
        s.append(&id, "t", b"y").await.unwrap();
        // The state of a database written before `card` existed.
        s.db.query("DELETE card").await.unwrap().check().unwrap();
        assert!(s.list_cards(None, 1000).await.unwrap().is_empty());
        let s = Surr::connect(&addr, &creds).await.unwrap();
        let all = s.list_cards(None, 100_000).await.unwrap();
        assert_eq!(all.iter().filter(|c| **c == id).count(), 1);
        // Paging resumes strictly after the cursor.
        let after = s.list_cards(Some(&id), 100_000).await.unwrap();
        assert!(after.iter().all(|c| *c > id));
    }

    /// The dev DB is shared and several tests wipe the `card` table: run them one at a time.
    static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn dev_db() -> Option<(String, Credentials)> {
        let Ok(addr) = std::env::var("L15_SURREAL") else {
            eprintln!("skipped: L15_SURREAL unset");
            return None;
        };
        Some((addr, Credentials::from_env().unwrap()))
    }

    /// Needs the dev DB; skipped otherwise. Prints how long a related query takes over 2,000
    /// cards for a 300-word paragraph (the latency budget is 50 ms; the assertion is looser
    /// because the DB is shared and may be busy). Its cards are deleted afterwards.
    #[tokio::test]
    async fn related_over_2000_cards_is_fast_enough_to_run_while_typing() {
        let _lock = DB_LOCK.lock().await;
        let Some((addr, creds)) = dev_db() else {
            return;
        };
        let s = Surr::connect(&addr, &creds).await.unwrap();
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let prefix = format!("relperf-{tag}-");
        let mut seed = 7u64;
        let mut prose = |n: usize| -> String {
            const SYL: [&str; 12] = [
                "ka", "lo", "mi", "ra", "te", "vu", "zo", "ni", "pa", "se", "du", "fi",
            ];
            (0..n)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let r = (seed >> 33) as usize;
                    let n = (r % 1700) * (r % 1700) / 1700 + r % 7;
                    format!(
                        "{}{}{}x",
                        SYL[n % 12],
                        SYL[(n / 12) % 12],
                        SYL[(n / 144) % 12]
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        for i in 0..2000 {
            let body = prose(60);
            s.put_index(&format!("{prefix}{i:04}"), &format!("Card {i}"), &body, &[])
                .await
                .unwrap();
        }
        let paragraph = prose(300);
        let mut times = vec![];
        let mut found = 0;
        for _ in 0..7 {
            let t = std::time::Instant::now();
            let got = s.related(&paragraph, "", 10).await.unwrap();
            times.push(t.elapsed());
            found = got.len();
        }
        s.db.query("DELETE idx WHERE string::starts_with(card, $p)")
            .bind(("p", prefix))
            .await
            .unwrap()
            .check()
            .unwrap();
        times.sort();
        eprintln!(
            "surreal related, 2000 cards, 300-word paragraph: min {:?} median {:?} max {:?}",
            times[0],
            times[times.len() / 2],
            times[times.len() - 1]
        );
        assert_eq!(found, 10, "paragraph found no cards");
        assert!(
            times[times.len() / 2] < std::time::Duration::from_millis(250),
            "median {:?}",
            times[times.len() / 2]
        );
    }

    /// Needs the dev DB; skipped otherwise.
    #[tokio::test]
    async fn connect_backfills_cards_missing_beside_existing_card_rows() {
        let _lock = DB_LOCK.lock().await;
        let Some((addr, creds)) = dev_db() else {
            return;
        };
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let (a, b, c) = (
            format!("bf-{tag}-a"),
            format!("bf-{tag}-b"),
            format!("bf-{tag}-c"),
        );
        let s = Surr::connect(&addr, &creds).await.unwrap();
        s.append(&a, "t", b"x").await.unwrap();
        s.append(&b, "t", b"x").await.unwrap();
        s.db.query("DELETE card").await.unwrap().check().unwrap();
        // The `card` table is no longer empty, but A and B have no row.
        s.append(&c, "t", b"x").await.unwrap();
        let s = Surr::connect(&addr, &creds).await.unwrap();
        let all = s.list_cards(None, 100_000).await.unwrap();
        for id in [&a, &b, &c] {
            assert_eq!(all.iter().filter(|x| *x == id).count(), 1, "{id}");
        }
    }

    /// Needs the dev DB; skipped otherwise.
    #[tokio::test]
    async fn concurrent_connects_both_succeed_without_duplicate_cards() {
        let _lock = DB_LOCK.lock().await;
        let Some((addr, creds)) = dev_db() else {
            return;
        };
        let id = format!("race-{}", uuid::Uuid::new_v4().simple());
        let s = Surr::connect(&addr, &creds).await.unwrap();
        s.append(&id, "t", b"x").await.unwrap();
        s.db.query("DELETE card").await.unwrap().check().unwrap();
        let (x, y) = tokio::join!(Surr::connect(&addr, &creds), Surr::connect(&addr, &creds));
        let (x, _y) = (x.unwrap(), y.unwrap());
        let all = x.list_cards(None, 100_000).await.unwrap();
        assert_eq!(all.iter().filter(|c| **c == id).count(), 1);
    }

    /// Needs the dev DB; skipped otherwise.
    #[tokio::test]
    async fn list_cards_pages_one_at_a_time_in_order() {
        let _lock = DB_LOCK.lock().await;
        let Some((addr, creds)) = dev_db() else {
            return;
        };
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let ids: Vec<String> = (0..5).map(|i| format!("pg-{tag}-{i}")).collect();
        let s = Surr::connect(&addr, &creds).await.unwrap();
        for id in ids.iter().rev() {
            s.append(id, "t", b"x").await.unwrap();
        }
        // Other tests share the DB, so walk from just before our ids until they run out.
        let start = format!("pg-{tag}");
        let mut after = start.clone();
        let mut seen = Vec::new();
        loop {
            let page = s.list_cards(Some(&after), 1).await.unwrap();
            assert!(page.len() <= 1);
            let Some(id) = page.into_iter().next() else {
                break;
            };
            if !id.starts_with(&start) {
                break;
            }
            after = id.clone();
            seen.push(id);
        }
        assert_eq!(seen, ids);
    }

    #[test]
    fn feed_item_reports_created_cards_only() {
        let d = json!({"card": "c1"});
        assert_eq!(feed_item(&Action::Create, &d).unwrap().unwrap(), "c1");
        assert!(feed_item(&Action::Create, &json!({})).is_none());
        assert!(feed_item(&Action::Update, &d).is_none());
        assert!(feed_item(&Action::Delete, &d).is_none());
    }

    #[test]
    fn feed_item_surfaces_a_dead_live_query_as_an_error() {
        let e = feed_item(&Action::Killed, &json!(null))
            .unwrap()
            .unwrap_err();
        assert!(e.to_string().contains("KILLED"), "{e}");
        let e = feed_item(&Action::Error, &json!("boom"))
            .unwrap()
            .unwrap_err();
        assert!(e.to_string().contains("boom"), "{e}");
    }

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
