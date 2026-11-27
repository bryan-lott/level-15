//! `POST /cards/{id}/updates`: append a raw Loro update.
use crate::{ApiError, AppState, author, load_card, reindex};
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

    // Reindex card for search/backlinks.
    // TODO: two concurrent updates can reindex out of order, leaving the index one edit stale
    // until the next write. Fix with a per-card reindex worker driven by the change feed.
    reindex(st.store.as_ref(), &id, &card).await?;

    Ok(StatusCode::NO_CONTENT)
}
