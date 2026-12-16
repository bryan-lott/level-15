# Dioxus desktop / wry / tao on Linux: display path and latency options

Research date 2026-12-15. Sources are GitHub API/search results and the vendored crate sources in `~/.cargo/registry/src`. "Not found" means my searches did not turn it up, not that it doesn't exist. The web_extract backend was unavailable (search-only Brave key), so I read GitHub through its REST API and `curl`. I could not read the GNOME GitLab page (bot challenge).

## Versions in level-15's Cargo.lock
dioxus 0.7.10, dioxus-desktop 0.7.10, dioxus-interpreter-js 0.7.10, wry 0.53.5, tao 0.34.8, webkit2gtk 2.0.1, gtk 0.18.2, muda 0.17.2.

Also in the registry: dioxus-desktop 0.8.0-alpha.4. It depends on tao 0.37.1 and wry 0.57.0, and the registry has wry 0.57.3 and tao 0.37.3. Both are still GTK 3 / webkit2gtk. wry 0.57.3's `Cargo.toml` has `webkit2gtk/v2_40`, with no gtk4 or webkit6.

## Headline findings (most actionable first)

### 1. GTK 3 paints the window background in software, every frame, under a full-window webview
- Source: wry issue #890 "Looking for bad performance samples on Linux", comment by MDrueke, 2026-12-12 (three days ago): https://github.com/tauri-apps/wry/issues/890#issuecomment-7648947045
- Profile of the main thread on GTK3 + Wayland + WebKitGTK 2.54.4 (DMA-BUF): `pixman_fill <- cairo_fill <- gtk_css_style_render_background <- gtk_window_draw <- gtk_main_do_event`.
- Quote: "the GTK window paints its theme background in software over the whole window on every frame, under a webview that covers all of it."
- Cost scales with pixel count: about 10 ms/frame at 4096x2304 (fractional scaling).
- The reported fix is `gtk_widget_set_app_paintable(window, true)`, which makes `gtk_window_draw` skip the background. A transparent CSS background on the window does the same.
- Measured key press to first `wl_surface.commit` showing the character, 240 keystrokes per run:

| setup | without | with |
|---|---|---|
| Hyprland 2560x1440 @165 Hz, scale 1.25 | p50 38 ms, p90 85 ms | p50 18 ms, p90 27 ms |
| headless sway 2560x1440 @60 Hz, scale 1.25 | p50 41 ms | p50 19 ms |
| headless sway 2560x1440 @60 Hz, scale 1 | p50 21 ms | (not measured) |

- It is plausibly part of your ~13 ms/frame native-Wayland shm cost, because that cost is also "software composite into a fresh wl_shm buffer on the UI thread". It would not explain the 1/10 cost under XWayland, though; X11 GTK3 paints the same background but into an X pixmap/shm with no per-frame buffer allocation.
- The knob exists in tao 0.34.8: `tao::platform::unix::WindowBuilderExtUnix::with_app_paintable(bool)`. See `tao-0.34.8/src/platform/unix.rs:146` and `src/platform_impl/linux/window.rs:143-147`: `if pl_attribs.app_paintable || attributes.transparent { window.set_app_paintable(true) }`.
- Dioxus can reach it through `Config::with_window(WindowBuilder::new().with_app_paintable(true))`. level-15 builds its window in `crates/l15-desktop/src/app.rs:209-215` and currently does not set it.
- wry/tao do not enable it by default; the commenter suggests they could. I did not check interaction with `background_color`. `with_transparent(true)` also sets it, but adds an RGBA visual and a `connect_draw` handler (`tao .../event_loop.rs:903`), so prefer the explicit flag.
- **Worth testing first** (cheap, no code beyond one builder call): A/B on both Wayland and X11 with your keystroke harness. The page body must then paint its own opaque background, or you get black or undefined pixels where WebKit hasn't painted.

