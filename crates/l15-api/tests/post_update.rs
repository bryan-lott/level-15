mod common;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use l15_core::Card;

async fn post_bytes(app: &axum::Router, id: &str, bytes: Vec<u8>) -> StatusCode {
    let req = Request::post(format!("/cards/{id}/updates"))
        .header("content-type", "application/octet-stream")
        .header("x-l15-author", "alice")
        .body(Body::from(bytes))
        .unwrap();
    send(app, req).await.0
}

/// A client's edit: fetch the snapshot, edit locally, post only the new ops.
async fn client_edit(
    app: &axum::Router,
    id: &str,
    peer: u64,
    f: impl FnOnce(&mut Card),
) -> Vec<u8> {
    let (_, snap) = send(
        app,
        Request::get(format!("/cards/{id}/snapshot"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let mut c = Card::from_updates(peer, &[snap]).unwrap();
    let v = c.version();
    f(&mut c);
    c.export_since(&v).unwrap()
}

#[tokio::test]
async fn update_is_merged_reindexed_and_attributed() {
    let (app, store) = app().await;
    let target = create(&app, "Target", "").await;
    let id = create(&app, "Note", "hello").await;
    let upd = client_edit(&app, &id, 11, |c| {
        c.insert(5, &format!(" giraffe [[{target}]]")).unwrap()
    })
    .await;
    assert_eq!(post_bytes(&app, &id, upd).await, StatusCode::NO_CONTENT);
    let (_, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(v["body"], format!("hello giraffe [[{target}]]"));
    assert_eq!(store.search("giraffe", 10).await.unwrap(), vec![id.clone()]);
    assert_eq!(store.backlinks(&target).await.unwrap(), vec![id.clone()]);
    let blobs = store.load(&id).await.unwrap();
    assert_eq!(blobs.len(), 2);
    assert!(blobs.iter().all(|b| b.author == "operator"));
}

#[tokio::test]
async fn concurrent_client_edits_both_survive() {
    let (app, _) = app().await;
    let id = create(&app, "Note", "ab").await;
    let u1 = client_edit(&app, &id, 21, |c| c.insert(0, "X").unwrap()).await;
    let u2 = client_edit(&app, &id, 22, |c| c.insert(2, "Y").unwrap()).await;
    assert_eq!(post_bytes(&app, &id, u1).await, StatusCode::NO_CONTENT);
    assert_eq!(post_bytes(&app, &id, u2).await, StatusCode::NO_CONTENT);
    let (_, v) = get_json(&app, &format!("/cards/{id}")).await;
    assert_eq!(v["body"], "XabY");
}

#[tokio::test]
async fn rejects_bad_input() {
    let (app, _) = app().await;
    let id = create(&app, "Note", "x").await;
    assert_eq!(post_bytes(&app, &id, vec![]).await, StatusCode::BAD_REQUEST);
    assert_eq!(
        post_bytes(&app, &id, b"not a loro update".to_vec()).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_bytes(&app, "nope", vec![1, 2, 3]).await,
        StatusCode::NOT_FOUND
    );
}
