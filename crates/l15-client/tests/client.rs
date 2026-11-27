use futures::StreamExt;
use l15_client::{Client, LiveCard};
use l15_store::{Store, mem::Mem};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

async fn serve() -> (String, Arc<dyn Store>) {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, store)
}

const T: Duration = Duration::from_secs(10);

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
async fn author_header_is_sent() {
    let (url, store) = serve().await;
    let c = Client::new(&url).with_author("alice");
    let id = c.create("T", "x").await.unwrap();
    let blobs = store.load(&id).await.unwrap();
    assert_eq!(blobs[0].author, "alice");
}

#[tokio::test]
async fn changes_stream_yields_ids() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let mut ch = Box::pin(c.changes());
    // Give the stream time to connect (it connects on first poll).
    let first = tokio::spawn({
        let c = c.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c.create("A", "").await.unwrap()
        }
    });
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    assert_eq!(got, first.await.unwrap());
}

#[tokio::test]
async fn changes_stream_reconnects() {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let h = tokio::spawn({
        let app = app.clone();
        async move { axum::serve(l, app).await.unwrap() }
    });
    let c = Client::new(&format!("http://{addr}"));
    let mut ch = Box::pin(c.changes());
    let c2 = c.clone();
    let id1 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c2.create("A", "").await.unwrap()
    });
    assert_eq!(
        timeout(T, ch.next()).await.unwrap().unwrap(),
        id1.await.unwrap()
    );
    // Kill the server (drops open connections), then bring it back on the same port.
    h.abort();
    let _ = h.await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let l = tokio::net::TcpListener::bind(addr).await.unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let c3 = c.clone();
    let id2 = tokio::spawn(async move {
        // Retry until the stream has reconnected and sees the event.
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            c3.create("B", "").await.unwrap();
        }
    });
    let got = timeout(T, ch.next()).await.unwrap().unwrap();
    id2.abort();
    assert!(!got.is_empty());
}

#[tokio::test]
async fn live_card_push_sends_only_new_ops() {
    let (url, store) = serve().await;
    let c = Client::new(&url).with_author("bob");
    let id = c.create("T", "hello").await.unwrap();
    let mut lc = LiveCard::open(c.clone(), &id).await.unwrap();
    assert_eq!(lc.body(), "hello");
    assert!(!lc.push().await.unwrap(), "nothing to push");
    let n0 = store.load(&id).await.unwrap().len();
    lc.insert(5, " world");
    lc.set_title("New");
    assert!(lc.push().await.unwrap());
    assert!(!lc.push().await.unwrap());
    assert_eq!(store.load(&id).await.unwrap().len(), n0 + 1);
    let v = c.get(&id).await.unwrap();
    assert_eq!((v.title.as_str(), v.body.as_str()), ("New", "hello world"));
    lc.delete(0, 6);
    lc.push().await.unwrap();
    assert_eq!(c.get(&id).await.unwrap().body, "world");
}

#[tokio::test]
async fn two_live_cards_converge() {
    let (url, _) = serve().await;
    let c = Client::new(&url);
    let id = c.create("T", "0123456789").await.unwrap();
    let mut a = LiveCard::open(c.clone().with_author("a"), &id)
        .await
        .unwrap();
    let mut b = LiveCard::open(c.clone().with_author("b"), &id)
        .await
        .unwrap();
    a.insert(0, "AAA");
    b.insert(10, "BBB");
    b.delete(2, 3);
    a.set_title("from a");
    a.push().await.unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();
    b.pull().await.unwrap();
    assert_eq!(a.body(), b.body());
    assert_eq!(a.title(), b.title());
    assert!(a.body().contains("AAA") && a.body().contains("BBB") && !a.body().contains("234"));
    assert_eq!(c.get(&id).await.unwrap().body, a.body());
    // Pull with unpushed local edits keeps them and still only pushes them once.
    a.insert(0, "x");
    b.insert(0, "y");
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
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        b.insert(4, "!");
        b.push().await.unwrap();
    });
    // Events for other ids are ignored; the one for our id pulls.
    assert!(!a.on_change(&other).await.unwrap());
    timeout(T, async {
        while let Some(changed) = ch.next().await {
            if a.on_change(&changed).await.unwrap() {
                break;
            }
        }
    })
    .await
    .unwrap();
    driver.await.unwrap();
    assert_eq!(a.body(), "base!");
}
