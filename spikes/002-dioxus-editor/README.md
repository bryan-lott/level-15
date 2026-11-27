# Spike 002: Dioxus desktop Markdown card editor (UI in Rust)

**Verdict: PARTIAL.** Dioxus 0.7.10 desktop (WebView) gives a working card list + editor + live preview
against the level-15 API, with all UI/state/CRDT logic in Rust. A Rust-driven `<textarea>` is a workable
v1 editor. A "good" editor (highlighting, richer editing) needs the CodeMirror island, which is JavaScript.
The pure-Rust native renderer (Blitz) draws the app but is not an editor you can rely on yet.

**Recommendation:** build the desktop client on Dioxus desktop. Ship v1 with the Rust-driven textarea (a);
keep the CodeMirror island (b) as a drop-in upgrade behind the same `Edit` -> `Card::insert/delete` mapping.
Re-check dioxus-native when Blitz leaves beta (0.8 line). Mermaid needs JavaScript in every WebView path.

## What was built

`spikes/002-dioxus-editor/` (standalone crate, not in the workspace; depends on `l15-core` by path):

| file | what |
|---|---|
| `src/edit.rs` | `diff(old,new) -> Edit{pos,del,ins}`, `apply(&mut Card)`, `shift_cursor`, UTF-16 <-> char conversions, `edit_from_utf16` (all unit-tested) |
| `src/md.rs` | pulldown-cmark -> HTML (tables, strikethrough, task lists; raw HTML escaped; ` ```mermaid ` fences -> `<pre class="mermaid">`) |
| `src/api.rs` | plain reqwest client: `search`, `create`, `snapshot`/`open` (into a real Loro `Card`), `push` (only new ops), `watch` (SSE `/changes`) |
| `src/bin/webview.rs` | Dioxus desktop app, mode switch: (a) Rust-driven textarea, (b) CodeMirror 6 island. `L15_SELFTEST=1` runs the measurements below |
| `src/bin/native.rs` | (c) the same app on `dioxus-native` (Blitz), no WebView, no JS |
| `src/bin/peer.rs` | scripted second writer (remote edits) |
| `js/island.js`, `assets/preview.js`, `assets/app.css` | the non-Rust code (42 + 16 + 22 lines); `assets/cm-island.js` is the esbuild bundle of the island, `assets/mermaid.min.js` is vendored mermaid |

Design: the client holds a real `l15_core::Card`. Opening a card downloads the snapshot. A local edit is
`diff(old,new)` -> `Card::insert/delete` -> `export_since` -> `POST /cards/{id}/updates`. The SSE feed triggers a
snapshot fetch and `Card::import`; the old/new body diff drives the caret fix-up.

Run it: `L15_STORE=mem cargo run -p l15-api`, then in `spikes/002-dioxus-editor`
`cargo run --release --bin webview` (`L15_MODE=cm` for CodeMirror, `L15_OPEN=<card id>` to open a card;
`peer http://127.0.0.1:7415 <id> <pos> <text> [times] [ms]` for remote edits).

## Results (this machine: CachyOS, KDE Wayland, RX 9060 XT, WebKitGTK 2.54.2)

Release numbers, `L15_SELFTEST=1` (scripted; 4 runs textarea, 5 runs CodeMirror; remote-edit timing is from the last 2 and 3 runs, after I fixed the harness to stop the clock before its settle delay).

| | (a) textarea, Rust-driven | (b) CodeMirror island | (c) dioxus-native (Blitz) |
|---|---|---|---|
| Keystroke -> preview updated (p50 / p95) | 17 ms / 18-39 ms | 17 ms / 18-47 ms | not measured |
| Rust work per edit (diff + Loro apply + export) | 0.07-0.11 ms | 0.06-0.08 ms | not measured |
| Remote edit: peer push -> state updated | 14-16 ms | 16-28 ms | ~0.7 s (polling, by design in the spike) |
| Caret after a remote insert before it (expected 27) | 27, every run | 27, every run | not testable (see below) |
| Mermaid in preview | yes (SVG, via mermaid.js) | yes | no (shown as source) |
| Non-Rust code to write/ship | ~12 lines of JS inside Rust strings (caret get/set) + preview glue 16 lines + mermaid.js (3.6 MB, vendored) | + 42-line island and a 0.5 MB npm/esbuild bundle (needs node to rebuild) | none |

How to read the latency rows: the textarea and CodeMirror handle typing themselves, so the glyph appears
without waiting for Rust. The harness measures the preview path (synthetic keystroke -> Rust -> preview DOM
updated). 17 ms is one 60 Hz frame; the 34 ms I saw in a debug build is two. **I did not hand-type in the
apps, so "typing feel" is not a human judgement.** Remote-edit time is measured from the peer's HTTP push to
the app's state signal.

Size and memory (stripped, `opt-level=s`, thin LTO):

| | webview | native |
|---|---|---|
| release binary | 13.2 MB (includes 4.1 MB embedded JS) | 28.2 MB |
| memory (PSS) | 337-378 MB for the process tree (own process 127-136 MB, rest is WebKit processes) | 164 MB (idle, one process) |
| debug binary | 366 MB | 736 MB |

Screenshots (captured in an isolated nested KWin, so nothing from the real desktop is in them):
`screenshots/webview-textarea.png`, `screenshots/webview-cm.png`, `screenshots/native.png`,
`screenshots/native-after-remote.png`.

![textarea](screenshots/webview-textarea.png)
![codemirror](screenshots/webview-cm.png)
![native](screenshots/native.png)

### (a) Rust-driven textarea
- Works. Input events map to `Card` ops in Rust; the textarea is uncontrolled so local typing never waits on Rust.
- Cursor stability is handled in Rust (`shift_cursor`, tested) via two small JS calls that read and write the
  selection. Passed the remote-insert test. Weak points I did not test: a keystroke landing between the selection read
  and the value write is overwritten (small window); assigning `value` resets the browser's undo stack, so Ctrl-Z
  does not undo across a remote edit; `diff` collapses a multi-region merge into one span, so the caret is only
  approximate then.
- Plain text only: no syntax highlighting or inline decoration.

### (b) CodeMirror 6 island via `document::eval`
- Works. Local changes arrive in Rust as UTF-16 `{pos,del,ins}`, converted with `edit_from_utf16`; remote
  changes go back as one `eval` call. CodeMirror maps the caret itself, no race window.
- Gives Markdown highlighting hooks, history, line wrapping, and room for vim keys, decorations, etc. (I only
  enabled the Markdown language, no highlight theme, so the screenshot shows plain text.)
- Costs: a JS toolchain (npm + esbuild) and an eval bridge that is stringly typed.

### (c) dioxus-native (Blitz 0.3 beta, via dioxus-native 0.7.10)
- Builds and runs on Wayland/Vulkan (RADV). Card list, textarea, headings/lists/emphasis/code in the preview
  render (`screenshots/native.png`), and a remote edit appears in both textarea and preview
  (`native-after-remote.png`).
- **Not usable as an editor yet, as far as I could tell.** I had no way to inject keyboard input into the
  nested compositor, so typing, selection, IME and undo in the Blitz textarea are *unverified*. There is no
  JS bridge, so the caret cannot be read or restored from Rust; whether Blitz keeps the caret when `value`
  changes is unknown. Mermaid has no renderer without JS (a Rust mermaid renderer was not tried). Table
  borders are unstyled in the screenshot (I did not give the native build the CSS the webview has), the window shows
  a white frame artifact, and the title is the default "Dioxus App".
- 28 MB / 164 MB, i.e. no size or memory win over the WebView build.

## Findings that matter beyond this spike
- **Missing system library.** `dioxus-desktop` 0.7 links `libxdo` on Linux (via `muda`/`tray-icon` defaults) and it
  is not installed here. I did not install packages; `vendor-muda.sh` vendors the two crates with that feature off and
  `[patch.crates-io]` points at them. A real build can instead install `xdotool` (provides libxdo) or keep the patch.
- **Blank window gotcha.** Inlining the 3.5 MB mermaid bundle in `<head>` (`with_custom_head`) gave a blank white
  WebView. Serving the scripts through `with_custom_protocol` fixed it (`l15://localhost/...`).
- **API gap.** There is no "list all cards" route. The app uses `GET /search?q=` with an empty query, which only
  lists everything because the mem store's `all()` over zero words is true; I did not check the SurrealDB store.
  Suggest a `GET /cards` (or an empty-query contract).
- SSE carries only the card id, so each remote change costs a full snapshot fetch. Fine at card sizes; the
  per-event cost was ~15 ms end to end here.
- Dioxus 0.8.0-alpha.4 exists; I used stable 0.7.10 as asked.
- Build cost: cold release build of both binaries took about 5 minutes under `capped.sh`; the spike's target dirs
  reached ~15 GB (debug + release, both renderers).

## Tests
`cargo test --no-default-features` in this directory: 19 unit tests (edit/diff/cursor/UTF-16, markdown) and 2
integration tests (`tests/api.rs`: create/list/open/edit/push round trip and the SSE feed, against an in-process
`l15-api` with the mem store). The GUI measurements come from the `L15_SELFTEST` harness, not from cargo tests.
Not done: native binary clippy, human typing trials, SurrealDB-backed runs.
