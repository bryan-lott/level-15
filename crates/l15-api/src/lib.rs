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
pub mod routes;

use axum::{
    Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use l15_core::Card;
use l15_store::Store;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn Store>,
    /// Author recorded on every write; never taken from the request.
    pub author: Arc<str>,
}

/// Identity recorded on writes unless configured otherwise.
pub const DEFAULT_AUTHOR: &str = "operator";

pub fn app(store: Arc<dyn Store>) -> Router {
    app_with_author(store, DEFAULT_AUTHOR)
}

/// Like [`app`], with a server-configured author for all writes.
pub fn app_with_author(store: Arc<dyn Store>, author: &str) -> Router {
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
            author: author.into(),
        })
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
