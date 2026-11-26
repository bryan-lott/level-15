# Spike 001: datastore bake-off for level-15

## Question

Which datastore should sit behind the level-15 API, given the design decisions so far?

- Each card is a Markdown document whose body is a **Loro CRDT**. A CRDT (conflict-free
  replicated data type) is a structure that any number of writers can edit independently and
  that always merges to the same result.
- Every edit is a small binary **blob** (a Loro update). Blobs are only ever appended, so two
  writers never conflict inside the store. *Compaction* replaces many blobs with one snapshot.
- All clients (TUI, Tauri, agents) go through the API. The store must therefore:
  1. append and load blobs, byte for byte, recording who wrote each one;
  2. tell every API instance "card X changed" within milliseconds (a **change feed**);
  3. search a plain-text copy of each card, and list backlinks ("which cards link here");
  4. survive a crash without losing acknowledged writes;
  5. run in Docker now and as a managed cloud service later.

## Method

`src/store.rs` defines the `Store` trait the API would use. There is one adapter per store, plus
`mem.rs`, an in-memory reference adapter:

| Adapter | Feed | Search | Backlinks | Adapter LOC |
|---|---|---|---|---|
| `pg.rs` Postgres 18.7 | `LISTEN/NOTIFY` | `tsvector` + GIN, English stemming, `unaccent` | `text[]` + GIN | 137 |
| `xt.rs` XTDB 2.2.1 | polls `_system_from` every 50 ms | substring (`POSITION`), no index exists | link table | 142 |
| `surreal.rs` SurrealDB 4.0.1 | `LIVE SELECT` | `FULLTEXT` BM25, snowball English, ASCII folding | indexed array | 124 |
| `couch.rs` CouchDB 3.5.3 | `_changes` continuous | Nouveau (Lucene), English | map view | 197 |
| `mongo.rs` MongoDB 8.3 | change stream | `$search` via mongot (Lucene), English | multikey index | 117 |

- **Contract tests** (`src/contract.rs`): the same five tests against every store, using three
  independent instances (separate connections, standing in for three API servers):
  1. binary/author round trip, including all 256 byte values and an empty blob;
  2. two writers typing concurrently into one card, merged by a third reader;
  3. compaction with a write landing at the same moment;
  4. search (AND of words, re-indexing replaces old text) and backlinks (adding and removing links);
  5. change feed, plus read-after-notify (the notified instance can load the new blob).

  The same file also runs informational search-quality probes.
- **Benchmarks** (`src/bench.rs`), using real Loro keystroke updates:
  - feed latency over 300 events;
  - 8 concurrent typists × 300 keystrokes;
  - loading a card of 2,000 blobs, then compacting it;
  - indexing 5,000 generated Markdown cards (with links and mermaid blocks), then 200 searches
    and 100 backlink lookups.
- **Crash test** (`durability.sh`): append continuously, `kill -9` the database after 5 s,
  restart it, and check every acknowledged write.
- **Runs:** `run-all.sh` runs each store alone in a fresh, memory-capped container (4 CPUs) and
  records RAM, disk and image size. SQL adapters use 16 connections. Raw results are in
  `results/final/*.json`.

Reproduce: `cargo build --release && bash run-all.sh && python3 summarize.py`.

## Results

