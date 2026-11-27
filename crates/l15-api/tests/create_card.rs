mod common;
use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn creates_and_indexes() {
    let (app, store) = app().await;
    let target = create(&app, "Target", "").await;
    let id = create(&app, "Zebra facts", &format!("stripes, see [[{target}]]")).await;
    assert_eq!(store.load(&id).await.unwrap().len(), 1);
    assert_eq!(store.search("zebra", 10).await.unwrap(), vec![id.clone()]);
    assert_eq!(store.backlinks(&target).await.unwrap(), vec![id]);
}

#[tokio::test]
async fn rejects_empty_title() {
    let (app, _) = app().await;
    let (s, _) = post_json(&app, "/cards", serde_json::json!({"title": "  "})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}
