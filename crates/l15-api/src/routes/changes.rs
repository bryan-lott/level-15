//! `GET /changes` -> Server-Sent Events, one `data: <card id>` per appended blob, from any
//! API instance sharing the store. Clients refetch the card (or its snapshot) on each event.
use crate::{ApiError, AppState};
use axum::{
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
};
use futures::{Stream, StreamExt};
use std::convert::Infallible;

pub async fn handler(
    State(st): State<AppState>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    // Subscribe before returning, so no change made after the response starts is missed.
    let feed = st.store.subscribe().await?;
    let events = feed.filter_map(|r| async move {
        match r {
            Ok(id) => Some(Ok(Event::default().data(id))),
            // A lagging/broken feed item: tell the client to resync everything.
            Err(e) => Some(Ok(Event::default().event("resync").data(format!("{e:#}")))),
        }
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}
