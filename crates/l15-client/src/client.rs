//! Typed HTTP client: one method per API route, plus the reconnecting change stream.
use futures::{Stream, StreamExt, stream};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fmt,
    net::{IpAddr, ToSocketAddrs},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use url::{Host, Url};

#[derive(Debug)]
pub enum Error {
    /// Transport failure (connect, TLS, body read).
    Http(reqwest::Error),
    /// The server answered with a non-success status.
    Status(StatusCode, String),
    /// The server's blob/JSON could not be understood, or it sent too much.
    Decode(String),
    /// The API URL is not plain HTTP to a loopback address.
    InvalidUrl(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Http(e) => write!(f, "http: {e}"),
            Error::Status(s, m) => write!(f, "server returned {s}: {m}"),
            Error::Decode(m) => write!(f, "decode: {m}"),
            Error::InvalidUrl(m) => write!(f, "invalid API URL: {m}"),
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
pub struct RelatedHit {
    pub id: String,
    pub title: String,
    /// About 160 characters of the card body around the first word shared with the query.
    pub snippet: String,
    /// The card's visible text, at most 600 characters and then `…`; only when asked for
    /// ([`Client::related_with_bodies`]), else empty.
    #[serde(default)]
    pub body: String,
    /// Relevance, higher is closer. Comparable only within one response (the first hit has the
    /// highest score); not normalised across queries.
    pub score: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CardView {
    pub id: String,
    pub title: String,
    pub body: String,
    pub links: Vec<String>,
}

/// Network limits. The defaults suit production; tests shrink them.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// TCP connect timeout for every call.
    pub connect_timeout: Duration,
    /// Whole-request timeout for ordinary calls (not the `/changes` stream).
    pub request_timeout: Duration,
    /// `/changes` is dropped and reconnected after this long without a byte (the server's
    /// keep-alive is 15 s, so the default is twice that).
    pub idle_timeout: Duration,
    /// A `/changes` connection that stayed up this long resets the reconnect backoff.
    pub stable_after: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(30),
            stable_after: Duration::from_secs(10),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    tuning: Tuning,
}

impl Client {
    /// `base_url` like `http://127.0.0.1:3000` (a trailing slash is fine).
    ///
    /// The client sends no author: the server attributes every write to its own configured
    /// single-operator identity (`L15_AUTHOR`).
    pub fn new(base_url: &str) -> Self {
        Client {
            http: Self::build_http(Tuning::default()),
            base: base_url.trim_end_matches('/').to_string(),
            tuning: Tuning::default(),
        }
    }

    /// Like [`Client::new`], but refuses anything except plain HTTP to a loopback address
    /// (see [`validate_api_url`]), so card content can't be sent to another host.
    pub fn try_new(base_url: &str) -> Result<Self, Error> {
        Ok(Self::new(&validate_api_url(base_url)?))
    }

    fn build_http(t: Tuning) -> reqwest::Client {
        reqwest::Client::builder()
            // Card content must only go to the API itself: ignore HTTP_PROXY & co., and never
            // follow a redirect (a port squatter could bounce POST bodies to another host).
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(t.connect_timeout)
            .build()
            .expect("reqwest client config is valid")
    }

    /// Replace the network limits (timeouts, backoff reset); mainly for tests.
    pub fn with_tuning(mut self, tuning: Tuning) -> Self {
        self.http = Self::build_http(tuning);
        self.tuning = tuning;
        self
    }

    /// Build the URL `base/seg/seg/..`, percent-encoding each segment.
    fn url(&self, segments: &[&str]) -> Result<reqwest::Url, Error> {
        let mut url = reqwest::Url::parse(&self.base).map_err(|e| Error::Decode(e.to_string()))?;
        let mut path = url
            .path_segments_mut()
            .map_err(|()| Error::Decode("base url cannot have a path".into()))?;
        path.pop_if_empty();
        for seg in segments {
            path.push(seg);
        }
        drop(path);
        Ok(url)
    }

    /// `base/cards/{id}[/{tail}]`. Ids come from the server, so empty, `.` and `..` (which
    /// would climb out of the route) are refused.
    fn id_url(&self, id: &str, tail: Option<&str>) -> Result<reqwest::Url, Error> {
        if matches!(id, "" | "." | "..") {
            return Err(Error::Decode(format!("invalid card id {id:?}")));
        }
        match tail {
            Some(t) => self.url(&["cards", id, t]),
            None => self.url(&["cards", id]),
        }
    }

    /// A request with the ordinary-call timeout.
    fn req(&self, method: reqwest::Method, url: reqwest::Url) -> RequestBuilder {
        self.http
            .request(method, url)
            .timeout(self.tuning.request_timeout)
    }

    async fn check(res: Response) -> Result<Response, Error> {
        let status = res.status();
        if status.is_success() {
            Ok(res)
        } else {
            Err(Error::Status(status, error_text(res).await))
        }
    }

    /// The whole body, refusing more than [`MAX_BODY_BYTES`].
    async fn read_capped(mut res: Response) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(Error::Decode(format!(
                    "response too large (over {MAX_BODY_BYTES} bytes)"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn read_json<T: DeserializeOwned>(res: Response) -> Result<T, Error> {
        serde_json::from_slice(&Self::read_capped(res).await?)
            .map_err(|e| Error::Decode(format!("invalid JSON response: {e}")))
    }

    async fn send(rb: RequestBuilder) -> Result<Response, Error> {
        Self::check(rb.send().await?).await
    }

    /// `POST /cards`; returns the new card id.
    pub async fn create(&self, title: &str, body: &str) -> Result<String, Error> {
        let rb = self
            .req(reqwest::Method::POST, self.url(&["cards"])?)
            .json(&serde_json::json!({ "title": title, "body": body }));
        let v: serde_json::Value = Self::read_json(Self::send(rb).await?).await?;
        v["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Decode("create response has no id".into()))
    }

    /// `GET /cards/{id}`.
    pub async fn get(&self, id: &str) -> Result<CardView, Error> {
        let rb = self.req(reqwest::Method::GET, self.id_url(id, None)?);
        Self::read_json(Self::send(rb).await?).await
    }

    /// `GET /cards/{id}/snapshot`: merged Loro snapshot bytes.
    pub async fn snapshot(&self, id: &str) -> Result<Vec<u8>, Error> {
        let rb = self.req(reqwest::Method::GET, self.id_url(id, Some("snapshot"))?);
        Self::read_capped(Self::send(rb).await?).await
    }

    /// `POST /cards/{id}/updates`: append a raw Loro update.
    pub async fn post_update(&self, id: &str, update: &[u8]) -> Result<(), Error> {
        let rb = self
            .req(reqwest::Method::POST, self.id_url(id, Some("updates"))?)
            .header("content-type", "application/octet-stream")
            .body(update.to_vec());
        Self::send(rb).await?;
        Ok(())
    }

    /// `GET /cards/{id}/backlinks`.
    pub async fn backlinks(&self, id: &str) -> Result<Vec<String>, Error> {
        let rb = self.req(reqwest::Method::GET, self.id_url(id, Some("backlinks"))?);
        Self::read_json(Self::send(rb).await?).await
    }

    /// `GET /search?q=..&limit=..`.
    pub async fn search(&self, q: &str, limit: usize) -> Result<Vec<SearchHit>, Error> {
        let rb = self
            .req(reqwest::Method::GET, self.url(&["search"])?)
            .query(&[("q", q), ("limit", &limit.to_string())]);
        Self::read_json(Self::send(rb).await?).await
    }

    /// `GET /related?text=..&exclude=..&limit=..`: cards that connect to `text`, best first.
    /// `exclude` is a card id to leave out (usually the one being edited); `""` excludes none.
    /// The server rejects `text` over 4 KiB and clamps `limit` to 1..=50.
    pub async fn related(
        &self,
        text: &str,
        exclude: &str,
        limit: usize,
    ) -> Result<Vec<RelatedHit>, Error> {
        self.related_query(text, exclude, limit, false).await
    }

    /// Like [`Client::related`], each hit with its `body` (one request, no extra gets).
    pub async fn related_with_bodies(
        &self,
        text: &str,
        exclude: &str,
        limit: usize,
    ) -> Result<Vec<RelatedHit>, Error> {
        self.related_query(text, exclude, limit, true).await
    }

    async fn related_query(
        &self,
        text: &str,
        exclude: &str,
        limit: usize,
        bodies: bool,
    ) -> Result<Vec<RelatedHit>, Error> {
        let mut rb = self
            .req(reqwest::Method::GET, self.url(&["related"])?)
            .query(&[
                ("text", text),
                ("exclude", exclude),
                ("limit", &limit.to_string()),
            ]);
        if bodies {
            rb = rb.query(&[("include_body", "1")]);
        }
        Self::read_json(Self::send(rb).await?).await
    }

    /// Change notifications from `GET /changes` (SSE). Connects lazily on first poll and
    /// reconnects with exponential backoff (100ms .. 5s) when the connection drops; it never
    /// ends. Changes made while disconnected (or before the first connection, e.g. since a
    /// card was pulled) are not replayed, so every new connection, the first included, yields
    /// [`Change::Reconnected`] (first thing on it), and when the server
    /// reports a feed gap it yields [`Change::Resync`]. On either, callers must re-pull
    /// everything they hold (see [`Change::needs_resync`]).
    pub fn changes(&self) -> impl Stream<Item = Change> + Send + 'static {
        struct St {
            client: Client,
            body: Option<futures::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>>,
            buf: Vec<u8>,
            backoff: Duration,
            /// When the current connection was established.
            connected_at: Instant,
        }
        let st = St {
            client: self.clone(),
            body: None,
            buf: Vec::new(),
            backoff: MIN_BACKOFF,
            connected_at: Instant::now(),
        };
        impl St {
            async fn backoff_sleep(&mut self) {
                tokio::time::sleep(self.backoff).await;
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
            }
        }
        stream::unfold(st, |mut st| async move {
            loop {
                // Emit any complete event already buffered.
                if let Some(ev) = take_event(&mut st.buf) {
                    if let Some(change) = ev.into_change() {
                        return Some((change, st));
                    }
                    continue;
                }
                if st.buf.len() > MAX_EVENT_BYTES {
                    // A server that never ends an event; drop it rather than buffer forever.
                    st.buf.clear();
                    st.body = None;
                    st.backoff_sleep().await;
                    continue;
                }
                match st.body.as_mut() {
                    None => {
                        let sent = match st.client.url(&["changes"]) {
                            Ok(url) => {
                                // No whole-request timeout (the body is endless); bound the wait
                                // for headers instead.
                                let rb = st.client.http.request(reqwest::Method::GET, url);
                                match timeout(st.client.tuning.idle_timeout, Self::send(rb)).await {
                                    Ok(r) => r,
                                    Err(_) => {
                                        Err(Error::Decode("timed out waiting for headers".into()))
                                    }
                                }
                            }
                            Err(e) => Err(e),
                        };
                        match sent {
                            Ok(res) => {
                                st.body = Some(res.bytes_stream().boxed());
                                st.buf.clear();
                                st.connected_at = Instant::now();
                                return Some((Change::Reconnected, st));
                            }
                            Err(_) => st.backoff_sleep().await,
                        }
                    }
                    Some(body) => {
                        match timeout(st.client.tuning.idle_timeout, body.next()).await {
                            Ok(Some(Ok(chunk))) => st.buf.extend_from_slice(&chunk),
                            // Error, clean end or idle timeout: drop the connection and retry
                            // after a pause. A connection that stayed up long enough was healthy,
                            // so its drop starts the backoff over; one that closes at once
                            // (accept-and-close) keeps growing it.
                            _ => {
                                st.body = None;
                                if st.connected_at.elapsed() >= st.client.tuning.stable_after {
                                    st.backoff = MIN_BACKOFF;
                                }
                                st.backoff_sleep().await;
                            }
                        }
                    }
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
    /// The stream (re)connected: changes made before it connected were not replayed.
    Reconnected,
}

impl Change {
    /// True when events may have been missed, so every open card/list must be re-pulled.
    pub fn needs_resync(&self) -> bool {
        !matches!(self, Change::CardChanged(_))
    }
}

const MIN_BACKOFF: Duration = Duration::from_millis(100);
/// Largest snapshot or JSON body accepted.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Error-body text kept in [`Error::Status`].
const MAX_ERROR_CHARS: usize = 300;
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// An SSE event larger than this is a misbehaving server; the connection is dropped.
const MAX_EVENT_BYTES: usize = 64 * 1024;

/// The start of an error response's body: at most [`MAX_ERROR_CHARS`] characters, however
/// much the server sends.
async fn error_text(mut res: Response) -> String {
    let mut body = Vec::new();
    // Four bytes per char is the UTF-8 worst case, so this is enough to fill the limit.
    while body.len() < MAX_ERROR_CHARS * 4 {
        match res.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&body);
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(MAX_ERROR_CHARS).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Plain HTTP to a loopback address (or `localhost`, which must resolve only to loopback),
/// no credentials, path, query or fragment. Returns the URL without a trailing slash.
pub fn validate_api_url(raw: &str) -> Result<String, Error> {
    const MESSAGE: &str =
        "API URL must be an HTTP localhost or loopback address with no credentials or path";
    let bad = |detail: String| Error::InvalidUrl(format!("{MESSAGE}{detail}"));
    let url = Url::parse(raw.trim_end_matches('/')).map_err(|e| bad(format!(": {e}")))?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(bad(String::new()));
    }
    let ok = match url.host() {
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        Some(Host::Domain("localhost")) => {
            let port = url.port_or_known_default().unwrap_or(80);
            let addrs: Vec<IpAddr> = ("localhost", port)
                .to_socket_addrs()
                .map_err(|e| bad(format!(": cannot resolve localhost: {e}")))?
                .map(|a| a.ip())
                .collect();
            all_loopback(&addrs)
        }
        _ => false,
    };
    if !ok {
        return Err(bad(String::new()));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// True when there is at least one address and every address is loopback.
fn all_loopback(addresses: &[IpAddr]) -> bool {
    !addresses.is_empty() && addresses.iter().all(IpAddr::is_loopback)
}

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

/// Index of the first blank line in `buf` (`\n\n`, `\r\n\r\n` or a mix) and the length of its
/// terminator, found on raw bytes so no partial UTF-8 is ever decoded.
fn find_blank_line(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while let Some(off) = buf[i..].iter().position(|&b| b == b'\n') {
        let nl = i + off;
        match buf[nl + 1..] {
            [b'\n', ..] => return Some((nl, 2)),
            [b'\r', b'\n', ..] => return Some((nl, 3)),
            _ => i = nl + 1,
        }
    }
    None
}

/// Pop the first complete SSE event (terminated by a blank line) from `buf`.
/// Comment-only blocks (keep-alives) are consumed and yield an empty event.
fn take_event(buf: &mut Vec<u8>) -> Option<SseEvent> {
    let (end, skip) = find_blank_line(buf)?;
    let raw = buf[..end].strip_suffix(b"\r").unwrap_or(&buf[..end]);
    let block = String::from_utf8_lossy(raw).into_owned();
    buf.drain(..end + skip);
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
    fn multibyte_char_split_after_a_completed_event_survives() {
        let mut b = b"data: a\n\ndata: \xC3".to_vec();
        assert_eq!(take_event(&mut b).unwrap().data, "a");
        assert!(take_event(&mut b).is_none());
        b.extend_from_slice(b"\xA9\n\n");
        assert_eq!(take_event(&mut b).unwrap().data, "é");
    }

    #[test]
    fn errors_display_their_cause() {
        assert_eq!(
            Error::Status(StatusCode::NOT_FOUND, "nope".into()).to_string(),
            "server returned 404 Not Found: nope"
        );
        assert_eq!(Error::Decode("bad".into()).to_string(), "decode: bad");
    }

    #[test]
    fn blank_line_variants_are_found() {
        assert_eq!(find_blank_line(b"a\n\nb"), Some((1, 2)));
        assert_eq!(find_blank_line(b"a\r\n\r\nb"), Some((2, 3)));
        assert_eq!(find_blank_line(b"a\nb\n"), None);
        assert_eq!(find_blank_line(b"a\n"), None);
    }

    #[test]
    fn loopback_check_needs_addresses_and_all_of_them() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let other: IpAddr = "10.0.0.1".parse().unwrap();
        assert!(!all_loopback(&[]));
        assert!(all_loopback(&[lo]));
        assert!(!all_loopback(&[lo, other]));
        assert!(!all_loopback(&[other, lo]));
    }

    #[test]
    fn only_card_changes_skip_resync() {
        assert!(!Change::CardChanged("a".into()).needs_resync());
        assert!(Change::Resync.needs_resync());
        assert!(Change::Reconnected.needs_resync());
    }
}
