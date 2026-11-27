//! `GET /cards/{id}/backlinks` -> ids of cards whose body links to `id` (empty if none).
use crate::{ApiError, AppState};
use axum::{
    Json,
    extract::{Path, State},
};

pub async fn handler(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(st.store.backlinks(&id).await?))
}
