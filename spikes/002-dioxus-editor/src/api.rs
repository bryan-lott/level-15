//! Plain-reqwest client for the level-15 API (crates/l15-client does not exist yet).
//!
//! The client holds a real Loro [`Card`]: it downloads the snapshot, edits locally, and pushes
//! only the new ops (`export_since`), exactly like the API's own tests do.
use anyhow::{Context, Result};
use l15_core::Card;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Summary {
    pub id: String,
    pub title: String,
}

#[derive(Clone)]
pub struct Api {
    base: String,
    http: reqwest::Client,
    author: String,
}

impl Api {
    pub fn new(base: &str, author: &str) -> Self {
        Api {
            base: base.trim_end_matches('/').to_string(),
            http: reqwest::Client::new(),
            author: author.to_string(),
        }
    }

    /// The API has no "list all" route; an empty query matches everything in the mem store.
    pub async fn search(&self, q: &str) -> Result<Vec<Summary>> {
        Ok(self
            .http
            .get(format!("{}/search", self.base))
            .query(&[("q", q), ("limit", "200")])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn create(&self, title: &str, body: &str) -> Result<String> {
        let v: serde_json::Value = self
            .http
            .post(format!("{}/cards", self.base))
            .header("x-l15-author", &self.author)
            .json(&serde_json::json!({"title": title, "body": body}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(v["id"].as_str().context("no id in response")?.to_string())
    }

    /// Raw merged snapshot bytes (import into an open Card to merge remote edits).
    pub async fn snapshot(&self, id: &str) -> Result<Vec<u8>> {
        Ok(self
            .http
            .get(format!("{}/cards/{id}/snapshot", self.base))
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?
            .to_vec())
    }

    /// Follow the SSE change feed, calling `on_id` with each changed card id. Returns when the
    /// connection ends.
    pub async fn watch(&self, mut on_id: impl FnMut(String)) -> Result<()> {
        use futures_util::StreamExt;
        let mut stream = self
            .http
            .get(format!("{}/changes", self.base))
            .send()
            .await?
            .error_for_status()?
            .bytes_stream();
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(i) = buf.find('\n') {
                let line: String = buf.drain(..=i).collect();
                if let Some(id) = line.trim_end().strip_prefix("data:") {
                    on_id(id.trim().to_string());
                }
            }
        }
        Ok(())
    }

    /// Fetch the merged snapshot and load it into a Card that writes as `peer`.
    pub async fn open(&self, id: &str, peer: u64) -> Result<Card> {
        Card::from_updates(peer, &[self.snapshot(id).await?])
    }

    /// Push local ops made since `since`.
    pub async fn push(&self, id: &str, card: &Card, since: &loro::VersionVector) -> Result<()> {
        self.push_bytes(id, card.export_since(since)?).await
    }

    /// Push an already exported update blob.
    pub async fn push_bytes(&self, id: &str, bytes: Vec<u8>) -> Result<()> {
        self.http
            .post(format!("{}/cards/{id}/updates", self.base))
            .header("x-l15-author", &self.author)
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}
