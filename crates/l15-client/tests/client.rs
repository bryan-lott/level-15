use futures::StreamExt;
use l15_client::{Change, Client, LiveCard};
use l15_store::{Store, mem::Mem};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

async fn serve() -> (String, Arc<dyn Store>) {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store.clone()).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, store)
}

const T: Duration = Duration::from_secs(10);

/// Every connection of the change stream starts with a resync signal; consume the first.
async fn connected(ch: &mut (impl futures::Stream<Item = Change> + Unpin)) {
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, Change::Reconnected);
}

#[tokio::test]
async fn create_and_get() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("Hello", "see [[other]]").await.unwrap();
    let v = c.get(&id).await.unwrap();
    assert_eq!(
        (v.title.as_str(), v.body.as_str()),
        ("Hello", "see [[other]]")
    );
    assert_eq!(v.links, vec!["other"]);
    assert!(c.get("nope").await.is_err());
    assert!(c.create("  ", "x").await.is_err());
}

#[tokio::test]
async fn snapshot_and_post_update() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "abc").await.unwrap();
    let mut card = l15_core::Card::from_updates(7, &[c.snapshot(&id).await.unwrap()]).unwrap();
    assert_eq!(card.body(), "abc");
    let v = card.version();
    card.insert(3, "def").unwrap();
    c.post_update(&id, &card.export_since(&v).unwrap())
        .await
        .unwrap();
    assert_eq!(c.get(&id).await.unwrap().body, "abcdef");
    assert!(c.post_update(&id, b"garbage").await.is_err());
    assert!(c.post_update(&id, b"").await.is_err());
}

#[tokio::test]
async fn backlinks_and_search() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let target = c.create("Target", "").await.unwrap();
    let src = c.create("Source", &format!("[[{target}]]")).await.unwrap();
    assert_eq!(c.backlinks(&target).await.unwrap(), vec![src.clone()]);
    let hits = c.search("Source", 5).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        (hits[0].id.as_str(), hits[0].title.as_str()),
        (src.as_str(), "Source")
    );
}

#[tokio::test]
async fn related_finds_cards_sharing_words_and_honors_exclude_and_limit() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let me = c.create("Draft", "quasar & nebula & pulsar").await.unwrap();
    let a = c
        .create("Stars", "a bright quasar and a nebula")
        .await
        .unwrap();
    let b = c.create("Dust", "just a nebula").await.unwrap();
    c.create("Cooking", "bread and butter").await.unwrap();
    let text = "thinking about a quasar & nebula today (50% done; ünïcode?)";
    let hits = c.related(text, &me, 10).await.unwrap();
    let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, [a.as_str(), b.as_str()]);
    assert_eq!(
        (hits[0].title.as_str(), hits[0].snippet.as_str()),
        ("Stars", "a bright quasar and a nebula")
    );
    assert!(
        hits[0].score > hits[1].score && hits[1].score > 0.0,
        "{hits:?}"
    );
    assert_eq!(c.related(text, "", 10).await.unwrap().len(), 3);
    // Asked for, the hits carry the visible body; otherwise it is empty.
    let hits = c.related_with_bodies(text, &me, 10).await.unwrap();
    assert_eq!(hits[0].body, "a bright quasar and a nebula");
    assert_eq!(c.related(text, &me, 10).await.unwrap()[0].body, "");
    assert_eq!(c.related(text, "", 1).await.unwrap().len(), 1);
    assert!(c.related("", "", 10).await.unwrap().is_empty());
    // The server's 4 KiB cap comes back as an error, not a panic or an empty list.
    assert!(c.related(&"word ".repeat(1000), "", 10).await.is_err());
}

#[tokio::test]
async fn writes_are_attributed_by_the_server() {
    let (url, store) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "x").await.unwrap();
    let blobs = store.load(&id).await.unwrap();
    assert_eq!(blobs[0].author, l15_api::DEFAULT_AUTHOR);
}

#[tokio::test]
async fn changes_stream_yields_ids() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let mut ch = Box::pin(c.changes());
    connected(&mut ch).await;
    // Give the stream time to connect (it connects on first poll).
    let first = tokio::spawn({
        let c = c.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c.create("A", "").await.unwrap()
        }
    });
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, Change::CardChanged(first.await.unwrap()));
}

/// Serve `app` on `addr` from its own runtime, so dropping the returned handle really closes
/// every open connection (aborting an `axum::serve` task leaves accepted connections alive).
fn serve_killable(addr: std::net::SocketAddr, app: axum::Router) -> tokio::runtime::Runtime {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let l = std::net::TcpListener::bind(addr).unwrap();
    l.set_nonblocking(true).unwrap();
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        axum::serve(l, app).await.unwrap()
    });
    rt
}