### 2. Dioxus delivers edits over a localhost websocket, as `Blob`, then waits for rAF
Read from dioxus-desktop 0.7.10 `src/edits.rs`, `src/webview.rs`, and dioxus-interpreter-js 0.7.10 `src/ts/native.ts`.

Rust to page:
- `edits.rs` header: "Originally, we used long-polling on the wry custom protocol... Due to bugs in wry on android, we switched to a websocket connection."
- `start_server()` (line ~145) binds `TcpListener` on 127.0.0.1:0. One listener per app. Each webview connection gets a thread (`tungstenite::accept_hdr`).
- That thread does `edits_incoming_rx.recv()` (blocking mpsc), then `websocket.send(Binary)`, then blocks in `websocket.read()` until the page acks. See `edits.rs:307-334`.
- No `set_nodelay` / `TCP_NODELAY` anywhere in the file (grep for `nodelay` is empty). The ~6 ms idle versus ~1.3 ms animating delta may partly be loopback and thread wakeup latency. Candidates: Nagle with the delayed-ack on the previous empty ack frame, and the WebKit network process / main-thread wake behaviour. This is a hypothesis, not confirmed.
- The VirtualDom is stalled until the page acks the previous batch. `webview.rs:563` calls `poll_edits_flushed`, and if it is pending the loop returns without running `wait_for_work`/`render_immediate`. So there is at most one batch in flight, and the ack is sent from inside the rAF callback.

Page side (`native.ts:445-490`, compiled into `src/js/native.js`):
```
rafEdits(bytes) {
  if (this.headless) { this.run_from_bytes(bytes); this.markEditsFinished(); }
  else { this.enqueueBytes(bytes); requestAnimationFrame(() => { this.flushQueuedBytes(); this.markEditsFinished(); }); }
}
waitForRequest(editsPath, key) {
  this.edits = new WebSocket(editsPath);
  ...
  this.edits.onmessage = (event) => { let data = event.data;
     if (data instanceof Blob) { if(!authenticated) return; data.arrayBuffer().then((buffer) => { this.rafEdits(buffer); }); } ... }
```
- `binaryType` is never set (`grep binaryType` is empty), so messages arrive as `Blob`, and `blob.arrayBuffer()` is an async, separate-task read in WebKit. That is an extra hop and a plausible contributor to the idle-only ~6 ms. While animating, the main thread is already awake every frame. Hypothesis only, but cheap to test by patching the interpreter JS to set `this.edits.binaryType = "arraybuffer"` and calling `rafEdits(event.data)` directly.
- There are no timers or batching delays in Rust. The only `setTimeout` is the 100 ms reconnect on close.
- rAF means DOM edits are applied at the next WebKit frame boundary and nowhere sooner. That matches your measurement. To avoid it you would patch `rafEdits` to apply immediately (`run_from_bytes`), as the `headless` branch already does. Applying immediately does not by itself get you a paint sooner, since WebKit still paints on its own frame tick, but it removes one frame-clock alignment step (edits applied in rAF, then painted at the next tick).
- Dioxus does not expose a config flag to disable rAF batching. Overriding means supplying a patched interpreter, or injecting JS via `Config::with_custom_head` that monkey-patches `window.interpreter.rafEdits` (the interpreter object is global and `waitForRequest` calls `this.rafEdits`). I did not test this.
- Events page to Rust: `handleVirtualdomEventSync` uses a synchronous `XMLHttpRequest` POST to `{baseUri}/__events` and blocks the page's main thread until Rust answers (`native.ts`, `sendSerializedEvent`). That sync XHR is why Rust handling time sits directly in the key path. The query/eval and IPC (`window.ipc.postMessage`) paths are separate from this.
- dioxus-desktop 0.8.0-alpha.4's `edits.rs` is restructured (a `touched` flag and `dioxus_vdom` types) but is still websocket-based. I did not find an interpreter-js 0.8 source in the registry. No changes to rAF batching are visible in the 0.8 desktop crate.
- Related merged PR: DioxusLabs/dioxus#1534 "Binary protocol for desktop and liveview" (merged 2024-01-04), https://github.com/DioxusLabs/dioxus/pull/1534.

