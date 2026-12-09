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
  // How a card lays out, measured on an untransformed copy (the card itself is scaled, tilted and
  // maybe sliding): lengths are layout pixels. Line rectangles are relative to the body's top.
  const metrics = (card) => {
    const field = card.parentElement;
    const c = card.cloneNode(true);
    c.removeAttribute('data-test');
    c.style.cssText = 'transform: none; opacity: 1; visibility: hidden; transition: none; animation: none; z-index: -1;';
    field.appendChild(c);
    try {
      const cb = c.querySelector('.cbody'), paper = c.querySelector('.paper');
      if (!cb) return null;
      const cs = getComputedStyle(cb);
      const top = cb.getBoundingClientRect().top;
      const rg = document.createRange();
      rg.selectNodeContents(cb);
      const lines = [];
      for (const r of rg.getClientRects()) {
        if (r.width < 1) continue;
        const t = r.top - top;
        if (!lines.some((l) => Math.abs(l[0] - t) < 1)) lines.push([t, r.bottom - top]);
      }
      return { body: cb.textContent, lh: parseFloat(cs.lineHeight),
               font: parseFloat(cs.fontSize), lines, room: paper.clientHeight - (cb.offsetTop + cb.offsetHeight),
               ch: cb.clientHeight, w: c.offsetWidth, h: c.offsetHeight };
    } finally { c.remove(); }
  };
  const els = [...document.querySelectorAll('[data-test]')].map((e) => {
    const r = e.getBoundingClientRect();
    const o = { test: e.dataset.test, id: e.dataset.id || null, text: e.textContent,
                attrs: { ...e.dataset }, x: r.x, y: r.y, w: r.width, h: r.height };
    if (window.__metrics && e.dataset.test === 'card' && e.dataset.leaving !== 'true') o.m = metrics(e);
    if (e.dataset.test === 'card') {
      o.transition = getComputedStyle(e).transitionDuration;
      // How the card is drawn: computed colours of its face, the field behind it, its title and body.
      const p = e.querySelector('.paper'), t = e.querySelector('.ctitle'), b = e.querySelector('.cbody');
      const ps = getComputedStyle(p), ts = getComputedStyle(t);
      o.look = { face: ps.backgroundColor, face_image: ps.backgroundImage, border: ps.borderTopColor,
                 border_px: parseFloat(ps.borderTopWidth), field: getComputedStyle(e.parentElement).backgroundColor,
                 title: ts.color, title_rule: ts.borderBottomColor, title_rule_px: parseFloat(ts.borderBottomWidth),
                 body: getComputedStyle(b).color };
    }
    return o;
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
    reduced_motion: window.matchMedia('(prefers-reduced-motion: reduce)').matches,
    elements: els,
  });
"#;

/// Records the time of every animation frame the page gets (the last 20000), for `frames`.
const FRAMES_JS: &str = r#"
  if (!window.__fr) {
    window.__fr = [];
    const f = (t) => { window.__fr.push(t); if (window.__fr.length > 20000) window.__fr.shift(); requestAnimationFrame(f); };
    requestAnimationFrame(f);
  }
  dioxus.send(true);
"#;
const TAKE_FRAMES_JS: &str = "dioxus.send(window.__fr ? window.__fr.splice(0) : []);";

/// Poll the page; write the file whenever the snapshot differs from the last one written.
pub async fn run(view: Signal<State>) {
    let Some(path) = std::env::var_os("L15_UITEST_STATE").map(std::path::PathBuf::from) else {
        return;
    };
    let tmp = path.with_extension("tmp");
    let frames_req = path.with_extension("frames-req");
    let frames_out = path.with_extension("frames");
    let _ = call::<bool>(FRAMES_JS).await;
    if std::env::var_os("L15_UITEST_METRICS").is_some() {
        let _ = call::<bool>("window.__metrics = true; dioxus.send(true);").await;
    }
    let mut last = String::new();
    let mut n = 0u64;
    loop {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if std::fs::remove_file(&frames_req).is_ok()
            && let Some(f) = call::<Vec<f64>>(TAKE_FRAMES_JS).await
        {
            let tmp = frames_out.with_extension("frames-tmp");
            if std::fs::write(&tmp, serde_json::to_string(&f).unwrap_or_default()).is_ok() {
                let _ = std::fs::rename(&tmp, &frames_out);
            }
        }
        let Some(mut snap) = call::<serde_json::Value>(SNAPSHOT_JS).await else {
            continue;
        };
        {
            let st = view.peek();
            snap["open"] = st.editor.as_ref().map(|e| e.id.clone()).into();
            snap["query"] = st.list.query.clone().into();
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
