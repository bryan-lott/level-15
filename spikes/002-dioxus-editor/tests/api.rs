use l15_dioxus_spike::{api::Api, edit};
use l15_store::mem::Mem;
use std::sync::Arc;

async fn server() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum_serve(l).await;
    });
    format!("http://{addr}")
}

async fn axum_serve(l: tokio::net::TcpListener) {
    axum::serve(l, l15_api::app(Arc::new(Mem::new()))).await.unwrap();
}

#[tokio::test]
async fn create_list_open_edit_push_roundtrip() {
    let api = Api::new(&server().await, "spike");
    let id = api.create("Hello", "first").await.unwrap();
    let listed = api.search("").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id.as_str(), listed[0].title.as_str()), (id.as_str(), "Hello"));

    let mut card = api.open(&id, 42).await.unwrap();
    assert_eq!(card.body(), "first");
    let since = card.version();
    let ed = edit::diff("first", "first second").unwrap();
    edit::apply(&mut card, &ed).unwrap();
    api.push(&id, &card, &since).await.unwrap();

    let again = api.open(&id, 43).await.unwrap();
    assert_eq!(again.body(), "first second");
}
