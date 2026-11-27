mod common;
use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn returns_merged_card() {
    let (app, _) = app().await;
    let other = create(&app, "Other", "").await;
    let id = create(&app, "Title", &format!("body with [[{other}]]")).await;
    let (s, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v,
        serde_json::json!({"id": id, "title": "Title", "body": format!("body with [[{other}]]"), "links": [other]})
    );
}

#[tokio::test]
async fn unknown_card_is_404() {
    let (app, _) = app().await;
    let (s, _) = get_json(&app, "/cards/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
