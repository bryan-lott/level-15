//! Measurements. All latencies are wall-clock from this process, in milliseconds.
use crate::contract::S;
use crate::work::{self, Typist};
use anyhow::Result;
use futures::{StreamExt, stream};
use rand::RngExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn stats(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return json!(null);
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
    json!({"n": v.len(), "p50": round(p(0.5)), "p95": round(p(0.95)), "p99": round(p(0.99)), "max": round(*v.last().unwrap())})
}
fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// A appends, B's subscription observes; one fresh card per append so each event is attributable.
async fn feed_latency(a: &S, b: &S, n: usize) -> Result<Value> {
    let sent: Arc<Mutex<HashMap<String, Instant>>> = Arc::default();
    let lat: Arc<Mutex<Vec<f64>>> = Arc::default();
    let mut sub = b.subscribe().await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (s2, l2) = (sent.clone(), lat.clone());
    let rx = tokio::spawn(async move {
        while let Some(Ok(id)) = sub.next().await {
            let now = Instant::now();
            if let Some(t) = s2.lock().unwrap().remove(&id) {
                l2.lock().unwrap().push(ms(now - t));
            }
        }
    });
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    for i in 0..n {
        let id = format!("lat-{prefix}-{i}");
        sent.lock().unwrap().insert(id.clone(), Instant::now());
        a.append(&id, "alice", b"k").await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    rx.abort();
    let lost = sent.lock().unwrap().len();
    let v = lat.lock().unwrap().clone();
    Ok(json!({"latency_ms": stats(v), "lost": lost}))
}

/// `writers` concurrent typists, each appending `per` keystroke updates, spread over 16 cards.
async fn write_throughput(stores: &[S], writers: usize, per: usize) -> Result<Value> {
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let t0 = Instant::now();
    let mut handles = vec![];
    for w in 0..writers {
        let s = stores[w % stores.len()].clone();
        let prefix = prefix.clone();
        handles.push(tokio::spawn(async move {
            let mut t = Typist::new(100 + w as u64);
            let mut lats = Vec::with_capacity(per);
            let card = format!("wt-{prefix}-{}", w % 16);
            for i in 0..per {
                let u = t.append(if i % 6 == 5 { " " } else { "x" });
                let s0 = Instant::now();
                s.append(&card, &format!("writer{w}"), &u).await?;
                lats.push(ms(s0.elapsed()));
            }
            anyhow::Ok(lats)
        }));
    }
    let mut all = vec![];
    for h in handles {
        all.extend(h.await??);
    }
    let secs = t0.elapsed().as_secs_f64();
    Ok(json!({"writers": writers, "appends": all.len(), "appends_per_sec": round(all.len() as f64 / secs), "append_ms": stats(all)}))
}

/// Load a card with `n` keystroke blobs, compact it, load again.
async fn load_compact(a: &S, n: usize) -> Result<Value> {
    let id = format!("heavy-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let mut t = Typist::new(7);
    let chunk = 32;
    let updates: Vec<Vec<u8>> = (0..n).map(|i| t.append(if i % 7 == 6 { " " } else { "w" })).collect();
    let t0 = Instant::now();
    stream::iter(updates.iter())
        .map(|u| a.append(&id, "alice", u))
        .buffer_unordered(chunk)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    let ingest = ms(t0.elapsed());
    let mut before = vec![];
    let mut blobs = vec![];
    for _ in 0..5 {
        let s = Instant::now();
        blobs = a.load(&id).await?;
        before.push(ms(s.elapsed()));
    }
    let count = blobs.len();
    let s = Instant::now();
    let snap = work::snapshot(&blobs.iter().map(|b| b.bytes.clone()).collect::<Vec<_>>());
    a.compact(&id, "compactor", &snap, &blobs.iter().map(|b| b.id.clone()).collect::<Vec<_>>()).await?;
    let compact_ms = ms(s.elapsed());
    let mut after = vec![];
    let mut nafter = 0;
    for _ in 0..5 {
        let s = Instant::now();
        nafter = a.load(&id).await?.len();
        after.push(ms(s.elapsed()));
    }
    let text = work::merge(&a.load(&id).await?.into_iter().map(|b| b.bytes).collect::<Vec<_>>());
    anyhow::ensure!(text == t.text(), "text changed by compaction");
    Ok(json!({"blobs": count, "ingest_ms": round(ingest), "load_ms": stats(before), "compact_ms": round(compact_ms),
              "blobs_after": nafter, "snapshot_bytes": snap.len(), "load_after_ms": stats(after)}))
}

async fn search_bench(a: &S, b: &S, cards: usize, queries: usize) -> Result<Value> {
    let mut rng = work::rng(42);
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let ids: Vec<String> = (0..cards).map(|i| format!("sc-{prefix}-{i}")).collect();
    let docs: Vec<(String, String, String, Vec<String>)> = (0..cards)
        .map(|i| {
            let links: Vec<String> = (0..rng.random_range(0..3)).map(|_| ids[rng.random_range(0..cards)].clone()).collect();
            let (t, body) = work::markdown_card(&mut rng, i, &links);
            (ids[i].clone(), t, body, links)
        })
        .collect();
    let t0 = Instant::now();
    stream::iter(docs.iter())
        .map(|(id, t, body, l)| a.put_index(id, t, body, l))
        .buffer_unordered(16)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    let index_ms = ms(t0.elapsed());
    // Sentinel: how long until a just-written entry is searchable.
    let sent = format!("sentinel{prefix}");
    let s = Instant::now();
    a.put_index(&format!("sc-{prefix}-sentinel"), "Sentinel", &sent, &[]).await?;
    loop {
        if !b.search(&sent, 1).await?.is_empty() || s.elapsed() > Duration::from_secs(120) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let lag = ms(s.elapsed());
    let vocab = ["graph", "river", "kernel", "harbor mosaic", "nebula", "quartz falcon", "mermaid", "zephyr", "café"];
    let mut lats = vec![];
    let mut hits = 0usize;
    for i in 0..queries {
        let q = vocab[i % vocab.len()];
        let s = Instant::now();
        hits += b.search(q, 20).await?.len();
        lats.push(ms(s.elapsed()));
    }
    let mut bl = vec![];
    for i in 0..queries.min(100) {
        let s = Instant::now();
        b.backlinks(&ids[i * 7 % cards]).await?;
        bl.push(ms(s.elapsed()));
    }
    Ok(json!({"cards": cards, "index_all_ms": round(index_ms), "index_to_searchable_ms": round(lag),
              "search_ms": stats(lats), "avg_hits": round(hits as f64 / queries as f64), "backlinks_ms": stats(bl)}))
}

pub async fn run(stores: Vec<S>, quick: bool) -> Value {
    let (a, b) = (stores[0].clone(), stores[1].clone());
    let scale = if quick { 1 } else { 4 };
    let mut out = serde_json::Map::new();
    macro_rules! m {
        ($name:literal, $e:expr) => {{
            eprintln!("  bench {} ...", $name);
            let t0 = Instant::now();
            let v = match tokio::time::timeout(Duration::from_secs(900), $e).await {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => json!({"error": format!("{e:#}")}),
                Err(_) => json!({"error": "timeout after 900s"}),
            };
            eprintln!("    {} ({:.1}s): {}", $name, t0.elapsed().as_secs_f64(), v);
            out.insert($name.into(), v);
        }};
    }
    m!("feed_latency", feed_latency(&a, &b, 75 * scale));
    m!("write_throughput", write_throughput(&stores, 8, 75 * scale));
    m!("load_compact", load_compact(&a, 500 * scale));
    m!("search", search_bench(&a, &b, 1250 * scale, 50 * scale));
    Value::Object(out)
}
