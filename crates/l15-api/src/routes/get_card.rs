//! `GET /cards/{id}`: return merged card.
use crate::{AppState, load_card, ApiError};
use axum::{extract::{Path, State}, Json, response::IntoResponse};
use serde_json::{json, Value};

pub async fn handler(State(st): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    // Load and merge the card.
    let card_opt = load_card(st.store.as_ref(), &id).await?;
    let card = match card_opt {
        Some(c) => c,
        None => return Err(ApiError::NotFound),
    };
    // Build JSON response.
    let body = Json(json!({
        "id": id,
        "title": card.title(),
        "body": card.body(),
        "links": card.links(),
    }));
    Ok(body)
}
