//! The reindex worker follows the change feed, so writes that bypass this instance's handlers
//! (i.e. writes by other API instances) still reach search and backlinks.
mod common;
use common::*;
use l15_core::Card;
use serde_json::json;
use std::time::{Duration, Instant};

async fn wait_for(app: &axum::Router, uri: &str, want: serde_json::Value) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, v) = get_json(app, uri).await;
        if v == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{uri} never became {want}, last {v}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn write_straight_to_store_becomes_searchable() {
    let (app, store) = app().await;
    let mut card = Card::new(7);
    let start = card.version();
    card.set_title("Okapi").unwrap();
    card.insert(0, "forest giraffe cousin, see [x](l15:target)")
        .unwrap();
    let bytes = card.export_since(&start).unwrap();
    store
        .append("other-instance-card", "peer", &bytes)
        .await
        .unwrap();

    wait_for(
        &app,
        "/search?q=giraffe",
        json!([{"id": "other-instance-card", "title": "Okapi"}]),
    )
    .await;
}

#[tokio::test]
async fn later_direct_edit_replaces_index_entry() {
    let (app, store) = app().await;
    let id = create(&app, "Tapir", "snout").await;
    let blobs = store.load(&id).await.unwrap();
    let bytes: Vec<Vec<u8>> = blobs.into_iter().map(|b| b.bytes).collect();
    let mut card = Card::from_updates(9, &bytes).unwrap();
    let v = card.version();
    card.insert(0, "marsh ").unwrap();
    store
        .append(&id, "peer", &card.export_since(&v).unwrap())
        .await
        .unwrap();
    wait_for(
        &app,
        "/search?q=marsh",
        json!([{"id": id, "title": "Tapir"}]),
    )
    .await;
}
