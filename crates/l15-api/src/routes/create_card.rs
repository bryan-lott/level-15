//! `POST /cards` `{title, body}` -> 201 `{id}`. The reference handler: other routes follow its style.
use crate::{ApiError, AppState, check_card_size};
use axum::{Json, extract::State, http::StatusCode};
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
    Json(new): Json<NewCard>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if new.title.trim().is_empty() {
        return Err(ApiError::BadRequest("title must not be empty".into()));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut card = Card::new(l15_core::peer_id(uuid::Uuid::new_v4().as_u64_pair().0));
    let start = card.version();
    card.set_title(&new.title)?;
    card.insert(0, &new.body)?;
    check_card_size(&id, &card)?;
    st.store
        .append(&id, &st.author, &card.export_since(&start)?)
        .await?;
    // The card is stored, so a failed index write must not fail the request (a retry would create
    // a duplicate). The reindex worker catches up from the store's change feed or a sweep.
    if let Err(e) = st.indexer.reindex(st.store.as_ref(), &id).await {
        eprintln!("create_card: card {id} stored but not indexed yet: {e:?}");
    }
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}
