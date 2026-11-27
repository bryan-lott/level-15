mod common;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use l15_core::Card;

#[tokio::test]
async fn snapshot_rebuilds_card() {
    let (app, _) = app().await;
    let id = create(&app, "Snap", "hello").await;
    let (s, bytes) = send(
        &app,
        Request::get(format!("/cards/{id}/snapshot"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let c = Card::from_updates(7, &[bytes]).unwrap();
    assert_eq!((c.title(), c.body()), ("Snap".into(), "hello".into()));
}

#[tokio::test]
async fn unknown_card_is_404() {
    let (app, _) = app().await;
    let (s, _) = send(
        &app,
        Request::get("/cards/nope/snapshot")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
