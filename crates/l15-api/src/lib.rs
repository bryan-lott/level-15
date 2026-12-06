//! HTTP API for level-15.
//!
//! Routes (each handler lives in `routes/<name>.rs`):
//! - `POST /cards`                 create a card from `{title, body}` -> 201 `{id}`
//! - `GET  /cards/{id}`            merged card -> `{id, title, body, links}`
//! - `GET  /cards/{id}/snapshot`   merged Loro snapshot bytes (clients sync their CRDT from this)
//! - `POST /cards/{id}/updates`    append a raw Loro update (octet-stream body) -> 204
//! - `GET  /cards/{id}/backlinks`  ids of cards linking here -> `["id", ...]`
//! - `GET  /search?q=..&limit=..`  -> `[{id, title}, ...]`
//! - `GET  /related?text=..&exclude=<id>&limit=..[&include_body=1]`  -> `[{id, title, snippet, score[, body]}, ...]` (ranked OR search; `body` is the visible text, at most 600 chars)
//! - `GET  /changes`               Server-Sent Events: one `data: <card id>` per change
//!
//! Write attribution is server-controlled: every blob is stored with the server's single-operator
//! identity (`AppState::author`, default `"operator"`, set via `app_with_author` / `L15_AUTHOR`).
//! The `x-l15-author` request header is ignored. This is an audit label for a localhost
//! single-operator API, not authentication; callers are not identified or verified.
//!
//! Threat model: the API is unauthenticated and listens on loopback only, so the attacker is a
//! web page open in a browser on the operator's machine. [`loopback_only`] defends against it:
//! DNS rebinding is stopped by requiring a loopback `Host` for the bound port, and cross-origin
//! requests by rejecting any `Origin` that isn't a loopback origin for that port. Updates must be
//! `application/octet-stream`, which a page cannot send without a CORS preflight (we grant none).
//! Native clients send no `Origin` and are unaffected. 500 responses carry only an error id;
//! the detail goes to stderr.
pub mod routes;

use axum::{
    Router,
    extract::Request,
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::{FutureExt, StreamExt, stream::BoxStream};
use l15_core::Card;
use l15_store::Store;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn Store>,
    pub indexer: Indexer,
    /// Author recorded on every write; never taken from the request.
    pub author: Arc<str>,
}

/// Identity recorded on writes unless configured otherwise.
pub const DEFAULT_AUTHOR: &str = "operator";

/// Serializes reindexing per card. Every reindex (inline after a write, or from the worker)
/// runs under the card's lock and *reloads* the card's blobs inside it, so whichever reindex
/// commits last has seen every blob appended before it took the lock. A request-local snapshot
/// is never indexed, so a slow stale writer can't overwrite a fresher index entry.
#[derive(Clone, Default)]
pub struct Indexer {
    locks: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Indexer {
    /// Number of cards with a live lock-map entry.
    pub fn tracked(&self) -> usize {
        self.locks.lock().unwrap().len()
    }

    /// Reload `id` from the store and rewrite its index entry. No-op if the card has no blobs.
    pub async fn reindex(&self, store: &dyn Store, id: &str) -> Result<(), ApiError> {
        let entry = EntryGuard {
            lock: self
                .locks
                .lock()
                .unwrap()
                .entry(id.to_string())
                .or_default()
                .clone(),
            locks: &self.locks,
            id,
        };
        let _guard = entry.lock.lock().await;
        reindex_id(store, id).await
    }
}

/// Holds a card's lock-map entry for one `reindex` call. Dropping it (also when the future is
/// cancelled mid-await) removes the entry once nobody else holds or waits on it.
struct EntryGuard<'a> {
    lock: Arc<tokio::sync::Mutex<()>>,
    locks: &'a std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    id: &'a str,
}

impl Drop for EntryGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.locks.lock() {
            // Map + `self.lock` = 2 refs: no one else is using the entry.
            if Arc::strong_count(&self.lock) == 2 {
                map.remove(self.id);
            }
        }
    }
}

