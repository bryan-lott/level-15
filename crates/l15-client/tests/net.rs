//! Misbehaving-server tests: in-process axum stubs that stall, flood, or close early.
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{StatusCode, Uri},
    routing::get,
};
use bytes::Bytes;
use futures::{StreamExt, stream};
use l15_client::{Change, Client, Error, Tuning};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

const T: Duration = Duration::from_secs(10);

async fn stub(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn sse(body: Body) -> axum::response::Response {
    axum::response::Response::builder()
        .header("content-type", "text/event-stream")
        .body(body)
        .unwrap()
}

/// A body that sends nothing and never ends.
fn silent() -> Body {
    Body::from_stream(stream::pending::<Result<Bytes, Infallible>>())
}

#[tokio::test]
async fn oversized_event_forces_reconnect() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/changes",
            get(|State(h): State<Arc<AtomicUsize>>| async move {
                if h.fetch_add(1, Ordering::SeqCst) == 0 {
                    // Endless flood with no event delimiter.
                    let flood = stream::repeat_with(|| {
                        Ok::<_, Infallible>(Bytes::from(vec![b'a'; 16 * 1024]))
                    });
                    sse(Body::from_stream(flood.then(|c| async {
                        tokio::task::yield_now().await;
                        c
                    })))
                } else {
                    sse(silent())
                }
            }),
        )
        .with_state(hits.clone());
    let url = stub(app).await;
    let mut ch = Box::pin(Client::new(&url).changes());
    // The first connection announces itself; the flood then forces a second one.
    assert_eq!(
        timeout(T, ch.next()).await.unwrap(),
        Some(Change::Reconnected)
    );
    let got = timeout(T, ch.next())
        .await
        .expect("client never gave up on the flood");
    assert_eq!(got, Some(Change::Reconnected));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn event_of_exactly_the_limit_is_accepted() {
    // 64 KiB of event text, delimiter arriving later: still one event, no reconnect.
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/changes",
            get(|State(h): State<Arc<AtomicUsize>>| async move {
                h.fetch_add(1, Ordering::SeqCst);
                let body = stream::iter([
                    Bytes::from(format!("data: {}", "a".repeat(64 * 1024 - 6))),
                    Bytes::from_static(b"\n\n"),
                ])
                .then(|c| async {
                    sleep(Duration::from_millis(100)).await;
                    Ok::<_, Infallible>(c)
                })
                .chain(stream::pending());
                sse(Body::from_stream(body))
            }),
        )
        .with_state(hits.clone());
    let url = stub(app).await;
    let mut ch = Box::pin(Client::new(&url).changes());
    assert_eq!(
        timeout(T, ch.next()).await.unwrap(),
        Some(Change::Reconnected)
    );
    let got = timeout(T, ch.next()).await.unwrap();
    assert_eq!(got, Some(Change::CardChanged("a".repeat(64 * 1024 - 6))));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn accept_and_close_does_not_reset_backoff() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/changes",
            get(|State(h): State<Arc<AtomicUsize>>| async move {
                h.fetch_add(1, Ordering::SeqCst);
                sse(Body::empty())
            }),
        )
        .with_state(hits.clone());
    let url = stub(app).await;
    let mut ch = Box::pin(Client::new(&url).changes());
    let drain = tokio::spawn(async move { while ch.next().await.is_some() {} });
    sleep(Duration::from_millis(1500)).await;
    drain.abort();
    // Backoff 100+200+400+800 ms: at most 5 attempts in 1.5 s. A reset on every accept
    // would retry every ~100 ms (~14).
    let n = hits.load(Ordering::SeqCst);
    assert!(n <= 6, "{n} connection attempts in 1.5 s");
}

type Times = Arc<Mutex<Vec<Instant>>>;

