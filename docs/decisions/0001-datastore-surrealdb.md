# 0001: SurrealDB is the datastore

- Status: accepted (2026-11-26)
- Evidence: [spikes/001-datastore-bakeoff](../../spikes/001-datastore-bakeoff/README.md)

## Context

level-15 stores each card as a Loro CRDT. Edits are append-only binary updates, compacted into
snapshots. All clients (TUI, Tauri, agents) go through the API, never the datastore. The store
must:
- append and load updates byte for byte, with authors;
- push "card changed" to every API server in near real time;
- provide full-text search and backlinks over a derived plain-text copy of each card;
- survive crashes;
- run in Docker now and as a managed cloud service later.

The bake-off ran the same contract tests and benchmarks against Postgres, XTDB, SurrealDB,
CouchDB and MongoDB. All five passed the contract.
- XTDB was ruled out: it has no full-text search and no managed service.
- Postgres was the conservative option, but it isn't wanted for this project.

## Decision

Use **SurrealDB 4** behind the API's `Store` trait:
- `LIVE SELECT` for the change feed;
- a BM25 `FULLTEXT` index (snowball English + ASCII folding) for search;
- indexed links (or graph edges) for backlinks.

Measured in the bake-off:
- notifications 4.4 ms p50 / 9.9 ms p99, none lost;
- 679 appends/s from 8 concurrent typists;
- search 4.1 ms p50 at 5,000 cards, with stemming, accent folding and ranking;
- no acknowledged writes lost after `kill -9`;
- ready 0.3–0.7 s after start, 146 MiB RAM idle.

## Caveats, and how we manage them

| Risk | Mitigation |
|---|---|
| Fast-moving project: three major versions since 2024 | Pin an exact version (start: `v4.0.1`, image and `surrealdb` crate together). Upgrade deliberately, and only when the contract test suite passes against the new version. |
| Durability default changed in the past (2025 shipped without fsync on commit) | Set `sync=every` explicitly in the datastore path, e.g. `surrealkv:/data/db?sync=every`. Never rely on the default. Keep the `kill -9` durability test in CI. |
| BSL 1.1 licence (source-available) | It only restricts offering SurrealDB as a hosted database service, which we don't do. |
| Managed hosting has one provider (SurrealDB Cloud) | The `Store` trait and contract suite keep the store swappable; the Postgres adapter from the spike is the known-good fallback. |

## Consequences

- The `Store` trait and contract suite from the spike carry into the real build. Every adapter
  (SurrealDB first, the in-memory one for tests) must pass them.
- Search and backlinks live in the store, so no separate search service is needed.
