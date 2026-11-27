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
//! The author of a write comes from the `x-l15-author` header (default "anonymous").
pub mod routes;

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::{FutureExt, StreamExt, stream::BoxStream};
use l15_core::Card;
use l15_store::Store;
use std::{collections::BTreeSet, sync::Arc, time::Duration};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn Store>,
}

/// Build the router and start this instance's reindex worker (see [`reindex_worker`]).
/// Must be called inside a Tokio runtime. Subscribes to the change feed before returning, so
/// any write made after `app` returns is seen by the worker.
pub async fn app(store: Arc<dyn Store>) -> Router {
    let feed = match store.subscribe().await {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("reindex: initial subscribe failed, will retry: {e:#}");
            None
        }
    };
    tokio::spawn(reindex_worker(store.clone(), feed));
    Router::new()
        .route("/cards", post(routes::create_card::handler))
        .route("/cards/{id}", get(routes::get_card::handler))
        .route("/cards/{id}/snapshot", get(routes::snapshot::handler))
        .route("/cards/{id}/updates", post(routes::post_update::handler))
        .route("/cards/{id}/backlinks", get(routes::backlinks::handler))
        .route("/search", get(routes::search::handler))
        .route("/changes", get(routes::changes::handler))
        .with_state(AppState { store })
}

/// Background task: for every card id on the change feed, reload the card and reindex it.
///
/// Events arrive after their blob was appended and are handled one at a time, so the last
/// reindex of a card always sees all of its blobs, whichever instance wrote them. Ids already
/// queued are coalesced. Feed errors (e.g. lag) and reindex failures are logged and skipped; a
/// feed that ends is resubscribed after a pause.
async fn reindex_worker(
    store: Arc<dyn Store>,
    mut feed: Option<BoxStream<'static, anyhow::Result<String>>>,
) {
    loop {
        let mut stream = match feed.take() {
            Some(f) => f,
            None => match store.subscribe().await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("reindex: subscribe failed: {e:#}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            },
        };
        while let Some(first) = stream.next().await {
            // Collect this event plus everything already queued, dropping duplicate ids.
            let mut pending = BTreeSet::new();
            let mut item = Some(first);
            while let Some(ev) = item {
                match ev {
                    Ok(id) => {
                        pending.insert(id);
                    }
                    Err(e) => eprintln!("reindex: change feed error: {e:#}"),
                }
                item = stream.next().now_or_never().flatten();
            }
            for id in pending {
                if let Err(e) = reindex_id(store.as_ref(), &id).await {
                    eprintln!("reindex: card {id}: {e:?}");
                }
            }
        }
        eprintln!("reindex: change feed ended, resubscribing");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn reindex_id(store: &dyn Store, id: &str) -> Result<(), ApiError> {
    if let Some(card) = load_card(store, id).await? {
        reindex(store, id, &card).await?;
    }
    Ok(())
}

/// Author of a write, from the `x-l15-author` header.
pub fn author(h: &HeaderMap) -> String {
    h.get("x-l15-author")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("anonymous")
        .to_string()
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
pub async fn reindex(store: &dyn Store, id: &str, card: &Card) -> Result<(), ApiError> {
    store
        .put_index(id, &card.title(), &card.body(), &card.links())
        .await?;
    Ok(())
}

/// Any handler error: 400 for bad input, 404, otherwise 500 with the error text.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound,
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
            ApiError::Internal(e) => {
                (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response()
            }
        }
    }
}