/// Build the router and start this instance's background reindex worker.
/// Must be called inside a Tokio runtime. Subscribes to the change feed before returning, so
/// any write made after `app` returns is seen by the worker.
pub async fn app(store: Arc<dyn Store>) -> Router {
    app_with(store, DEFAULT_AUTHOR, Recovery::default()).await
}

/// Like [`app`], with a server-configured author for all writes.
pub async fn app_with_author(store: Arc<dyn Store>, author: &str) -> Router {
    app_with(store, author, Recovery::default()).await
}

/// Timing and size limits for the reindex worker's recovery sweeps.
#[derive(Clone, Debug)]
pub struct Recovery {
    /// First pause after a failed subscribe/sweep, and after the feed ends.
    pub retry_delay: Duration,
    /// Failures double the pause up to this cap; it never grows past it.
    pub max_retry_delay: Duration,
    /// Card ids fetched per `list_cards` call during a sweep.
    pub page_size: usize,
    /// A card whose reindex failed this many times in a row is quarantined until a new event.
    pub quarantine_after: u32,
    /// Full sweep this often even when the feed is quiet (guards against a silently dead feed).
    pub safety_sweep_interval: Duration,
}

impl Default for Recovery {
    fn default() -> Self {
        Recovery {
            retry_delay: Duration::from_secs(1),
            max_retry_delay: Duration::from_secs(30),
            page_size: 256,
            quarantine_after: 5,
            safety_sweep_interval: Duration::from_secs(600),
        }
    }
}

/// Like [`app`], with an explicit write author and recovery limits.
pub async fn app_with(store: Arc<dyn Store>, author: &str, recovery: Recovery) -> Router {
    let feed = match store.subscribe().await {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("reindex: initial subscribe failed, will retry: {e:#}");
            None
        }
    };
    let indexer = Indexer::default();
    tokio::spawn(reindex_worker(
        store.clone(),
        indexer.clone(),
        feed,
        recovery,
    ));
    Router::new()
        .route("/cards", post(routes::create_card::handler))
        .route("/cards/{id}", get(routes::get_card::handler))
        .route("/cards/{id}/snapshot", get(routes::snapshot::handler))
        .route("/cards/{id}/updates", post(routes::post_update::handler))
        .route("/cards/{id}/backlinks", get(routes::backlinks::handler))
        .route("/search", get(routes::search::handler))
        .route("/related", get(routes::related::handler))
        .route("/changes", get(routes::changes::handler))
        .with_state(AppState {
            store,
            indexer,
            author: author.into(),
        })
}

