//! Second review: dead feeds, quarantine bookkeeping, inline reindex failures, import status and
//! card size. Time-sensitive tests run on a paused clock.
mod common;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use futures::stream::{BoxStream, StreamExt};
use http_body_util::BodyExt;
use l15_api::{MAX_CARD_JSON, Recovery, card_view};
use l15_core::Card;
use l15_store::{Blob, Store, mem::Mem};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// What a feed's detail would reveal if it leaked to a client.
const SECRET: &str = "surreal-internal-detail-0xBEEF";

#[derive(Default)]
struct TestStore {
    inner: Mem,
    feed: Mutex<Option<UnboundedSender<Result<String>>>>,
    subscribe_calls: AtomicUsize,
    put_calls: AtomicUsize,
    load_calls: AtomicUsize,
    append_calls: AtomicUsize,
    /// The first this-many `subscribe` calls return a feed that yields one error, then pends.
    err_feeds: AtomicUsize,
    /// Every `subscribe` call does that.
    always_err_feed: AtomicBool,
    /// The next this-many `put_index` calls fail.
    fail_put: AtomicUsize,
    /// The next this-many `list_cards` calls fail.
    fail_list: AtomicUsize,
}

impl TestStore {
    fn send(&self, item: Result<String>) {
        if let Some(tx) = self.feed.lock().unwrap().as_ref() {
            let _ = tx.send(item);
        }
    }
}

#[async_trait]
impl Store for TestStore {
    fn name(&self) -> &'static str {
        "test"
    }
    async fn reset(&self) -> Result<()> {
        self.inner.reset().await
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        self.append_calls.fetch_add(1, SeqCst);
        self.inner.append(card, author, bytes).await // no feed event
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        self.load_calls.fetch_add(1, SeqCst);
        self.inner.load(card).await
    }
    async fn compact(&self, c: &str, a: &str, s: &[u8], covered: &[String]) -> Result<()> {
        self.inner.compact(c, a, s, covered).await
    }
    async fn put_index(&self, card: &str, t: &str, b: &str, links: &[String]) -> Result<()> {
        self.put_calls.fetch_add(1, SeqCst);
        if self.fail_put.load(SeqCst) > 0 {
            self.fail_put.fetch_sub(1, SeqCst);
            return Err(anyhow!("index unavailable"));
        }
        self.inner.put_index(card, t, b, links).await
    }
    async fn search(&self, q: &str, limit: usize) -> Result<Vec<String>> {
        self.inner.search(q, limit).await
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        self.inner.backlinks(card).await
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        if self.fail_list.load(SeqCst) > 0 {
            self.fail_list.fetch_sub(1, SeqCst);
            return Err(anyhow!("listing unavailable"));
        }
        self.inner.list_cards(after, limit).await
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let n = self.subscribe_calls.fetch_add(1, SeqCst);
        if self.always_err_feed.load(SeqCst) || n < self.err_feeds.load(SeqCst) {
            // One error, then open and silent forever.
            return Ok(futures::stream::once(async { Err(anyhow!(SECRET)) })
                .chain(futures::stream::pending())
                .boxed());
        }
        let (tx, rx) = unbounded_channel();
        *self.feed.lock().unwrap() = Some(tx);
        Ok(futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .boxed())
    }
}

fn cfg() -> Recovery {
    Recovery {
        retry_delay: Duration::from_millis(100),
        max_retry_delay: Duration::from_millis(400),
        page_size: 4,
        ..Recovery::default()
    }
}

async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

async fn write_silently(store: &TestStore, id: &str, word: &str) {
    let mut card = Card::new(7);
    let start = card.version();
    card.set_title(&format!("Title {word}")).unwrap();
    card.insert(0, word).unwrap();
    let bytes = card.export_since(&start).unwrap();
    store.append(id, "peer", &bytes).await.unwrap();
}

async fn found(app: &axum::Router, word: &str) -> bool {
    let (_, v) = get_json(app, &format!("/search?q={word}")).await;
    v.as_array().is_some_and(|a| a.len() == 1)
}

