//! XTDB 2.x adapter over the Postgres wire protocol.
//!
//! XTDB has no LISTEN/NOTIFY and no full-text search, so:
//! - the change feed polls `_system_from` (XTDB's built-in per-row system-time column),
//! - search is a substring match per word (no stemming, no ranking, full scan).
use crate::store::{Blob, Store};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};
use tokio_postgres::{Client, NoTls, types::Type};

pub struct Xt {
    pool: Vec<Client>,
    rr: AtomicUsize,
    url: String,
    poll: Duration,
}

async fn connect(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

impl Xt {
    pub async fn connect(url: &str, pool: usize, poll: Duration) -> Result<Self> {
        let mut v = vec![];
        for _ in 0..pool {
            v.push(connect(url).await?);
        }
        // A table XTDB has never seen is a planning error, not an empty result: seed both.
        v[0].batch_execute(
            "INSERT INTO card_blob (_id, card, author, bytes) VALUES ('__init__', '__init__', '', NULL);
             INSERT INTO card_index (_id, title, body, links) VALUES ('__init__', '', '', ['__none__']);
             INSERT INTO card_link (_id, src, dst) VALUES ('__init__', '__init__', '__none__');",
        )
        .await?;
        Ok(Xt { pool: v, rr: AtomicUsize::new(0), url: url.into(), poll })
    }
    fn c(&self) -> &Client {
        &self.pool[self.rr.fetch_add(1, Ordering::Relaxed) % self.pool.len()]
    }
}

#[async_trait]
impl Store for Xt {
    fn name(&self) -> &'static str {
        "xtdb"
    }
    async fn reset(&self) -> Result<()> {
        // DELETE keeps history in XTDB (that is the point of it); ERASE would remove it.
        self.c().batch_execute("DELETE FROM card_blob WHERE _id <> '__init__'; DELETE FROM card_index WHERE _id <> '__init__'; DELETE FROM card_link WHERE _id <> '__init__';").await?;
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        // XTDB describes DML as having 0 parameters, so tokio-postgres' normal prepare path rejects
        // it; query_typed sends the parameter types itself and skips that check.
        self.c()
            .query_typed(
                "INSERT INTO card_blob (_id, card, author, bytes) VALUES ($1, $2, $3, $4)",
                &[(&id, Type::TEXT), (&card, Type::TEXT), (&author, Type::TEXT), (&bytes, Type::BYTEA)],
            )
            .await?;
        Ok(id)
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let rows = self.c().query("SELECT _id, author, bytes FROM card_blob WHERE card = $1", &[&card]).await?;
        Ok(rows.iter().map(|r| Blob { id: r.get(0), author: r.get(1), bytes: r.get(2) }).collect())
    }
    async fn compact(&self, card: &str, author: &str, snapshot: &[u8], covered: &[String]) -> Result<()> {
        self.append(card, author, snapshot).await?;
        for chunk in covered.chunks(200) {
            let list = chunk.iter().map(|id| format!("'{}'", id.replace('\'', "''"))).collect::<Vec<_>>().join(",");
            self.c().execute(&format!("DELETE FROM card_blob WHERE _id IN ({list})"), &[]).await?;
        }
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        // INSERT on an existing _id replaces the document in XTDB.
        // Backlinks use one row per link: filtering a plain column is ~36x faster than UNNEST
        // over an array at 20k cards (XTDB has no secondary indexes).
        let c = self.c();
        c.query_typed("DELETE FROM card_link WHERE src = $1", &[(&card, Type::TEXT)]).await?;
        for l in links {
            let id = format!("{card}>{l}");
            c.query_typed("INSERT INTO card_link (_id, src, dst) VALUES ($1, $2, $3)", &[(&id, Type::TEXT), (&card, Type::TEXT), (l, Type::TEXT)]).await?;
        }
        c
            .query_typed(
                "INSERT INTO card_index (_id, title, body, links) VALUES ($1, $2, $3, $4)",
                &[(&card, Type::TEXT), (&title, Type::TEXT), (&body, Type::TEXT), (&links, Type::TEXT_ARRAY)],
            )
            .await?;
        Ok(())
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let words = crate::mem::words(query);
        if words.is_empty() {
            return Ok(vec![]);
        }
        // Not ILIKE: in XTDB 2.2.1 `%` does not match across newlines, so multi-line cards never match.
        let cond = (1..=words.len()).map(|i| format!("POSITION(${i} IN LOWER(title || ' ' || body)) > 0")).collect::<Vec<_>>().join(" AND ");
        let pats: Vec<String> = words.clone();
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = pats.iter().map(|p| p as _).collect();
        let sql = format!("SELECT _id FROM card_index WHERE {cond} ORDER BY _id LIMIT {limit}");
        let rows = self.c().query(&sql, &params).await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let rows = self
            .c()
            .query("SELECT DISTINCT src FROM card_link WHERE dst = $1", &[&card])
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let c = connect(&self.url).await?;
        let poll = self.poll;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            // Start from "now" according to the database, not this machine's clock.
            let mut last: SystemTime = match c.query_one("SELECT CURRENT_TIMESTAMP", &[]).await {
                Ok(r) => r.get(0),
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
            };
            loop {
                match c
                    .query_typed(
                        "SELECT card, _system_from FROM card_blob WHERE _system_from > $1 ORDER BY _system_from",
                        &[(&last, Type::TIMESTAMPTZ)],
                    )
                    .await
                {
                    Ok(rows) => {
                        for r in rows {
                            last = last.max(r.get(1));
                            if tx.send(Ok(r.get::<_, String>(0))).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.into()));
                        return;
                    }
                }
                tokio::time::sleep(poll).await;
            }
        });
        Ok(tokio_stream::wrappers::UnboundedReceiverStream::new(rx).boxed())
    }
}