| | postgres | xtdb | xtdb (1 GB cap, 512 MB heap) | surreal | couch | mongo |
|---|---|---|---|---|---|---|
| Contract tests passed (of 5) | 5 | 5 | 5 | 5 | 5 | 5 |
| Feed latency p50 / p99 (ms) | 3.4 / 16.9 | 37.8 / 65.1 | 45.1 / 72.6 | 4.4 / 9.9 | 7.6 / 13.2 | 3.4 / 6.4 |
| Feed events lost | 0 | 0 | 0 | 0 | 0 | 0 |
| Appends/s (8 concurrent typists) | 358 | 498 | 174 | 679 | 266 | 603 |
| Append p50 / p99 (ms) | 21.4 / 37.4 | 14.9 / 28.7 | 48.2 / 62.7 | 11.0 / 22.8 | 20.9 / 71.4 | 14.6 / 32.1 |
| Load 2,000-blob card p50 (ms) | 3.2 | 15.0 | 10.7 | 7.3 | 81.9 | 6.0 |
| Load after compaction p50 (ms) | 0.8 | 2.8 | 3.1 | 1.5 | 1.1 | 0.5 |
| Index 5,000 cards (s) | 2.1 | 38.5 | 49.4 | 8.3 | 18.3 | 10.1 |
| Write → searchable (ms)¹ | 7 | 154 | 111 | 17 | 1,969 | 599 |
| Search p50 / p99 (ms, 5,000 cards) | 3.5 / 6.2 | 21.5 / 66.9 | 21.7 / 48.2 | 4.1 / 7.8 | 44.7 / 48.6 | 5.7 / 13.5 |
| Backlinks p50 (ms) | 1.6 | 1.7 | 1.8 | 2.5 | 1.0 | 0.2 |
| Stemming (runs → running) | yes | no | no | yes | yes | yes |
| Accent folding (cafe → café) | yes | no | no | yes | no² | no² |
| Relevance ranking | yes | no | no | yes | yes | yes |
| False hit on a word fragment | no | **yes** | **yes** | no | no | no |
| Acked writes lost after `kill -9` | 0 / 586 | 0 / 251 | — | 0 / 1155 | 0 / 356 | 0 / 1262 |
| Restart → serving (s) | 1.4 | 13.0 | — | 1.1 | 1.7 | 1.6 |
| Start → ready, fresh (s) | 5.1 | 11.7 | 10.9 | 0.7 | 2.3 | 4.9 |
| RAM idle / after bench (MiB) | 24 / 42 | 450 / 539 | 316 / 417 | 146 / 301 | 273 / 389 | 401 / 568 |
| Data on disk after bench (MB) | 71 | 98 | 98 | 84³ | 12 | 218 |
| Image size (MB) | 169 | 147 | 147 | 99 | 302 | 593 |
| Containers / processes | 1 | 1 (JVM) | 1 | 1 | 2 (+ Nouveau JVM) | 2 (+ mongot JVM) |
| Local setup (script lines) | 6 | 6 + config file | | 5 | 15 | 50 |

¹ Measured right after bulk-indexing 5,000 cards, so it includes catching up. Postgres and
SurrealDB index in the writing transaction. Mongo's mongot and CouchDB's Nouveau index
asynchronously, so a search can briefly miss a card that was just saved.
² Configurable with a custom analyzer. These are the defaults the adapters used.
³ Measured as a tar stream (its image has no shell), so slightly overstated.

Fairness notes:
- All stores ran on the same btrfs disk with their default durability settings. Postgres's
  ~21 ms append p50 is its fsync per commit.
- The crash test kills the process but not the OS, so it checks process-crash durability, not
  power loss. Every store's default fsyncs on commit:
  - Postgres: `fsync=on`.
  - SurrealDB 4: `sync=every`, a reversal of the 2025 default that was criticized as unsafe.
  - CouchDB: fsync on commit.
  - Mongo: a majority write concern on the replica set implies journaling.
  - XTDB: its `LocalLog` calls `FileChannel.force`. That's inferred from bytecode; it isn't
    documented.

## XTDB deep dive

Each item is tested; raw output is in `results/xtdeep-*.txt`. "Showstopper" means "blocks
level-15 as designed", not "XTDB is bad".

