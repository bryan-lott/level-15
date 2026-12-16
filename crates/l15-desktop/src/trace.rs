//! Selftest only: per-hop timestamps for a keystroke, on one clock (CLOCK_MONOTONIC, ns).
//!
//! Rust marks (`mark`) are taken where the app receives an input event, starts and ends handling
//! it, and renders. The page keeps its own timestamps (`HOOK_JS`, `performance.now()`); the
//! selftest relates the two clocks with round trips. `gdk_probe` records the GTK frame clock of
//! the window (frame times, paints, and presentation times where GDK has them) and every draw of
//! the WebView widget. `L15_SELFTEST_TRACE=file` makes the selftest write everything as one JSON
//! file; `scripts/keystroke-hops.py` turns it into the hop table.
use gtk::prelude::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);
static MARKS: Mutex<Vec<(&'static str, u64, i64)>> = Mutex::new(Vec::new());
static GDK: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn mono_ns() -> i64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is a valid timespec; CLOCK_MONOTONIC always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

pub fn enable() {
    ON.store(true, Ordering::SeqCst);
    dioxus::desktop::l15_probe::enable();
}

/// Record that `what` happened now (for input events, `seq` is the page's input sequence number).
pub fn mark(what: &'static str, seq: u64) {
    if ON.load(Ordering::Relaxed) {
        MARKS.lock().unwrap().push((what, seq, mono_ns()));
    }
}

fn gdk_event(line: String) {
    if ON.load(Ordering::Relaxed) {
        GDK.lock().unwrap().push(line);
    }
}

/// The Rust marks and GDK events recorded so far, as JSON arrays.
pub fn dump() -> (String, String) {
    // When Dioxus actually wrote each edits message to its websocket (vendored dioxus-desktop).
    for (a, b) in dioxus::desktop::l15_probe::take() {
        if ON.load(Ordering::Relaxed) {
            let mut m = MARKS.lock().unwrap();
            m.push(("ws_send", 0, a));
            m.push(("ws_sent", 0, b));
        }
    }
    let m: Vec<String> = MARKS
        .lock()
        .unwrap()
        .iter()
        .map(|(w, s, t)| format!("[\"{w}\",{s},{t}]"))
        .collect();
    let g = GDK.lock().unwrap().join(",");
    (format!("[{}]", m.join(",")), format!("[{g}]"))
}

/// Page-side recorder. Wraps `requestAnimationFrame` and the interpreter's two edit hooks
/// (`rafEdits`: edits arrived over the websocket; `flushQueuedBytes`: they are applied, inside
/// the next animation frame), and watches `#pv`. All times are `performance.now()` ms. Replies
/// whether the interpreter hooks were found.
pub const HOOK_JS: &str = r#"
  if (!window.__h) {
    const h = (window.__h = { raf: [], ws: [], recv: [], flush: [], mut: [], rec: [], cur: 0, interp: false });
    const now = () => performance.now();
    const raf0 = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) => raf0((ts) => { const a = now(); h.cur = ts; cb(ts); h.raf.push([ts, a, now()]); });
    const I = window.interpreter;
    if (I && I.rafEdits && I.flushQueuedBytes) {
      h.interp = true;
      // The websocket message itself, before Dioxus reads its Blob (`blob.arrayBuffer()`, async).
      if (I.edits && I.edits.addEventListener) I.edits.addEventListener('message', (e) => { if (e.data && e.data.size !== undefined) h.ws.push([now(), e.data.size]); });
      const r0 = I.rafEdits.bind(I);
      I.rafEdits = (b) => { h.recv.push([now(), b.byteLength]); return r0(b); };
      const f0 = I.flushQueuedBytes.bind(I);
      I.flushQueuedBytes = () => { const a = now(); f0(); h.flush.push([a, now(), h.cur]); };
    }
    new MutationObserver(() => h.mut.push(now())).observe(document.getElementById('pv'), { subtree: true, childList: true, characterData: true });
  }
  window.__h.raf = []; window.__h.ws = []; window.__h.recv = []; window.__h.flush = []; window.__h.mut = []; window.__h.rec = [];
  dioxus.send(window.__h.interp);
"#;

/// Reads the page clock now.
pub const NOW_JS: &str = "dioxus.send(performance.now())";

/// Hooks the window's GTK frame clock and the WebView widget. Must run on the GTK main thread
/// (the selftest task does). Returns a short description of what it found.
pub fn gdk_probe() -> String {
    use dioxus::desktop::tao::platform::unix::WindowExtUnix;
    let win = dioxus::desktop::window();
    let gw = win.gtk_window();
    let Some(clock) = gw.frame_clock() else {
        return "no frame clock".into();
    };
    // Completed frames are looked up a few counters back on every paint, so that the
    // presentation time shows up once the compositor has reported it.
    let sweep = |c: &gtk::gdk::FrameClock| {
        let now = c.frame_counter();
        for k in (now - 12).max(c.history_start())..=now {
            if let Some(t) = c.timings(k) {
                gdk_event(format!(
                    "[\"t\",{k},{},{},{},{},{}]",
                    mono_ns(),
                    t.frame_time(),
                    t.presentation_time().map_or(0, |v| v.get()),
                    t.refresh_interval().map_or(0, |v| v.get()),
                    t.is_complete()
                ));
            }
        }
    };
    clock.connect_before_paint(|c| {
        gdk_event(format!("[\"bp\",{},{}]", c.frame_counter(), mono_ns()))
    });
    clock.connect_after_paint(move |c| {
        gdk_event(format!(
            "[\"ap\",{},{},{}]",
            c.frame_counter(),
            mono_ns(),
            c.frame_time()
        ));
        sweep(c);
    });
    fn find(w: &gtk::Widget) -> Option<gtk::Widget> {
        if w.type_().name().contains("WebKitWebView") {
            return Some(w.clone());
        }
        w.downcast_ref::<gtk::Container>()?
            .children()
            .iter()
            .find_map(find)
    }
    let found = match find(gw.upcast_ref::<gtk::Widget>()) {
        Some(wv) => {
            wv.connect_draw(|_, _| {
                gdk_event(format!("[\"wd\",{}]", mono_ns()));
                gtk::glib::Propagation::Proceed
            });
            format!("webview {}", wv.type_().name())
        }
        None => "no webview widget".into(),
    };
    format!(
        "{found}; display {}",
        gtk::gdk::Display::default().map_or_else(String::new, |d| d.type_().name().to_string())
    )
}
