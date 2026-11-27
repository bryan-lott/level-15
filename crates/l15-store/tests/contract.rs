//! Every adapter must pass the contract. SurrealDB runs only when L15_SURREAL is set
//! (e.g. L15_SURREAL=127.0.0.1:8000 with `docker compose up surreal`).
use l15_store::{Store, contract, mem::Mem, surreal::Surr};
use std::sync::Arc;

fn check(v: serde_json::Value) {
    assert_eq!(v["failed"], 0, "contract failures: {v:#}");
}

#[tokio::test]
async fn mem_passes_contract() {
    let m: Arc<dyn Store> = Arc::new(Mem::new());
    check(contract::run(m.clone(), m.clone(), m).await);
}

#[tokio::test]
async fn surreal_passes_contract() {
    let Ok(addr) = std::env::var("L15_SURREAL") else {
        eprintln!("skipped: L15_SURREAL unset");
        return;
    };
    let s = || async { Arc::new(Surr::connect(&addr).await.unwrap()) as Arc<dyn Store> };
    check(contract::run(s().await, s().await, s().await).await);
}