### 3. GTK4 / WebKitGTK 6.0 backend: wanted by the Tauri team, not merged, no timeline
All checked via the GitHub API on 2026-12-15.

- wry #1474 "Upgrade wry to gtk4-rs and webkit6" (opened 2025-01-30, open, "prioritized"). Motivation is glib unsoundness, not performance. https://github.com/tauri-apps/wry/issues/1474
- wry PR #1767 "Migrating to gtk4/webkit6", by Ranrar. Opened 2026-07-14, still open, last updated 2026-12-15. +8426/-2587 in 96 files; gtk4 0.11 / webkit6 0.6. https://github.com/tauri-apps/wry/pull/1767
  - Maintainer FabianLars, 2026-12-15: "will take a while still... this pr can't be merged anyway, it does too many thing that are not related to the migration... maybe this is something the team wants to do themselves anyway and we'd just pull out what we need from here."
  - Also on #1767: breaking API changes include an opaque `WebViewHandle`, a raised MSRV, and a `libadwaita` option. Xlib reparenting is handled via `build_gtk()`. Tested on Wayland (Ubuntu 26.04) and X11 in a VM only.
  - Issue #1474 thread, 2026-07-06 to 07-07: FabianLars: "it would just really help to get out of the limbo we've been in for over a year now". He explained that wry is blocked on tauri's release cadence, and that a feature-flag approach to run gtk3 and gtk4 side by side lost the argument ("i was overruled"). A `winit-gtk4` alternative to tao was also raised by amrbashir (tao#1258) and left unresolved.
- tao PR #1258 "feat(linux): port to gtk4" (johncarmack1984, opened 2026-07-03). Listed as closed on 2026-09-07 by the API (the `merged` field was null, so I can't tell whether it was merged; treat the status as unknown). https://github.com/tauri-apps/tao/issues/1258 Earlier tao work: #1104 (conradhale), rmakestrash-jpg's fork.
- Older wry PR #1530 "fix(linux): Port to webkitgtk6" (draft, opened 2025-03-25, last updated 2026-07-22), https://github.com/tauri-apps/wry/pull/1530. Fork with working branch: https://github.com/rmakestrash-jpg/wry/tree/gtk4. Other fork: https://github.com/johncarmack1984/wry (gtk4-webkit6-integration). Muda gtk4 branch: tauri-apps/muda#369.
- Tauri PR #14684 "feat(linux): migrate to GTK4 and WebKitGTK 6.0", open, https://github.com/tauri-apps/tauri/pull/14684. Tauri issue #12561.
- johncarmack1984 ran a real Tauri app on the full gtk4 stack (tao gtk4 + wry gtk4 + muda gtk4) in July 2026.
- **Can Dioxus use it?** Not today. dioxus-desktop 0.7.10 and 0.8.0-alpha.4 both pin released wry/tao (0.53/0.34 and 0.57/0.37), which are GTK 3. I found no Dioxus issue or PR about GTK4. You could try a `[patch.crates-io]` of wry and tao onto the forks above, with muda too. It would be an experimental build, and Dioxus's use of tao/wry/muda APIs (`gtk` types in `WindowBuilderExtUnix`, menus) may not compile against the breaking changes (e.g. `WebViewHandle`, gtk4 types in the Unix ext traits). Expect real porting work. Not tried.
- Hypothesised benefit: GTK4 renders through GSK, so it would not do the GTK3 per-frame cairo/shm paint. WebKit's own GTK4 port also gives one wheel event per frame (see wry #1948 below). I found no published latency measurements of wry-on-GTK4 versus GTK3.