#[tokio::test]
async fn changes_stream_reports_reconnect_after_real_disconnect() {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store.clone()).await;
    let addr = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let rt = serve_killable(addr, app.clone());
    let c = Client::new(&format!("http://{addr}"));
    let mut ch = Box::pin(c.changes());
    connected(&mut ch).await;
    let c2 = c.clone();
    let id1 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c2.create("A", "").await.unwrap()
    });
    assert_eq!(
        timeout(T, ch.next()).await.unwrap().unwrap(),
        Change::CardChanged(id1.await.unwrap())
    );
    // Kill the server and every connection it holds, then bring it back on the same port.
    rt.shutdown_background();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rt2 = serve_killable(addr, app);
    // The consumer is told about the gap before anything else on the new connection...
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, Change::Reconnected);
    assert!(got.needs_resync());
    // ...and the new connection works.
    let c3 = c.clone();
    let id2 = tokio::spawn(async move { c3.create("B", "").await.unwrap() });
    assert_eq!(
        timeout(T, ch.next()).await.unwrap().unwrap(),
        Change::CardChanged(id2.await.unwrap())
    );
    rt2.shutdown_background();
}

#[tokio::test]
async fn live_card_push_sends_only_new_ops() {
    let (url, store) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "hello").await.unwrap();
    let mut lc = LiveCard::open(c.clone(), &id).await.unwrap();
    assert_eq!(
        (lc.id(), lc.title().as_str(), lc.body().as_str()),
        (id.as_str(), "T", "hello")
    );
    assert!(!lc.push().await.unwrap(), "nothing to push");
    let n0 = store.load(&id).await.unwrap().len();
    lc.insert(5, " world").unwrap();
    lc.set_title("New").unwrap();
    assert!(lc.push().await.unwrap());
    assert!(!lc.push().await.unwrap());
    assert_eq!(store.load(&id).await.unwrap().len(), n0 + 1);
    let v = c.get(&id).await.unwrap();
    assert_eq!((v.title.as_str(), v.body.as_str()), ("New", "hello world"));
    lc.delete(0, 6).unwrap();
    lc.push().await.unwrap();
    assert_eq!(c.get(&id).await.unwrap().body, "world");
}

#[tokio::test]
async fn live_card_cursor_follows_a_pulled_remote_insert() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "aa").await.unwrap();
    let mut a = LiveCard::open(c.clone(), &id).await.unwrap();
    let mut b = LiveCard::open(c.clone(), &id).await.unwrap();
    let at_end = a.cursor(2).unwrap();
    b.insert(0, "a").unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();
    assert_eq!((a.body().as_str(), a.cursor_pos(&at_end)), ("aaa", Some(3)));
}

#[tokio::test]
async fn two_live_cards_converge() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "0123456789").await.unwrap();
    let mut a = LiveCard::open(c.clone(), &id).await.unwrap();
    let mut b = LiveCard::open(c.clone(), &id).await.unwrap();
    a.insert(0, "AAA").unwrap();
    b.insert(10, "BBB").unwrap();
    b.delete(2, 3).unwrap();
    a.set_title("from a").unwrap();
    a.push().await.unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();
    b.pull().await.unwrap();
    assert_eq!(a.body(), b.body());
    assert_eq!(a.title(), b.title());
    assert!(a.body().contains("AAA") && a.body().contains("BBB") && !a.body().contains("234"));
    assert_eq!(c.get(&id).await.unwrap().body, a.body());
    // Pull with unpushed local edits keeps them and still only pushes them once.
    a.insert(0, "x").unwrap();
    b.insert(0, "y").unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();
    assert!(a.push().await.unwrap());
    b.pull().await.unwrap();
    assert_eq!(a.body(), b.body());
    assert!(a.body().starts_with('x') || a.body().starts_with('y'));
}

#[tokio::test]
async fn live_card_follows_change_events() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "base").await.unwrap();
    let other = c.create("O", "").await.unwrap();
    let mut a = LiveCard::open(c.clone(), &id).await.unwrap();
    let mut b = LiveCard::open(c.clone(), &id).await.unwrap();
    let mut ch = Box::pin(c.changes());
    connected(&mut ch).await;
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        b.insert(4, "!").unwrap();
        b.push().await.unwrap();
    });
    // Events for other ids are ignored; the one for our id pulls.
    assert!(!a.on_change(&other).await.unwrap());
    timeout(T, async {
        while let Some(changed) = ch.next().await {
            if a.apply(&changed).await.unwrap() {
                break;
            }
        }
    })
    .await
    .unwrap();
    driver.await.unwrap();
    assert_eq!(a.body(), "base!");
}

