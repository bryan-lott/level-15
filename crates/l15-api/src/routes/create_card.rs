//! `POST /cards` `{title, body}` -> 201 `{id}`. The reference handler: other routes follow its style.
use crate::{ApiError, AppState, author, reindex};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use l15_core::Card;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct NewCard {
    pub title: String,
    #[serde(default)]
    pub body: String,
}

pub async fn handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(new): Json<NewCard>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if new.title.trim().is_empty() {
        return Err(ApiError::BadRequest("title must not be empty".into()));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut card = Card::new(rand_peer());
    let start = card.version();
    card.set_title(&new.title)?;
    card.insert(0, &new.body)?;
    st.store
        .append(&id, &author(&headers), &card.export_since(&start)?)
        .await?;
    reindex(st.store.as_ref(), &id, &card).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// A fresh Loro peer id per server-side writer (must not collide across writers).
fn rand_peer() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0 >> 1
}
