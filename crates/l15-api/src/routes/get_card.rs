//! `GET /cards/{id}`: return merged card.
use crate::{ApiError, AppState, card_view, load_card};
use axum::{
    Json,
    extract::{Path, State},
};
use serde_json::Value;

pub async fn handler(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    // Load and merge the card.
    let card_opt = load_card(st.store.as_ref(), &id).await?;
    let card = match card_opt {
        Some(c) => c,
        None => return Err(ApiError::NotFound),
    };
    // Build JSON response.
    Ok(Json(card_view(&id, &card)))
}
