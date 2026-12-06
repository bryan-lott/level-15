//! Contract tests every adapter must pass, plus informational search-quality probes.
//! `a`, `b`, `c` are independent instances (separate connections) of the same store,
//! standing in for three API servers.
use crate::store::Store;
use crate::work::{self, Typist};
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type S = Arc<dyn Store>;

fn card(tag: &str) -> String {
    format!("{tag}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

/// Poll `f` until it returns true or `timeout`; returns the time it took.
async fn eventually<F, Fut>(timeout: Duration, mut f: F) -> Result<Duration>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let t0 = Instant::now();
    loop {
        if f().await? {
            return Ok(t0.elapsed());
        }
        if t0.elapsed() > timeout {
            bail!("condition not met within {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn roundtrip(a: &S, b: &S) -> Result<Value> {
    let c = card("rt");
    let all_bytes: Vec<u8> = (0..=255u8).chain([0, 0, 255, 0]).collect();
    a.append(&c, "alice", &all_bytes).await?;
    a.append(&c, "bob-agent", b"").await.context("empty blob")?;
    let got = eventually(Duration::from_secs(10), || async {
        Ok(b.load(&c).await?.len() == 2)
    })
    .await?;
    let blobs = b.load(&c).await?;
    ensure!(
        blobs
            .iter()
            .any(|x| x.bytes == all_bytes && x.author == "alice"),
        "binary/author roundtrip mismatch"
    );
    ensure!(
        blobs
            .iter()
            .any(|x| x.bytes.is_empty() && x.author == "bob-agent"),
        "empty blob lost"
    );
    Ok(json!({"cross_instance_visible_ms": got.as_millis()}))
}

async fn crdt_merge(a: &S, b: &S, c: &S) -> Result<Value> {
    let id = card("merge");
    let mut base = Typist::new(1);
    let seed = base.append("Hello world");
    a.append(&id, "alice", &seed).await?;
    let mut alice = Typist::new(2);
    alice.doc.import(&seed)?;
    let mut bob = Typist::new(3);
    bob.doc.import(&seed)?;
    // Concurrent keystrokes from two instances.
    let (r1, r2) = tokio::join!(
        async {
            for ch in ", dear".chars() {
                let u = alice.type_at(5, &ch.to_string());
                a.append(&id, "alice", &u).await?;
            }
            anyhow::Ok(alice)
        },
        async {
            for ch in "!!".chars() {
                let u = bob.append(&ch.to_string());
                b.append(&id, "bob", &u).await?;
            }
            anyhow::Ok(bob)
        }
    );
    let (alice, bob) = (r1?, r2?);
    let expected = {
        let d = loro::LoroDoc::new();
        d.import(&alice.doc.export(loro::ExportMode::Snapshot)?)?;
        d.import(&bob.doc.export(loro::ExportMode::Snapshot)?)?;
        d.get_text("body").to_string()
    };
    let want = 1 + ", dear".len() + 2;
    eventually(Duration::from_secs(10), || async {
        Ok(c.load(&id).await?.len() == want)
    })
    .await?;
    let merged = work::merge(
        &c.load(&id)
            .await?
            .into_iter()
            .map(|b| b.bytes)
            .collect::<Vec<_>>(),
    );
    ensure!(
        merged == expected,
        "merged {merged:?} != expected {expected:?}"
    );
    Ok(json!({"merged": merged}))
}

async fn compact(a: &S, b: &S) -> Result<Value> {
    let id = card("compact");
    let mut t = Typist::new(9);
    for w in ["alpha ", "beta ", "gamma"] {
        a.append(&id, "alice", &t.append(w)).await?;
    }
    eventually(Duration::from_secs(10), || async {
        Ok(a.load(&id).await?.len() == 3)
    })
    .await?;
    let blobs = a.load(&id).await?;
    let snap = work::snapshot(&blobs.iter().map(|b| b.bytes.clone()).collect::<Vec<_>>());
    // A write that lands concurrently with compaction must survive it.
    let late = t.append(" delta");
    let covered: Vec<String> = blobs.iter().map(|b| b.id.clone()).collect();
    let (r1, r2) = tokio::join!(
        a.compact(&id, "compactor", &snap, &covered),
        b.append(&id, "bob", &late)
    );
    r1?;
    r2?;
    eventually(Duration::from_secs(10), || async {
        Ok(b.load(&id).await?.len() == 2)
    })
    .await?;
    let text = work::merge(
        &b.load(&id)
            .await?
            .into_iter()
            .map(|b| b.bytes)
            .collect::<Vec<_>>(),
    );
    ensure!(
        text == "alpha beta gamma delta",
        "after compaction: {text:?}"
    );
    Ok(json!({}))
}

async fn search_and_links(a: &S, b: &S) -> Result<Value> {
    let tag = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let (x, y, z) = (card("sx"), card("sy"), card("sz"));
    let w1 = format!("zq{tag}apple");
    let w2 = format!("zq{tag}pear");
    a.put_index(
        &x,
        "First",
        &format!("# First\n{w1} and {w2}\n```mermaid\nflowchart LR\n A-->B\n```"),
        std::slice::from_ref(&y),
    )
    .await?;
    a.put_index(&y, "Second", &format!("only {w1} here"), &[])
        .await?;
    a.put_index(&z, "Third", "nothing", std::slice::from_ref(&y))
        .await?;
    let lag = eventually(Duration::from_secs(60), || async {
        Ok(b.search(&w1, 10).await?.len() == 2)
    })
    .await
    .context("search never saw indexed cards")?;
    let both = b.search(&format!("{w1} {w2}"), 10).await?;
    ensure!(both == vec![x.clone()], "AND query got {both:?}");
    // Re-index must replace, not duplicate.
    a.put_index(&y, "Second", "renamed body", &[]).await?;
    eventually(Duration::from_secs(60), || async {
        Ok(b.search(&w1, 10).await? == vec![x.clone()])
    })
    .await
    .context("re-index did not replace old text")?;
    let mut bl = b.backlinks(&y).await?;
    bl.sort();
    let mut want = vec![x.clone(), z.clone()];
    want.sort();
    ensure!(bl == want, "backlinks {bl:?} != {want:?}");
    a.put_index(&z, "Third", "nothing", &[]).await?;
    eventually(Duration::from_secs(60), || async {
        Ok(b.backlinks(&y).await? == vec![x.clone()])
    })
    .await
    .context("removing a link did not drop the backlink")?;
    Ok(json!({"index_to_searchable_ms": lag.as_millis()}))
}

/// Empty (or whitespace-only) query lists every indexed card, ordered by id, honoring `limit`.
async fn list_all(a: &S, b: &S) -> Result<Value> {
    let ids: Vec<String> = (0..3).map(|_| card("ls")).collect();
    for id in &ids {
        a.put_index(id, "Listed", "body", &[]).await?;
    }
    eventually(Duration::from_secs(60), || async {
        let all = b.search("", 10_000).await?;
        Ok(ids.iter().all(|i| all.contains(i)))
    })
    .await
    .context("empty query never listed the indexed cards")?;
    let all = b.search("", 10_000).await?;
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    ensure!(all == sorted, "list-all not unique and ordered by id");
    ensure!(b.search("  ", 10_000).await? == all, "whitespace != empty");
    // limit: a prefix of the full ordering.
    let two = b.search("", 2).await?;
    ensure!(two == all[..2.min(all.len())], "limit=2 gave {two:?}");
    ensure!(b.search("", 1).await? == all[..1], "limit=1 not a prefix");
    ensure!(b.search("", 0).await?.is_empty(), "limit=0 not empty");
    Ok(json!({"total": all.len()}))
}

/// Related search: OR over the query's words, rarer shared words rank higher, `exclude` and
/// `limit` are honored, and a query with no usable words relates to nothing.
async fn related(a: &S, b: &S) -> Result<Value> {
    let tag = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let rare = format!("zq{tag}rare");
    let common = format!("zq{tag}common");
    let (r, c1, c2, c3) = (card("rr"), card("rc"), card("rc"), card("rc"));
    a.put_index(&r, "Rare", &format!("notes about {rare} things"), &[])
        .await?;
    for (id, t) in [(&c1, "One"), (&c2, "Two"), (&c3, "Three")] {
        a.put_index(id, t, &format!("notes about {common} things"), &[])
            .await?;
    }
    let text = format!("a paragraph that mentions {common} and also {rare} in passing");
    let lag = eventually(Duration::from_secs(60), || async {
        Ok(b.related(&text, "", 10).await?.len() >= 4)
    })
    .await
    .context("related never saw indexed cards")?;
    let all = b.related(&text, "", 10).await?;
    ensure!(
        all.first().map(|x| &x.id) == Some(&r),
        "rare-word card not first: {all:?}"
    );
    ensure!(
        all.windows(2).all(|w| w[0].score >= w[1].score),
        "not best-first: {all:?}"
    );
    ensure!(
        all[0].score > all[1].score,
        "rare word did not outscore common: {all:?}"
    );
    // OR: a card matching only one of the words is still returned.
    for id in [&r, &c1, &c2, &c3] {
        ensure!(all.iter().any(|x| &x.id == id), "{id} missing: {all:?}");
    }
    // Exclusion.
    let ex = b.related(&text, &r, 10).await?;
    ensure!(
        ex.iter().all(|x| x.id != r),
        "excluded card returned: {ex:?}"
    );
    ensure!(
        ex.iter().any(|x| x.id == c1),
        "exclusion dropped other cards"
    );
    // Limit: a prefix of the full ordering.
    let one = b.related(&text, "", 1).await?;
    ensure!(one.len() == 1 && one[0].id == r, "limit=1 gave {one:?}");
    ensure!(b.related(&text, "", 2).await?.len() == 2, "limit=2");
    ensure!(b.related(&text, "", 0).await?.is_empty(), "limit=0");
    // Nothing usable in the query (empty, short words, stopwords only): nothing, not everything.
    for q in [
        "",
        "   ",
        "a to of",
        "the and that with this",
        "!!! ??? ...",
    ] {
        let got = b.related(q, "", 10).await?;
        ensure!(got.is_empty(), "query {q:?} related to {got:?}");
    }
    Ok(json!({"index_to_related_ms": lag.as_millis()}))
}

async fn feed(a: &S, b: &S) -> Result<Value> {
    let mut sub = b.subscribe().await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let id = card("feed");
    let t0 = Instant::now();
    a.append(&id, "alice", b"x").await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(m) = sub.next().await {
            if m? == id {
                return anyhow::Ok(());
            }
        }
        bail!("feed ended")
    })
    .await
    .context("no notification within 10s")??;
    let ms = t0.elapsed().as_millis();
    // Read-after-notify: the notified instance must see the blob.
    let n = b.load(&id).await?.len();
    ensure!(n == 1, "notified, but load returned {n} blobs (stale read)");
    Ok(json!({"first_notify_ms": ms}))
}

async fn list_cards(a: &S, b: &S) -> Result<Value> {
    let ids = [card("la"), card("lb"), card("lc")];
    for id in &ids {
        a.append(id, "alice", b"x").await?;
    }
    let mut seen: Vec<String> = vec![];
    let mut after: Option<String> = None;
    loop {
        let page = b.list_cards(after.as_deref(), 2).await?;
        ensure!(page.len() <= 2, "page over limit: {page:?}");
        let Some(last) = page.last().cloned() else {
            break;
        };
        // Each page must move past the cursor, or a paging client loops forever.
        ensure!(
            after.as_ref().is_none_or(|a| last > *a),
            "list_cards did not advance past {after:?}: {page:?}"
        );
        seen.extend(page);
        after = Some(last);
    }
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    ensure!(sorted == seen, "list_cards not strictly ascending/unique");
    for id in &ids {
        ensure!(seen.contains(id), "{id} missing from list_cards");
    }
    Ok(json!({"listed": seen.len()}))
}

/// Informational: which search features the store's engine has.
pub async fn probes(a: &S, b: &S) -> Result<Value> {
    let tag = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let c1 = card("p1");
    let c2 = card("p2");
    let c3 = card("p3");
    a.put_index(
        &c1,
        "Runner",
        &format!("pz{tag} running fast in the park. café crème"),
        &[],
    )
    .await?;
    a.put_index(
        &c2,
        "Other",
        &format!("pz{tag} pz{tag} pz{tag} lots of mentions"),
        &[],
    )
    .await?;
    a.put_index(
        &c3,
        "Quarterly",
        &format!("pz{tag} quarterly planning document"),
        &[],
    )
    .await?;
    eventually(Duration::from_secs(60), || async {
        Ok(b.search(&format!("pz{tag}"), 10).await?.len() == 3)
    })
    .await?;
    let has = |r: Vec<String>, c: &str| r.iter().any(|x| x == c);
    // Queries a substring matcher cannot satisfy: only a stemmer maps runs->run<-running.
    let stem = has(
        b.search(&format!("pz{tag} runs"), 10)
            .await
            .unwrap_or_default(),
        &c1,
    );
    let stem2 = has(
        b.search(&format!("pz{tag} plans"), 10)
            .await
            .unwrap_or_default(),
        &c3,
    );
    // A word fragment: word-based engines return nothing, substring matchers return a false hit.
    let fragment_false_hit = has(
        b.search(&format!("pz{tag} unnin"), 10)
            .await
            .unwrap_or_default(),
        &c1,
    );
    let accent = has(
        b.search(&format!("pz{tag} cafe"), 10)
            .await
            .unwrap_or_default(),
        &c1,
    );
    let ranked = b.search(&format!("pz{tag}"), 10).await?.first() == Some(&c2);
    let title = has(
        b.search(&format!("pz{tag} runner"), 10)
            .await
            .unwrap_or_default(),
        &c1,
    );
    Ok(
        json!({"stemming_run": stem, "stemming_plan": stem2, "accent_folding": accent, "ranked_by_relevance": ranked, "title_searchable": title, "fragment_false_hit": fragment_false_hit}),
    )
}

pub async fn run(a: S, b: S, c: S) -> Value {
    let mut out = serde_json::Map::new();
    let mut pass = 0;
    let mut fail = 0;
    macro_rules! t {
        ($name:literal, $e:expr) => {{
            let t0 = Instant::now();
            let r = tokio::time::timeout(Duration::from_secs(120), $e).await;
            let v = match r {
                Ok(Ok(v)) => {
                    pass += 1;
                    eprintln!("  PASS {}", $name);
                    json!({"ok": true, "ms": t0.elapsed().as_millis(), "detail": v})
                }
                Ok(Err(e)) => {
                    fail += 1;
                    eprintln!("  FAIL {}: {e:#}", $name);
                    json!({"ok": false, "error": format!("{e:#}")})
                }
                Err(_) => {
                    fail += 1;
                    eprintln!("  FAIL {}: timeout", $name);
                    json!({"ok": false, "error": "timeout"})
                }
            };
            out.insert($name.into(), v);
        }};
    }
    t!("roundtrip_binary_author", roundtrip(&a, &b));
    t!("crdt_concurrent_merge", crdt_merge(&a, &b, &c));
    t!("compact_with_concurrent_write", compact(&a, &b));
    t!("search_and_backlinks", search_and_links(&a, &b));
    t!("related_ranked_or_search", related(&a, &b));
    t!("list_all_empty_query", list_all(&a, &b));
    t!("change_feed_and_read_after_notify", feed(&a, &b));
    t!("list_cards_paging", list_cards(&a, &b));
    let p = probes(&a, &b)
        .await
        .unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
    out.insert("search_probes".into(), p);
    out.insert("passed".into(), json!(pass));
    out.insert("failed".into(), json!(fail));
    Value::Object(out)
}