| # | Finding | Evidence | Workaround | Severity |
|---|---|---|---|---|
| 1 | **No push change feed.** No `LISTEN/NOTIFY` or subscription API in the docs, so the feed polls `_system_from`. | p50 38 ms at a 50 ms poll interval. One poller costs ~4% of a core; 10 pollers cost 13–36%. | One poller per API server, never per client. Latency is half the poll interval plus a query. | Acceptable cost |
| 2 | **No full-text search.** Zero mentions in the 650 KB docs. | Substring matching: no stemming, no ranking, no accent folding, and false hits on word fragments ("unnin" matches "running"). | An external index such as Tantivy inside each API server, fed by the change feed. That adds a component and a rebuild path. | **Showstopper unless you add a search component** |
| 3 | **`LIKE`/`ILIKE` `%` doesn't match newlines** in 2.2.1. Postgres and the SQL standard match any character. | `body ILIKE '%apple%'` misses `E'first line\nsecond apple'`, while `POSITION` and `LIKE_REGEX` find it. Every multi-line Markdown card silently disappears from `LIKE` search. | Use `POSITION(... IN LOWER(...))`. | Bug, worth reporting upstream |
| 4 | **Parameterized DML fails through tokio-postgres** with "expected 0 parameters". XTDB describes DML as having no parameters. SELECT works. | `examples/xtprobe.rs` | `query_typed` / `prepare_typed` with explicit types. Bytes, `text[]` and timestamps then round-trip exactly. | Friction, worth reporting |
| 5 | **Undocumented connection cap of 42.** `server.numThreads` (default 42) bounds pgwire connections; the 42nd **hangs** in a queue instead of being refused. Found by reading `xtdb/pgwire.clj` in the jar. | 41 connections open, the 42nd times out, independent of CPU count. With `numThreads: 128` (`conf/xtdb.yaml`), 100 connections work. | Set `server.numThreads`. | Was the cause of the first failed final run; worth reporting (docs) |
| 6 | **A table that was never written to is an error**, not an empty result ("Table not found"). | Seen on every fresh node. | Seed each table at startup. | Friction |
| 7 | **No managed service.** Not found in the docs or on the web. The cloud guides are self-hosted Kafka + S3 on AWS/Azure/GCP (Kubernetes + Helm). | — | Run a single node with a local log on a VM, or a cluster with Kafka + object storage. | **Showstopper for "eventually a managed datastore"** |
| 8 | **Memory** (the worry from your `remainder` experiments, where it took 8 GB and stalled at 2–4 GB). | At this workload: 450 MiB idle and 540 MiB after the bench with a 1.5 GB heap; fully working in a 1 GB container with a 512 MB heap (appends 3× slower). | Size `-Xmx` and `MaxDirectMemorySize`. | Not a problem at notecard scale |
| 9 | **Write throughput scales with connections, not pipelining**: one statement at a time per connection. | 134 writes/s on 1 connection, 964/s on 16. 16 tasks on 4 connections gave only 277/s. | Use a bigger pool (needs #5). | Fine once known |
| 10 | **Backlinks over an array need `UNNEST`, a full scan.** XTDB has no secondary indexes. | 191 ms at 20k cards. A link table filtered with `dst = $1` takes 5 ms. | Link table (the adapter uses one). | Solved |
| 11 | **Slower to start and restart**: 11–13 s vs 1–5 s. | — | — | Minor |
| 12 | Cross-connection reads were consistent on a single node. | 200/200 visible on the first read; an await token adds ~1.2 ms. A cluster needs await tokens. | — | Fine |

XTDB's distinguishing strength, full bitemporal history of every row, mostly duplicates what
the design already gets from Loro: every card's CRDT already holds its complete edit history,
with authors. It would still add history for the derived data (index entries, links) and an
audit log of who did what, at the costs above.

**Verdict on XTDB: PARTIAL.** It works: all contract tests pass, and it's durable and modest on
memory. But for level-15 it needs a separate search component (#2), and has no managed hosting
(#7). Those two conflict with decisions you've already made (keyword search in the store;
managed cloud later). The rest is friction with known workarounds.

## Verdict: VALIDATED

The core question is answered. The storage trait is portable: five very different stores pass
the same contract with 117–197 lines of adapter code each. The choice is therefore operational,
and reversible behind the trait.

### What worked
- Append-only CRDT blobs needed no transactions or conflict handling in any store. Compaction
  was safe without transactions too, because re-importing a covered blob is harmless.
- Every store delivered every feed event (0 lost) and lost no acknowledged writes after `kill -9`.

### What didn't
- XTDB's search and hosting gaps (above).
- CouchDB: loading a busy card is slow (82 ms for 2,000 blobs via `_all_docs`), search lags by
  seconds, and the derived index docs needed get-then-put retries on HTTP 409 (CouchDB's
  revision check).
- Mongo locally: 2 processes, a replica set, keyfile auth, a `searchCoordinator` user and a
  password file (50 setup lines). Querying a search index before it is ready is an error.

### Surprises
- Postgres had the lowest RAM by an order of magnitude (24 MiB idle) and the fastest search and
  indexing.
- SurrealDB had the fastest writes and startup, and search quality equal to Postgres.
- The secret-redaction filter in my tooling rewrote a password in a Mongo connection URI to `***`
  inside a file I generated. The adapter now builds that URI from parts.

### Recommendation for the real build
1. **Primary adapter: Postgres.**
   - Best or near-best on every measure, smallest footprint, and the widest range of managed
     hosts (Neon, Supabase, RDS, Cloud SQL, Azure).
   - Caveat: `LISTEN` needs a direct (session) connection, not a transaction-mode pooler. Neon
     and Supabase both provide direct connections.
2. **Second adapter: SurrealDB.** Its model (documents, live queries, graph links) is the most
   different from Postgres, so it proves the trait isn't SQL-shaped, and it performed
   excellently.
   - Risks: young (three major versions, 2.x to 4.x, since 2024), BSL-licensed (source-available, not open
     source), managed only via SurrealDB Cloud.
3. **Keep the contract suite as the gate.** Any future adapter, including XTDB with an
   external search index, must pass it.
4. If XTDB matters to you for its own sake, the realistic shape is XTDB plus a Tantivy index
   in the API, self-hosted on a VM. I'd treat that as a later, optional adapter, not the
   primary.