/// Background task: for every card id on the change feed, reload the card and reindex it.
///
/// Events arrive after their blob was appended and are handled one at a time, so the last
/// reindex of a card always sees all of its blobs, whichever instance wrote them. Ids already
/// queued are coalesced.
///
/// The feed can silently miss events: a lagging subscriber is told it dropped some, a dropped
/// connection loses everything in between, a restart loses everything while down, and a live
/// query can die without a word. So the worker also *sweeps*: it pages through
/// `Store::list_cards` and reindexes every card. A full sweep runs at startup, after a feed
/// error (at most one per `retry_delay`), after every resubscribe (always subscribing first, so
/// a write during the sweep is still seen on the feed), and every `safety_sweep_interval`. A
/// sweep whose listing fails is retried with exponentially growing pauses capped at
/// `max_retry_delay`.
///
/// A card that fails to reindex is tracked on its own ([`Failures`]): retried with the same
/// backoff, quarantined after `quarantine_after` failures, and released by its next feed event.
/// One bad card therefore costs a few retries, never a sweep per event. Failures are logged and
/// never end the worker.
async fn reindex_worker(
    store: Arc<dyn Store>,
    indexer: Indexer,
    mut feed: Option<BoxStream<'static, anyhow::Result<String>>>,
    cfg: Recovery,
) {
    let mut fails = Failures::default();
    let mut sweep_due = Some(Instant::now());
    let mut retry_all = false; // the due sweep also retries failing and quarantined cards
    let mut delay = cfg.retry_delay; // pause after a failed listing
    let mut last_sweep = Instant::now();
    let mut last_subscribe = Instant::now();
    loop {
        let mut stream = match feed.take() {
            Some(f) => f,
            None => match store.subscribe().await {
                Ok(f) => {
                    last_subscribe = Instant::now();
                    f
                }
                Err(e) => {
                    eprintln!("reindex: subscribe failed: {e:#}");
                    tokio::time::sleep(delay).await;
                    delay = backoff(delay, &cfg);
                    continue;
                }
            },
        };
        let mut feed_failed = false;
        loop {
            let now = Instant::now();
            if sweep_due.is_some_and(|t| t <= now) {
                last_sweep = now;
                if sweep(store.as_ref(), &indexer, &cfg, &mut fails, retry_all).await {
                    sweep_due = None;
                    retry_all = false; // only a completed sweep has retried everything
                    delay = cfg.retry_delay;
                } else {
                    sweep_due = Some(Instant::now() + delay);
                    delay = backoff(delay, &cfg);
                }
            }
            for id in fails.due(Instant::now()) {
                if let Err(e) = indexer.reindex(store.as_ref(), &id).await {
                    fails.fail(&id, &e, &cfg);
                } else {
                    fails.clear(&id);
                }
            }
            let safety_at = last_sweep + cfg.safety_sweep_interval;
            if safety_at <= Instant::now() {
                sweep_due = Some(Instant::now());
                retry_all = true;
                continue;
            }
            let wake = [sweep_due, fails.next_due(), Some(safety_at)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(safety_at);
            let first = match tokio::time::timeout_at(wake, stream.next()).await {
                Ok(ev) => ev,
                Err(_) => continue,
            };
            let Some(first) = first else { break };
            // Collect this event plus everything already queued, dropping duplicate ids.
            let mut pending = BTreeSet::new();
            let mut item = Some(first);
            while let Some(ev) = item {
                match ev {
                    Ok(id) => {
                        pending.insert(id);
                    }
                    Err(e) => {
                        eprintln!("reindex: change feed error, sweep scheduled: {e:#}");
                        feed_failed = true;
                        // The sweep runs after the resubscribe below, which waits until
                        // `retry_delay` after the last subscribe: that wait is the rate limit
                        // (at most one sweep per retry_delay, however many errors).
                        sweep_due = Some(Instant::now());
                    }
                }
                item = stream.next().now_or_never().flatten();
            }
            for id in pending {
                // A new event retries even a quarantined card, but only a success clears its
                // failure count, so a card that keeps failing does reach quarantine.
                match indexer.reindex(store.as_ref(), &id).await {
                    Ok(()) => fails.clear(&id),
                    Err(e) => fails.fail(&id, &e, &cfg),
                }
            }
            if feed_failed {
                // A live query can die and leave its stream open and silent: drop it and
                // subscribe afresh, at most once per `retry_delay`.
                break;
            }
        }
        if feed_failed {
            // The error handler already scheduled a (rate-limited) sweep.
            eprintln!("reindex: change feed failed, resubscribing");
            tokio::time::sleep_until(last_subscribe + cfg.retry_delay).await;
        } else {
            eprintln!("reindex: change feed ended, resubscribing");
            sweep_due = Some(Instant::now());
            tokio::time::sleep(cfg.retry_delay).await;
        }
    }
}

/// Cards that failed to reindex, each with its own retry schedule.
#[derive(Default)]
struct Failures(HashMap<String, Retry>);

struct Retry {
    failures: u32,
    delay: Duration,
    next_at: Instant,
    quarantined: bool,
}

impl Failures {
    /// Note one more failure of `id` and schedule its retry. Returns true when this failure
    /// quarantines the card (the first time only), so the caller can log it once.
    fn record(&mut self, id: &str, cfg: &Recovery) -> bool {
        let r = self.0.entry(id.to_string()).or_insert(Retry {
            failures: 0,
            delay: cfg.retry_delay / 2, // doubled below to the first delay
            next_at: Instant::now(),
            quarantined: false,
        });
        r.failures += 1;
        r.delay = backoff(r.delay, cfg);
        r.next_at = Instant::now() + r.delay;
        let newly = r.failures >= cfg.quarantine_after && !r.quarantined;
        r.quarantined |= newly;
        newly
    }

    /// [`record`](Self::record), and log the failure (once, when the card is quarantined).
    fn fail(&mut self, id: &str, err: &ApiError, cfg: &Recovery) {
        if self.record(id, cfg) {
            eprintln!(
                "reindex: card {id} quarantined after {} failures (last: {err:?}); \
                 retried on its next change or safety sweep",
                cfg.quarantine_after
            );
        } else {
            eprintln!("reindex: card {id}: {err:?}");
        }
    }

    fn clear(&mut self, id: &str) {
        self.0.remove(id);
    }

    fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Ids whose retry time has come.
    fn due(&self, now: Instant) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, r)| !r.quarantined && r.next_at <= now)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn next_due(&self) -> Option<Instant> {
        self.0
            .values()
            .filter(|r| !r.quarantined)
            .map(|r| r.next_at)
            .min()
    }
}

