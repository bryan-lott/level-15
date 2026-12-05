//! A hostile or squatting server on the API port: redirects and unbounded bodies.
use l15_client::{Client, Error};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

/// Serve every connection with `head` then `body_chunk` repeated forever (or until the peer
/// goes away).
async fn flood(head: &'static str, chunk: &'static [u8]) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                if s.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let block = chunk.repeat(1024);
                while s.write_all(&block).await.is_ok() {}
            });
        }
    });
    url
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let hits = Arc::new(AtomicUsize::new(0));
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let counter = hits.clone();
    tokio::spawn(async move {
        while target.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let squatter = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", squatter.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = squatter.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://{target_addr}/cards\r\ncontent-length: 0\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    let r = Client::new(&url)
        .create("secret title", "secret body")
        .await;
    assert!(r.is_err(), "{r:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect was followed");
}

#[tokio::test]
async fn endless_snapshot_is_refused_as_too_large() {
    let url = flood(
        "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\n\r\n",
        b"x",
    )
    .await;
    let r = timeout(Duration::from_secs(5), Client::new(&url).snapshot("a")).await;
    let e = r.expect("snapshot must stop reading").unwrap_err();
    assert!(e.to_string().contains("too large"), "{e}");
}

#[tokio::test]
async fn endless_json_is_refused_as_too_large() {
    let url = flood(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n",
        b" ",
    )
    .await;
    let r = timeout(Duration::from_secs(5), Client::new(&url).get("a")).await;
    let e = r.expect("get must stop reading").unwrap_err();
    assert!(e.to_string().contains("too large"), "{e}");
}

#[tokio::test]
async fn endless_error_body_is_truncated() {
    let url = flood("HTTP/1.1 500 Internal Server Error\r\n\r\n", b"y").await;
    let r = timeout(Duration::from_secs(5), Client::new(&url).get("a")).await;
    match r.expect("error body must stop being read").unwrap_err() {
        Error::Status(s, m) => {
            assert_eq!(s.as_u16(), 500);
            assert!(m.chars().count() <= 310, "{}", m.len());
            assert!(m.starts_with("yyy"));
        }
        e => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn short_error_body_is_kept_whole() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf).await;
        let _ = s
            .write_all(
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 7\r\nconnection: close\r\n\r\nno card",
            )
            .await;
    });
    match Client::new(&url).get("a").await.unwrap_err() {
        Error::Status(_, m) => assert_eq!(m, "no card"),
        e => panic!("{e:?}"),
    }
}

const CAP: usize = 8 * 1024 * 1024;

/// Answer one request with a 200 whose body is `len` zero bytes.
async fn sized(len: usize) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf).await;
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n");
        let _ = s.write_all(head.as_bytes()).await;
        let _ = s.write_all(&vec![0u8; len]).await;
    });
    url
}

#[tokio::test]
async fn a_snapshot_of_exactly_the_cap_is_accepted_and_one_more_byte_is_not() {
    let ok = Client::new(&sized(CAP).await).snapshot("a").await;
    assert_eq!(ok.unwrap().len(), CAP);
    let e = Client::new(&sized(CAP + 1).await)
        .snapshot("a")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("too large"), "{e}");
}

/// Send `head`, then `pieces` of `piece` a millisecond apart, then stall with the connection open.
async fn trickle(head: &'static str, piece: &'static str, pieces: usize) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf).await;
        let _ = s.write_all(head.as_bytes()).await;
        for _ in 0..pieces {
            let _ = s.write_all(piece.as_bytes()).await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        std::future::pending::<()>().await;
    });
    url
}

#[tokio::test]
async fn error_text_stops_reading_at_the_limit_and_keeps_exactly_300_chars() {
    // 300 four-byte chars = 1200 bytes, then the server goes quiet without closing.
    let url = trickle("HTTP/1.1 500 Oops\r\n\r\n", "😀", 300).await;
    let r = timeout(Duration::from_secs(5), Client::new(&url).get("a")).await;
    match r.expect("must not wait for more").unwrap_err() {
        Error::Status(_, m) => assert_eq!(m, "😀".repeat(300)),
        e => panic!("{e:?}"),
    }
}
