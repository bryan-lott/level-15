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

#[test]
fn related_words_cleans_the_query() {
    use l15_store::related_words;
    // lowercase, dedupe, drop short words and stopwords; longest first, then alphabetical.
    assert_eq!(
        related_words("The Quick, quick brown FOX and a ox with ELEPHANT"),
        ["elephant", "brown", "quick", "fox"]
    );
    assert!(related_words("").is_empty());
    assert!(related_words("a to of the and that with this have from").is_empty());
    // Length counts characters, not bytes.
    assert_eq!(related_words("été ça"), ["été"]);
}

#[test]
fn related_words_keeps_the_32_longest() {
    use l15_store::related_words;
    let text: String = (0..40)
        .map(|i| format!("w{}x ", "a".repeat(i + 1)))
        .collect();
    let ws = related_words(&text);
    assert_eq!(ws.len(), 32);
    assert!(ws.contains(&format!("w{}x", "a".repeat(40))));
    assert!(!ws.contains(&format!("w{}x", "a".repeat(8))));
    assert!(ws.contains(&format!("w{}x", "a".repeat(9))));
}

#[tokio::test]
async fn mem_related_scores_idf_and_breaks_ties_by_id() {
    let m = Mem::new();
    m.put_index("b", "T", "alpha beta", &[]).await.unwrap();
    m.put_index("a", "T", "alpha beta", &[]).await.unwrap();
    m.put_index("c", "T", "alpha", &[]).await.unwrap();
    m.put_index("d", "T", "other", &[]).await.unwrap();
    // N=4: alpha in 3 cards, beta in 2.
    let (alpha, beta) = ((1.0f64 + 4.0 / 3.0).ln(), (1.0f64 + 4.0 / 2.0).ln());
    let got = m.related("Alpha BETA alpha", "", 10).await.unwrap();
    let ids: Vec<_> = got.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"], "ties by id, non-matching card absent");
    assert!((got[0].score - (alpha + beta)).abs() < 1e-12);
    assert!((got[1].score - (alpha + beta)).abs() < 1e-12);
    assert!((got[2].score - alpha).abs() < 1e-12);
    // Excluding a card leaves N and df alone.
    let got = m.related("alpha beta", "a", 10).await.unwrap();
    assert_eq!(got.len(), 2);
    assert!((got[0].score - (alpha + beta)).abs() < 1e-12);
    // Re-indexing replaces the card's words.
    m.put_index("c", "T", "gamma", &[]).await.unwrap();
    assert!(
        m.related("alpha", "", 10)
            .await
            .unwrap()
            .iter()
            .all(|r| r.id != "c")
    );
    // Words come from the title too; reset forgets them.
    m.put_index("t", "Zebra", "", &[]).await.unwrap();
    assert_eq!(m.related("zebra", "", 10).await.unwrap()[0].id, "t");
    m.reset().await.unwrap();
    assert!(m.related("zebra", "", 10).await.unwrap().is_empty());
}

/// A store that implements nothing but its name: `related` must fail, not look empty.
struct Bare;

#[async_trait::async_trait]
impl Store for Bare {
    fn name(&self) -> &'static str {
        "bare"
    }
    async fn reset(&self) -> anyhow::Result<()> {
        unimplemented!()
    }
    async fn append(&self, _: &str, _: &str, _: &[u8]) -> anyhow::Result<String> {
        unimplemented!()
    }
    async fn load(&self, _: &str) -> anyhow::Result<Vec<l15_store::Blob>> {
        unimplemented!()
    }
    async fn compact(&self, _: &str, _: &str, _: &[u8], _: &[String]) -> anyhow::Result<()> {
        unimplemented!()
    }
    async fn put_index(&self, _: &str, _: &str, _: &str, _: &[String]) -> anyhow::Result<()> {
        unimplemented!()
    }
    async fn search(&self, _: &str, _: usize) -> anyhow::Result<Vec<String>> {
        unimplemented!()
    }
    async fn backlinks(&self, _: &str) -> anyhow::Result<Vec<String>> {
        unimplemented!()
    }
    async fn list_cards(&self, _: Option<&str>, _: usize) -> anyhow::Result<Vec<String>> {
        unimplemented!()
    }
    async fn subscribe(
        &self,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<String>>> {
        unimplemented!()
    }
}

#[tokio::test]
async fn a_store_without_related_fails_instead_of_returning_nothing() {
    let e = Bare.related("quasar", "", 10).await.unwrap_err();
    assert!(e.to_string().contains("bare"), "{e}");
}
