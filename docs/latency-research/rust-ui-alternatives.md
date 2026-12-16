# Rust-native UI / rendering alternatives to a WebKitGTK webview (level-15)

Research date: 2026-12-15. Web research only, no code run, no local measurement.
Confidence tags: **[P]** read from a primary page (docs, changelog, issue/PR body); **[S]** search snippet or secondary or third-party summary; **[?]** not verified, inferred.
Pages that could not be fetched and were not read in full: GitHub rendered pages (partly fetched as text), docs.rs source views.

## 0. Why the current stack is slow (checks the premise)

- WebKitGTK GTK 3 port is pinned near 60 fps for two independent reasons. A 2026-10-12 measurement (WebKitGTK 2.54.1, GTK 3.24.52, Wayland, Mesa 26.2.3 AMD, 120 Hz) found: [P]
  1. `PreferPageRenderingUpdatesNear60FPS` is on by default.
  2. A GTK 3 window drawn with GL never requests Wayland frame callbacks, so its frame clock runs at a fixed 60 Hz. Upstream: https://gitlab.gnome.org/GNOME/gtk/-/work_items/8461
  - `GDK_GL=disable` is no workaround. Frames then go through the CPU, which is far slower at 4K.
  - The GTK 4 port was not tried.
  - Source: https://bugs.webkit.org/show_bug.cgi?id=199376 (comments 8–9)
- This matches the "GTK 3 software shm path on native Wayland" finding. Several reports say `WEBKIT_DISABLE_DMABUF_RENDERER=1` forces CPU repaint and 40–90 ms frames on big windows [S]:
  - https://github.com/xnmp/tauri-explorer/issues/1057
  - https://v2.tauri.app/develop/debug/linux-graphics/
- A third-party Wayland benchmark (fakeland, a headless compositor with explicit-sync fences) measured Tauri+Solid on WebKitGTK 2.52: [P]
  - Keystroke response is 9–10 ms for GPU-finished-to-commit.
  - It misses about 26% of refreshes while scrolling, and commits 43 frames/s while idle.
  - This is one NVIDIA machine, which the author calls a worst case for Tauri. https://blog.zortax.de/posts/benchmarking-gui-frameworks
- **wry on GTK 4 / WebKitGTK 6 is not available.**
  - The migration PRs are still open: https://github.com/tauri-apps/wry/pull/1767 (updated 2026-12-15, +8426/−2587, "breaking changes") [P], https://github.com/tauri-apps/wry/pull/1530, issue https://github.com/tauri-apps/wry/issues/1474.
  - Even if merged, the 60 Hz cap may or may not go away. GTK 4 does use frame callbacks, but nobody has measured it here [?].

## 1. Dioxus Native (Blitz) — the only drop-in for existing RSX