async fn post_bytes(app: &axum::Router, id: &str, bytes: Vec<u8>) -> StatusCode {
    let req = Request::post(format!("/cards/{id}/updates"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    send(app, req).await.0
}

/// A client's edit: fetch the snapshot, edit locally, return only the new ops.
async fn client_edit(app: &axum::Router, id: &str, f: impl FnOnce(&mut Card)) -> Vec<u8> {
    let (_, snap) = send(
        app,
        Request::get(format!("/cards/{id}/snapshot"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let mut c = Card::from_updates(l15_core::peer_id(99), &[snap]).unwrap();
    let v = c.version();
    f(&mut c);
    c.export_since(&v).unwrap()
}

// ---- finding 2: a feed that errors and then stays open and silent ----

#[tokio::test(start_paused = true)]
async fn worker_resubscribes_after_a_feed_error_and_indexes_before_the_safety_sweep() {
    let store = Arc::new(TestStore::default());
    store.err_feeds.store(1, SeqCst);
    let rec = Recovery {
        safety_sweep_interval: Duration::from_secs(60),
        ..cfg()
    };
    let app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(1_000).await; // error handled; any error sweep is long done
    assert_eq!(store.subscribe_calls.load(SeqCst), 2, "subscribed again");

    write_silently(&store, "late", "okapi").await;
    store.send(Ok("late".into()));
    sleep_ms(10).await;
    assert!(found(&app, "okapi").await, "indexed from the new feed");
}

#[tokio::test]
async fn changes_sends_resync_then_closes_so_the_client_reconnects() {
    let store = Arc::new(TestStore::default());
    store.always_err_feed.store(true, SeqCst);
    let app = l15_api::app(store.clone()).await;
    let res = tower::ServiceExt::oneshot(
        app.clone(),
        Request::get("/changes").body(Body::empty()).unwrap(),
    )
    .await
    .unwrap();
    let mut body = res.into_body();
    let mut text = String::new();
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = body.frame().await {
            if let Some(d) = frame.unwrap().data_ref() {
                text.push_str(std::str::from_utf8(d).unwrap());
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "stream stayed open after resync: {text:?}");
    assert!(text.contains("event: resync"), "{text:?}");
    // ---- finding 3: no internals on the wire ----
    assert!(!text.contains(SECRET), "leaked feed detail: {text:?}");
}

// ---- finding 5: quarantine bookkeeping ----

#[tokio::test(start_paused = true)]
async fn a_card_that_keeps_failing_on_events_reaches_quarantine() {
    let store = Arc::new(TestStore::default());
    store.append("bad", "peer", b"garbage").await.unwrap();
    let rec = Recovery {
        quarantine_after: 3,
        ..cfg()
    };
    let _app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(10).await; // startup sweep: failure 1
    for _ in 0..2 {
        store.send(Ok("bad".into())); // failures 2 and 3
        sleep_ms(10).await;
    }
    sleep_ms(30_000).await;
    assert_eq!(
        store.load_calls.load(SeqCst),
        3,
        "quarantined after 3 failures, no backoff retries"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_safety_listing_keeps_retry_all_until_a_sweep_succeeds() {
    let store = Arc::new(TestStore::default());
    store.append("bad", "peer", b"garbage").await.unwrap();
    let rec = Recovery {
        quarantine_after: 2,
        safety_sweep_interval: Duration::from_secs(60),
        ..cfg()
    };
    let _app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(5_000).await; // quarantined after 2 failed loads
    assert_eq!(store.load_calls.load(SeqCst), 2);
    store.fail_list.store(1, SeqCst); // the safety sweep's listing fails once
    sleep_ms(58_000).await;
    assert_eq!(
        store.load_calls.load(SeqCst),
        3,
        "retried by a safety sweep"
    );
}

// ---- finding 6: the append is durable, so the reindex failure is not the client's error ----

#[tokio::test(start_paused = true)]
async fn create_succeeds_when_only_the_inline_reindex_fails() {
    let store = Arc::new(TestStore::default());
    let app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    sleep_ms(50).await;
    store.fail_put.store(1, SeqCst);
    let (s, v) = post_json(
        &app,
        "/cards",
        serde_json::json!({"title": "T", "body": "b"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap();
    let (s, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!((s, v["title"].as_str()), (StatusCode::OK, Some("T")));
    assert_eq!(store.append_calls.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn update_succeeds_when_only_the_inline_reindex_fails() {
    let store = Arc::new(TestStore::default());
    let app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    let id = create(&app, "T", "hello").await;
    let upd = client_edit(&app, &id, |c| c.insert(5, " world").unwrap()).await;
    store.fail_put.store(1, SeqCst);
    assert_eq!(post_bytes(&app, &id, upd).await, StatusCode::NO_CONTENT);
    let (_, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(v["body"], "hello world");
}

// ---- finding 4: ops whose dependencies are missing never apply ----

#[tokio::test]
async fn update_with_missing_dependencies_is_rejected_and_not_stored() {
    let (app, store) = app().await;
    let id = create(&app, "T", "hello").await;
    // Two edits in sequence; the second depends on the first, which is never posted.
    let mut c = Card::from_updates(
        l15_core::peer_id(5),
        &[send(
            &app,
            Request::get(format!("/cards/{id}/snapshot"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .1],
    )
    .unwrap();
    let v1 = c.version();
    c.insert(5, " one").unwrap();
    let v2 = c.version();
    c.insert(9, " two").unwrap();
    let second = c.export_since(&v2).unwrap();
    let first = c.export_since(&v1).unwrap();
    let blobs = store.load(&id).await.unwrap().len();

    assert_eq!(post_bytes(&app, &id, second).await, StatusCode::CONFLICT);
    assert_eq!(store.load(&id).await.unwrap().len(), blobs, "not stored");
    let (_, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(v["body"], "hello");
    // The full range, dependencies included, is accepted.
    assert_eq!(post_bytes(&app, &id, first).await, StatusCode::NO_CONTENT);
}

// ---- finding 7: the merged card must stay readable through MCP ----

fn json_len(id: &str, title: &str, body: &str) -> usize {
    let mut c = Card::new(1);
    c.set_title(title).unwrap();
    c.insert(0, body).unwrap();
    serde_json::to_vec(&card_view(id, &c)).unwrap().len()
}

#[tokio::test]
async fn update_that_pushes_the_card_past_the_limit_is_413_and_not_stored() {
    let (app, store) = app().await;
    let id = create(&app, "T", &"a".repeat(600_000)).await;
    let upd = client_edit(&app, &id, |c| c.insert(0, &"b".repeat(600_000)).unwrap()).await;
    let blobs = store.load(&id).await.unwrap().len();
    assert_eq!(
        post_bytes(&app, &id, upd).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(store.load(&id).await.unwrap().len(), blobs);
    let (s, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(
        (s, v["body"].as_str().unwrap().len()),
        (StatusCode::OK, 600_000)
    );
}

#[tokio::test]
async fn card_json_exactly_at_the_limit_is_accepted_and_one_more_byte_is_not() {
    let (app, _) = app().await;
    let id = create(&app, "T", "").await;
    let room = MAX_CARD_JSON - json_len(&id, "T", "");
    let upd = client_edit(&app, &id, |c| c.insert(0, &"a".repeat(room)).unwrap()).await;
    assert_eq!(post_bytes(&app, &id, upd).await, StatusCode::NO_CONTENT);
    let (_, raw) = send(
        &app,
        Request::get(format!("/cards/{id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(raw.len(), MAX_CARD_JSON);

    let upd = client_edit(&app, &id, |c| c.insert(0, "a").unwrap()).await;
    assert_eq!(
        post_bytes(&app, &id, upd).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn create_over_the_limit_is_413() {
    let (app, store) = app().await;
    let (s, _) = post_json(
        &app,
        "/cards",
        serde_json::json!({"title": "T", "body": "a".repeat(MAX_CARD_JSON)}),
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(store.search("", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn limit_counts_json_escaping() {
    let (app, _) = app().await;
    // Each newline is 2 bytes in the JSON, so 600k of them is over the limit.
    let (s, _) = post_json(
        &app,
        "/cards",
        serde_json::json!({"title": "T", "body": "\n".repeat(600_000)}),
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn card_limit_leaves_headroom_under_mcps_one_mib_cap() {
    let mib = 1 << 20;
    assert!(
        MAX_CARD_JSON <= mib - (32 << 10),
        "headroom for MCP framing"
    );
    assert!(MAX_CARD_JSON >= mib - (256 << 10), "not needlessly small");
}

#[tokio::test(start_paused = true)]
async fn a_feed_that_errors_at_once_is_resubscribed_at_most_once_per_retry_delay() {
    let store = Arc::new(TestStore::default());
    store.always_err_feed.store(true, SeqCst);
    let _app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    sleep_ms(1_000).await;
    let n = store.subscribe_calls.load(SeqCst);
    assert!((9..=12).contains(&n), "one subscribe per 100 ms, got {n}");
}
