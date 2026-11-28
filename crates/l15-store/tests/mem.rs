//! Mem-only behaviour the shared contract doesn't cover. (The contract never calls `reset`:
//! against SurrealDB it would wipe the shared dev database.)
use l15_store::{Store, mem::Mem};

#[test]
fn mem_names_itself() {
    assert_eq!(Mem::new().name(), "mem");
}

#[tokio::test]
async fn reset_forgets_everything() {
    let m = Mem::new();
    m.append("c1", "alice", b"x").await.unwrap();
    assert_eq!(m.list_cards(None, 10).await.unwrap(), ["c1"]);
    m.reset().await.unwrap();
    assert!(m.list_cards(None, 10).await.unwrap().is_empty());
    assert!(m.load("c1").await.unwrap().is_empty());
}
