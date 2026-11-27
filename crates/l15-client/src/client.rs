//! Typed HTTP client: one method per API route, plus the reconnecting change stream.
use futures::{Stream, StreamExt, stream};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use std::{fmt, time::Duration};

#[derive(Debug)]
pub enum Error {
    /// Transport failure (connect, TLS, body read).
    Http(reqwest::Error),
    /// The server answered with a non-success status.
    Status(StatusCode, String),
    /// The server's blob/JSON could not be understood.
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Http(e) => write!(f, "http: {e}"),
            Error::Status(s, m) => write!(f, "server returned {s}: {m}"),
            Error::Decode(m) => write!(f, "decode: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http(e)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SearchHit {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CardView {
    pub id: String,
    pub title: String,
    pub body: String,
    pub links: Vec<String>,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    author: String,
}

impl Client {
    /// `base_url` like `http://127.0.0.1:3000` (a trailing slash is fine). Author is "anonymous".
    pub fn new(base_url: &str) -> Self {
        Client {
            http: reqwest::Client::new(),
            base: base_url.trim_end_matches('/').to_string(),
            author: "anonymous".into(),
        }
    }

    /// Set the `x-l15-author` header sent with every request.
    pub fn with_author(mut self, author: &str) -> Self {
        self.author = author.to_string();
        self
    }

    fn req(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .header("x-l15-author", &self.author)
    }

    async fn check(res: Response) -> Result<Response, Error> {
        let status = res.status();
        if status.is_success() {
            Ok(res)
        } else {
            Err(Error::Status(status, res.text().await.unwrap_or_default()))
        }
    }

    async fn send(rb: RequestBuilder) -> Result<Response, Error> {
        Self::check(rb.send().await?).await
    }

    /// `POST /cards`; returns the new card id.
    pub async fn create(&self, title: &str, body: &str) -> Result<String, Error> {
        let rb = self
            .req(reqwest::Method::POST, "/cards")
            .json(&serde_json::json!({ "title": title, "body": body }));
        let v: serde_json::Value = Self::send(rb).await?.json().await?;
        v["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Decode("create response has no id".into()))
    }

    /// `GET /cards/{id}`.
    pub async fn get(&self, id: &str) -> Result<CardView, Error> {
        let rb = self.req(reqwest::Method::GET, &format!("/cards/{id}"));
        Ok(Self::send(rb).await?.json().await?)
    }

    /// `GET /cards/{id}/snapshot`: merged Loro snapshot bytes.
    pub async fn snapshot(&self, id: &str) -> Result<Vec<u8>, Error> {
        let rb = self.req(reqwest::Method::GET, &format!("/cards/{id}/snapshot"));
        Ok(Self::send(rb).await?.bytes().await?.to_vec())
    }

    /// `POST /cards/{id}/updates`: append a raw Loro update.
    pub async fn post_update(&self, id: &str, update: &[u8]) -> Result<(), Error> {
        let rb = self
            .req(reqwest::Method::POST, &format!("/cards/{id}/updates"))
            .header("content-type", "application/octet-stream")
            .body(update.to_vec());
        Self::send(rb).await?;
        Ok(())
    }

    /// `GET /cards/{id}/backlinks`.
    pub async fn backlinks(&self, id: &str) -> Result<Vec<String>, Error> {
        let rb = self.req(reqwest::Method::GET, &format!("/cards/{id}/backlinks"));
        Ok(Self::send(rb).await?.json().await?)
    }

    /// `GET /search?q=..&limit=..`.
    pub async fn search(&self, q: &str, limit: usize) -> Result<Vec<SearchHit>, Error> {
        let rb = self
            .req(reqwest::Method::GET, "/search")
            .query(&[("q", q), ("limit", &limit.to_string())]);
        Ok(Self::send(rb).await?.json().await?)
    }

    /// Change notifications from `GET /changes` (SSE). Connects lazily on first poll and
    /// reconnects with exponential backoff (100ms .. 5s) when the connection drops; it never
    /// ends. Changes made while disconnected are not replayed, so after a reconnect the stream
    /// yields [`Change::Reconnected`] (first thing on the new connection), and when the server
    /// reports a feed gap it yields [`Change::Resync`]. On either, callers must re-pull
    /// everything they hold (see [`Change::needs_resync`]).
    pub fn changes(&self) -> impl Stream<Item = Change> + Send + 'static {
        struct St {
            client: Client,
            body: Option<futures::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>>,
            buf: Vec<u8>,
            backoff: Duration,
            /// A connection was established before, so the next one is a reconnect.
            connected_before: bool,
        }
        let st = St {
            client: self.clone(),
            body: None,
            buf: Vec::new(),
            backoff: MIN_BACKOFF,
            connected_before: false,
        };
        stream::unfold(st, |mut st| async move {
            loop {
                // Emit any complete event already buffered.
                if let Some(ev) = take_event(&mut st.buf) {
                    if let Some(change) = ev.into_change() {
                        return Some((change, st));
                    }
                    continue;
                }
                match st.body.as_mut() {
                    None => {
                        let rb = st.client.req(reqwest::Method::GET, "/changes");
                        match Self::send(rb).await {
                            Ok(res) => {
                                st.body = Some(res.bytes_stream().boxed());
                                st.buf.clear();
                                st.backoff = MIN_BACKOFF;
                                if std::mem::replace(&mut st.connected_before, true) {
                                    return Some((Change::Reconnected, st));
                                }
                            }
                            Err(_) => {
                                tokio::time::sleep(st.backoff).await;
                                st.backoff = (st.backoff * 2).min(MAX_BACKOFF);
                            }
                        }
                    }
                    Some(body) => match body.next().await {
                        Some(Ok(chunk)) => st.buf.extend_from_slice(&chunk),
                        // Error or clean end: drop the connection and retry after a pause.
                        _ => {
                            st.body = None;
                            tokio::time::sleep(st.backoff).await;
                            st.backoff = (st.backoff * 2).min(MAX_BACKOFF);
                        }
                    },
                }
            }
        })
    }
}

/// One item of the change stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A blob was appended to this card.
    CardChanged(String),
    /// The server's change feed had a gap (`event: resync`); changes may have been missed.
    Resync,
    /// The stream lost its connection and re-established it; changes made in between were
    /// not replayed.
    Reconnected,
}

