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
| input event -> preview text changed, polled from Rust (50 synthetic keystrokes; not painted, see "Where the keystroke time goes") | p50 16 ms, p95 17 ms (one 60 Hz frame) |
| input event -> preview text changed, polled from Rust, field re-ranking and sliding, counter on (108 synthetic keystrokes, 40 topic cards, preview on; not painted) | **p50 17-18 ms, p95 29-37 ms** (Xvfb and nested KWin, 3 runs each, ~66 frames/s; the same script with the field still is p50 16-17, p95 17-18, so the animating case is about one frame over the p50 target and meets p95 ≤ 33 in most runs, not all). Before the drawing changes (6717245 reverted): p50 78-79, p95 156-175. Originally: p50 91-92, p95 209-218 (197 before no-blur shadows). See "Profile of a slide under typing" below |
| 2,000-card store, typing stopped -> card in front / field settled (Xvfb, software rendering, `tests/perf.rs`, 8 rounds) | p50 179 ms / 260 ms, p95 1067 ms / 1067 ms (first round, cold) |
| page frame rate while cards slide (same run) | median 52 fps, frame gap p95 47 ms, worst 64 ms |
| remote edit -> textarea updated | 16-21 ms |
| caret at 20, peer inserts 7 chars at 0 | caret ends at 27 (every run) |

### On a real desktop: Wayland vs XWayland

The numbers above came from Xvfb and a nested KWin, both going through X11. On the operator's own
KDE Plasma 6 session (KWin, Wayland, three 4K screens at 125%, RX 9060 XT, release selftest, 108
keystrokes, re-ranks and slides happening, 3 runs per row, ms):

| backend | input event → preview text changed (polled), cards sliding, p50 / p95 (**not** on screen) | input event → page's MutationObserver p50 | field still, polled p50 |
|---|---|---|---|
| native Wayland | 45-73 / 61-132 | 22-33 | 17-33 |
| native Wayland, `GDK_SCALE=1` | 41-50 / 70-84 | 21-23 | 20-27 |
| native Wayland, software rendering forced | 49-51 / 73-88 | 22-24 | 17-31 |
| XWayland (`GDK_BACKEND=x11`) | 18-19 / 20-39 | 11-13 | 16 |
| **default now** (XWayland chosen by the app, GPU in use) | **18-24 / 21-48** | 11-14 | 15-16 |

