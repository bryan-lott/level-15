//! HTTP API for level-15.
//!
//! Routes (each handler lives in `routes/<name>.rs`):
//! - `POST /cards`                 create a card from `{title, body}` -> 201 `{id}`
//! - `GET  /cards/{id}`            merged card -> `{id, title, body, links}`
//! - `GET  /cards/{id}/snapshot`   merged Loro snapshot bytes (clients sync their CRDT from this)
//! - `POST /cards/{id}/updates`    append a raw Loro update (octet-stream body) -> 204
//! - `GET  /cards/{id}/backlinks`  ids of cards linking here -> `["id", ...]`
//! - `GET  /search?q=..&limit=..`  -> `[{id, title}, ...]`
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
    http::{HeaderMap, StatusCode, header},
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
    /// Reload `id` from the store and rewrite its index entry. No-op if the card has no blobs.
    pub async fn reindex(&self, store: &dyn Store, id: &str) -> Result<(), ApiError> {
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default()
            .clone();
        let result = {
            let _guard = lock.lock().await;
            reindex_id(store, id).await
        };
        // Drop the map entry once nobody else holds or waits on it (map + `lock` = 2 refs).
        let mut map = self.locks.lock().unwrap();
        if Arc::strong_count(&lock) == 2 {
            map.remove(id);
        }
        result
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
}

impl Default for Recovery {
    fn default() -> Self {
        Recovery {
            retry_delay: Duration::from_secs(1),
            max_retry_delay: Duration::from_secs(30),
            page_size: 256,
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
/// connection loses everything in between, and a restart loses everything while down. So the
/// worker also *sweeps*: it pages through `Store::list_cards` and reindexes every card. A sweep
/// runs at startup, after every feed error, and after every resubscribe (always subscribing
/// first, so a write during the sweep is still seen on the feed). A sweep that fails in any part
/// stays pending and is retried, with exponentially growing pauses capped at
/// `max_retry_delay`; failures are logged and never end the worker.
async fn reindex_worker(
    store: Arc<dyn Store>,
    indexer: Indexer,
    mut feed: Option<BoxStream<'static, anyhow::Result<String>>>,
    cfg: Recovery,
) {
    let mut sweep_pending = true;
    let mut delay = cfg.retry_delay;
    loop {
        let mut stream = match feed.take() {
            Some(f) => f,
            None => match store.subscribe().await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("reindex: subscribe failed: {e:#}");
                    tokio::time::sleep(delay).await;
                    delay = backoff(delay, &cfg);
                    continue;
                }
            },
        };
        loop {
            if sweep_pending {
                if sweep(store.as_ref(), &indexer, cfg.page_size).await {
                    sweep_pending = false;
                    delay = cfg.retry_delay;
                } else {
                    delay = backoff(delay, &cfg);
                }
            }
            let first = if sweep_pending {
                // Wait for the retry time, but keep serving events meanwhile.
                match tokio::time::timeout(delay, stream.next()).await {
                    Ok(ev) => ev,
                    Err(_) => continue,
                }
            } else {
                stream.next().await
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
                        sweep_pending = true;
                    }
                }
                item = stream.next().now_or_never().flatten();
            }
            for id in pending {
                if let Err(e) = indexer.reindex(store.as_ref(), &id).await {
                    eprintln!("reindex: card {id}: {e:?}");
                    sweep_pending = true;
                }
            }
        }
        eprintln!("reindex: change feed ended, resubscribing");
        sweep_pending = true;
        tokio::time::sleep(cfg.retry_delay).await;
    }
}

fn backoff(d: Duration, cfg: &Recovery) -> Duration {
    (d * 2).min(cfg.max_retry_delay)
}

/// Reindex every card, `page_size` ids at a time. Returns whether everything succeeded.
async fn sweep(store: &dyn Store, indexer: &Indexer, page_size: usize) -> bool {
    let page_size = page_size.max(1);
    let mut ok = true;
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
            return ok;
        };
        // A store that doesn't advance would loop forever.
        if after.as_deref().is_some_and(|a| last.as_str() <= a) {
            eprintln!("reindex: sweep: list_cards did not advance past {last}");
            return false;
        }
        for id in &page {
            // Through the per-card lock, like every other reindex (see [`Indexer`]).
            if let Err(e) = indexer.reindex(store, id).await {
                eprintln!("reindex: sweep: card {id}: {e:?}");
                ok = false;
            }
        }
        if page.len() < page_size {
            return ok;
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

/// Any handler error: 400 for bad input, 404, 415, otherwise 500 with a generic message and id.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound,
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