impl Change {
    /// True when events may have been missed, so every open card/list must be re-pulled.
    pub fn needs_resync(&self) -> bool {
        !matches!(self, Change::CardChanged(_))
    }
}

const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Debug, Default, PartialEq)]
struct SseEvent {
    name: Option<String>,
    data: String,
}

impl SseEvent {
    /// The change this event stands for; keep-alives and unknown events yield none.
    fn into_change(self) -> Option<Change> {
        match self.name.as_deref() {
            None | Some("message") if !self.data.is_empty() => Some(Change::CardChanged(self.data)),
            Some("resync") => Some(Change::Resync),
            _ => None,
        }
    }
}

/// Pop the first complete SSE event (terminated by a blank line) from `buf`.
/// Comment-only blocks (keep-alives) are consumed and yield an empty event.
fn take_event(buf: &mut Vec<u8>) -> Option<SseEvent> {
    let text = String::from_utf8_lossy(buf).into_owned();
    let norm = text.replace("\r\n", "\n");
    let end = norm.find("\n\n")?;
    let block = norm[..end].to_string();
    *buf = norm.as_bytes()[end + 2..].to_vec();
    let mut ev = SseEvent::default();
    let mut lines = Vec::new();
    for line in block.lines() {
        if let Some(v) = line.strip_prefix("data:") {
            lines.push(v.strip_prefix(' ').unwrap_or(v).to_string());
        } else if let Some(v) = line.strip_prefix("event:") {
            ev.name = Some(v.trim().to_string());
        }
    }
    ev.data = lines.join("\n");
    Some(ev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_across_chunks() {
        let mut b =
            b"data: abc\n\n: keep\n\nevent: resync\ndata: x\n\nevent: other\ndata: y\n\ndata: de"
                .to_vec();
        let c = |b: &mut Vec<u8>| take_event(b).unwrap().into_change();
        assert_eq!(c(&mut b), Some(Change::CardChanged("abc".into())));
        assert_eq!(c(&mut b), None);
        assert_eq!(c(&mut b), Some(Change::Resync));
        assert_eq!(c(&mut b), None);
        assert!(take_event(&mut b).is_none());
        b.extend_from_slice(b"f\r\n\r\n");
        assert_eq!(c(&mut b), Some(Change::CardChanged("def".into())));
    }

    #[test]
    fn only_card_changes_skip_resync() {
        assert!(!Change::CardChanged("a".into()).needs_resync());
        assert!(Change::Resync.needs_resync());
        assert!(Change::Reconnected.needs_resync());
    }
}
