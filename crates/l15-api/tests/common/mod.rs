//! Shared test helpers: an app over the in-memory store, and request shortcuts.
#![allow(dead_code)]
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use l15_store::{Store, mem::Mem};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

pub async fn app() -> (Router, Arc<dyn Store>) {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    (l15_api::app(store.clone()).await, store)
}

/// Send a request; returns status and raw body bytes.
pub async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

pub async fn get_json(app: &Router, uri: &str) -> (StatusCode, Value) {
    let (s, b) = send(app, Request::get(uri).body(Body::empty()).unwrap()).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

pub async fn post_json(app: &Router, uri: &str, v: Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(v.to_string()))
        .unwrap();
    let (s, b) = send(app, req).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Create a card via the API; returns its id.
pub async fn create(app: &Router, title: &str, body: &str) -> String {
    let (s, v) = post_json(
        app,
        "/cards",
        serde_json::json!({"title": title, "body": body}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    v["id"].as_str().unwrap().to_string()
}
