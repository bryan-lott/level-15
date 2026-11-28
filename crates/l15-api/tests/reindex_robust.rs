//! The reindex worker under persistent faults: a card that can never be indexed, a feed that
//! errors in a loop, a live query that dies silently, and a cancelled reindex future.
//!
//! Time-sensitive tests run with a paused clock, so "10 minutes later" is instant and exact.
mod common;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use common::*;
use futures::stream::{BoxStream, StreamExt};
use l15_api::{Indexer, Recovery};
use l15_core::Card;
use l15_store::{Blob, Store, mem::Mem};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

#[derive(Default)]
struct TestStore {
    inner: Mem,
    feed: Mutex<Option<UnboundedSender<Result<String>>>>,
    put_calls: AtomicUsize,
    list_calls: AtomicUsize,
    load_calls: AtomicUsize,
    /// The next this-many `list_cards` calls fail.
    fail_list: AtomicUsize,
    /// `load` of this card never returns.
    hang_on: Mutex<Option<String>>,
}

impl TestStore {
    fn send(&self, item: Result<String>) {
        let g = self.feed.lock().unwrap();
        g.as_ref().expect("no subscriber").send(item).unwrap();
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
        self.inner.append(card, author, bytes).await // no feed event
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        self.load_calls.fetch_add(1, SeqCst);
        if self.hang_on.lock().unwrap().as_deref() == Some(card) {
            std::future::pending::<()>().await;
        }
        self.inner.load(card).await
    }
    async fn compact(&self, c: &str, a: &str, s: &[u8], covered: &[String]) -> Result<()> {
        self.inner.compact(c, a, s, covered).await
    }
    async fn put_index(&self, card: &str, t: &str, b: &str, links: &[String]) -> Result<()> {
        self.put_calls.fetch_add(1, SeqCst);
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
        if self.fail_list.load(SeqCst) > 0 {
            self.fail_list.fetch_sub(1, SeqCst);
            return Err(anyhow!("listing unavailable"));
        }
        self.inner.list_cards(after, limit).await
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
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

async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

#[tokio::test(start_paused = true)]
async fn corrupt_card_does_not_turn_every_event_into_a_full_sweep() {
    let store = Arc::new(TestStore::default());
    store
        .append("corrupt", "peer", b"definitely not a loro update")
        .await
        .unwrap();
    for i in 0..5 {
        write_silently(&store, &format!("seed{i}"), &format!("seed{i}")).await;
    }
    let app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    sleep_ms(50).await;
    assert!(found(&app, "seed4").await, "startup sweep indexed the rest");

    let before = store.put_calls.load(SeqCst);
    for i in 0..50 {
        let id = format!("n{i}");
        write_silently(&store, &id, &format!("word{i}")).await;
        store.send(Ok(id));
        sleep_ms(1).await; // well under retry_delay, so backoff retries can't add calls
    }
    sleep_ms(20).await;
    let spent = store.put_calls.load(SeqCst) - before;
    assert_eq!(spent, 50, "one put_index per event, no full sweeps");
    assert!(found(&app, "word49").await);
}

#[tokio::test(start_paused = true)]
async fn failing_card_is_retried_with_backoff_then_quarantined() {
    let store = Arc::new(TestStore::default());
    store.append("bad", "peer", b"garbage").await.unwrap();
    let rec = Recovery {
        quarantine_after: 3,
        ..cfg()
    };
    let _app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(10).await;
    // Attempt 1 was the startup sweep. Retries follow after 100 ms and then 200 ms.
    assert_eq!(store.load_calls.load(SeqCst), 1);
    sleep_ms(100).await;
    assert_eq!(
        store.load_calls.load(SeqCst),
        2,
        "first retry after retry_delay"
    );
    sleep_ms(150).await;
    assert_eq!(store.load_calls.load(SeqCst), 2, "backoff doubled");
    sleep_ms(60).await;
    assert_eq!(store.load_calls.load(SeqCst), 3, "second retry");
    // Three failures: quarantined, so nothing more is attempted.
    sleep_ms(30_000).await;
    assert_eq!(store.load_calls.load(SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn quarantined_card_recovers_when_a_new_event_arrives() {
    let store = Arc::new(TestStore::default());
    store.append("bad", "peer", b"garbage").await.unwrap();
    let rec = Recovery {
        quarantine_after: 2,
        ..cfg()
    };
    let app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(5_000).await; // quarantined by now

    // Repair the card (replace its blobs with a valid snapshot) and announce the write.
    let mut card = Card::new(7);
    let start = card.version();
    card.set_title("Title phoenix").unwrap();
    card.insert(0, "phoenix").unwrap();
    let snap = card.export_since(&start).unwrap();
    let ids: Vec<String> = store
        .load("bad")
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    store.compact("bad", "peer", &snap, &ids).await.unwrap();
    store.send(Ok("bad".into()));
    sleep_ms(5).await;
    assert!(found(&app, "phoenix").await);
}

#[tokio::test(start_paused = true)]
async fn repeated_feed_errors_cause_at_most_one_sweep_per_retry_delay() {
    let store = Arc::new(TestStore::default());
    let app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    sleep_ms(500).await; // startup sweep done and its retry window long past
    let base = store.list_calls.load(SeqCst);

    for _ in 0..30 {
        store.send(Err(anyhow!("feed broke")));
        sleep_ms(1).await;
    }
    // 30 ms in: the first error swept at once; the rest are held back.
    assert_eq!(store.list_calls.load(SeqCst) - base, 1);

    // A write missed during the storm is picked up by the deferred sweep.
    write_silently(&store, "late", "zebra").await;
    assert!(!found(&app, "zebra").await);
    sleep_ms(120).await;
    assert_eq!(
        store.list_calls.load(SeqCst) - base,
        2,
        "one deferred sweep"
    );
    assert!(found(&app, "zebra").await);
    sleep_ms(1_000).await;
    assert_eq!(store.list_calls.load(SeqCst) - base, 2, "and then quiet");
}

#[tokio::test(start_paused = true)]
async fn silent_feed_is_covered_by_periodic_safety_sweep() {
    let store = Arc::new(TestStore::default());
    let rec = Recovery {
        safety_sweep_interval: Duration::from_secs(60),
        ..cfg()
    };
    let app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(500).await;
    write_silently(&store, "quiet", "walrus").await; // the feed never hears of it
    sleep_ms(30_000).await;
    assert!(!found(&app, "walrus").await, "not before the interval");
    sleep_ms(31_000).await;
    assert!(found(&app, "walrus").await, "safety sweep repaired it");

    // And it keeps repeating.
    write_silently(&store, "quiet2", "narwhal").await;
    sleep_ms(61_000).await;
    assert!(found(&app, "narwhal").await);
}

#[test]
fn default_safety_sweep_is_about_ten_minutes() {
    assert_eq!(
        Recovery::default().safety_sweep_interval,
        Duration::from_secs(600)
    );
}

#[tokio::test]
async fn cancelled_reindex_does_not_leak_its_lock_entry() {
    let store = TestStore::default();
    write_silently(&store, "stuck", "x").await;
    *store.hang_on.lock().unwrap() = Some("stuck".into());
    let indexer = Indexer::default();
    let r = tokio::time::timeout(Duration::from_millis(50), indexer.reindex(&store, "stuck")).await;
    assert!(r.is_err(), "reindex was blocked inside the store");
    assert_eq!(
        indexer.tracked(),
        0,
        "entry removed when the future was dropped"
    );
}

#[tokio::test]
async fn lock_entry_survives_while_another_reindex_waits() {
    let store = Arc::new(TestStore::default());
    write_silently(&store, "c", "x").await;
    *store.hang_on.lock().unwrap() = Some("c".into());
    let indexer = Indexer::default();
    let holder = tokio::spawn({
        let (i, s) = (indexer.clone(), store.clone());
        async move { i.reindex(s.as_ref(), "c").await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let waiter = tokio::spawn({
        let (i, s) = (indexer.clone(), store.clone());
        async move { i.reindex(s.as_ref(), "c").await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    holder.abort();
    let _ = holder.await;
    assert_eq!(indexer.tracked(), 1, "the waiter still needs the entry");
    waiter.abort();
    let _ = waiter.await;
    assert_eq!(indexer.tracked(), 0);
}

#[tokio::test(start_paused = true)]
async fn failed_listing_is_retried_with_growing_pauses() {
    let store = Arc::new(TestStore::default());
    store.fail_list.store(2, SeqCst);
    let _app = l15_api::app_with(store.clone(), "operator", cfg()).await;
    sleep_ms(10).await;
    assert_eq!(store.list_calls.load(SeqCst), 1, "startup attempt");
    sleep_ms(60).await;
    assert_eq!(store.list_calls.load(SeqCst), 1, "not before retry_delay");
    sleep_ms(50).await;
    assert_eq!(store.list_calls.load(SeqCst), 2, "retry after 100 ms");
    sleep_ms(150).await;
    assert_eq!(store.list_calls.load(SeqCst), 2, "pause doubled to 200 ms");
    sleep_ms(60).await;
    assert_eq!(store.list_calls.load(SeqCst), 3, "third attempt succeeds");
    sleep_ms(5_000).await;
    assert_eq!(store.list_calls.load(SeqCst), 3, "then quiet");
}

#[tokio::test(start_paused = true)]
async fn only_the_safety_sweep_retries_a_quarantined_card() {
    let store = Arc::new(TestStore::default());
    store.append("bad", "peer", b"garbage").await.unwrap();
    let rec = Recovery {
        quarantine_after: 2,
        safety_sweep_interval: Duration::from_secs(60),
        ..cfg()
    };
    let _app = l15_api::app_with(store.clone(), "operator", rec).await;
    sleep_ms(5_000).await; // quarantined after 2 failed loads
    let loads = store.load_calls.load(SeqCst);
    assert_eq!(loads, 2);

    store.send(Err(anyhow!("feed broke"))); // error sweep: leaves the quarantined card alone
    sleep_ms(500).await;
    assert_eq!(store.load_calls.load(SeqCst), loads);

    sleep_ms(60_000).await; // safety sweep: tries it once more
    assert_eq!(store.load_calls.load(SeqCst), loads + 1);
}

#[tokio::test(start_paused = true)]
async fn sweep_stops_at_a_short_page() {
    let store = Arc::new(TestStore::default());
    for i in 0..5 {
        write_silently(&store, &format!("c{i}"), &format!("w{i}")).await;
    }
    let _app = l15_api::app_with(store.clone(), "operator", cfg()).await; // page_size 4
    sleep_ms(50).await;
    // A full page (4) then a short one (1): the short page ends the sweep, no empty third page.
    assert_eq!(store.list_calls.load(SeqCst), 2);
}
