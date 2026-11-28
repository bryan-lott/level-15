//! The change feed may drop events (lag), end (disconnect), or fail to subscribe. The reindex
//! worker must repair search and backlinks anyway, with no further write to the affected card.
//!
//! Determinism: `FaultyStore` wraps `Mem` but owns the feed. Nothing reaches the worker unless
//! the test sends it, so "a missed event" is simply a blob appended without an event.
mod common;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use common::*;
use futures::stream::{BoxStream, StreamExt};
use l15_api::Recovery;
use l15_core::Card;
use l15_store::{Blob, Store, mem::Mem};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

type Tx = UnboundedSender<Result<String>>;

#[derive(Default)]
struct FaultyStore {
    inner: Mem,
    feed: Mutex<Option<Tx>>,
    subscribes: AtomicUsize,
    list_calls: AtomicUsize,
    subscribe_failures: AtomicUsize,
    list_failures: AtomicUsize,
}

impl FaultyStore {
    /// Deliver one feed item to the current subscriber.
    fn send(&self, item: Result<String>) {
        let g = self.feed.lock().unwrap();
        g.as_ref().expect("no subscriber").send(item).unwrap();
    }
    /// End the current feed, as a dropped connection would.
    fn disconnect(&self) {
        self.feed.lock().unwrap().take();
    }
}

fn take_one(n: &AtomicUsize) -> bool {
    n.load(SeqCst) > 0 && n.fetch_sub(1, SeqCst) > 0
}

#[async_trait]
impl Store for FaultyStore {
    fn name(&self) -> &'static str {
        "faulty"
    }
    async fn reset(&self) -> Result<()> {
        self.inner.reset().await
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        self.inner.append(card, author, bytes).await // no feed event
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        self.inner.load(card).await
    }
    async fn compact(&self, c: &str, a: &str, s: &[u8], covered: &[String]) -> Result<()> {
        self.inner.compact(c, a, s, covered).await
    }
    async fn put_index(&self, card: &str, t: &str, b: &str, links: &[String]) -> Result<()> {
        self.inner.put_index(card, t, b, links).await
    }
    async fn search(&self, q: &str, limit: usize) -> Result<Vec<String>> {
        self.inner.search(q, limit).await
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        self.inner.backlinks(card).await
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        self.list_calls.fetch_add(1, SeqCst);
        if take_one(&self.list_failures) {
            return Err(anyhow!("injected list failure"));
        }
        self.inner.list_cards(after, limit).await
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        if take_one(&self.subscribe_failures) {
            return Err(anyhow!("injected subscribe failure"));
        }
        let (tx, rx) = unbounded_channel();
        *self.feed.lock().unwrap() = Some(tx);
        self.subscribes.fetch_add(1, SeqCst);
        Ok(futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .boxed())
    }
}

fn fast() -> Recovery {
    Recovery {
        retry_delay: Duration::from_millis(5),
        max_retry_delay: Duration::from_millis(20),
        page_size: 2,
        ..Recovery::default()
    }
}

async fn until(what: &str, mut cond: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Append a card straight to the store, bypassing API and feed. Links to card `target`.
async fn write_silently(store: &FaultyStore, id: &str, word: &str) {
    let mut card = Card::new(7);
    let start = card.version();
    card.set_title(&format!("Title {word}")).unwrap();
    card.insert(0, &format!("{word} see [[target]]")).unwrap();
    let bytes = card.export_since(&start).unwrap();
    store.append(id, "peer", &bytes).await.unwrap();
}

async fn start() -> (axum::Router, Arc<FaultyStore>) {
    let store = Arc::new(FaultyStore::default());
    let app = l15_api::app_with(store.clone(), l15_api::DEFAULT_AUTHOR, fast()).await;
    // The startup sweep (one list call on an empty store) is done, so later repairs are
    // attributable to the fault under test.
    until("startup sweep", async || store.list_calls.load(SeqCst) >= 1).await;
    (app, store)
}

async fn assert_repaired(app: &axum::Router, id: &str, word: &str) {
    until(&format!("{id} indexed"), async || {
        let (_, found) = get_json(app, &format!("/search?q={word}")).await;
        let (_, back) = get_json(app, "/cards/target/backlinks").await;
        found == json!([{"id": id, "title": format!("Title {word}")}]) && back == json!([id])
    })
    .await;
}

async fn assert_unindexed(app: &axum::Router, word: &str) {
    let (_, found) = get_json(app, &format!("/search?q={word}")).await;
    assert_eq!(
        found,
        json!([]),
        "card must not be indexed before the fault is repaired"
    );
}

#[tokio::test]
async fn missed_event_repaired_after_feed_lag_error() {
    let (app, store) = start().await;
    write_silently(&store, "lagged", "okapi").await;
    assert_unindexed(&app, "okapi").await;

    // The feed reports it dropped events (what a lagging broadcast subscriber gets).
    store.send(Err(anyhow!("lagged: skipped 1 message")));

    assert_repaired(&app, "lagged", "okapi").await;
}

#[tokio::test]
async fn missed_event_repaired_after_feed_disconnect() {
    let (app, store) = start().await;
    write_silently(&store, "gone", "tapir").await;
    assert_unindexed(&app, "tapir").await;

    store.disconnect();

    assert_repaired(&app, "gone", "tapir").await;
    assert_eq!(store.subscribes.load(SeqCst), 2, "worker resubscribed");
}

#[tokio::test]
async fn sweep_pages_through_every_card() {
    let (app, store) = start().await;
    // page_size is 2, so 5 cards need 3 pages.
    for i in 0..5 {
        write_silently(&store, &format!("c{i}"), &format!("w{i}")).await;
    }
    store.send(Err(anyhow!("lagged")));
    for i in 0..5 {
        until(&format!("c{i} indexed"), async || {
            let (_, found) = get_json(&app, &format!("/search?q=w{i}")).await;
            found.as_array().is_some_and(|a| a.len() == 1)
        })
        .await;
    }
}

#[tokio::test]
async fn repeated_subscribe_and_list_failures_do_not_stop_recovery() {
    let store = Arc::new(FaultyStore::default());
    // Written while no worker exists (e.g. API down), so only a startup sweep can find it.
    write_silently(&store, "early", "ocelot").await;
    store.subscribe_failures.store(3, SeqCst);
    store.list_failures.store(3, SeqCst);

    let app = l15_api::app_with(store.clone(), l15_api::DEFAULT_AUTHOR, fast()).await;

    assert_repaired(&app, "early", "ocelot").await;
    assert!(store.list_calls.load(SeqCst) >= 4, "sweep was retried");
    assert_eq!(store.subscribe_failures.load(SeqCst), 0);

    // The worker is still alive and still follows the feed.
    write_silently(&store, "late", "lemur").await;
    store.send(Ok("late".into()));
    until("late indexed", async || {
        let (_, found) = get_json(&app, "/search?q=lemur").await;
        found.as_array().is_some_and(|a| a.len() == 1)
    })
    .await;
}
