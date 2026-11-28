//! A stale reindex must never overwrite a fresher index entry, whatever order the index writes
//! commit in.
mod common;
use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use futures::stream::BoxStream;
use l15_core::Card;
use l15_store::{Blob, Store, mem::Mem};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// Store wrapper that parks the first `put_index` whose body holds `park_when` (and not
/// `unless`) until released, so a test can force that index write to commit last.
struct Gated {
    inner: Arc<dyn Store>,
    park_when: &'static str,
    unless: &'static str,
    parked: AtomicBool,
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl Store for Gated {
    fn name(&self) -> &'static str {
        "gated"
    }
    async fn reset(&self) -> anyhow::Result<()> {
        self.inner.reset().await
    }
    async fn append(&self, c: &str, a: &str, b: &[u8]) -> anyhow::Result<String> {
        self.inner.append(c, a, b).await
    }
    async fn load(&self, c: &str) -> anyhow::Result<Vec<Blob>> {
        self.inner.load(c).await
    }
    async fn compact(&self, c: &str, a: &str, s: &[u8], v: &[String]) -> anyhow::Result<()> {
        self.inner.compact(c, a, s, v).await
    }
    async fn put_index(&self, c: &str, t: &str, b: &str, l: &[String]) -> anyhow::Result<()> {
        if b.contains(self.park_when)
            && !b.contains(self.unless)
            && !self.parked.swap(true, Ordering::SeqCst)
        {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.put_index(c, t, b, l).await
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> anyhow::Result<Vec<String>> {
        self.inner.list_cards(after, limit).await
    }
    async fn search(&self, q: &str, n: usize) -> anyhow::Result<Vec<String>> {
        self.inner.search(q, n).await
    }
    async fn backlinks(&self, c: &str) -> anyhow::Result<Vec<String>> {
        self.inner.backlinks(c).await
    }
    async fn subscribe(&self) -> anyhow::Result<BoxStream<'static, anyhow::Result<String>>> {
        self.inner.subscribe().await
    }
}

async fn post_update(app: &axum::Router, id: &str, bytes: Vec<u8>) {
    let req = Request::post(format!("/cards/{id}/updates"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    assert_eq!(send(app, req).await.0, StatusCode::NO_CONTENT);
}

async fn wait_for(app: &axum::Router, uri: &str, want: Value) {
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

/// Update A (replaces the link to `old` with "alpha") has its index write parked while update B
/// (adds "beta" and a link to `new`) is applied. A's write is then released, committing after
/// B's index work. The index must still hold both edits and drop the removed link.
#[tokio::test]
async fn stale_index_write_cannot_overwrite_fresher_one() {
    let gated = Arc::new(Gated {
        inner: Arc::new(Mem::new()),
        park_when: "alpha",
        unless: "beta",
        parked: AtomicBool::new(false),
        entered: Notify::new(),
        release: Notify::new(),
    });
    let store: Arc<dyn Store> = gated.clone();
    let app = l15_api::app(store.clone()).await;

    let old = create(&app, "Old", "").await;
    let new = create(&app, "New", "").await;
    let id = create(&app, "Note", &format!("[[{old}]]")).await;
    assert_eq!(store.backlinks(&old).await.unwrap(), vec![id.clone()]);

    let bytes: Vec<Vec<u8>> = store
        .load(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.bytes)
        .collect();
    let mut a = Card::from_updates(31, &bytes).unwrap();
    let mut b = Card::from_updates(32, &bytes).unwrap();
    let (va, vb) = (a.version(), b.version());
    let len = a.body().chars().count();
    a.delete(0, len).unwrap();
    a.insert(0, "alpha").unwrap();
    b.insert(len, &format!(" beta [[{new}]]")).unwrap();
    let (ua, ub) = (a.export_since(&va).unwrap(), b.export_since(&vb).unwrap());

    let ta = tokio::spawn({
        let (app, id) = (app.clone(), id.clone());
        async move { post_update(&app, &id, ua).await }
    });
    tokio::time::timeout(Duration::from_secs(5), gated.entered.notified())
        .await
        .expect("A's index write never started");
    let tb = tokio::spawn({
        let (app, id) = (app.clone(), id.clone());
        async move { post_update(&app, &id, ub).await }
    });
    // Unserialized, B's whole request (fresh index write included) finishes in this window.
    tokio::time::sleep(Duration::from_millis(200)).await;
    gated.release.notify_one();
    ta.await.unwrap();
    tb.await.unwrap();

    let me = || json!([{"id": id.clone(), "title": "Note"}]);
    wait_for(&app, "/search?q=alpha", me()).await;
    wait_for(&app, "/search?q=beta", me()).await;
    wait_for(
        &app,
        &format!("/cards/{new}/backlinks"),
        json!([id.clone()]),
    )
    .await;
    wait_for(&app, &format!("/cards/{old}/backlinks"), json!([])).await;
}