GPU vs software rendering and the display scale made no difference; the native Wayland path of
WebKitGTK did (even the page's own work doubles there). These columns end when the preview's DOM
has changed, before anything is painted or presented; "Where the keystroke time goes" below
measures to the pixels and says why Wayland is slower. Until 2026-12-16 the app therefore forced
XWayland whenever an X server was reachable. It no longer does: on COSMIC native Wayland is the
faster backend (next section), so GTK's own choice applies, and `GDK_BACKEND=x11` selects XWayland
on KDE at fractional scaling. With KWin's "legacy applications scale themselves"
setting the XWayland window is sharp at 125%. Drawing the background cards as app panels instead of paper
made no measurable difference to these numbers (it is a look change). The p95 still goes over 33 ms
in some runs.

### Pop!_OS / COSMIC, and the edits websocket (2026-12-15)

Environment: Pop!_OS 26.04, COSMIC (cosmic-comp), Xwayland 24.1.10, Mesa 26.2.3, RX 9060 XT (WebKit and the app use renderD129, the AMD card), three 4K 60 Hz screens at 100%, GTK 3.24.52, WebKitGTK 2.52.6, dioxus-desktop 0.7.10 / wry 0.53.5. Release selftest builds of b00cb80 plus probes (branch `card/pop-latency`), `scripts/keystroke-bench.py`, 5 runs per cell; input → painted p50/p95 ms.

**Only the attended run counts.** The morning runs were unattended: the screens had blanked or the session had locked. Under those conditions the edits websocket took 7-12 ms to reach the page and changing the transport looked like a 10-15 ms win. On the unlocked desktop with the screens on, neither holds. Those numbers are kept in `target/pop-*` but are not results.

**Attended desktop, same binary, same session** (`target/pop-desk2`; per-run p50s in brackets):

| cell | sliding | still |
|---|---|---|
| native Wayland, websocket | 19.5 / 31.9 [18.1-20.1] | 19.1 / 21.1 [19.0-19.5] |
| native Wayland, script evaluation | 17.1 / 23.8 [16.9-17.4] | 17.4 / 20.1 [17.0-18.8] |
| XWayland (the old default), websocket | 23.2 / 32.2 [22.8-23.6] | 22.8 / 24.5 [22.4-23.3] |
| XWayland, script evaluation | 22.6 / 28.4 [17.3-23.3] | 22.7 / 24.0 [22.4-22.9] |

- **Native Wayland beats XWayland on COSMIC by 3.5-4 ms in every run.** GTK 3's per-frame software paint is ~1.6-5 ms here, against 13.8 ms on KDE at 125%, because the window is drawn at scale 1.
- **The websocket is not a bottleneck on an attended desktop.** The send-to-`message` time (`ws_wire`) is 0.6 ms p50 and the whole Rust → page hop is 1.2 ms. Delivering the edits by `evaluate_script` instead saves about 2 ms on native Wayland, in every run, and nothing clear on XWayland. `TCP_NODELAY` made no difference.
- **Where the time goes:**
  - About 13 ms (`wait_raf`) is the edits waiting in the page for its next animation frame, where Dioxus applies them.
  - Another 3.5-4.5 ms (`ui_draw`) goes to GTK drawing the result.
  - The 13 ms is nearly constant because the selftest's keystrokes keep a fixed phase against the 60 Hz frame clock. Real typing lands at random phases, so the expected wait is half a frame (~8 ms).
  - What remains is the one-frame pipeline of a 60 Hz display, not work in level-15 or Dioxus.

**After switching the default to native Wayland** (release selftest of the switch commit, `target/pop-nw1`, attended, 5 runs each; the default cell started on `GdkWaylandDisplay` in all 5 runs): default 19.2 / 27.9 sliding, 18.6 / 21.2 still; `GDK_BACKEND=x11` 22.5 / 32.4 sliding, 22.3 / 30.2 still. GTK paint 1.6 ms vs 4.4 ms.

### Where the keystroke time goes

Measured on the operator's real session (KDE Plasma 6, Wayland, 3 × 4K at 125%, RX 9060 XT, WebKitGTK 2.54.4, GTK 3.24.52), release selftest, 3 runs per cell (108 keystrokes sliding, 56 still or hidden, 30 ms apart + typing time), 60 Hz. Re-run with `scripts/keystroke-matrix.sh` (runner `scripts/keystroke-bench.py`, tables `scripts/keystroke-hops.py`, UI-thread profile `scripts/ui-profile.py`, thread states `scripts/thread-sampler.py`; screens must be on: with them blanked KWin sends no frame callbacks and the page never renders). The old metric names said "keystroke → preview"/"page_internal"; both stop when the preview's DOM changed, before any paint. New names: `*_input_to_preview_polled_ms_*` (was `*keystroke_to_preview_ms_*`) and `*_input_to_preview_mutation_ms_*` (was `*page_internal_ms_*`); the old keys are still printed for the sliding phase. `*` = `field_animating` (cards sliding under typing), `field_still` (field frozen by a synthetic mouseenter, 20 cards on screen), `field_hidden` (`#field` `display:none`). Typing is synthetic (JS `input` events), so GTK key handling and the input method are not in these numbers.

Hops, ms from the page dispatching the input event (one clock, CLOCK_MONOTONIC; the page's `performance.now()` mapped by round trips, best 0.2 ms; page times are 1 ms resolution), pooled p50 / p95:

| hop | Wayland sliding | XWayland sliding | Wayland still | XWayland still | Wayland hidden | XWayland hidden |
|---|---|---|---|---|---|---|
| page → Rust receives (IPC) | 0.3 / 1.1 | 0.1 / 0.8 | 0.4 / 1.1 | 0.0 / 0.8 | 0.3 / 1.2 | 0.1 / 0.8 |
| Rust handles + renders (Session, `view.set`, Root) | 0.1 / 0.2 | 0.1 / 0.2 | 0.1 / 0.2 | 0.1 / 0.2 | 0.1 / 0.3 | 0.1 / 0.2 |
| Rust render → edits arrive in page (websocket) | 2.4 / 15.4 | 1.7 / 7.2 | 12.5 / 16.7 | 6.7 / 7.8 | 4.3 / 5.3 | 3.2 / 4.4 |
| edits wait for the next animation frame | 14 / 25 | 8 / 11 | 7 / 10 | 5 / 6 | 9 / 25 | 12 / 13 |
| edits applied / MutationObserver | 0 / 1 | 0 / 1 | 0 / 1 | 0 / 1 | 0 / 1 | 0 / 1 |
| **= input → DOM changed** | **22 / 28** | **11 / 15** | **20 / 23** | **12 / 13** | **14 / 30** | **16 / 16** |
| DOM changed → end of the GTK frame that paints it | 26 / 36 | 16 / 17 | 11 / 29 | 10 / 21 | 26 / 36 | 5 / 10 |
| **= input → painted by the UI process** | **49.8 / 61.1** | **26.9 / 29.5** | **30.0 / 51.5** | **21.5 / 32.0** | **32.8 / 64.9** | **20.8 / 28.7** |
| selftest polled p50 / p95 (old metric) | 35-40 / 52-63 | 18 / 26-27 | 35-37 / 50-54 | 18 / 22-24 | 21-32 / 31-35 | 18 / 19 |
| page rAF gap p50 / p95 / >25 ms | 17 / 34 / 30% | 17 / 17 / 0% | 16 / 17 / 0% | 16 / 17 / 0% | 16 / 28 / 6% | 16 / 17 / 0% |
| GTK frame (paint) gap p50 / p95 | 32 / 56 | 17 / 33 | 32 / 62 | 25 / 40 | 31 / 34 | 25 / 36 |
| **GTK paint duration (before-paint → after-paint) p50 / p95** | **13.8 / 16.6** | **0.7 / 0.8** | **14.4 / 16.8** | **0.6 / 0.9** | **13.8 / 16.1** | **0.6 / 0.9** |

"Painted" is the end of the GTK frame (`GdkFrameClock` after-paint) whose WebView draw first follows the page's DOM change; it is the last point observable on XWayland. A native Wayland run with `WAYLAND_DEBUG=1` adds the compositor's frame-callback timestamp for that frame's `wl_surface.commit` (KWin's frame time for it, in the same clock): input → that point p50 56.5 sliding, 32.5 still, 36.5 hidden (one run; the log itself slows the app a little), i.e. 5-9 ms after painted. GDK's own `presentation_time` is not used: it is `frame_time` + about 2 intervals and no `wp_presentation_feedback` request is ever sent (checked in the log), so it is an estimate, not a presentation. On XWayland no real presentation time exists (GDK reports 0), so nothing after the UI process's paint is measured there: KWin's composite of the XWayland surface is still to be added (up to one more frame).

**What the numbers say.**
- Rust is not it: 0.1-0.2 ms to handle and render (3% of the process earlier, 0.1-0.2 ms per keystroke here), IPC in 0.3 ms. The hypothesis that IPC waits behind frame work in the page thread is mostly refuted: the websocket delivery to the page is 1.7-2.4 ms p50 while sliding (p95 15 ms on Wayland, 7 ms on XWayland) and the WebProcess main thread is blocked on nothing: it is running 32-40% of the time while sliding and sits in `poll` (idle, waiting for events) the other 59-67%, futex 1% (`thread-sampler.py`, `/proc/<tid>/syscall`, 2 runs per backend, sandbox off for that run). What does wait is structural: Dioxus applies edits only inside a `requestAnimationFrame` callback (`interpreter.rafEdits`, dioxus-interpreter-js native.ts), so every edit waits for the next frame start: 5-14 ms p50 (half a 16.7 ms frame on average, longer when frames are late).
- **The difference between native Wayland and XWayland is in the GTK UI process, not in the page or in Rust.** On native Wayland the UI process's one thread (GTK main loop, which also runs the Rust app) is running 51% of the time even with the field hidden and 53% while sliding; on XWayland 8-10%. Its GTK frames take 13.8 ms (p95 16.6) from before-paint to after-paint on Wayland and 0.7 ms on XWayland, 20×. A GTK frame cannot start until the previous one's frame callback came back (`wl_surface.commit` → callback: 8-9 ms later, measured), so the cycle is 13.8 + 8.8 ≈ 22 ms rounded up to two vblanks: **GTK paints every 32 ms (30 Hz) on Wayland** (paint gap p50 32 in every cell, `wl commit gap` identical) against 17 ms on XWayland while sliding. The page keeps producing 60 Hz animation frames when little changes (rAF gap 16-17), but when frames carry damage (sliding) 30% of its gaps are 33-37 ms, and edits wait longer (14 vs 8 ms p50): the page's frame cadence follows the UI process, which is the only part that differs. This pipeline link (page frame → UI process) is inferred from the matching cadences; it is not read out of WebKit.
- What the 13.8 ms is: an in-process wall-clock sampler (`prof.rs`, 1 kHz, `backtrace` + `dladdr`) on the UI thread, sliding phase: 49% of samples in `ppoll` (idle), 26% in `cairo_fill` → `pixman_fill` called from `gdk_window_begin_draw_frame` (22%) which clears the whole window buffer, 16% in `cairo_paint` → `pixman_image_composite32` / `pixman_blt` (11% + 7%) which copy WebKit's frame in, 2% `munmap`; nothing in WebKit's own functions or in Rust (`webkit_web_view_run_javascript` 0.1%). So the UI process composites the window in software on its main thread. The `WAYLAND_DEBUG` log shows why it is that large and never cheaper: GDK creates a **new 19,508,800-byte `wl_shm` pool and buffer (2740×1780×4, `set_buffer_scale(2)`) for every frame** (685 `create_pool` for 684 commits, 683 pool destroys), so each frame page-faults and clears 19.5 MB and repaints the whole window. The page's device-pixel ratio is 2 on Wayland (the outputs report scale 2; KWin scales down to 125%) and 1.25 under XWayland, `GDK_SCALE=1` does nothing on Wayland (paint 14.0 ms, same hops), so the buffer is about 4× the XWayland window's pixels.
- The paint cost follows the window's area (`L15_SELFTEST_SIZE`, sliding, 2 runs each): Wayland 640×400 paint 4.4 ms (polled p50 18 / p95 28-29 ms, same as XWayland), 1280×800 13.9 ms (polled 35-39 / 53-56), 1920×1200 28.9 ms (polled 55-65 / 111-150, 35-40 fps); XWayland 0.2 / 0.7 / 1.2 ms (polled 18 at all sizes). Pixel count alone does not explain XWayland: its 1920×1200 window (about 2.3 MP) paints in 1.2 ms against 13.9 ms for Wayland's 1280×800 (about 4.1 MP).
- Not the cause: the harness. With all typing inside one page script, no polling and no reads between keystrokes (`L15_SELFTEST_QUIET=1`), the hops are the same (Wayland sliding painted 53.5 / 72.3 vs 49.8 / 61.1; XWayland 26.7 / 34.0 vs 26.9 / 29.5; Wayland GTK paint 13.9 ms). Nor GPU or fractional scaling (README above), nor the slide: with the field hidden Wayland still paints at 13.8 ms and 32 ms gaps, input → painted 32.8 vs 20.8 ms. What sliding adds is the page's own work (rAF gaps of 34 ms and wait 14 ms vs 7-9) on top of that fixed UI-process cost.

**Does the XWayland default address the cause or hide it?** It avoids the cause rather than fixing it: the slow part is GTK 3's native Wayland software window path, which XWayland bypasses (GTK draws to an X window: 0.7 ms per frame, 8-10% of the UI thread). The page, Rust and the cards' CSS are the same in both. So the default is justified by the measurements and should stay until the UI toolkit changes; what it does not give is a measured end-of-pipeline (see above) and it ties the app to XWayland being present.

**Recommended fix (not implemented).** (1) Keep the XWayland default (already there; cost: zero now; limit: KWin's composite of the XWayland surface is unmeasured). (2) The real fix is to stop GTK 3 from software-compositing a window-sized buffer per frame: moving the window to a toolkit/WebView that presents WebKit's frame without a CPU copy (WebKitGTK 6 with GTK 4, whose GL renderer presents WebKit's dmabuf frames, or Tauri/wry once it supports it). Evidence for it: the cost is in `gdk_window_begin_draw_frame`/cairo/pixman on the UI thread and scales with window area. Cost: high (wry and tao are GTK 3 only today; this is a platform change, not a patch), so do it only when the XWayland path stops being acceptable. (3) Cheaper things that would each need their own measurement first and that I did not try: a smaller default window (paint 4.4 ms at 640×400 on Wayland, but this limits the field), and reporting the per-frame 19.5 MB `wl_shm_pool` allocation to GTK, since GTK 3.24.52 may be missing buffer reuse. (4) Independent of the backend: Dioxus applies edits only in `requestAnimationFrame`, which costs 5-14 ms p50 per edit; applying the websocket edits immediately would not move the paint earlier unless the frame is already late (it is, on Wayland, 30% of the time while sliding), so measure before touching it.

**Unknown.** The WebProcess main thread was only sampled by state (running / blocked in which syscall), not by function: no `perf` here, WebKit's internals have no symbols, and it cannot be hooked from the app, so what it does while running (32-40% of the time) is not attributed. The websocket delivery to the page takes 6-12 ms when the page is idle (still cells) against 2 ms while it is busy; the cause is not known. Real key presses, the input method and the XWayland compositing step after the UI process's paint are not in any number. The first-frame matching ("first WebView draw after the page applied the edits") can pick a frame one earlier than the one that really holds the change, so painted times are lower bounds, by at most one UI frame.

### Follow-up measurements on the XWayland default (2026-12-09)

Same runner and build as above (release selftest from 3900cdc, `scripts/keystroke-bench.py`), on the operator's session under XWayland; `ui_draw` = from the page applying the edits to the end of the GTK frame that draws them, ms.

- **Native Wayland with `GDK_GL=always`** (GTK 3 paints the window with GL): GTK paint 12.6 → 6.3 ms p50 and 60 Hz painting while sliding, but input → painted is still 34.3 ms p50 sliding, against 27.8 under XWayland (3 runs each). The XWayland default stays.
- **The remaining time on XWayland is not work but waiting for frames.** GTK paint is 0.5-0.9 ms, Rust 0.1 ms, IPC ≤ 0.4 ms. What remains is two waits on frame boundaries: the page's next `requestAnimationFrame` (5-12 ms p50) and then the GTK frame that draws the page's new frame (`ui_draw`). While cards slide, `ui_draw` is one frame in every run (15-16 ms, 13 runs). With the field still or hidden it is **constant within a run but different between runs, 1.5-18 ms** (base runs, field still: 15.0, 11.4, 6.5, 5.9, 8.6, 16.4, 13.6, 18.1): the offset between the page's frame timing and GTK's frame clock, fixed when the window starts.
- **CSS ablations** (`L15_SELFTEST_CSS`, 3 runs each) were within that run-to-run spread: no `will-change`, no `isolation` on the panel, no card or paper transitions, no card animation. A first comparison against one 3-run baseline suggested "no transitions" saved 11 ms with the field still; a fresh baseline and the split ablations showed that was the random offset, not the CSS. Compare against a baseline from the same session, with 5+ runs, before believing a CSS effect.
- **`WEBKIT_DISABLE_COMPOSITING_MODE=1`** (5 runs vs 5): no change (28.1 vs 27.2 ms p50 sliding; still 28.5 vs 25.5, inside the spread).

So on XWayland nothing in the app's own code (Rust, CSS, DOM) is a measurable cost per keystroke any more; the latency is the frame pipeline: about 1.5-2 frames at 60 Hz. What could still move it, each needing its own measurement: (1) why the Rust → page websocket delivery takes 6 ms when the page is idle (field still) against 1.3 ms while it animates; (2) whether WebKit's display-refresh timing can be tied to GTK's frame clock under X11 (it is an engine internal); (3) a higher refresh rate (the operator's screens are 60 Hz; the pipeline scales with the frame interval).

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
