//! `L15_UITEST_STATE=<file>` (only with `--features uitest`): after every change the window
//! writes what it shows to `<file>` as JSON, so crates/l15-uitest can find things to click and
//! check what a real keystroke did. The snapshot is read back from the page itself (focus,
//! field values, rectangles), not from our own state, so it says what a user would see.
use crate::app::call;
use dioxus::prelude::*;
use l15_desktop::state::App as State;
use std::time::Duration;

/// Everything with a `data-test` id, plus focus and field values. Rectangles are in viewport
/// pixels (the WebView fills the window); `screen` is the window's origin on the screen.
const SNAPSHOT_JS: &str = r#"
  const act = document.activeElement;
  const name = (e) => (e && e.dataset && e.dataset.test) || (e ? 'tag:' + e.tagName.toLowerCase() : null);
  const q = (s) => document.querySelector(s);
  const els = [...document.querySelectorAll('[data-test]')].map((e) => {
    const r = e.getBoundingClientRect();
    return { test: e.dataset.test, id: e.dataset.id || null, text: e.textContent,
             x: r.x, y: r.y, w: r.width, h: r.height };
  });
  const ta = q('#ta');
  const ti = q('[data-test=title]');
  dioxus.send({
    focus: name(act),
    title: ti ? ti.value : null,
    body: ta ? ta.value : null,
    status: (q('[data-test=status]') || {}).textContent || '',
    screen: [window.screenX, window.screenY],
    viewport: [window.innerWidth, window.innerHeight],
    elements: els,
  });
"#;

/// Poll the page; write the file whenever the snapshot differs from the last one written.
pub async fn run(view: Signal<State>) {
    let Some(path) = std::env::var_os("L15_UITEST_STATE").map(std::path::PathBuf::from) else {
        return;
    };
    let tmp = path.with_extension("tmp");
    let mut last = String::new();
    let mut n = 0u64;
    loop {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let Some(mut snap) = call::<serde_json::Value>(SNAPSHOT_JS).await else {
            continue;
        };
        {
            let st = view.peek();
            snap["open"] = st.editor.as_ref().map(|e| e.id.clone()).into();
            snap["hits"] = st
                .list
                .hits
                .iter()
                .map(|h| serde_json::json!({"id": h.id, "title": h.title}))
                .collect::<Vec<_>>()
                .into();
        }
        let text = snap.to_string();
        if text == last {
            continue;
        }
        n += 1;
        snap["n"] = n.into();
        // Write then rename, so a reader never sees half a file.
        if std::fs::write(&tmp, snap.to_string()).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            last = text;
        }
    }
}
