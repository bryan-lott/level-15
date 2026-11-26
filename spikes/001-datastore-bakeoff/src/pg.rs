//! PostgreSQL adapter: insert-only blob table, LISTEN/NOTIFY feed, tsvector + GIN search.
use crate::store::{Blob, Store};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_postgres::{AsyncMessage, Client, NoTls};

pub struct Pg {
    pool: Vec<Client>,
    rr: AtomicUsize,
    url: String,
}

async fn connect(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS card_blob (
  id bigserial PRIMARY KEY, card text NOT NULL, author text NOT NULL, bytes bytea NOT NULL,
  created timestamptz NOT NULL DEFAULT now());
CREATE INDEX IF NOT EXISTS card_blob_card ON card_blob (card, id);
CREATE TABLE IF NOT EXISTS card_index (
  card text PRIMARY KEY, title text NOT NULL, body text NOT NULL, links text[] NOT NULL,
  tsv tsvector GENERATED ALWAYS AS (
    setweight(to_tsvector('english', unaccent_imm(title)), 'A') ||
    setweight(to_tsvector('english', unaccent_imm(body)), 'B')) STORED);
CREATE INDEX IF NOT EXISTS card_index_tsv ON card_index USING gin (tsv);
CREATE INDEX IF NOT EXISTS card_index_links ON card_index USING gin (links);
";

impl Pg {
    pub async fn connect(url: &str, pool: usize) -> Result<Self> {
        let mut v = vec![];
        for _ in 0..pool {
            v.push(connect(url).await?);
        }
        // unaccent is not IMMUTABLE, so generated columns need a wrapper.
        v[0].batch_execute(
            "CREATE EXTENSION IF NOT EXISTS unaccent;
             CREATE OR REPLACE FUNCTION unaccent_imm(text) RETURNS text LANGUAGE sql IMMUTABLE PARALLEL SAFE
               AS $$ SELECT public.unaccent('public.unaccent'::regdictionary, $1) $$;",
        )
        .await?;
        v[0].batch_execute(SCHEMA).await?;
        Ok(Pg { pool: v, rr: AtomicUsize::new(0), url: url.into() })
    }
    fn c(&self) -> &Client {
        &self.pool[self.rr.fetch_add(1, Ordering::Relaxed) % self.pool.len()]
    }
}

#[async_trait]
impl Store for Pg {
    fn name(&self) -> &'static str {
        "postgres"
    }
    async fn reset(&self) -> Result<()> {
        self.c().batch_execute("TRUNCATE card_blob, card_index").await?;
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        // One statement: the NOTIFY is delivered when this autocommit transaction commits.
        let r = self
            .c()
            .query_one(
                "WITH ins AS (INSERT INTO card_blob (card, author, bytes) VALUES ($1, $2, $3) RETURNING id)
                 SELECT id, pg_notify('cards', $1) FROM ins",
                &[&card, &author, &bytes],
            )
            .await?;
        Ok(r.get::<_, i64>(0).to_string())
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let rows = self.c().query("SELECT id, author, bytes FROM card_blob WHERE card = $1 ORDER BY id", &[&card]).await?;
        Ok(rows
            .iter()
            .map(|r| Blob { id: r.get::<_, i64>(0).to_string(), author: r.get(1), bytes: r.get(2) })
            .collect())
    }
    async fn compact(&self, card: &str, author: &str, snapshot: &[u8], covered: &[String]) -> Result<()> {
        self.append(card, author, snapshot).await?;
        let ids: Vec<i64> = covered.iter().map(|s| s.parse()).collect::<Result<_, _>>()?;
        self.c().execute("DELETE FROM card_blob WHERE card = $1 AND id = ANY($2)", &[&card, &ids]).await?;
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        self.c()
            .execute(
                "INSERT INTO card_index (card, title, body, links) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (card) DO UPDATE SET title = excluded.title, body = excluded.body, links = excluded.links",
                &[&card, &title, &body, &links],
            )
            .await?;
        Ok(())
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let rows = self
            .c()
            .query(
                "SELECT card FROM card_index, websearch_to_tsquery('english', unaccent_imm($1)) q
                 WHERE tsv @@ q ORDER BY ts_rank(tsv, q) DESC, card LIMIT $2",
                &[&query, &(limit as i64)],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let rows = self.c().query("SELECT card FROM card_index WHERE links @> ARRAY[$1::text]", &[&card]).await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let (client, mut conn) = tokio_postgres::connect(&self.url, NoTls).await?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut msgs = futures::stream::poll_fn(move |cx| conn.poll_message(cx));
            while let Some(m) = msgs.next().await {
                match m {
                    Ok(AsyncMessage::Notification(n)) => {
                        if tx.send(Ok(n.payload().to_string())).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = tx.send(Err(e.into()));
                        break;
                    }
                }
            }
        });
        client.batch_execute("LISTEN cards").await?;
        // The stream owns the client so the LISTEN session stays open as long as the stream lives.
        Ok(tokio_stream::wrappers::UnboundedReceiverStream::new(rx)
            .map(move |m| {
                let _keep = &client;
                m
            })
            .boxed())
    }
}
