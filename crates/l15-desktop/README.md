# l15-desktop

Dioxus 0.7 desktop client for level-15: a WebView window whose UI, state and sync logic are all Rust
(the only JavaScript is a few small snippets in `src/app.rs`: they report textarea input and link clicks, and read and write the textarea).

```
l15-desktop [--api URL]        # or L15_API_URL; default http://127.0.0.1:7415
```

The API URL must be plain `http://` to a loopback address (`localhost`, `127.x.x.x`, `[::1]`), with no
credentials or path; anything else is refused at startup, like `l15-mcp`.

## What it does

- Card list with search as you type; click a card to open it; **Ctrl-N** (Cmd-N) new card (the title
  field gets focus), **Ctrl-S** pushes now.
- Title and body editing. Edits go into a local Loro replica (`l15_client::LiveCard`) and are pushed 300 ms
  after the last keystroke. As in the TUI, a failed push never drops an edit: switching cards stays on the
  edited card, and the close button keeps the window open (a second close within 3 s quits and discards).
- Live Markdown preview (pulldown-cmark; raw HTML is escaped, link targets other than
  http, https, mailto and relative ones (and `//host`) are dropped, and images are never loaded: each shows as a link with its alt text. A Content-Security-Policy keeps the page from fetching anything remote, and a click on a link opens it in the system browser, never in the window). Mermaid is not rendered in v1: ` ```mermaid ` blocks
  show as code (`<code class="language-mermaid">`).
- Remote edits merge live. The caret and the selection follow Loro stable cursors, so they stay on the
  same logical characters, also among repeated characters. The merge is written with `setRangeText` over
  just the changed span.
- Backlinks panel; clicking one opens it.
- IME: text being composed is not committed (nor pushed to peers) until the composition ends.
- A body with `\r` or `\r\n` is converted to `\n` when the card is opened (one edit, pushed), because a
  textarea reports every newline as `\n`.

Not in v1: undo across a remote edit. Measured in WebKitGTK 2.54 (selftest `undo_after_remote_edit_*`):
after a peer edit, `execCommand('undo')` does **not** remove text the user typed before it, so treat the
undo history as lost at a remote merge (even with `setRangeText`). Also not in v1: syntax highlighting
(the CodeMirror island from spike 002 is the drop-in for that).

## The field of index cards

20 cards behind the editor (`src/field.rs`, pure and unit-tested): the text around the caret (current and previous paragraph, 300 words, plus the title) goes to `GET /related`; relative score sets depth (scale 1.0..0.6, opacity, z-order); 5 foreground slots in the gutters beside the editor, 15 background slots in the gaps between them and along the top edge. Cards hang from the middle of their top edge, and the layout guarantees that every card's title band (top 30%) is at least half visible, not under the editor, the window's buttons or any nearer card, at 1280x800, 1920x1080 and 1024x768 (unit test `every_cards_title_band_shows_at_the_usual_window_sizes`). A foreground card shows its whole body as plain text (Markdown stripped, `l15_core::visible_text`), at most 600 characters and then "…"; the font is sized from the card width (22vw / 30) so 600 characters fit the 5:3 card. Every card is drawn like the rest of the app, not as an index card: an opaque flat panel with a border, the title set apart from the body by a rule; front cards are lighter than back cards (click test `cards_are_app_panels_with_the_title_set_apart` checks the contrasts). A background card shows its title and a line or two, dimmer. The bodies come in the same `GET /related?include_body=1` response (no extra request). Same ranking, same places. Cards slide/rescale/fade with CSS `transform`/`opacity` (400 ms; with `prefers-reduced-motion` they just appear: no transition, tested by starting the window with GTK animations off). Re-rank: 400 ms debounce, at least every 1.5 s while typing, one request at a time (awaited beside the actor loop, never in front of input), stale answers dropped, 15% hysteresis, frozen while the mouse is over the field or the keyboard is in it. Click opens a card; the `link` button or Ctrl-click inserts `[[id]]` at the caret; `Esc` (not during IME, not in title/search) moves focus to the field, arrows walk the cards, Enter opens, `l` links, any other key returns to the editor. Search lives in an overlay (Ctrl-K or `/`, Esc closes; Enter opens the first hit) so the field can fill the window; the Markdown preview is hidden until Ctrl-P. Counters: body 600 / title 80 visible characters (`l15_core::visible_len`), soft only.

Timing tests: `L15_PERF=1 UITEST_RELEASE=1 UITEST_THREADS=1 scripts/uitest.sh --test perf`.

## Layout

| file | what |
|---|---|
| `src/state.rs` | UI-free state: list, editor buffers, shortcuts, `Msg` -> `Cmd`. Unit-tested. |
| `src/session.rs` | Performs `Cmd`s against the API, debounced push, remote merge, edit-loss rules (same as `l15-tui`). Integration-tested in `tests/session.rs` against an in-process API. |
| `src/edit.rs` | Textarea text -> CRDT edit (`diff`), `hunks`, `rebase_over`, UTF-16 <-> char conversions (from spike 002). |
| `src/md.rs` | Markdown -> HTML. |
| `src/config.rs` | `--api` / `L15_API_URL`, loopback check. |
| `src/app.rs` | The Dioxus components and the one task that owns the `Session`. Thin; excluded from mutation testing. |
| `src/selftest.rs` | Only built with `--features selftest`. `L15_SELFTEST=1`: drives the real window and prints one `SELFTEST {...}` line (see below). It creates cards in the store it is pointed at, so it is not in default or release builds. |

The textarea is uncontrolled, so typing never waits on Rust. When a remote edit arrives the app reads the
textarea (text and caret), merges, and writes the merged text back **only if the textarea still holds
what the merge started from**. If the user typed in between, those keystrokes are taken first (moved over
the merge with `edit::rebase`) and the write is retried, so a remote edit is never undone by a stale
overwrite.

## Build

The library (state, session, edit, md, config) builds and tests without any system library:

```
cargo test -p l15-desktop --no-default-features
```

The window needs the WebKitGTK stack and `libxdo` (dioxus-desktop links it through `muda`):

```
# Debian / Ubuntu (this is what .github/workflows/ci.yml installs)
sudo apt-get install libwebkit2gtk-4.1-dev libxdo-dev libayatana-appindicator3-dev
# Arch
sudo pacman -S webkit2gtk-4.1 xdotool
```

Run against a dev API: `L15_STORE=mem cargo run -p l15-api`, then `cargo run --release -p l15-desktop`.

## Measured

Release build (the workspace's default release profile: `opt-level=3`, no LTO) on CachyOS, KDE Wayland
(nested KWin), WebKitGTK 2.54.3, Dioxus 0.7.10. `L15_SELFTEST=1 l15-desktop --api ...` (a binary built with `cargo build --release -p l15-desktop --features selftest`; point it at a throwaway `L15_STORE=mem` API, and set `BROWSER=/bin/true` so the link click does not open a browser) drives the real window
(DOM events, a second writer through the API) and prints one `SELFTEST {...}` line:

| | |
|---|---|
| binary | 17.8 MB (13.3 MB after `strip`) |
| memory at idle (PSS) | 125 MB own process, 273 MB with the WebKit child processes |
| keystroke -> preview updated (50 synthetic keystrokes) | p50 16 ms, p95 17 ms (one 60 Hz frame) |
| keystroke -> preview updated, field re-ranking and sliding, counter on (108 synthetic keystrokes, 40 topic cards, preview on) | **p50 17-18 ms, p95 29-37 ms** (Xvfb and nested KWin, 3 runs each, ~66 frames/s; the same script with the field still is p50 16-17, p95 17-18, so the animating case is about one frame over the p50 target and meets p95 ≤ 33 in most runs, not all). Before the drawing changes (6717245 reverted): p50 78-79, p95 156-175. Originally: p50 91-92, p95 209-218 (197 before no-blur shadows). See "Profile of a slide under typing" below |
| 2,000-card store, typing stopped -> card in front / field settled (Xvfb, software rendering, `tests/perf.rs`, 8 rounds) | p50 179 ms / 260 ms, p95 1067 ms / 1067 ms (first round, cold) |
| page frame rate while cards slide (same run) | median 52 fps, frame gap p95 47 ms, worst 64 ms |
| remote edit -> textarea updated | 16-21 ms |
| caret at 20, peer inserts 7 chars at 0 | caret ends at 27 (every run) |

### On a real desktop: Wayland vs XWayland

The numbers above came from Xvfb and a nested KWin, both going through X11. On the operator's own
KDE Plasma 6 session (KWin, Wayland, three 4K screens at 125%, RX 9060 XT, release selftest, 108
keystrokes, re-ranks and slides happening, 3 runs per row, ms):

| backend | keystroke → screen while cards slide, p50 / p95 | page's own work p50 | field still, p50 |
|---|---|---|---|
| native Wayland | 45-73 / 61-132 | 22-33 | 17-33 |
| native Wayland, `GDK_SCALE=1` | 41-50 / 70-84 | 21-23 | 20-27 |
| native Wayland, software rendering forced | 49-51 / 73-88 | 22-24 | 17-31 |
| XWayland (`GDK_BACKEND=x11`) | 18-19 / 20-39 | 11-13 | 16 |
| **default now** (XWayland chosen by the app, GPU in use) | **18-24 / 21-48** | 11-14 | 15-16 |

GPU vs software rendering and the display scale made no difference; the native Wayland path of
WebKitGTK did (even the page's own work doubles there). So the app starts on XWayland when an X
server is reachable (`config::gdk_backend_to_force`): set `GDK_BACKEND` yourself, or
`L15_WAYLAND=1`, to keep native Wayland. With KWin's "legacy applications scale themselves"
setting the XWayland window is sharp at 125%. Drawing the background cards as app panels instead of paper
made no measurable difference to these numbers (it is a look change). The p95 still goes over 33 ms
in some runs.

### Profile of a slide under typing

Measured with re-ranks and slides really happening under the keystrokes (`field_card_transitions_started` 28-34 in 108 keystrokes; `L15_FIELD_HOLD` unset, see below).

**Where the time goes.** Per-thread CPU over a 4 s window of typing and sliding (Xvfb, software rendering, `/proc/<pid>/task/*/stat`): before the drawing changes the WebKit *WebProcess main thread* used 287 ticks (72% of one core), the app's own process (Rust/Dioxus) 14 (3.5%), the network process 2. After: WebProcess main 149 (37%), app 5. So the bottleneck is the page's one thread doing style, layout, paint and software raster of the cards for every frame a keystroke causes; Rust/Dioxus work is not it. Page-internal latency (input event to preview changed) was p50 40 ms before and 10-11 ms after: the frame the keystroke waits for was slow. It is not the slide itself: with `.card { transition: none }` p50 stayed 79 ms, because a keystroke already makes the page repaint the cards behind.

**Which paint cost** (before-state binary, one rule ablated at a time via `L15_SELFTEST_CSS`, p50 / p95 ms): nothing 78 / 156; plain `.field` background instead of the radial gradient 65 / 141; no ruled-line gradient on `.cbody` 65 / 152; flat `.paper` instead of two gradients 62 / 126; no `.paper` shadow 65 / 133; all four 18 / 35. Each costs about 13 ms per frame and they add up.

**What 6717245 removed:** about 60 of the 78 ms p50 and about 125 of the ~160 ms p95, all in the paint/raster stage of the WebProcess main thread (gradients, CSS ruled-line tile and box shadows replaced by one plain colour, one SVG face per foreground card and flat paper behind). Layout and style were not the cost. Before that, removing blur from the shadows took 197 to 91.

**Holding re-ranks while typing** (`L15_FIELD_HOLD=1`: a ranking that keeps the same foreground cards waits for the 400 ms pause): on, p50 17-18 / p95 27-34 (6 runs); off, p50 17-18 / p95 30-37 (Xvfb and nested KWin). No difference worth keeping once drawing is cheap, so it is **off by default**; the code and its tests stay. The 400 ms debounce stays (fewer requests).

**What is left** (Xvfb, 3-4 runs per row, p50 / p95 ms; current build 18 / 34-41): further CSS ablations on the current build are all within run-to-run noise (p50 17-19, p95 26-49): `will-change: auto`, `contain: layout paint style` on cards, back cards opaque, back-card `.cbody` hidden, `transition: none; animation: none`, back-card text hidden. The only things that move p95 clearly are removing the 15 background cards (`display: none`: p50 17, p95 20-26) or the editor panel (p50 16, p95 22-32): what is left is the software raster of the 15 moving background cards, which costs frame time in proportion to how many there are, not any one property. The still field measures p50 16-17 with the same harness, so a p50 of 17-18 is the one-frame (16.7 ms at 60 Hz) quantum plus harness jitter, not a stage that can still be removed. Getting p95 under 33 ms every run would mean fewer or static background cards; that changes the look, so it is left to the operator.

Typing was done by scripted events, not by hand, so this says nothing about how typing feels.

## UI tests (real keyboard and mouse)

`selftest` dispatches synthetic DOM events from inside the page, so it cannot see a bug where a key never
reaches the page or reaches an element without the handler (that is how Ctrl-N with nothing focused went
unnoticed). `crates/l15-uitest` drives the real window instead: a private Xvfb display (a free
number the X server picks itself with `-displayfd`), an in-memory `l15-api`, and the app with `GDK_BACKEND=x11`, all started and killed by the
test (only those PIDs, also on panic). Keys and clicks are `xdotool` events through the X server's input
path (XTEST), so they go X → GTK → WebKit → DOM like a user's. Your Wayland session and `$DISPLAY` are not
touched.

```
scripts/uitest.sh                        # builds l15-api and l15-desktop --features uitest, runs the tests
scripts/uitest.sh --test shortcuts       # one test file; UITEST_THREADS=1 runs the tests one at a time
```

Needs `Xvfb` and `xdotool` (Arch: `xorg-server-xvfb xdotool`; Debian: `xvfb xdotool`), and ImageMagick's `import`
for failure screenshots. Without Xvfb or xdotool the tests print `SKIPPED ...` and pass. A test takes about
a second (one app per test: about 1 s each on the dev machine, 5 tests in 1.9 s with 2 in parallel).

**How the harness sees the window.** The `uitest` cargo feature (off by default, never in a release build)
makes the app write `L15_UITEST_STATE` (a JSON file, set by the harness) whenever what it shows changes:
focused element (`data-test` id, else `tag:<name>`), title and body field values, list hits, status, open
card id, and the viewport rectangle of every element with a `data-test` id (`search`, `new`, `hit`, `title`,
`body`, `status`). The harness polls it with a timeout; there are no fixed sleeps.

**Writing a test** (`crates/l15-uitest/tests/*.rs`):

```rust
use l15_uitest::harness;

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_n_opens_a_card() {
    let Some(h) = harness!("ctrl_n_opens_a_card") else { return }; // skips if Xvfb/xdotool are missing
    h.wait_for("the window", |s| s.element("new").is_some());
    h.key("ctrl+n");                     // also: h.click("new"), h.click_hit("title"), h.type_text("..")
    let s = h.wait_for("a card open", |s| s.open.is_some() && s.focus.as_deref() == Some("title"));
    let card = h.client().get(s.open.as_deref().unwrap()).await.unwrap(); // the API, via a Client
    assert_eq!(card.body, "");
}
```

Give a new element a stable `"data-test": "name"` in `app.rs` to click it by name. State that only the
server knows (a card saved after a debounce) is checked with `h.until(..)`, which polls an async closure.
On a failed or timed-out wait, the screenshot, last state file and app log are saved in
`target/uitest-failures/` and their paths printed.