### 4. Other relevant wry / Tauri issues
- wry #1948 "Linux (GTK3): touchpad scrolling moves 2-3x less than native GTK3 and Chromium, with ~4 wheel events per frame" (2026-11-20, open; upstream WebKit bug 332612). Says the GTK3 WebKit port dispatches one `wheel` event per `wl_pointer.frame`, whereas "The GTK4 port and Chromium deliver one per frame". Evidence that WebKitGTK's GTK3 port differs from GTK4 in event/frame handling. https://github.com/tauri-apps/wry/issues/1948
- wry #2000 "[Linux] Async custom protocol responses are starved while a CSS animation runs" (2026-12-13, open). The responder uses `MainContext::default().invoke(...)` from a non-owner thread, which attaches an idle-priority (`G_PRIORITY_DEFAULT_IDLE`, 200) source, and a higher-priority source is ready on each loop iteration while animating. This is the wry custom-protocol path, not the Dioxus websocket, but it shows idle-priority GLib wakeups are a known source of delay. Dioxus's `__events` / asset requests use custom protocols; the edits path does not. https://github.com/tauri-apps/wry/issues/2000
- wry #890 "Looking for bad performance samples on Linux" (2023-02-22, open, updated 2026-12-12). Collects WebKitGTK slowness. 2023-07-06 comment: setting `WEBKIT_DISABLE_COMPOSITING_MODE=1` fixed one slow case but made others slower. https://github.com/tauri-apps/wry/issues/890
- wry #1315 "wry's webkitgtk2 performance is noticeably slower than previous versions" (2024-07-10, open). https://github.com/tauri-apps/wry/issues/1315
- wry #618 "Stuttering in animations when moving the mouse" (2022, open). https://github.com/tauri-apps/wry/issues/618
- tauri #7021 "WebKit2GTK 2.40 causes Tauri app to render slowly" (closed, label status: upstream). https://github.com/tauri-apps/tauri/issues/7021
- tauri #14424 "[feat] set hardware-acceleration-policy for webview on Linux" (2025-11-05, open); the `webkit2gtk` `SettingsExt::set_hardware_acceleration_policy` exists in the bindings. wry 0.53.5 `set_webview_settings` (`webkitgtk/mod.rs:411+`) only sets a few settings (e.g. `enable_webgl(true)`), not the acceleration policy. https://github.com/tauri-apps/tauri/issues/14424
- wry #1826 "WebView can stay white when XWayland ignores minimum size" (2026-08-28, open). Relevant because you run under XWayland. https://github.com/tauri-apps/wry/issues/1826
- On the GTK side, a comment on wry #1767 by Xarishark (2026-12-13) mentions GTK merge request https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/10713 about GTK3 behaviour with VRR frame pacing ("I dont see this ever getting merged by GTK to patch GTK3"). I could not read the MR, so I don't know its contents. Check it by hand.
- No dioxus-specific issue for typing latency, rAF batching, or Wayland slowness turned up. My GitHub searches for "input lag", "typing latency" and "requestAnimationFrame" on DioxusLabs/dioxus only returned unrelated items (#6081 Android mounted-event, #5091 iOS scroll freeze). Dioxus #2388 asks about custom wayland-surface rendering (closed, labelled blocked). Dioxus #1636 is startup time on WebKitGTK (closed 2023-11-14).
- The "~6 ms idle Rust->page delivery" has no matching issue. Nothing in wry/tao/dioxus issues describes it.

### 5. Dioxus Native / Blitz (no webview)
- `dioxus-native` on crates.io: 0.8.0-alpha.4 published 2026-11-27 (alphas .0 to .4 from 2026-05-19 to 2026-11-27); stable line is 0.7.10 (2026-07-30). https://crates.io/crates/dioxus-native
- Deps include anyrender 0.6.2, anyrender_vello 0.6, anyrender_vello_cpu 0.8, blitz-dom ^0.2.4, blitz-shell, winit 0.30.11. Default features: accessibility, hot-reload, net, html, svg, system-fonts, clipboard, file_dialog.
- Newer: DioxusLabs/dioxus PR #6217 "Upgrade Blitz to 0.3.0-beta.7 and sync native crates", merged 2026-12-09; #6114 "Sync dioxus-native and dioxus-native-dom with Blitz", merged 2026-11-25. The registry here has blitz-dom 0.3.0-beta.6.
- Blitz README (https://github.com/DioxusLabs/blitz/blob/main/README.md): "Blitz is currently in a **beta** state... usable for making apps if you are an early adopter and willing to live on the bleeding edge. But there are also still many bugs and missing features." It doesn't provide "websockets, localstorage..." etc. There is no JS engine. The styling engine is Stylo, the layout engine is Taffy, and text uses Parley.
- To use the git version, you replace `dioxus` with `dioxus-native` and `use dioxus::prelude::*` with `use dioxus_native::prelude::*`. It uses the winit event loop and winit (not tao) windowing, and renders via Vello (GPU, wgpu) or Vello CPU.
- **Can it run an unchanged Dioxus app?** RSX/components/signals/hooks/events work (the Dioxus VirtualDom is shared). But apps need changes if they use `document::eval`/JS interop, `dioxus::desktop::*` APIs (window, `Config`, `use_window`, menus, tray, custom protocols, `with_custom_head`, `with_navigation_handler`), `web-sys`, or CSS/HTML that Stylo/Blitz don't support yet. level-15 uses `dioxus::desktop::Config` and `LaunchBuilder::desktop()` (app.rs:209-225) with a custom `<head>` that injects a CSP meta tag and the CSS. So expect a port of the launch code, plus visual regression testing of the stylesheet. I have not built level-15 on dioxus-native.
- Measured data: Zortax benchmark, 2026-12-01, https://blog.zortax.de/posts/benchmarking-gui-frameworks (NVIDIA RTX 3080 Ti, Wayland compositor "fakeland", 1280x800, dioxus-native 0.8.0-alpha.4, Tauri 2.13.0 + WebKitGTK 2.52). Hover on a row at 3.5k elements: Tauri+Solid 3.1 ms, Dioxus Native 3.6 ms; at 33k elements: Tauri 4.3 ms, Dioxus Native 10.8 ms. At 144 Hz, Tauri+Solid misses 25% of refreshes on glide scrolling and Dioxus Native 0% (up to 1k rows) but 31% at 3k rows. The article says Dioxus Native and the Skia variant occasionally "panic with an EGL out-of-memory error during window resizes". The benchmark excludes the wait for the next vsync, so it measures response time rather than total keystroke-to-photon latency. It does not measure text typing latency in an input.
- Verdict for late 2026: it is viable as an experiment and, because it renders through wgpu/Vello and winit, it avoids GTK3 and WebKit frame-clock pacing entirely. It is beta, and text editing/IME and Wayland polish are the areas I would test first (I did not check them). Not a drop-in replacement for a stylesheet-heavy webview app.

## 6. Env vars and config knobs affecting frame timing / display path
Verified in vendored source:
- `GDK_BACKEND=x11|wayland` is read by GTK; wry/tao do not set it. level-15 already forces x11 in `crates/l15-desktop/src/config.rs` (`gdk_backend_to_force`; `L15_WAYLAND=1` opts out).
- tao: `WindowBuilderExtUnix::with_app_paintable(bool)` (see #1), also `with_rgba_visual`, `with_double_buffered(bool)` (`window.rs:150`: `if !pl_attribs.double_buffered {...}`), `with_default_vbox`. tao has no frame-pacing, vsync or frame-clock option, and no vsync knob on the wry side either.
- wry `set_webview_settings` (0.53.5 `webkitgtk/mod.rs:411`): sets webgl and a few options; there is no public `hardware_acceleration_policy` option (see tauri#14424). A custom wry fork or access to the `webkit2gtk::WebView` through `DesktopContext` would be needed to call `SettingsExt::set_hardware_acceleration_policy`. The raw WebView is reachable on Unix via `wry::WebViewExtUnix::webview()` on `dioxus::desktop::window().webview`. I did not verify this exact call path.
- WebKitGTK env vars (documented by WebKit/Tauri discussion, not wry-specific; not tested here): `WEBKIT_DISABLE_COMPOSITING_MODE=1` (forces non-accelerated compositing; wry#890 comment says it helped in one case and slowed others), `WEBKIT_DISABLE_DMABUF_RENDERER=1` (falls back to the older shm/GL path), `WEBKIT_FORCE_COMPOSITING_MODE`. Worth an A/B for latency, because disabling compositing makes WebKit paint synchronously into the widget, which could remove a frame-clock hop.
- GTK3 env/settings: `GDK_DEBUG`, `GTK_CSD`, `GDK_SCALE` are standard but I found nothing documenting frame timing effects. GTK3's frame clock follows the compositor's `wl_surface.frame` callbacks on Wayland and the X11 `_NET_WM_FRAME_DRAWN` or a fixed 60 Hz timer on X11. See the GNOME discourse thread https://discourse.gnome.org/t/gtkglarea-appears-capped-at-60-fps/8625 (Emmanuele Bassi: "On X11, it needs to support frame synchronisation... otherwise GTK uses a 60 fps source as a fallback"; GTK3 on Wayland also stuck at 60 FPS). That is consistent with a random WebKit-vs-GTK frame offset under XWayland: a fixed-timer GTK clock versus WebKit's own display-link, with no shared phase.

## Suggested experiments, in order of expected payoff / cost
1. `with_app_paintable(true)` on the tao `WindowBuilder` (one line; ensure the page paints an opaque body). Test both X11 and native Wayland. This directly targets GTK3's per-frame software fill.
2. Patch the interpreter: `binaryType = "arraybuffer"` and skip `Blob.arrayBuffer().then`, to test the ~6 ms idle delivery gap. Check by logging `performance.now()` at `onmessage` and at the rAF callback.
3. Try `set_nodelay(true)` on the accepted `TcpStream`. This is not possible without patching dioxus-desktop (vendored `[patch]`), but it is a one-line change in `edits.rs` around `tungstenite::accept_hdr`.
4. A/B `WEBKIT_DISABLE_COMPOSITING_MODE=1` and `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
5. Apply edits immediately instead of via rAF (override `rafEdits`) to see whether the frame-boundary wait shrinks.
6. Longer term: watch wry#1767 / tao#1258; dioxus-native for a no-webview path.

## URL list
- https://github.com/tauri-apps/wry/issues/890 (+ comment 7648947045)
- https://github.com/tauri-apps/wry/issues/1474, /pull/1767, /pull/1530, /issues/1948, /issues/2000, /issues/1315, /issues/618, /issues/1826
- https://github.com/tauri-apps/tao/issues/1258
- https://github.com/tauri-apps/tauri/pull/14684, /issues/14424, /issues/7021, /issues/12561
- https://github.com/DioxusLabs/dioxus/pull/1534, /pull/6217, /pull/6114, /issues/1636, /issues/2388
- https://crates.io/crates/dioxus-native
- https://github.com/DioxusLabs/blitz/blob/main/README.md
- https://blog.zortax.de/posts/benchmarking-gui-frameworks
- https://discourse.gnome.org/t/gtkglarea-appears-capped-at-60-fps/8625
- Local: `~/.cargo/registry/src/index.crates.io-*/dioxus-desktop-0.7.10/src/{edits.rs,webview.rs}`, `dioxus-interpreter-js-0.7.10/src/ts/native.ts`, `tao-0.34.8/src/platform_impl/linux/window.rs`, `wry-0.53.5/src/webkitgtk/mod.rs`
