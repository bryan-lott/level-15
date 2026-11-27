//! Write attribution is server-controlled: the `x-l15-author` header never reaches the store.
mod common;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use l15_core::Card;
use l15_store::{Store, mem::Mem};
use std::sync::Arc;

async fn create_with_headers(app: &Router, headers: &[&str]) -> String {
    let mut req = Request::post("/cards").header("content-type", "application/json");
    for h in headers {
        req = req.header("x-l15-author", *h);
    }
    let body = serde_json::json!({"title": "T", "body": "hi"}).to_string();
    let (s, b) = send(app, req.body(Body::from(body)).unwrap()).await;
    assert_eq!(s, StatusCode::CREATED);
    serde_json::from_slice::<serde_json::Value>(&b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn update_with_headers(app: &Router, id: &str, headers: &[&str]) {
    let (_, snap) = send(
        app,
        Request::get(format!("/cards/{id}/snapshot"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let mut c = Card::from_updates(77, &[snap]).unwrap();
    let v = c.version();
    c.insert(0, "x").unwrap();
    let mut req = Request::post(format!("/cards/{id}/updates"))
        .header("content-type", "application/octet-stream");
    for h in headers {
        req = req.header("x-l15-author", *h);
    }
    let (s, _) = send(
        app,
        req.body(Body::from(c.export_since(&v).unwrap())).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

async fn authors(store: &Arc<dyn Store>, id: &str) -> Vec<String> {
    store
        .load(id)
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.author)
        .collect()
}

#[tokio::test]
async fn create_and_update_ignore_client_author_headers() {
    let (app, store) = app().await;
    for hs in [
        vec![],
        vec!["alice"],
        vec!["mallory", "root"], // multiple header values
        vec![""],
        vec!["operator-but-not"],
    ] {
        let id = create_with_headers(&app, &hs).await;
        update_with_headers(&app, &id, &hs).await;
        assert_eq!(
            authors(&store, &id).await,
            ["operator", "operator"],
            "{hs:?}"
        );
    }
}

#[tokio::test]
async fn server_configured_author_is_used_and_not_overridable() {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app_with_author(store.clone(), "bryan").await;
    let hs = ["alice", "bob"];
    let id = create_with_headers(&app, &hs).await;
    update_with_headers(&app, &id, &hs).await;
    assert_eq!(authors(&store, &id).await, ["bryan", "bryan"]);
}