#[tokio::test]
async fn long_lived_connection_resets_backoff() {
    let hits = Arc::new(AtomicUsize::new(0));
    let times: Times = Arc::default();
    let app = Router::new()
        .route(
            "/changes",
            get(
                |State((h, t)): State<(Arc<AtomicUsize>, Times)>| async move {
                    t.lock().unwrap().push(Instant::now());
                    if h.fetch_add(1, Ordering::SeqCst) == 3 {
                        // Fourth connection: stay up past `stable_after`, then close.
                        let body = stream::once(async {
                            sleep(Duration::from_millis(500)).await;
                            Ok::<_, Infallible>(Bytes::from_static(b": k\n\n"))
                        });
                        sse(Body::from_stream(body))
                    } else {
                        sse(Body::empty())
                    }
                },
            ),
        )
        .with_state((hits.clone(), times.clone()));
    let url = stub(app).await;
    let tuning = Tuning {
        stable_after: Duration::from_millis(250),
        ..Tuning::default()
    };
    let mut ch = Box::pin(Client::new(&url).with_tuning(tuning).changes());
    let drain = tokio::spawn(async move { while ch.next().await.is_some() {} });
    timeout(T, async {
        while hits.load(Ordering::SeqCst) < 5 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    drain.abort();
    let t = times.lock().unwrap();
    // Backoff had grown to 800 ms; a stable connection must drop it back to 100 ms.
    let gap = t[4] - t[3];
    assert!(gap < Duration::from_millis(1000), "gap {gap:?}");
}

#[tokio::test]
async fn idle_change_stream_reconnects() {
    let app = Router::new().route(
        "/changes",
        get(|| async {
            // One keep-alive, then silence forever.
            let body = stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b": k\n\n")) })
                .chain(stream::pending());
            sse(Body::from_stream(body))
        }),
    );
    let url = stub(app).await;
    let tuning = Tuning {
        idle_timeout: Duration::from_millis(300),
        ..Tuning::default()
    };
    let mut ch = Box::pin(Client::new(&url).with_tuning(tuning).changes());
    let got = timeout(T, ch.next())
        .await
        .expect("idle stream never reconnected");
    assert_eq!(got, Some(Change::Reconnected));
}

#[tokio::test]
async fn change_stream_without_headers_reconnects() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/changes",
            get(|State(h): State<Arc<AtomicUsize>>| async move {
                if h.fetch_add(1, Ordering::SeqCst) == 0 {
                    std::future::pending::<()>().await;
                }
                sse(silent())
            }),
        )
        .with_state(hits.clone());
    let url = stub(app).await;
    let tuning = Tuning {
        idle_timeout: Duration::from_millis(300),
        ..Tuning::default()
    };
    let mut ch = Box::pin(Client::new(&url).with_tuning(tuning).changes());
    // The first connect hangs before headers and must be abandoned. The retry is a
    // fresh connection (it yields Reconnected); just check it happens.
    let _ = timeout(Duration::from_millis(1500), ch.next()).await;
    assert!(hits.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn ordinary_calls_time_out() {
    let app = Router::new().route(
        "/cards/{id}",
        get(|| async {
            std::future::pending::<()>().await;
        }),
    );
    let url = stub(app).await;
    let tuning = Tuning {
        request_timeout: Duration::from_millis(200),
        ..Tuning::default()
    };
    let c = Client::new(&url).with_tuning(tuning);
    let r = timeout(T, c.get("x")).await.expect("get never timed out");
    assert!(matches!(r, Err(Error::Http(e)) if e.is_timeout()));
}

#[tokio::test]
async fn ids_are_percent_encoded_and_bad_ids_rejected() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let app = Router::new()
        .fallback(
            |State(s): State<Arc<Mutex<Vec<String>>>>, uri: Uri| async move {
                s.lock().unwrap().push(uri.to_string());
                StatusCode::NOT_FOUND
            },
        )
        .with_state(seen.clone());
    let url = stub(app).await;
    let c = Client::new(&url);
    let id = "a/b?c#d%e f";
    let enc = "a%2Fb%3Fc%23d%25e%20f";
    let _ = c.get(id).await;
    let _ = c.snapshot(id).await;
    let _ = c.post_update(id, b"x").await;
    let _ = c.backlinks(id).await;
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            format!("/cards/{enc}"),
            format!("/cards/{enc}/snapshot"),
            format!("/cards/{enc}/updates"),
            format!("/cards/{enc}/backlinks"),
        ]
    );
    seen.lock().unwrap().clear();
    for bad in ["", ".", ".."] {
        assert!(
            matches!(c.get(bad).await, Err(Error::Decode(_))),
            "get {bad:?}"
        );
        assert!(matches!(c.snapshot(bad).await, Err(Error::Decode(_))));
        assert!(matches!(
            c.post_update(bad, b"x").await,
            Err(Error::Decode(_))
        ));
        assert!(matches!(c.backlinks(bad).await, Err(Error::Decode(_))));
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "bad ids reached the server"
    );
}
