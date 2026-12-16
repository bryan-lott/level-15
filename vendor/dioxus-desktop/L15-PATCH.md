# level-15 changes to dioxus-desktop 0.7.10

This is dioxus-desktop 0.7.10 from crates.io, wired in with `[patch.crates-io]` in the
workspace `Cargo.toml`. Changes are marked `level-15` in the source. `l15.diff` is the full
diff against the published crate (regenerate it when the source changes; see below).

**Why.** Dioxus sends each batch of DOM edits from Rust to the page over a localhost
websocket. In WebKitGTK 2.52 that message reaches the page 7-12 ms after Rust writes it, while
the page's thread is idle: the cost is in WebKit's websocket path, not in work.
`webview.evaluate_script` delivers the same bytes in about 1 ms. Measurements are in
`crates/l15-desktop/README.md`, section "Pop!_OS / COSMIC, and the edits websocket".

**What changed.**
- `edits.rs`: when the page is connected, the edits bytes are handed to a `deliver` callback
  first. If it succeeds, the message is queued as `delivered` and the websocket thread skips
  sending it but still waits for the page's acknowledgement, which still comes over the
  websocket. Dioxus therefore still waits for each batch to be applied before the next render.
  While the page is still connecting, edits are queued and sent over the websocket as before.
  A message that was delivered but not yet acknowledged when the connection closed is re-sent
  over the websocket to the next connection, as upstream re-sends unacknowledged edits.
- `webview.rs`: the callback runs `window.interpreter.rafEdits(<bytes>)` by script evaluation.
  This is the same call the websocket's message handler makes.
- `L15_EDITS_VIA_WEBSOCKET=1` restores upstream behaviour (for A/B benchmarks).
- `lib.rs`: `l15_probe`, timestamps of each hand-off for the latency selftest. It records
  nothing unless enabled by the selftest's tracing.

**Leaving.** Drop the `[patch.crates-io]` entry and this directory when upgrading Dioxus, then
re-measure. If the websocket delay is still there, port the change.

Regenerate the diff with:

    diff -ru ~/.cargo/registry/src/index.crates.io-*/dioxus-desktop-0.7.10/src vendor/dioxus-desktop/src > vendor/dioxus-desktop/l15.diff
