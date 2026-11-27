//! `GET /cards/{id}/snapshot`: return merged Loro snapshot bytes.
use crate::{ApiError, AppState, load_card};
use axum::{
    extract::{Path, State},
    http::header::CONTENT_TYPE,
    response::IntoResponse,
};

pub async fn handler(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let card_opt = load_card(st.store.as_ref(), &id).await?;
    let card = match card_opt {
        Some(c) => c,
        None => return Err(ApiError::NotFound),
    };
    let bytes = card.snapshot()?;
    Ok(([(CONTENT_TYPE, "application/octet-stream")], bytes))
}
