//! TODO: see the route list in lib.rs.
use crate::AppState;
use axum::{extract::State, http::StatusCode};

pub async fn handler(State(_st): State<AppState>) -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}