fn backoff(d: Duration, cfg: &Recovery) -> Duration {
    (d * 2).min(cfg.max_retry_delay)
}

/// Reindex every card, `page_size` ids at a time. Returns whether the listing completed; a card
/// that fails is recorded in `fails`, not reported here. Cards already in `fails` are left to
/// their own schedule unless `retry_all`.
async fn sweep(
    store: &dyn Store,
    indexer: &Indexer,
    cfg: &Recovery,
    fails: &mut Failures,
    retry_all: bool,
) -> bool {
    let page_size = cfg.page_size.max(1);
    let mut after: Option<String> = None;
    loop {
        let page = match store.list_cards(after.as_deref(), page_size).await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("reindex: sweep list failed: {e:#}");
                return false;
            }
        };
        let Some(last) = page.last().cloned() else {
            return true;
        };
        // A store that doesn't advance would loop forever.
        if after.as_deref().is_some_and(|a| last.as_str() <= a) {
            eprintln!("reindex: sweep: list_cards did not advance past {last}");
            return false;
        }
        for id in &page {
            if !retry_all && fails.contains(id) {
                continue;
            }
            // Through the per-card lock, like every other reindex (see [`Indexer`]).
            match indexer.reindex(store, id).await {
                Ok(()) => fails.clear(id),
                Err(e) => fails.fail(id, &e, cfg),
            }
        }
        if page.len() < page_size {
            return true;
        }
        after = Some(last);
    }
}

async fn reindex_id(store: &dyn Store, id: &str) -> Result<(), ApiError> {
    if let Some(card) = load_card(store, id).await? {
        reindex(store, id, &card).await?;
    }
    Ok(())
}

/// Largest JSON a card may serialize to in `GET /cards/{id}` (see [`card_view`]). MCP caps tool
/// responses at 1 MiB, so this leaves 64 KiB for its framing and untrusted-content labels.
pub const MAX_CARD_JSON: usize = (1 << 20) - (64 << 10);

/// The JSON `GET /cards/{id}` returns for a merged card.
pub fn card_view(id: &str, card: &Card) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "title": card.title(),
        "body": card.body(),
        "links": card.links(),
    })
}

/// 413 unless `card`'s JSON ([`card_view`]) fits in [`MAX_CARD_JSON`].
pub fn check_card_size(id: &str, card: &Card) -> Result<(), ApiError> {
    if serde_json::to_vec(&card_view(id, card))?.len() > MAX_CARD_JSON {
        return Err(ApiError::PayloadTooLarge);
    }
    Ok(())
}

