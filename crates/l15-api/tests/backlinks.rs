mod common;
use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn lists_linking_cards() {
    let (app, _) = app().await;
    let t = create(&app, "Target", "").await;
    let a = create(&app, "A", &format!("[[{t}]]")).await;
    let b = create(&app, "B", &format!("see [[{t}|it]]")).await;
    let (s, v) = get_json(&app, &format!("/cards/{t}/backlinks")).await;
    assert_eq!(s, StatusCode::OK);
    let mut got: Vec<String> = serde_json::from_value(v).unwrap();
    got.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(got, want);
    let (_, v) = get_json(&app, &format!("/cards/{t}/backlinks")).await;
    assert!(v.is_array());
    let (s, v) = get_json(&app, "/cards/unlinked/backlinks").await;
    assert_eq!((s, v), (StatusCode::OK, serde_json::json!([])));
}
