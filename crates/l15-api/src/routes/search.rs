//! `GET /search?q=..&limit=..` -> `[{id, title}, ...]`, best match first. `q` is required but may be empty: an empty query lists all cards ordered by id.
use crate::{ApiError, AppState, load_card};
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct Params {
    pub q: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    20
}

pub async fn handler(
    State(st): State<AppState>,
    Query(p): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let limit = p.limit.clamp(1, 200);
    let mut out = Vec::new();
    for id in st.store.search(&p.q, limit).await? {
        // A card can vanish between search and load; skip it rather than fail the search.
        if let Some(card) = load_card(st.store.as_ref(), &id).await? {
            out.push(json!({"id": id, "title": card.title()}));
        }
    }
    Ok(Json(Value::Array(out)))
}
