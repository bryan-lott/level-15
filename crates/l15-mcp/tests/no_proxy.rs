//! Env vars are process-global, so this binary holds exactly one test.
use l15_mcp::{Level15Mcp, SearchInput};
use rmcp::handler::server::wrapper::Parameters;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn proxy_environment_variables_are_ignored() {
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let counter = proxy_hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((_socket, _)) = proxy.accept().await else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    let api_hits = Arc::new(AtomicUsize::new(0));
    let counter = api_hits.clone();
    let app = axum::Router::new().fallback(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            axum::Json(serde_json::json!([]))
        }
    });
    let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = api.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(api, app).await.unwrap() });

    // SAFETY: this is the only test in this binary, so nothing reads the environment
    // concurrently with these writes.
    unsafe {
        for var in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(var, format!("http://{proxy_addr}"));
        }
        for var in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(var);
        }
    }

    let server = Level15Mcp::new(format!("http://{api_addr}"));
    let result = server
        .search_cards(Parameters(SearchInput {
            query: "q".into(),
            limit: None,
        }))
        .await;
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.message));
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "proxy was contacted");
    assert_eq!(
        api_hits.load(Ordering::SeqCst),
        1,
        "API was not reached directly"
    );
}
