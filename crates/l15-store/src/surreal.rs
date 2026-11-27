//! SurrealDB 4 adapter (WebSocket): blob records, LIVE SELECT for the feed, a BM25 FULLTEXT
//! index for search, and `CONTAINS` over an indexed array for backlinks.
use crate::store::{Blob, Store};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use surrealdb::Surreal;
use surrealdb::engine::remote::ws::{Client, Ws};
use surrealdb::opt::auth::Root;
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

impl Surr {
    pub async fn connect(addr: &str) -> Result<Self> {
        let db = Surreal::new::<Ws>(addr).await?;
        db.signin(Root {
            username: "root".into(),
            password: "pw".into(),
        })
        .await?;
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
            return Ok(vec![]);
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