/// Mem store whose change feed reports one error (a gap) on demand. Every subscriber sees the
/// gap (the API's reindex worker subscribes too, so a single shared flag would race).
struct Flaky {
    inner: Mem,
    /// Bumped to inject a gap; each stream reports one error per bump it hasn't seen.
    gaps: Arc<std::sync::atomic::AtomicU64>,
}

#[async_trait::async_trait]
impl Store for Flaky {
    fn name(&self) -> &'static str {
        "flaky"
    }
    async fn reset(&self) -> anyhow::Result<()> {
        self.inner.reset().await
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> anyhow::Result<String> {
        self.inner.append(card, author, bytes).await
    }
    async fn load(&self, card: &str) -> anyhow::Result<Vec<l15_store::Blob>> {
        self.inner.load(card).await
    }
    async fn compact(
        &self,
        card: &str,
        author: &str,
        snapshot: &[u8],
        covered: &[String],
    ) -> anyhow::Result<()> {
        self.inner.compact(card, author, snapshot, covered).await
    }
    async fn put_index(&self, c: &str, t: &str, b: &str, l: &[String]) -> anyhow::Result<()> {
        self.inner.put_index(c, t, b, l).await
    }
    async fn search(&self, q: &str, limit: usize) -> anyhow::Result<Vec<String>> {
        self.inner.search(q, limit).await
    }
    async fn backlinks(&self, card: &str) -> anyhow::Result<Vec<String>> {
        self.inner.backlinks(card).await
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> anyhow::Result<Vec<String>> {
        self.inner.list_cards(after, limit).await
    }
    async fn subscribe(
        &self,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<String>>> {
        let gaps = self.gaps.clone();
        let mut seen = gaps.load(std::sync::atomic::Ordering::SeqCst);
        Ok(self
            .inner
            .subscribe()
            .await?
            .map(move |r| {
                let now = gaps.load(std::sync::atomic::Ordering::SeqCst);
                match r {
                    Ok(_) if now > seen => {
                        seen = now;
                        Err(anyhow::anyhow!("feed lagged"))
                    }
                    other => other,
                }
            })
            .boxed())
    }
}

#[tokio::test]
async fn server_resync_event_reaches_consumer_and_repulls_open_card() {
    let gaps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let store: Arc<dyn Store> = Arc::new(Flaky {
        inner: Mem::new(),
        gaps: gaps.clone(),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = l15_api::app(store).await;
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let c = Client::new(&url);
    let id = c.create("T", "base").await.unwrap();
    let mut open = LiveCard::open(c.clone(), &id).await.unwrap();
    let mut writer = LiveCard::open(c.clone(), &id).await.unwrap();
    let c2 = c.clone();
    let mut ch = Box::pin(c.changes());
    connected(&mut ch).await;
    // Connect, then make the feed drop the event for the next write.
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        gaps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        writer.insert(4, "!").unwrap();
        writer.push().await.unwrap();
    });
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, Change::Resync, "gap must be surfaced, not skipped");
    assert!(got.needs_resync());
    // The id was never announced, so only the resync signal can bring the open card up to date.
    assert_eq!(open.body(), "base");
    assert!(open.apply(&got).await.unwrap());
    assert_eq!(open.body(), "base!");
    driver.await.unwrap();
    // The server closes the feed after a resync; the client reconnects (and must re-pull again).
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, Change::Reconnected);
    // A write after that comes through as a normal event.
    let later = c2.create("later", "").await.unwrap();
    assert_eq!(
        timeout(T, ch.next()).await.unwrap().unwrap(),
        Change::CardChanged(later)
    );
}

#[tokio::test]
async fn first_connection_yields_a_resync_so_changes_before_it_are_not_lost() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "one").await.unwrap();
    let mut mine = LiveCard::open(c.clone(), &id).await.unwrap();
    // Another writer changes the card after our snapshot but before our stream connects.
    let mut other = LiveCard::open(Client::new(&url), &id).await.unwrap();
    other.insert(3, " two").unwrap();
    other.push().await.unwrap();

    let mut ch = Box::pin(c.changes());
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert!(got.needs_resync(), "{got:?}");
    assert!(mine.apply(&got).await.unwrap());
    assert_eq!(mine.body(), "one two");
}
