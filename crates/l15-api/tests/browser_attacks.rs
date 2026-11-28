//! A web page on the operator's machine must not be able to read or write cards: DNS rebinding
//! (wrong Host), cross-origin requests (Origin), CORS-free "simple" POSTs (Content-Type), and
//! internal error text in 500 bodies.
mod common;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use futures::stream::BoxStream;
use l15_store::{Blob, Store, mem::Mem};
use std::sync::Arc;

const PORT: u16 = 7415;
const HOST: &str = "127.0.0.1:7415";

/// The guarded router, plus a card created through the unguarded one.
async fn guarded() -> (Router, String) {
    let (open, _) = app().await;
    let id = create(&open, "Secret", "hidden").await;
    (l15_api::loopback_only(open, PORT), id)
}

fn get(uri: &str, host: Option<&str>, origin: Option<&str>) -> Request<Body> {
    let mut r = Request::get(uri);
    if let Some(h) = host {
        r = r.header("host", h);
    }
    if let Some(o) = origin {
        r = r.header("origin", o);
    }
    r.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn host_header_must_be_loopback_with_bound_port() {
    let (app, _) = guarded().await;
    for host in [HOST, "localhost:7415", "[::1]:7415", "LOCALHOST:7415"] {
        let (s, _) = send(&app, get("/search?q=", Some(host), None)).await;
        assert_eq!(s, StatusCode::OK, "{host} should be allowed");
    }
    for host in [
        Some("evil.example:7415"),
        Some("evil.example"),
        Some("127.0.0.1"),
        Some("127.0.0.1:80"),
        Some("localhost:7416"),
        Some("localhost.evil.example:7415"),
        Some("127.0.0.1:7415.evil.example"),
        Some(""),
        None,
    ] {
        for uri in ["/search?q=", "/cards/x/snapshot", "/changes"] {
            let (s, _) = send(&app, get(uri, host, None)).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{host:?} {uri}");
        }
    }
    let post = Request::post("/cards")
        .header("host", "evil.example:7415")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"title":"x","body":"y"}"#))
        .unwrap();
    assert_eq!(send(&app, post).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn origin_must_be_loopback_when_present() {
    let (app, _) = guarded().await;
    for origin in [
        "http://127.0.0.1:7415",
        "http://localhost:7415",
        "http://[::1]:7415",
    ] {
        let (s, _) = send(&app, get("/search?q=", Some(HOST), Some(origin))).await;
        assert_eq!(s, StatusCode::OK, "{origin} should be allowed");
    }
    for origin in [
        "http://evil.example",
        "http://evil.example:7415",
        "null",
        "http://127.0.0.1:7416",
        "http://127.0.0.1",
        "https://127.0.0.1:7415",
        "http://localhost.evil.example:7415",
    ] {
        let (s, _) = send(&app, get("/search?q=", Some(HOST), Some(origin))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{origin}");
    }
}

#[tokio::test]
async fn update_requires_octet_stream() {
    let (app, id) = guarded().await;
    let post = |ct: Option<&str>| {
        let mut r = Request::post(format!("/cards/{id}/updates")).header("host", HOST);
        if let Some(ct) = ct {
            r = r.header("content-type", ct);
        }
        r.body(Body::from(vec![1, 2, 3])).unwrap()
    };
    for ct in [
        Some("text/plain"),
        Some("text/plain;charset=UTF-8"),
        Some("application/x-www-form-urlencoded"),
        Some("multipart/form-data; boundary=x"),
        Some("application/json"),
        Some("application/octet-streamx"),
        None,
    ] {
        let (s, _) = send(&app, post(ct)).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ct:?}");
    }
    // An accepted type gets past the check (then fails as an invalid update, not 415).
    for ct in ["application/octet-stream", "Application/Octet-Stream"] {
        let (s, _) = send(&app, post(Some(ct))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{ct}");
    }
}

/// Mem, except search fails with a message that looks like a DB error with a path.
struct Broken(Mem);

const SECRET: &str = "surrealkv open failed at /home/operator/.local/share/l15/db";

#[async_trait]
impl Store for Broken {
    fn name(&self) -> &'static str {
        "broken"
    }
    async fn reset(&self) -> Result<()> {
        self.0.reset().await
    }
    async fn append(&self, c: &str, a: &str, b: &[u8]) -> Result<String> {
        self.0.append(c, a, b).await
    }
    async fn load(&self, c: &str) -> Result<Vec<Blob>> {
        self.0.load(c).await
    }
    async fn compact(&self, c: &str, a: &str, s: &[u8], covered: &[String]) -> Result<()> {
        self.0.compact(c, a, s, covered).await
    }
    async fn put_index(&self, c: &str, t: &str, b: &str, l: &[String]) -> Result<()> {
        self.0.put_index(c, t, b, l).await
    }
    async fn search(&self, _: &str, _: usize) -> Result<Vec<String>> {
        Err(anyhow!(SECRET))
    }
    async fn backlinks(&self, c: &str) -> Result<Vec<String>> {
        self.0.backlinks(c).await
    }
    async fn list_cards(&self, a: Option<&str>, l: usize) -> Result<Vec<String>> {
        self.0.list_cards(a, l).await
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        self.0.subscribe().await
    }
}

#[tokio::test]
async fn internal_errors_are_generic_with_distinct_ids() {
    let store: Arc<dyn Store> = Arc::new(Broken(Mem::new()));
    let app = l15_api::app(store).await;
    let (s1, b1) = send(&app, get("/search?q=x", None, None)).await;
    let (s2, b2) = send(&app, get("/search?q=x", None, None)).await;
    assert_eq!(s1, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(s2, StatusCode::INTERNAL_SERVER_ERROR);
    let (t1, t2) = (
        String::from_utf8(b1).unwrap(),
        String::from_utf8(b2).unwrap(),
    );
    for t in [&t1, &t2] {
        assert!(
            !t.contains("surrealkv") && !t.contains("/home"),
            "leaked: {t}"
        );
        assert!(t.starts_with("internal error (id "), "{t}");
    }
    assert_ne!(t1, t2, "each error gets its own id");
}
