mod common;
use axum::{body::Body, http::Request};
use common::*;
use http_body_util::BodyExt;
use std::time::Duration;
use tower::ServiceExt;

#[tokio::test]
async fn streams_changed_card_ids() {
    let (app, _) = app().await;
    let res = app
        .clone()
        .oneshot(Request::get("/changes").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body();
    let id = create(&app, "Fresh", "x").await;
    let want = format!("data: {id}");
    let got = tokio::time::timeout(Duration::from_secs(5), async {
        let mut buf = String::new();
        while !buf.contains(&want) {
            let frame = body
                .frame()
                .await
                .expect("stream ended")
                .expect("stream error");
            if let Some(d) = frame.data_ref() {
                buf.push_str(std::str::from_utf8(d).unwrap());
            }
        }
        buf
    })
    .await;
    assert!(got.is_ok(), "no SSE event for {id} within 5s");
}
