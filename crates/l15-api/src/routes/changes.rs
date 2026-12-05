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
    // A broken feed item ends the stream after a `resync` event: the live query behind it may be
    // dead yet silent, so the client must reconnect (and refetch everything) rather than wait.
    let events = futures::stream::unfold((feed, false), |(mut feed, done)| async move {
        if done {
            return None;
        }
        match feed.next().await? {
            Ok(id) => Some((Ok(Event::default().data(id)), (feed, false))),
            Err(e) => {
                eprintln!("changes: feed error, telling the client to resync: {e:#}");
                let ev = Event::default()
                    .event("resync")
                    .data("change feed interrupted");
                Some((Ok(ev), (feed, true)))
            }
        }
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}
