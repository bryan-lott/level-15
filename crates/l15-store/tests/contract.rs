//! Every adapter must pass the contract. SurrealDB runs only when L15_SURREAL is set
//! (plus L15_SURREAL_USER and L15_SURREAL_PASS; `scripts/dev-db.sh` sets these up).
use l15_store::{
    Store, contract,
    mem::Mem,
    surreal::{Credentials, Surr},
};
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
    let creds = Credentials::from_env().expect("L15_SURREAL_USER and L15_SURREAL_PASS(_FILE)");
    let s = || async { Arc::new(Surr::connect(&addr, &creds).await.unwrap()) as Arc<dyn Store> };
    let probe = s().await;
    assert_eq!(probe.name(), "surreal");
    check(contract::run(probe, s().await, s().await).await);
}
