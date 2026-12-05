//! In-memory reference adapter: defines the semantics the real adapters must match.
use crate::store::{Blob, Related, Store, related_words};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Default)]
struct Inner {
    next: u64,
    blobs: BTreeMap<String, Vec<(String, Blob)>>, // card -> (id, blob)
    index: BTreeMap<String, (String, String, Vec<String>)>,
    /// card -> distinct words of "title body", kept beside `index` so `related` need not
    /// re-tokenize every card per query.
    wordsets: BTreeMap<String, HashSet<String>>,
}

impl Default for Mem {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct Mem {
    inner: Arc<Mutex<Inner>>,
    tx: broadcast::Sender<String>,
}

impl Mem {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(4096);
        Mem {
            inner: Arc::default(),
            tx,
        }
    }
}

pub fn words(q: &str) -> Vec<String> {
    q.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

#[async_trait]
impl Store for Mem {
    fn name(&self) -> &'static str {
        "mem"
    }
    async fn reset(&self) -> Result<()> {
        *self.inner.lock().unwrap() = Inner::default();
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        let id = {
            let mut g = self.inner.lock().unwrap();
            g.next += 1;
            let id = g.next.to_string();
            let b = Blob {
                id: id.clone(),
                author: author.into(),
                bytes: bytes.to_vec(),
            };
            g.blobs
                .entry(card.into())
                .or_default()
                .push((id.clone(), b));
            id
        };
        let _ = self.tx.send(card.into());
        Ok(id)
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let g = self.inner.lock().unwrap();
        Ok(g.blobs
            .get(card)
            .map(|v| v.iter().map(|(_, b)| b.clone()).collect())
            .unwrap_or_default())
    }
    async fn compact(
        &self,
        card: &str,
        author: &str,
        snapshot: &[u8],
        covered: &[String],
    ) -> Result<()> {
        self.append(card, author, snapshot).await?;
        let mut g = self.inner.lock().unwrap();
        if let Some(v) = g.blobs.get_mut(card) {
            v.retain(|(id, _)| !covered.contains(id));
        }
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        let set = words(&format!("{title} {body}")).into_iter().collect();
        let mut g = self.inner.lock().unwrap();
        g.index
            .insert(card.into(), (title.into(), body.into(), links.to_vec()));
        g.wordsets.insert(card.into(), set);
        Ok(())
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let ws = words(query);
        let g = self.inner.lock().unwrap();
        Ok(g.index
            .iter()
            .filter(|(_, (t, b, _))| {
                // Empty query: every card (ids come out ordered, the map is a BTreeMap).
                let have = words(&format!("{t} {b}"));
                ws.iter().all(|w| have.contains(w))
            })
            .map(|(k, _)| k.clone())
            .take(limit)
            .collect())
    }
    async fn related(&self, text: &str, exclude: &str, limit: usize) -> Result<Vec<Related>> {
        let ws = related_words(text);
        if ws.is_empty() || limit == 0 {
            return Ok(vec![]);
        }
        let g = self.inner.lock().unwrap();
        // df: how many cards contain each query word.
        let df = |w: &String| g.wordsets.values().filter(|s| s.contains(w)).count();
        let n = g.wordsets.len() as f64;
        let idf: Vec<f64> = ws
            .iter()
            .map(|w| (1.0 + n / df(w).max(1) as f64).ln())
            .collect();
        let mut out: Vec<Related> = g
            .wordsets
            .iter()
            .filter(|(id, _)| id.as_str() != exclude)
            .filter_map(|(id, set)| {
                let score: f64 = ws
                    .iter()
                    .zip(&idf)
                    .filter(|(w, _)| set.contains(*w))
                    .map(|(_, i)| i)
                    .sum();
                (score > 0.0).then(|| Related {
                    id: id.clone(),
                    score,
                })
            })
            .collect();
        // BTreeMap order is id order and the sort is stable, so ties come out by id.
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out.truncate(limit);
        Ok(out)
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let g = self.inner.lock().unwrap();
        Ok(g.index
            .iter()
            .filter(|(_, (_, _, l))| l.iter().any(|x| x == card))
            .map(|(k, _)| k.clone())
            .collect())
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        let g = self.inner.lock().unwrap();
        Ok(g.blobs
            .iter()
            .filter(|(k, v)| !v.is_empty() && after.is_none_or(|a| k.as_str() > a))
            .map(|(k, _)| k.clone())
            .take(limit)
            .collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let rx = self.tx.subscribe();
        Ok(tokio_stream::wrappers::BroadcastStream::new(rx)
            .map(|r| r.map_err(anyhow::Error::from))
            .boxed())
    }
}
