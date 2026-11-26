mod bench;
mod couch;
mod mongo;
mod surreal;
mod contract;
mod mem;
mod pg;
mod store;
mod work;
mod xt;

use anyhow::{Result, bail};
use clap::Parser;
use contract::S;
use std::sync::Arc;

#[derive(Parser)]
struct Args {
    /// mem | postgres | xtdb | mongo | couch | surreal
    store: String,
    /// Smaller benchmark sizes.
    #[arg(long)]
    quick: bool,
    /// Contract tests only.
    #[arg(long)]
    contract_only: bool,
    #[arg(long)]
    skip_contract: bool,
    /// Append until killed, writing each acknowledged card id to this file.
    #[arg(long)]
    durability_write: Option<String>,
    /// Check every id in this file is present.
    #[arg(long)]
    durability_verify: Option<String>,
}

async fn open(name: &str, shared: &Option<mem::Mem>) -> Result<S> {
    Ok(match name {
        "mem" => Arc::new(shared.clone().unwrap()),
        "postgres" => Arc::new(pg::Pg::connect("host=127.0.0.1 port=54320 user=postgres password=pw dbname=postgres", std::env::var("PG_POOL").ok().and_then(|v| v.parse().ok()).unwrap_or(16)).await?),
        "xtdb" => {
            let poll: u64 = std::env::var("XT_POLL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(50);
            let pool: usize = std::env::var("XT_POOL").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
            Arc::new(xt::Xt::connect("host=127.0.0.1 port=54330 user=xtdb dbname=xtdb", pool, std::time::Duration::from_millis(poll)).await?)
        }
        "couch" => Arc::new(couch::Couch::connect("http://admin:pw@127.0.0.1:59840", "level15").await?),
        "mongo" => Arc::new(mongo::Mongo::connect(&format!("mongodb://{}:{}@127.0.0.1:57017/?directConnection=true&authSource=admin", "admin", "pw")).await?),
        "surreal" => Arc::new(surreal::Surr::connect("127.0.0.1:58000").await?),
        other => bail!("unknown store {other}"),
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let a = Args::parse();
    let shared = (a.store == "mem").then(mem::Mem::new);
    // Three independent instances: separate connections, like three API servers.
    if let Some(f) = &a.durability_write {
        use std::io::Write;
        let s = open(&a.store, &shared).await?;
        let mut out = std::fs::File::create(f)?;
        let run = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
        let mut i = 0u64;
        loop {
            let id = format!("dur-{run}-{i}");
            if s.append(&id, "dur", id.as_bytes()).await.is_err() {
                eprintln!("write failed after {i} acks");
                return Ok(());
            }
            writeln!(out, "{id}")?;
            out.flush()?;
            i += 1;
        }
    }
    if let Some(f) = &a.durability_verify {
        let s = open(&a.store, &shared).await?;
        let ids: Vec<String> = std::fs::read_to_string(f)?.lines().map(String::from).collect();
        let mut missing = 0;
        for id in &ids {
            if s.load(id).await?.iter().all(|b| b.bytes != id.as_bytes()) {
                missing += 1;
            }
        }
        println!("{{\"acked\": {}, \"missing\": {missing}}}", ids.len());
        return Ok(());
    }
    let stores = vec![open(&a.store, &shared).await?, open(&a.store, &shared).await?, open(&a.store, &shared).await?];
    stores[0].reset().await?;
    let mut out = serde_json::Map::new();
    out.insert("store".into(), stores[0].name().into());
    if !a.skip_contract {
        eprintln!("contract: {}", a.store);
        out.insert("contract".into(), contract::run(stores[0].clone(), stores[1].clone(), stores[2].clone()).await);
    }
    if !a.contract_only {
        eprintln!("bench: {}", a.store);
        stores[0].reset().await?;
        out.insert("bench".into(), bench::run(stores.clone(), a.quick).await);
    }
    println!("{}", serde_json::to_string_pretty(&serde_json::Value::Object(out))?);
    Ok(())
}
