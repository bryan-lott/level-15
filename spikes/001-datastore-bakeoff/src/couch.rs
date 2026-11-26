//! CouchDB 3.5 adapter: one document per blob, `_all_docs` range reads, `_changes` feed,
//! Nouveau (Lucene) search, and a map view for backlinks.
use crate::store::{Blob, Store};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::stream::{BoxStream, StreamExt};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

pub struct Couch {
    http: Client,
    db: String, // e.g. http://admin:pw@127.0.0.1:59840/level15
}

const DDOC: &str = r#"{
  "views": {
    "backlinks": {"map": "function(doc){ if (doc.type === 'idx' && doc.links) { doc.links.forEach(function(l){ emit(l, null); }); } }"}
  },
  "nouveau": {
    "search": {
      "default_analyzer": "english",
      "index": "function(doc){ if (doc.type === 'idx') { index('text', 'default', doc.title + ' ' + doc.body); } }"
    }
  }
}"#;

impl Couch {
    pub async fn connect(base: &str, db: &str) -> Result<Self> {
        let http = Client::builder().build()?;
        let db = format!("{base}/{db}");
        let r = http.put(&db).send().await?;
        if !(r.status().is_success() || r.status() == StatusCode::PRECONDITION_FAILED) {
            bail!("create db: {} {}", r.status(), r.text().await?);
        }
        let s = Couch { http, db };
        let ddoc: Value = serde_json::from_str(DDOC)?;
        s.put_with_retry("_design/l15", |_| ddoc.clone()).await?;
        Ok(s)
    }

    /// PUT a document, fetching the current `_rev` and retrying on 409 (CouchDB's MVCC check).
    async fn put_with_retry(&self, id: &str, body: impl Fn(Option<&str>) -> Value) -> Result<()> {
        for _ in 0..20 {
            let cur = self.http.get(format!("{}/{}", self.db, enc(id))).send().await?;
            let rev = if cur.status().is_success() { cur.json::<Value>().await?["_rev"].as_str().map(String::from) } else { None };
            let mut doc = body(rev.as_deref());
            if let Some(r) = &rev {
                doc["_rev"] = json!(r);
            }
            let r = self.http.put(format!("{}/{}", self.db, enc(id))).json(&doc).send().await?;
            match r.status() {
                s if s.is_success() => return Ok(()),
                StatusCode::CONFLICT => continue,
                s => bail!("put {id}: {s} {}", r.text().await?),
            }
        }
        bail!("put {id}: too many conflicts")
    }
}

fn enc(id: &str) -> String {
    if id.starts_with("_design/") { id.to_string() } else { id.replace('/', "%2F").replace(':', "%3A") }
}

#[async_trait]
impl Store for Couch {
    fn name(&self) -> &'static str {
        "couch"
    }
    async fn reset(&self) -> Result<()> {
        let _ = self.http.delete(&self.db).send().await?;
        self.http.put(&self.db).send().await?.error_for_status()?;
        let ddoc: Value = serde_json::from_str(DDOC)?;
        self.put_with_retry("_design/l15", |_| ddoc.clone()).await
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        // The card id lives in the doc id, so the changes feed needs no include_docs.
        let id = format!("b:{card}:{}", uuid::Uuid::new_v4().simple());
        let r = self
            .http
            .put(format!("{}/{}", self.db, enc(&id)))
            .json(&json!({"type": "blob", "card": card, "author": author, "bytes": B64.encode(bytes)}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        Ok(format!("{id}|{}", r["rev"].as_str().context("no rev")?))
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let (lo, hi) = (format!("\"b:{card}:\""), format!("\"b:{card}:\u{fff0}\""));
        let r: Value = self
            .http
            .get(format!("{}/_all_docs", self.db))
            .query(&[("startkey", lo.as_str()), ("endkey", hi.as_str()), ("include_docs", "true")])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        r["rows"]
            .as_array()
            .context("rows")?
            .iter()
            .map(|row| {
                let d = &row["doc"];
                Ok(Blob {
                    id: format!("{}|{}", d["_id"].as_str().unwrap_or(""), d["_rev"].as_str().unwrap_or("")),
                    author: d["author"].as_str().unwrap_or("").into(),
                    bytes: B64.decode(d["bytes"].as_str().unwrap_or(""))?,
                })
            })
            .collect()
    }
    async fn compact(&self, card: &str, author: &str, snapshot: &[u8], covered: &[String]) -> Result<()> {
        self.append(card, author, snapshot).await?;
        let docs: Vec<Value> = covered
            .iter()
            .filter_map(|c| c.split_once('|'))
            .map(|(id, rev)| json!({"_id": id, "_rev": rev, "_deleted": true}))
            .collect();
        for chunk in docs.chunks(500) {
            self.http.post(format!("{}/_bulk_docs", self.db)).json(&json!({"docs": chunk})).send().await?.error_for_status()?;
        }
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        let v = json!({"type": "idx", "card": card, "title": title, "body": body, "links": links});
        self.put_with_retry(&format!("i:{card}"), |_| v.clone()).await
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let words = crate::mem::words(query);
        if words.is_empty() {
            return Ok(vec![]);
        }
        let q = words.join(" AND ");
        let r = self
            .http
            .post(format!("{}/_design/l15/_nouveau/search", self.db))
            .json(&json!({"q": q, "limit": limit}))
            .send()
            .await?;
        if !r.status().is_success() {
            bail!("nouveau: {} {}", r.status(), r.text().await?);
        }
        let v: Value = r.json().await?;
        Ok(v["hits"]
            .as_array()
            .context("hits")?
            .iter()
            .filter_map(|h| h["id"].as_str()?.strip_prefix("i:").map(String::from))
            .collect())
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let key = serde_json::to_string(card)?;
        let r: Value = self
            .http
            .get(format!("{}/_design/l15/_view/backlinks", self.db))
            .query(&[("key", key.as_str())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(r["rows"].as_array().context("rows")?.iter().filter_map(|x| x["id"].as_str()?.strip_prefix("i:").map(String::from)).collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let r = self
            .http
            .post(format!("{}/_changes", self.db))
            .query(&[("feed", "continuous"), ("since", "now"), ("heartbeat", "5000"), ("filter", "_selector")])
            .json(&json!({"selector": {"type": "blob"}}))
            .send()
            .await?
            .error_for_status()?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut body = r.bytes_stream();
            let mut buf: Vec<u8> = vec![];
            while let Some(chunk) = body.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(Err(e.into()));
                        return;
                    }
                };
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
                    if v.get("deleted").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(card) = v["id"].as_str().and_then(|id| id.strip_prefix("b:")).and_then(|r| r.rsplit_once(':')).map(|(c, _)| c.to_string()) {
                        if tx.send(Ok(card)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Ok(tokio_stream::wrappers::UnboundedReceiverStream::new(rx).boxed())
    }
}
