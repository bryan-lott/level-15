mod common;
use axum::http::StatusCode;
use common::*;
use serde_json::json;

#[tokio::test]
async fn finds_cards_with_titles() {
    let (app, _) = app().await;
    let z = create(&app, "Zebras", "striped horses").await;
    create(&app, "Lions", "big cats").await;
    let (s, v) = get_json(&app, "/search?q=striped").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!([{"id": z, "title": "Zebras"}]));
    let (_, v) = get_json(&app, "/search?q=nothing-matches").await;
    assert_eq!(v, json!([]));
}

#[tokio::test]
async fn respects_limit_and_requires_q() {
    let (app, _) = app().await;
    for i in 0..5 {
        create(&app, &format!("Card {i}"), "common word").await;
    }
    let (_, v) = get_json(&app, "/search?q=common&limit=2").await;
    assert_eq!(v.as_array().unwrap().len(), 2);
    let (_, v) = get_json(&app, "/search?q=common").await;
    assert_eq!(v.as_array().unwrap().len(), 5);
    let (s, _) = get_json(&app, "/search").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn empty_query_lists_all_cards_with_limit() {
    let (app, _) = app().await;
    for i in 0..5 {
        create(&app, &format!("Card {i}"), "x").await;
    }
    let (s, v) = get_json(&app, "/search?q=").await;
    assert_eq!(s, StatusCode::OK);
    let all = v.as_array().unwrap().clone();
    assert_eq!(all.len(), 5);
    let (_, v) = get_json(&app, "/search?q=&limit=2").await;
    assert_eq!(v.as_array().unwrap()[..], all[..2]);
}