/// Load every blob of `id` and merge them. `None` if the card has no blobs (doesn't exist).
pub async fn load_card(store: &dyn Store, id: &str) -> Result<Option<Card>, ApiError> {
    let blobs = store.load(id).await?;
    if blobs.is_empty() {
        return Ok(None);
    }
    let bytes: Vec<Vec<u8>> = blobs.into_iter().map(|b| b.bytes).collect();
    // Peer 0: this Card is only read, never edited.
    Ok(Some(Card::from_updates(0, &bytes)?))
}

/// Rewrite the card's search/backlink entry from its merged state.
async fn reindex(store: &dyn Store, id: &str, card: &Card) -> Result<(), ApiError> {
    store
        .put_index(id, &card.title(), &card.body(), &card.links())
        .await?;
    Ok(())
}

/// Wrap `app` so it only serves requests aimed at the loopback address `port` is bound to:
/// 403 unless `Host` is `127.0.0.1`, `localhost` or `[::1]` with that port, and, when an
/// `Origin` header is present, unless it is `http://` plus one of those same authorities.
pub fn loopback_only(app: Router, port: u16) -> Router {
    app.layer(middleware::from_fn(
        move |req: Request, next: Next| async move {
            let h = req.headers();
            let host_ok = h
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| loopback_authority(v, port));
            let origin_ok = h.get(header::ORIGIN).is_none_or(|o| {
                o.to_str()
                    .ok()
                    .and_then(|o| o.strip_prefix("http://"))
                    .is_some_and(|a| loopback_authority(a, port))
            });
            if host_ok && origin_ok {
                next.run(req).await
            } else {
                StatusCode::FORBIDDEN.into_response()
            }
        },
    ))
}

/// Whether `a` is exactly `<loopback name>:<port>` (name compared case-insensitively).
fn loopback_authority(a: &str, port: u16) -> bool {
    let a = a.to_ascii_lowercase();
    ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|n| a == format!("{n}:{port}"))
}

/// Any handler error: 400 for bad input, 404, 409, 413, 415, otherwise 500 with a generic message and id.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound,
    Conflict(String),
    PayloadTooLarge,
    UnsupportedMediaType,
    Internal(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError::Internal(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m).into_response(),
            ApiError::NotFound => StatusCode::NOT_FOUND.into_response(),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, m).into_response(),
            ApiError::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("card would exceed {MAX_CARD_JSON} bytes of JSON"),
            )
                .into_response(),
            ApiError::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
            ApiError::Internal(e) => {
                let id = uuid::Uuid::new_v4();
                eprintln!("internal error {id}: {e:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("internal error (id {id})"),
                )
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Recovery {
        Recovery {
            retry_delay: Duration::from_millis(100),
            max_retry_delay: Duration::from_millis(400),
            quarantine_after: 3,
            ..Recovery::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn record_reports_quarantine_once_at_the_threshold() {
        let mut f = Failures::default();
        let c = cfg();
        assert!(!f.record("a", &c));
        assert!(!f.record("a", &c));
        assert!(f.record("a", &c), "third failure quarantines");
        assert!(!f.record("a", &c), "reported only once");
        assert!(!f.record("b", &c), "ids are counted separately");
    }

    #[tokio::test(start_paused = true)]
    async fn due_follows_the_per_id_backoff_and_skips_quarantined() {
        let mut f = Failures::default();
        let c = cfg();
        let t0 = Instant::now();
        f.record("a", &c);
        assert!(f.contains("a") && !f.contains("b"));
        assert!(f.due(t0).is_empty());
        assert_eq!(f.next_due(), Some(t0 + c.retry_delay));
        assert_eq!(f.due(t0 + c.retry_delay), ["a"]);
        f.clear("a");
        assert!(!f.contains("a") && f.next_due().is_none());
        for _ in 0..3 {
            f.record("q", &c);
        }
        assert!(f.contains("q"), "quarantined ids stay tracked");
        assert!(f.due(t0 + Duration::from_secs(99)).is_empty());
        assert!(f.next_due().is_none());
    }
}