- **What it is.** `dioxus-native` is a Dioxus renderer built on Blitz: stylo (Servo's CSS engine), taffy (layout), parley (text), winit windows, and AccessKit. [P]
  - Latest crates.io is 0.8.0-alpha.4, with 0.7.10 as the stable line. https://crates.io/crates/dioxus-native
  - Blitz README: "currently in a **beta** state… usable for making apps if you are an early adopter and willing to live on the bleeding edge." https://github.com/DioxusLabs/blitz/blob/main/README.md
- **Renderer.** It goes through `anyrender`, with these backends: [P]
  - Vello (wgpu).
  - Vello Hybrid.
  - Vello CPU.
  - Skia.
  - An open PR makes Skia the default on native and keeps Vello Hybrid on wasm. https://github.com/DioxusLabs/dioxus/pull/6069
  - Skia prebuilts are downloaded at build time.
  - `desired_maximum_frame_latency` now defaults to 1, instead of 2, for lower input latency. The reasoning is that Blitz is a damage-driven UI. https://github.com/DioxusLabs/anyrender/pull/93
- **Can existing RSX + CSS run?** Mostly yes for RSX and components. Not yet fully for desktop-only APIs. The parity tracker https://github.com/DioxusLabs/dioxus/issues/4479 lists these as still missing [P]:
  - `element.scrollTo` and similar.
  - Raw DOM access (onMounted, getElementById, querySelector).
  - History.
  - Devserver UI.
  - Done: `dangerous_inner_html`, inline styles, router, assets with hot reload, window config.
  - There is no JS engine, so anything using `document::eval`/JS interop must be rewritten. Blitz has only an experimental Boa-based scripting hook (roadmap "JavaScript embedding hooks").
  - Real-world CSS gap report (Tailwind v4 library): `@media (hover: hover)` is unrecognised, so every Tailwind hover style failed. https://github.com/DioxusLabs/blitz/issues/389 (status of the fix not checked).
- **CSS support** (https://blitz.is/status/css, read 2026-12-15) [P]:
  - `transform`, `transform-origin`, `translate`, `scale`, `rotate`: ✅ (2D only; 3D ❌).
  - Transitions ✅ (the page prints 81% usage coverage). Animations ✅ (71%).
  - `opacity` ✅, with the caveat "nodes with opacity are currently clipped regardless of overflow".
  - `will-change` ❌ (harmless).
  - `filter` and `backdrop-filter` only on the Skia backend. Vello Hybrid has partial filter (blur, drop-shadow).
  - flex and grid ✅, but subgrid is not supported.
  - `position: sticky` is in progress.
  - **Caveat for the slide/animate field.** The roadmap lists "Web Animations: a new `stylo_web_animations` crate that runs CSS animations, CSS transitions…" and "Animation and transition *events* 1.0" as planned or open (https://blitz.is/roadmap, https://github.com/DioxusLabs/blitz/pull/1277). The status table says transitions work. Whether they run smoothly with ~20 panels and transform-only paint invalidation is unknown, so the spike must test it. [?]
- **Input / textarea / IME.** [P]
  - `<input type=text>` and `<textarea>` are supported. `password`, `email`, `url` and `<select>` are not (https://blitz.is/status/elements, tracker https://github.com/DioxusLabs/blitz/issues/258).
  - A basic IME path exists. Still being built: composition events from IME (PR #1086, closed 2026-12-15, so just landed on main) and an underlined preedit (PR #1513, open). The author tested with IBus over XIM.
  - Roadmap items: "IME composition 1.0", "Form controls and selection: `maxlength`, sizing inputs/textareas from `cols`/`rows`, `::selection`".
  - Undo/redo in the textarea was **not found**. It matters for a notes editor. Check `blitz-dom`'s text editor (parley's `PlainEditor`) [?].
- **Wayland.** winit-based with wgpu or Skia surfaces, so GPU-presented buffers (not GTK 3 shm). Frame-callback pacing comes from winit and wgpu. Blitz documents `request_redraw` as "aligned with the windowing system drawing loop". https://docs.rs/blitz-shell/latest/blitz_shell/struct.Window.html [S]
- **Accessibility.** AccessKit is built in. The roadmap still lists "Accessible text layout and input" and "Richer accessibility tree" as to do.
- **Maturity.** Beta. Blitz is on 0.3.0-beta.x (per roadmap text), the roadmap is long and the issue tracker is very active. Text is parley (also used by Xilem/Masonry).
- **Reuse of existing code.** Highest of everything here, likely 70–95% of RSX/components/CSS. State/hooks/signals are unchanged. Desktop-only escape hatches (eval, DOM queries, `scrollTo`) are the work.
- **Latency numbers (third-party, Dec 2026).** [P] https://blog.zortax.de/posts/benchmarking-gui-frameworks
  - Setup: fakeland headless compositor, 144 Hz, RTX 3080 Ti, NVIDIA proprietary, 1280×800 @ 1x, `dioxus-native 0.8.0-alpha.4`.
  - Hover response at 3.5k elements is 3.6 ms, and 10.8 ms at 33k. At 30 rows (558 elements) every framework responds to hover in under 4 ms.
  - A page switch with 3.5k elements takes 26 ms (retained frameworks pay a mount cost).
  - It is the only measurement here that times input to GPU-finished with explicit sync. For keystrokes the "Type" capacity column shows Dioxus Native and Dioxus (Skia) staying within one frame up to about 13k and 18k elements. Freya is 9.3k, Iced 16k and egui <558.
  - The reported Dioxus-Native slope is 0.24 ms per 1k elements (idiomatic, untuned).
  - Our field of ~20 panels is far below the lowest tested size, so this stack is not expected to be the bottleneck.

## 2. Freya

- **What it is.** Skia-rendered native GUI, winit, Torin layout, AccessKit. [P] https://freyaui.dev/posts/0.5 (2026-11-06), https://freyaui.dev/posts/0.4 (2026-07-16)
- **Not Dioxus any more.**
  - Since 0.4 Freya dropped Dioxus for its own reactive/component model and **removed the `rsx!` macro**, replacing it with a typed builder API.
  - Reuse of existing RSX is therefore about 0%. Only the Dioxus-style mental model carries over (hooks, signals, callbacks).
  - Latest is 0.5.x (GitHub tags show 0.5.4 on 22 Nov); the benchmark used 0.6.0-alpha.2.
- **Rendering and Wayland.** Skia. 0.5 added "software-only builds", renderer preferences, "improved backend selection and fallback, including **Linux Wayland systems with multiple GPUs**", a shared Vulkan context, and manual frame throttling for software rendering. [P] The frame-callback and presentation protocols used were not verified [?].
- **Text editing.**
  - 0.5 added multiline inputs, wrapped-line navigation, whole-word selection dragging and Ctrl+Backspace.
  - `freya-edit` has a rope editor with an editor history (undo).
  - IME fixes are ongoing: a preedit caret fix on 2026-11-23 (#2609) and "stop dropping IME characters" on 2026-12-02 (#2654). [S]
  - Verdict: usable, but IME has only just been fixed.
- **Animation.** `freya-animation`, with custom easing functions added in 0.5. There is no CSS. Styling is attributes.
- **Accessibility.** AccessKit, with improved action handling and text announcements.
- **HTML option.** `freya-html`, powered by Blitz, renders HTML/CSS inside Freya (no JS). It replaced the wry-based `freya-webview` (see section 11 for webview crates).
- **Latency numbers.** [P] Zortax benchmark: hover at 3.5k elements is 1.9 ms and 5.1 ms at 33k. The typing capacity cell is 9.3k elements. Recreating 3,000 rows takes 2.7 s, which is weak for mount-heavy UIs but irrelevant for 20 panels.

## 3. Iced (what COSMIC itself uses)

- **Rendering.** wgpu (`iced_wgpu`) or tiny-skia software (`iced_tiny_skia`), via winit. The present mode is selectable with `ICED_PRESENT_MODE`. https://docs.iced.rs/iced_wgpu/window/compositor/fn.present_mode_from_env.html [P]
- **0.14.0 (2025-12-07)** added reactive rendering, an `Animation` API, input method support (#2777), time-travel debugging, `x11`/`wayland` feature flags, and headless e2e testing. [P] https://docs.rs/crate/iced/latest/source/CHANGELOG.md
- **COSMIC uses a libcosmic fork/branch of iced**, so the matching Wayland integration is the most exercised on this very desktop. Not verified whether libcosmic's iced is closer to 0.14 or older. [?]
- **Text editing.** [P unless noted]
  - The `text_editor` widget has Undo/Redo bindings, indent/unindent, and line-ending support. https://docs.iced.rs/iced/widget/text_editor/enum.Binding.html
  - Known gaps: issue #3162 says common shortcuts are missing (open, updated 2026-06-17).
  - PR #3404, merged 2026-08-01, unified text editing between `text_input` and `text_editor`.
  - IME exists as of 0.14, with fixes for preedit position and clearing.
  - Rich-text live Markdown preview would use `markdown::view`. There is no selectable rich text.
- **Animation.** The `Animation` API plus widget-driven redraw requests. There is no CSS or declarative transitions. A panel field of ~20 sliding cards is custom `Widget`/canvas work.
- **Accessibility.** Weak. No AccessKit integration found [?]. (libcosmic adds some of its own accessibility via accesskit. Not verified.)
- **Maturity.** Pre-1.0, with breaking releases about yearly. Widely used (COSMIC, Halloy, Kraken).
- **Reuse.** About 0%. UI logic is rewritten in the Elm architecture (Message/update/view). The Markdown parser and card logic stay.
- **Latency numbers.** [P] Zortax benchmark: hover is 1.4 ms at 3.5k elements and 3.2 ms at 33k. Typing a character is linear, +0.33 ms per 1k elements, 12.0 ms at 33k (7.4 ms with `lazy`). The author calls it "plenty fast for standard desktop UIs". Its typing capacity is 16k elements and it never missed refreshes on glide or fling.
  - At 20 panels this is likely sub-millisecond response, and the end-to-end latency is then bounded by frame scheduling and `wgpu` present mode.

## 4. Slint

- **Rendering.** FemtoVG (OpenGL), Skia, or a software renderer. winit backend by default; Qt backend optional. https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backends_and_renderers [S]
- **Version.** 1.19.1 (2026-11-24); 1.19 added backdrop blur, animated images, and `ensure-visible` scrolling. https://www.slint.dev/blog/slint-1.19-released [P] A Slint team member said breaking changes are avoided (the "editions" mechanism, introduced in 1.19).
- **Text editing.** [S]
  - `TextEdit` (multi-line) and `LineEdit`, with undo/redo implemented (#4569). Slint's text-editing issue #474 was closed as "most shortcuts are now implemented".
  - A 2026-12-11 commit says "Follow each platform's keyboard shortcuts in text inputs". https://github.com/slint-ui/slint/commit/414183a2558feacd6cf3aa44532f7737dd8789b6
  - IME is handled through winit `WindowEvent::Ime` and maps to preedit/commit events (internal/backends/winit/event_loop.rs). https://sparkles-docs.pages.dev/research/window-system-integration/slint
  - Performance issues are reported for very long text in `TextInput` (#8877 and the perf-scan #13007). Fine for notes, but check with big cards.
- **Animation.** First-class declarative `animate` properties and states/transitions. It is the closest to CSS transitions of the non-web options.
- **Accessibility.** AccessKit integration and a platform accessibility tree. Mature relative to peers. [S]
- **Licensing.** GPL-3 / royalty-free desktop licence / commercial. Check against level-15's licence.
- **Reuse.** About 0% of RSX. Needs the `.slint` DSL plus Rust glue (Markdown to rich text would be a custom element or a preview rendered as an image or `StyledText`; `StyledText` for Markdown exists in recent versions [?]).
- **Latency numbers.** None found for Wayland keystrokes. It is not in the Zortax suite (the author asks for PRs adding Slint, Xilem, Makepad).

## 5. egui

- **Rendering.** Immediate mode on `eframe` (winit + wgpu or glow). 0.38.0 was released 2026-12-01. https://github.com/emilk/egui/releases/tag/0.38.0 [P]
- **Wayland.**
  - It works through winit.
  - Immediate mode means repaints are on demand (`request_repaint`).
  - The Wayland-specific bug (continuous repaint with IME while a `TextEdit` is focused) was fixed in #4269. Workaround crates still exist. https://docs.rs/patina-ui/latest/patina/ime/index.html [S]
- **Text editing.** Weakest of the serious options. [S]
  - `TextEdit::multiline` has undo and selection.
  - IME was re-enabled on Linux in #5198 (Dec 2024).
  - There is no rich text editing. A Markdown "live preview" is a separate pane.
  - Latency characteristic: egui typically needs a second pass or frame to settle layout after input (`request_repaint` after events), which can add one frame [?].
- **Animation.** `animate_value_with_time` and manual repaint. A hand-written easing for ~20 panels is trivial but is custom code.
- **Accessibility.** AccessKit built in. Open issue #9054: a long `TextEdit` builds a node per row every frame (38 ms for 20,000 rows). https://github.com/emilk/egui/issues/9054 [P]
- **Reuse.** About 0%.
- **Latency numbers.** [P] Zortax benchmark: hover is 4.0 ms at 3.5k elements and 25.4 ms at 33k (slope 0.72 ms per 1k, since it runs all UI code every frame). Typing capacity is <558 elements at 144 Hz. At 60 Hz, 1,000 rows still scrolls without drops. 20 panels is well within budget.

## 6. Makepad

- **Rendering.** Its own GPU shader-based renderer (OpenGL/EGL on Linux; Metal, D3D, WebGL elsewhere). Makepad 2.0 was announced 2026-02-12 with a runtime "Splash" scripting language that replaces `live_design!`. https://github.com/zhanghandong/makepad-skills/blob/main/skills/makepad-2.0-splash/SKILL.md [S]
- **Wayland.** A native Wayland platform layer exists (`platform/src/os/linux/wayland`). A fork's code comment says the layer paces presents using `wl_surface::frame` callbacks (a window is presented only after the previous frame's callback fires). [S, a fork, not upstream] Linked `zwp_text_input_v3` handling is in the same tree.
- **Text editing.** `TextInput` has multiline, undo/redo history, and `replace_range` (PR #1224, 2026-09-10). IME: a Linux fcitx problem (#795) was closed 2026-09-28. Open PR #1567 (2026-12-05) populates the IME composition range. [S] https://github.com/makepad/makepad/pull/1567. Evidence suggests text editing is workable but still being hardened.
- **Animation.** Excellent. Shader-driven animator, a core selling point.
- **Accessibility.** Weak/none that was found. [?]
- **Maturity.** Real products (Robrix Matrix client moved to Makepad 2.0 in alpha, 2026-07-22). Docs are thin and the API churn has been high. https://github.com/project-robius/robrix/releases/tag/v1.0.0-alpha.1
- **Reuse.** About 0%.
- **Latency numbers.** None found.

## 7. Xilem / Masonry (Linebender)

- **Rendering.** Vello (wgpu) via winit. Masonry is moving to an `imaging` abstraction. Parley for text. AccessKit built in. https://linebender.org/blog/tmil-25 [S]
- **Version.** Xilem 0.5.0 / Masonry 0.5.0 on 2026-12-03, described as a "transitory release… lots of small quality-of-life improvements". https://linebender.org/blog/xilem-masonry-050/ [P]
  - It adds subwindows and tooltips, a new CSS-like layout system, property cascading, and initial Linux window attributes.
  - The Masonry test harness uses Vello CPU.
- **Text editing.** `TextArea`/`TextInput` with parley's `PlainEditor`, selection, and IME (`Ime::Preedit/Commit`) (https://docs.rs/masonry_core/latest/masonry_core/core/enum.Ime.html). Undo/redo: not found [?]. Multi-line editor widget maturity is behind the others. Open work: "Make TextArea measurement side-effect free" (#1824). [S]
- **Animation.** Limited. Widget-level `request_anim_frame` style. No declarative transitions. [?]
- **Accessibility.** Strongest design intent (AccessKit authored by the same group). [S]
- **Maturity.** Alpha. The project says so, with breaking changes each release.
- **Reuse.** About 0%.
- **Latency numbers.** None found.

## 8. GPUI (Zed's UI framework)

- **Standalone now.** Announced 2026-12-09: GPUI moved to its own repo https://github.com/zed-industries/gpui (Apache-2.0), with crate **gpui 0.3.0** on crates.io, docs https://gpui.rs/docs/installation/, and a wasm port. [P] https://appdevelopermagazine.com/rust-ui-framework-gpui-goes-standalone/, https://crates.io/crates/gpui
  - Usable outside Zed as of days ago. Expect churn: 0.x, with a Linux platform crate `gpui_platform_linux` at 0.3.0.
- **Rendering.** wgpu on Linux (the blade renderer was removed in 2026-02, PR #46758). Prefers **Mailbox** present on Wayland to avoid FIFO stalls (PR #57077, 2026-05). [P]
- **Wayland.** Native Wayland (feature `wayland`) and X11. It selects Wayland if `WAYLAND_DISPLAY` is set. The Wayland client uses `wl_surface.frame` callbacks and `zwp_text_input_v3` for IME. https://docs.rs/gpui/latest/src/gpui/platform/linux/wayland/window.rs.html [S] The docs say fractional scaling needs extra protocols that not all compositors support. cosmic-comp support was not verified [?].
- **Latency instrumentation.** [P]
  - GPUI records an input-to-frame latency histogram (HdrHistogram) and has a "Dump Input Latency Histogram" command. https://github.com/zed-industries/zed/commit/a9e7b77672
  - A discussion (https://github.com/zed-industries/zed/discussions/65731) proposes exposing `wp_presentation_feedback` for key-to-photon measurement. #65013 binds `wp_presentation` for frame pacing.
  - Zed issues: "Many frames of latency between input and render" (#26900); "≈2 frame/33ms delay (Linux, X11)" (#13203, closed 2025-08).
- **Text editing.** Zed's editor is a custom element and can't be dropped in. `gpui-component` provides inputs. IME exists (text_input v3). Undo/redo/selection for a plain widget are mostly your job.
- **Animation.** `with_animation` API (time-based, interpolated element properties). There is no CSS. [?]
- **Accessibility.** Weak/absent in the framework at present [?].
- **Maturity.** Powers Zed and Delta, but the public API is new and docs thin.
- **Reuse.** About 0%.
- **Latency numbers.** [P] Zortax benchmark (note: author works on a competing framework and wrote all apps):
  - Hover is 11.7 ms at 3.5k elements and 118.9 ms at 33k. At 30 rows (558 elements) it is within a frame.
  - "Zed feels smooth because its heavy surface, the editor, is a custom element that bypasses this path."
  - Typing capacity is about 1.2k elements. Our 20 panels fit.

## 9. Servo as a webview replacement (libservo)

- **State.** `servo` crate 0.1.0 (LTS) published 2026-04-13; **0.9.0 on 2026-12-11**, after 585 commits. [P] https://servo.org/blog/2026/04/13/servo-0.1.0-release/, https://servo.org/blog/2026/12/11/servo-0.9.0-release/
  - There is a half-yearly LTS line and monthly releases with breaking changes. The team has "still not finished discussing what 1.0 means".
  - Speedometer 3.1 score went from 7.66 (0.6.0) to 11.84 (0.9.0), with memory around 1 GB average. Slow compared with browsers, and a performance risk for a 20-panel animated page.
  - 0.9.0 added popovers/dialogs, `:focus-visible`, forms, `align-content`, and animating `@property` in transitions.
- **Embedding API.** `ServoBuilder` and `WebView`, with offscreen and window rendering contexts and pixel readback (https://doc.servo.org/servo/struct.WebView.html, https://github.com/servo/servo/blob/main/components/servo/examples/winit_minimal.rs). [P/S]
  - Rendering is WebRender with GL (surfman) and a software fallback. Whether it uses native Wayland frame callbacks or presentation-time on COSMIC was **not verified** [?], so it could suffer the same class of problem as GTK 3 if composited badly.
- **Fit.**
  - **Dioxus desktop** (wry/tao) needs wry alternatives, see section 11. A Dioxus app talks to its webview through JS interop (the wry IPC, `document::eval`), which Servo-backed runtimes have to emulate.
  - **Known problems for a notes app.**
    - A user of the wry-Servo prototype reports that `contenteditable` and CSS `:has()` are missing. Plain `<textarea>` works. "Performance seems to come close to Electron." https://github.com/tauri-apps/wry/pull/1797 (closed unmerged, 2026-08-26)
    - An experimental Tauri runtime, `tauri-runtime-servo`, runs libservo in-process, keeps tao for windowing, and cannot read custom-protocol request bodies, so IPC goes through a `postMessage` shim. https://github.com/copse-dev/tauri-runtime-servo. It carries its own patched forks for SVG, `contenteditable` and `:has()`.
- **IME / accessibility.** Servo handles IME through its embedder (the `inputmode` attribute is OpenHarmony only for now). Accessibility is in progress upstream; not verified [?].
- **Reuse.** The best of the web-stack options: keeps HTML/CSS/JS and the Dioxus-web-style bridge, but needs a new runtime, and Dioxus desktop (the `dioxus-desktop` crate) has no Servo backend today.
- **Latency numbers.** None found. Its ceiling is a full JS and layout engine at single-digit-ms interactions, so only a spike will tell.

## 10. Other options worth noting

- **Floem, Vizia, zgui** appear in the Zortax benchmark (https://blog.zortax.de/posts/benchmarking-gui-frameworks): Floem is fast at hover (2.7 ms at 3.5k), but has high memory per row (376 KB). Vizia is slowest at hover (17.4 ms). The author works on zgui.
- **cpui** (https://cpui.io/guides/performance/) claims typing p95 0.077 ms at 800×600 (frame time only, not end-to-end; vendor numbers). [S]
- **Qt / GTK 4 via gtk4-rs** are outside "Rust UI" but are native ways to get frame callbacks. Not researched.

## 11. wry alternatives and "webview" crates

| Option | Status (late 2026) | Notes |
|---|---|---|
| wry on GTK 4 + WebKitGTK 6 | Open PRs only: https://github.com/tauri-apps/wry/pull/1767, https://github.com/tauri-apps/wry/pull/1530, https://github.com/tauri-apps/tauri/pull/14684 | Unreleased. Would fix GTK 3's fixed 60 Hz frame clock *if* the GTK 4 path is not also throttled (untested). |
| wry + Servo | Draft wry#1797 closed unmerged. wry maintainers prefer separate runtime crates. | Moved to `tauri-runtime-servo`. https://github.com/copse-dev/tauri-runtime-servo |
| tauri-runtime-verso | Verso archived Oct 2025, last prebuilt pinned to Servo of Sep 2025. | Dead end. https://ttlab.hopto.org/blog/2026-07-17-servo-embedding-crates-io-verso-archived?lang=en |
| tauri-runtime-cef | Exists per tauri-runtime-servo's README. | Chromium Embedded Framework: GPU compositing, much larger. Not evaluated. |
| `freya-html` (Blitz) | Part of Freya 0.5. | HTML/CSS without JS. |
| WPE WebKit | Not evaluated. | Frame-callback and `wp_presentation_feedback` handling exist in the WPE platform (https://github.com/WebKit/WebKit/pull/45684). Only a hint. [S] |

## 12. Cross-cutting facts that decide latency

1. **A GPU toolkit alone does not give a low floor.**
   - A native framework paints in the frame after input. At 60 Hz, a keystroke arriving at a random point waits on average about 8 ms and at most 16.7 ms for the next present.
   - To lower it you need a higher refresh rate, or to render right after input (`Mailbox` or `Immediate` present, `desired_maximum_frame_latency = 1`).
   - Present mode:
     - `Fifo` is the only mode guaranteed everywhere. `Mailbox` and `Immediate` may crash if unsupported. https://wgpu.rs/doc/wgpu/enum.PresentMode.html [P]
     - GPUI switched to Mailbox on Wayland (https://github.com/zed-industries/zed/pull/57077). Iced exposes `ICED_PRESENT_MODE`.
2. **The existing 25–28 ms p50 includes a roughly 8 ms average wait on the display cycle plus a multi-frame pipeline** in WebKitGTK. A native pipeline plausibly lands in the region of roughly 8–17 ms on 60 Hz [?, an estimate, not a measurement]. Measure it.
3. **How to measure fairly.** A key-to-present measurement should use `wp_presentation_feedback`. GPUI discussion #65731 describes the approach. The zortax/fakeland approach (fence-based, headless compositor) times only input-to-GPU-done and excludes the wait for refresh. Both are published. Typometer (https://github.com/pavelfatin/typometer) injects OS events and samples pixels, so it measures a similar path to the existing numbers.
4. **Three 4K screens.** All of the GPU options rasterise at full resolution. Skia and Vello are fine on an RX 9060 XT. A software path (tiny-skia, vello-cpu, WebKit shm) at 4K is what hurts.

## 13. Comparison summary

| | Renderer | Wayland | Multiline text / IME / undo | Animation | A11y | Maturity | Reuse of Dioxus RSX/CSS | Published latency |
|---|---|---|---|---|---|---|---|---|
| Dioxus Native (Blitz) | Vello/Vello Hybrid/Skia/CPU | winit | textarea ✅; IME basic, composition events just merged; undo unverified | CSS transitions/animations/2D transforms listed ✅ | AccessKit, partial | Beta | **High** | Zortax: hover 3.6 ms @3.5k elements |
| Freya | Skia | winit, multi-GPU fixes | Multiline, rope editor + history, IME fixed Nov-Dec 2026 | Own animation crate | AccessKit | 0.5.x | None (no rsx) | hover 1.9 ms @3.5k |
| Iced | wgpu / tiny-skia | winit; COSMIC's toolkit | `text_editor` undo/redo, IME since 0.14, shortcut gaps | `Animation` API, manual | Weak | 0.14, pre-1.0 | None | hover 1.4 ms @3.5k; typing +0.33 ms/1k |
| Slint | FemtoVG / Skia / SW | winit (+Qt) | TextEdit with undo; IME via winit | Declarative | AccessKit | 1.19, stable | None (DSL) | none |
| egui | wgpu / glow | winit | Multiline + undo; IME ok; no rich text | Manual | AccessKit | 0.38 | None | hover 4.0 ms @3.5k |
| Makepad | Own GL | Own Wayland layer, frame callbacks (fork) | Multiline, undo, IME in progress | Excellent (shader) | Weak | 2.0, churn | None | none |
| Xilem/Masonry | Vello | winit | Parley editor; IME ok; undo unverified | Limited | Strong | 0.5 alpha | None | none |
| GPUI | wgpu (Mailbox on Wayland) | Native, frame cb, text-input-v3 | DIY | `with_animation` | Weak | 0.3, new | None | Zortax: hover 11.7 ms @3.5k; has a latency histogram |
| Servo (libservo) | WebRender GL | Via winit/embedder, unverified | `<textarea>` yes, `contenteditable` missing | Full CSS | Partial | 0.9, LTS line | Web reuse; Dioxus needs a runtime | none |

## 14. Ranked shortlist for a measured spike

Spike design: one minimal harness per candidate with the textarea (about 10 KB of text), a live Markdown preview, ~20 sliding panels, and the same measurement method. Use key-to-photon via `wp_presentation_feedback` (or a high-speed camera/photodiode), 60 Hz and 144 Hz, native Wayland on COSMIC, at 4K. Record p50/p95/p99 and missed frames.

1. **Dioxus Native (dioxus-native 0.8.0-alpha.4 or main with Skia).** It is the only candidate that keeps the RSX, the CSS transitions and the Rust UI. Test points:
   - Whether transitions on `transform` animate smoothly for 20 panels.
   - Textarea undo, selection and IME (IBus/fcitx5 on COSMIC).
   - Vello Hybrid vs Skia.
   - `desired_maximum_frame_latency=1`.
   - What `eval`/DOM access the current code relies on.
2. **Iced (libcosmic-compatible).** Closest to COSMIC and the best-measured fast widgets. Mature text editor with undo. Cost is a full rewrite and hand-built animation.
3. **Slint.** Best animation, accessibility and release stability among the DSL toolkits. Test `TextEdit` with big text, Markdown preview via `StyledText` or an image, and licence fit.
4. **Servo (libservo 0.9 LTS line) behind a custom runtime.** Keeps the whole web UI, but with unknown latency, no `contenteditable`, and an unproven Wayland presentation path. Run it only as a time-boxed measurement.
5. **GPUI 0.3.** It is the lowest-level, most latency-aware stack (histogram, Mailbox, frame pacing work). But it is brand new as a standalone crate and the UI is a rewrite with no ready text widget.

Lower priority: Freya (no RSX; text/IME just stabilised), egui (weak text editing, though trivially quick to prototype as a latency floor), Makepad (high churn, rewrite), Xilem (alpha).

Baseline control: also measure wry with `GDK_GL`/WebKit feature flags only if cheap. The bug-199376 data suggests the GTK 3 path cannot beat about 16.7 ms frame intervals.

## 15. Gaps and caveats

- No Wayland keystroke-to-photon number for any candidate was found. The Zortax benchmark is the only independent number, on NVIDIA, 144 Hz, headless, an idiomatic dashboard app by an author who works on a competitor (zgui). It measures input-to-GPU-finished, not scanout.
- Not verified:
  - COSMIC/cosmic-comp-specific behaviour (fractional scale, presentation-time, text-input-v3) for every toolkit.
  - Servo's Wayland present path.
  - Whether Blitz textarea has undo.
  - iced/libcosmic's pinned iced version.
  - Accessibility depth of each toolkit.
- Several rows (Slint, egui, Makepad, Xilem details) come from search snippets and third-party docs, not the projects' own pages.
