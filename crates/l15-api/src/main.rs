//! level-15 API server.
//!
//! Environment:
//! - `L15_STORE`: `surreal` (default) or `mem` (in-memory, for development; data is lost on exit)
//! - `L15_SURREAL`: SurrealDB address (default `127.0.0.1:8000`, see docker-compose.yml)
//! - `L15_SURREAL_USER` + `L15_SURREAL_PASS` (or `L15_SURREAL_PASS_FILE`): database-level SurrealDB
//!   user, required for `surreal`; there is no default (see README, `scripts/dev-db.sh`)
//! - `L15_AUTHOR`: author recorded on every write (default `operator`); clients cannot override it
//! - `L15_BIND`: listen address, `host:port` (default `127.0.0.1:7415`). Must resolve only to
//!   loopback addresses: v1 is localhost-only and unauthenticated, so wildcard and
//!   non-loopback binds are refused at startup.
use anyhow::{Context, Result, bail};
use l15_store::{
    Store,
    mem::Mem,
    surreal::{Credentials, Surr},
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let store: Arc<dyn Store> = match env("L15_STORE", "surreal").as_str() {
        "mem" => Arc::new(Mem::new()),
        "surreal" => {
            let addr = env("L15_SURREAL", "127.0.0.1:8000");
            let creds = Credentials::from_env()?;
            Arc::new(
                Surr::connect(&addr, &creds)
                    .await
                    .with_context(|| format!("connecting to SurrealDB at {addr}"))?,
            )
        }
        other => bail!("unknown L15_STORE {other:?} (expected surreal or mem)"),
    };
    let bind = env("L15_BIND", "127.0.0.1:7415");
    let addr = resolve_loopback(&bind).await?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    let bind = listener.local_addr()?;
    eprintln!("level-15 API on http://{bind} (store: {})", store.name());
    let author = env("L15_AUTHOR", l15_api::DEFAULT_AUTHOR);
    let app = l15_api::loopback_only(l15_api::app_with_author(store, &author).await, bind.port());
    axum::serve(listener, app).await?;
    Ok(())
}

/// Resolve `spec` and require every resulting address to be loopback, returning the first.
/// The validated address (not the original string) is what gets bound, so a hostname
/// cannot re-resolve to something else between check and bind.
async fn resolve_loopback(spec: &str) -> Result<std::net::SocketAddr> {
    let addrs: Vec<_> = tokio::net::lookup_host(spec)
        .await
        .with_context(|| {
            format!("L15_BIND {spec:?} must be host:port resolving to a loopback address")
        })?
        .collect();
    if let Some(bad) = addrs.iter().find(|a| !a.ip().is_loopback()) {
        bail!(
            "refusing L15_BIND {spec:?}: {bad} is not a loopback address. The v1 API is \
             unauthenticated and localhost-only; remote access needs an authentication decision first"
        );
    }
    addrs
        .into_iter()
        .next()
        .with_context(|| format!("L15_BIND {spec:?} resolved to no loopback address"))
}
