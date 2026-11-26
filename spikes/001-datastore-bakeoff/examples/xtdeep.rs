//! XTDB deep-dive probes. Usage: xtdeep <insert|stale|poll SECS N INTERVAL_MS|scan N>
use std::time::{Duration, Instant};
use tokio_postgres::{Client, NoTls, types::Type};

async fn conn() -> Client {
    let (c, conn) = tokio_postgres::connect("host=127.0.0.1 port=54330 user=xtdb dbname=xtdb", NoTls).await.unwrap();
    tokio::spawn(conn);
    c
}
fn pct(mut v: Vec<f64>) -> String {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
    format!("n={} p50={:.2} p95={:.2} p99={:.2} max={:.2}", v.len(), p(0.5), p(0.95), p(0.99), v[v.len() - 1])
}
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

async fn futures_join(n: usize) -> Vec<std::sync::Arc<Client>> {
    let mut v = vec![];
    for _ in 0..n { v.push(std::sync::Arc::new(conn().await)); }
    v
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let c = conn().await;
    let tag = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let body = "lorem ipsum ".repeat(60);
    match args[1].as_str() {
        "insert" => {
            // Same doc shape, varying table/columns, sequential, to isolate what makes a write slow.
            for (label, table, with_links, big) in [
                ("blob-like small", "d_small", false, false),
                ("index-like 720B body", "d_body", false, true),
                ("index-like body+links[]", "d_links", true, true),
                ("upsert same 50 ids", "d_upsert", true, true),
            ] {
                let mut v = vec![];
                for i in 0..400 {
                    let id = if label.starts_with("upsert") { format!("{tag}-{}", i % 50) } else { format!("{tag}-{i}") };
                    let links = vec!["a".to_string(), "b".to_string()];
                    let b = if big { body.as_str() } else { "x" };
                    let t = Instant::now();
                    if with_links {
                        c.query_typed(&format!("INSERT INTO {table} (_id, body, links) VALUES ($1, $2, $3)"),
                            &[(&id, Type::TEXT), (&b, Type::TEXT), (&links, Type::TEXT_ARRAY)]).await.unwrap();
                    } else {
                        c.query_typed(&format!("INSERT INTO {table} (_id, body) VALUES ($1, $2)"),
                            &[(&id, Type::TEXT), (&b, Type::TEXT)]).await.unwrap();
                    }
                    v.push(ms(t.elapsed()));
                }
                println!("insert {label:28} {}", pct(v));
            }
        }
        "stale" => {
            // Write on A, read on B: how often is B behind, and does an await token fix it?
            let b = conn().await;
            c.batch_execute("INSERT INTO st (_id, v) VALUES ('seed', 0)").await.unwrap();
            for use_token in [false, true] {
                let mut lag = vec![];
                let mut immediate = 0;
                for i in 0..200 {
                    let id = format!("{tag}-{use_token}-{i}");
                    c.query_typed("INSERT INTO st (_id, v) VALUES ($1, 1)", &[(&id, Type::TEXT)]).await.unwrap();
                    let t = Instant::now();
                    if use_token {
                        let tok = c.simple_query("SHOW AWAIT_TOKEN").await.unwrap();
                        let tok = tok.iter().find_map(|m| match m {
                            tokio_postgres::SimpleQueryMessage::Row(r) => r.get(0).map(String::from),
                            _ => None,
                        }).unwrap();
                        b.batch_execute(&format!("SET AWAIT_TOKEN = '{tok}'")).await.unwrap();
                    }
                    let mut first = true;
                    loop {
                        let n = b.query("SELECT _id FROM st WHERE _id = $1", &[&id]).await.unwrap().len();
                        if n == 1 { break; }
                        first = false;
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    if first { immediate += 1; }
                    lag.push(ms(t.elapsed()));
                }
                println!("cross-connection read (await_token={use_token}): visible on first read {immediate}/200; time-to-visible ms {}", pct(lag));
            }
        }
        "poll" => {
            // N idle subscribers polling every INTERVAL ms for SECS; the caller samples container CPU.
            let secs: u64 = args[2].parse().unwrap();
            let n: usize = args[3].parse().unwrap();
            let every: u64 = args[4].parse().unwrap();
            c.batch_execute("INSERT INTO card_blob (_id, card, author) VALUES ('__init__', '__init__', '')").await.unwrap();
            let mut hs = vec![];
            for _ in 0..n {
                hs.push(tokio::spawn(async move {
                    let c = conn().await;
                    let since = std::time::SystemTime::now();
                    let t0 = Instant::now();
                    let mut polls = 0u64;
                    while t0.elapsed() < Duration::from_secs(secs) {
                        c.query_typed("SELECT card, _system_from FROM card_blob WHERE _system_from > $1", &[(&since, Type::TIMESTAMPTZ)]).await.unwrap();
                        polls += 1;
                        tokio::time::sleep(Duration::from_millis(every)).await;
                    }
                    polls
                }));
            }
            let mut total = 0;
            for h in hs { total += h.await.unwrap(); }
            println!("poll: {n} subscribers x {every}ms for {secs}s = {total} polls");
        }
        "scan" => {
            // Substring search and backlinks latency at N cards (inserted here), no index possible.
            let n: usize = args[2].parse().unwrap();
            let table = format!("scan_{tag}");
            let t = Instant::now();
            for chunk in 0..(n / 500) {
                let values: Vec<String> = (0..500).map(|i| {
                    let k = chunk * 500 + i;
                    format!("('{k}', 'card {k} {}', ['{}'])", if k % 97 == 0 { "needle" } else { "hay" }, (k * 7) % n)
                }).collect();
                c.batch_execute(&format!("INSERT INTO {table} (_id, body, links) VALUES {}", values.join(","))).await.unwrap();
            }
            println!("scan: inserted {n} in {:.1}s (500-row statements)", t.elapsed().as_secs_f64());
            tokio::time::sleep(Duration::from_secs(2)).await;
            let mut s = vec![];
            let mut bl = vec![];
            for i in 0..30 {
                let t = Instant::now();
                c.query(&format!("SELECT _id FROM {table} WHERE POSITION('needle' IN LOWER(body)) > 0 LIMIT 20"), &[]).await.unwrap();
                s.push(ms(t.elapsed()));
                let t = Instant::now();
                let target = ((i * 31) % n).to_string();
                c.query(&format!("SELECT _id FROM {table} WHERE $1 IN (SELECT * FROM UNNEST(links) AS l(x))"), &[&target]).await.unwrap();
                bl.push(ms(t.elapsed()));
            }
            println!("scan {n}: substring search {}", pct(s));
            println!("scan {n}: backlinks via UNNEST {}", pct(bl));
            // Alternative: one row per link, filtered by column equality.
            let lt = format!("link_{tag}");
            for chunk in 0..(n / 500) {
                let values: Vec<String> = (0..500).map(|i| { let k = chunk * 500 + i; format!("('{k}>{}', '{k}', '{}')", (k * 7) % n, (k * 7) % n) }).collect();
                c.batch_execute(&format!("INSERT INTO {lt} (_id, src, dst) VALUES {}", values.join(","))).await.unwrap();
            }
            c.batch_execute(&format!("INSERT INTO {table} (_id, body, links) VALUES ('rare', 'zzrareterm here', [])")).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (mut lk, mut rare) = (vec![], vec![]);
            for i in 0..30 {
                let target = ((i * 31) % n).to_string();
                let t = Instant::now();
                c.query(&format!("SELECT src FROM {lt} WHERE dst = $1"), &[&target]).await.unwrap();
                lk.push(ms(t.elapsed()));
                let t = Instant::now();
                c.query(&format!("SELECT _id FROM {table} WHERE POSITION('zzrareterm' IN LOWER(body)) > 0 LIMIT 20"), &[]).await.unwrap();
                rare.push(ms(t.elapsed()));
            }
            println!("scan {n}: backlinks via link table (dst = $1) {}", pct(lk));
            println!("scan {n}: rare-term search (full scan) {}", pct(rare));
        }
        "conc" => {
            // Throughput of index-like upserts: tasks x connections, pipelined when tasks > conns.
            for (tasks, conns) in [(1, 1), (4, 4), (16, 16), (16, 4), (8, 8)] {
                let cs: Vec<std::sync::Arc<Client>> = futures_join(conns).await;
                let t = Instant::now();
                let mut hs = vec![];
                for k in 0..tasks {
                    let c = cs[k % conns].clone();
                    let body = body.clone();
                    let tag = tag.clone();
                    hs.push(tokio::spawn(async move {
                        for i in 0..100 {
                            let id = format!("{tag}-{tasks}-{conns}-{k}-{i}");
                            let links = vec!["x".to_string()];
                            c.query_typed("INSERT INTO conc (_id, body, links) VALUES ($1, $2, $3)",
                                &[(&id, Type::TEXT), (&body.as_str(), Type::TEXT), (&links, Type::TEXT_ARRAY)]).await.unwrap();
                        }
                    }));
                }
                for h in hs { h.await.unwrap(); }
                let n = tasks * 100;
                println!("conc tasks={tasks:2} conns={conns:2}: {n} inserts in {:.2}s = {:.0}/s", t.elapsed().as_secs_f64(), n as f64 / t.elapsed().as_secs_f64());
            }
        }
        "conns" => {
            // Open N connections, then query on all of them concurrently.
            let n: usize = args[2].parse().unwrap();
            let mut cs = vec![];
            for i in 0..n {
                match tokio::time::timeout(Duration::from_secs(10), tokio_postgres::connect("host=127.0.0.1 port=54330 user=xtdb dbname=xtdb", NoTls)).await {
                    Ok(Ok((c, conn))) => { tokio::spawn(conn); cs.push(c); }
                    Ok(Err(e)) => { println!("conns: connect #{i} failed: {e}"); break; }
                    Err(_) => { println!("conns: connect #{i} timed out"); break; }
                }
            }
            let futs = cs.iter().map(|c| tokio::time::timeout(Duration::from_secs(10), c.query_one("SELECT 1", &[])));
            let rs = futures::future::join_all(futs).await;
            let ok = rs.iter().filter(|r| matches!(r, Ok(Ok(_)))).count();
            println!("conns: opened {} of {n}; concurrent SELECT 1 ok on {ok}", cs.len());
        }
        _ => panic!("usage"),
    }
}
