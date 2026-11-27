//! `POST /cards/{id}/updates`: append a raw Loro update.
use crate::{ApiError, AppState, author, load_card};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};

pub async fn handler(
    State(st): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    // Empty body is bad
    if body.is_empty() {
        return Err(ApiError::BadRequest("empty update".into()));
    }

    // Load existing card
    let Some(mut card) = load_card(st.store.as_ref(), &id).await? else {
        return Err(ApiError::NotFound);
    };

    // Validate and merge update
    if let Err(e) = card.import(&body) {
        return Err(ApiError::BadRequest(format!("invalid Loro update: {e:#}")));
    }

    // Append to store
    st.store.append(&id, &author(&headers), &body).await?;

    // Reindex now so the writer can search its own write immediately. The indexer reloads the
    // card under a per-card lock rather than using `card` above, so concurrent updates (and the
    // feed-driven worker) can't commit a stale index entry over a fresher one.
    st.indexer.reindex(st.store.as_ref(), &id).await?;

    Ok(StatusCode::NO_CONTENT)
}
