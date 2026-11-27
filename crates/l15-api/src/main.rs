//! level-15 API server.
//!
//! Environment:
//! - `L15_STORE`: `surreal` (default) or `mem` (in-memory, for development; data is lost on exit)
//! - `L15_SURREAL`: SurrealDB address (default `127.0.0.1:8000`, see docker-compose.yml)
//! - `L15_AUTHOR`: author recorded on every write (default `operator`); clients cannot override it
//! - `L15_BIND`: listen address (default `127.0.0.1:7415`)
use anyhow::{Context, Result, bail};
use l15_store::{Store, mem::Mem, surreal::Surr};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let store: Arc<dyn Store> = match env("L15_STORE", "surreal").as_str() {
        "mem" => Arc::new(Mem::new()),
        "surreal" => {
            let addr = env("L15_SURREAL", "127.0.0.1:8000");
            Arc::new(
                Surr::connect(&addr)
                    .await
                    .with_context(|| format!("connecting to SurrealDB at {addr}"))?,
            )
        }
        other => bail!("unknown L15_STORE {other:?} (expected surreal or mem)"),
    };
    let bind = env("L15_BIND", "127.0.0.1:7415");
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    eprintln!("level-15 API on http://{bind} (store: {})", store.name());
    axum::serve(
        listener,
        l15_api::app_with_author(store, &env("L15_AUTHOR", l15_api::DEFAULT_AUTHOR)),
    )
    .await?;
    Ok(())
}
