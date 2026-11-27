//! Dioxus desktop (WebView) card editor: textarea mode (Rust-driven) and CodeMirror-island mode.
//! `L15_API` (default http://127.0.0.1:7415), `L15_MODE=textarea|cm`, `L15_SELFTEST=1` runs the
//! scripted measurements and exits (prints one `SELFTEST {json}` line).
use dioxus::desktop::{Config, WindowBuilder};
use dioxus::prelude::*;
use l15_core::Card;
use l15_dioxus_spike::{
    api::{Api, Summary},
    edit::{self, Edit},
    md,
};
use serde::Deserialize;
use std::time::{Duration, Instant};

const CSS: &str = include_str!("../../assets/app.css");
const MERMAID: &str = include_str!("../../assets/mermaid.min.js");
const CM: &str = include_str!("../../assets/cm-island.js");
const PREVIEW_JS: &str = include_str!("../../assets/preview.js");

const SEED: &str = "# Spike note\n\nSome *markdown* text here for the caret.\n\n```mermaid\ngraph TD; A-->B; B-->C;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";

const MOUNT_CM: &str = r#"
  const el = document.getElementById('cm');
  window.l15cm.mount(el, await dioxus.recv(), (ch) => dioxus.send(ch));
  await new Promise(() => {});
"#;
const TYPE_LOOP: &str = r#"
  const mode = await dioxus.recv();
  const pv = document.getElementById('pv');
  const ta = document.getElementById('ta');
  if (mode === 'ta') { ta.focus(); ta.setSelectionRange(ta.value.length, ta.value.length); }
  else { window.l15cm.setHead(window.l15cm.text().length); }
  const res = [];
  for (let i = 0; i < 100; i++) {
    const want = (+pv.dataset.len) + 1;
    const done = new Promise((r) => {
      const mo = new MutationObserver(() => { if (+pv.dataset.len === want) { mo.disconnect(); r(); } });
      mo.observe(pv, { attributes: true, attributeFilter: ['data-len'] });
      setTimeout(() => { mo.disconnect(); r(); }, 2000);
    });
    const t0 = performance.now();
    if (mode === 'ta') {
      ta.setRangeText('x', ta.selectionStart, ta.selectionEnd, 'end');
      ta.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: 'x' }));
    } else { window.l15cm.type('x'); }
    await done;
    res.push(performance.now() - t0);
  }
  dioxus.send(res);
"#;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Textarea,
    CodeMirror,
}

#[derive(Deserialize)]
struct Ch {
    pos: usize,
    del: usize,
    ins: String,
}

#[derive(Clone, Copy)]
struct St {
    api: Signal<Api>,
    doc: Signal<Option<Card>>,
    body: Signal<String>,
    initial: Signal<String>,
    epoch: Signal<u32>,
    cur: Signal<Option<String>>,
    mode: Signal<Mode>,
    stats: Signal<String>,
    samples: Signal<Vec<f64>>,
    cards: Signal<Vec<Summary>>,
}

fn peer() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        & 0xffff_ffff_ffff
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v.get(((v.len() as f64 - 1.0) * p).round() as usize)
        .copied()
        .unwrap_or(0.0)
}

impl St {
    async fn refresh_list(mut self) {
        let api = self.api.read().clone();
        match api.search("").await {
            Ok(l) => self.cards.set(l),
            Err(e) => self.stats.set(format!("list failed: {e:#}")),
        }
    }

    async fn open(mut self, id: String) {
        let api = self.api.read().clone();
        match api.open(&id, peer()).await {
            Ok(c) => {
                let b = c.body();
                self.doc.set(Some(c));
                self.body.set(b.clone());
                self.initial.set(b);
                self.cur.set(Some(id));
                *self.epoch.write() += 1;
            }
            Err(e) => self.stats.set(format!("open failed: {e:#}")),
        }
    }

    /// A local (user) edit: into the CRDT, preview signal, and pushed to the API.
    fn local_edit(mut self, e: Edit, t0: Instant) {
        let Some(id) = self.cur.read().clone() else {
            return;
        };
        let api = self.api.read().clone();
        let (bytes, new) = {
            let mut d = self.doc.write();
            let Some(c) = d.as_mut() else { return };
            let since = c.version();
            edit::apply(c, &e).expect("apply");
            (c.export_since(&since).expect("export"), c.body())
        };
        self.body.set(new);
        let us = t0.elapsed().as_secs_f64() * 1e3;
        self.samples.write().push(us);
        spawn(async move {
            let _ = api.push_bytes(&id, bytes).await;
        });
    }

    /// A remote change arrived for the open card: merge, update preview, keep the caret stable.
    async fn remote(mut self, id: String) {
        let api = self.api.read().clone();
        let Ok(bytes) = api.snapshot(&id).await else {
            return;
        };
        let (old, new) = {
            let mut d = self.doc.write();
            let Some(c) = d.as_mut() else { return };
            let old = c.body();
            if c.import(&bytes).is_err() {
                return;
            }
            (old, c.body())
        };
        let Some(e) = edit::diff(&old, &new) else {
            return;
        };
        self.body.set(new.clone());
        match *self.mode.read() {
            Mode::Textarea => {
                let mut ev = document::eval(
                    r#"const ta = document.getElementById('ta');
                       dioxus.send([ta.selectionStart, ta.selectionEnd]);
                       const m = await dioxus.recv();
                       ta.value = m.text; ta.setSelectionRange(m.s, m.e);"#,
                );
                let Ok((s, en)) = ev.recv::<(usize, usize)>().await else {
                    return;
                };
                let mv = |u16i: usize| {
                    let c = edit::shift_cursor(edit::char_from_utf16(&old, u16i), &e);
                    edit::utf16_from_char(&new, c)
                };
                let _ = ev.send(serde_json::json!({"text": new, "s": mv(s), "e": mv(en)}));
            }
            Mode::CodeMirror => {
                let pos = edit::utf16_from_char(&old, e.pos);
                let del = edit::utf16_from_char(&old, e.pos + e.del) - pos;
                let ins = serde_json::to_string(&e.ins).unwrap();
                document::eval(&format!("window.l15cm.remote({pos},{del},{ins})"));
            }
        }
    }

    async fn mount_cm(self) {
        let mut ev = document::eval(MOUNT_CM);
        let _ = ev.send(self.body.read().clone());
        while let Ok(chs) = ev.recv::<Vec<Ch>>().await {
            for ch in chs {
                let t0 = Instant::now();
                let old = self.doc.read().as_ref().map(Card::body).unwrap_or_default();
                self.local_edit(edit::edit_from_utf16(&old, ch.pos, ch.del, &ch.ins), t0);
            }
        }
    }

    /// Scripted measurements (see README). Prints one `SELFTEST {json}` line and exits.
    async fn selftest(mut self) {
        let sleep = |ms| tokio::time::sleep(Duration::from_millis(ms));
        let api = self.api.read().clone();
        sleep(1000).await;
        let id = api.create("Selftest", SEED).await.expect("create");
        self.refresh_list().await;
        self.open(id.clone()).await;
        sleep(2000).await;
        let is_ta = *self.mode.read() == Mode::Textarea;
        let mut out = serde_json::Map::new();
        out.insert(
            "mode".into(),
            if is_ta { "textarea" } else { "codemirror" }.into(),
        );

        let mut ev = document::eval(
            "await window.l15mermaid(); dioxus.send(!!document.querySelector('#pv pre.mermaid svg'))",
        );
        out.insert(
            "mermaid_svg".into(),
            ev.recv::<bool>().await.unwrap_or(false).into(),
        );

        // Caret stability: caret at char 20, a peer inserts 7 chars at 0 -> expect 27.
        let set = if is_ta {
            "const t=document.getElementById('ta'); t.focus(); t.setSelectionRange(20,20); dioxus.send(1)"
        } else {
            "window.l15cm.setHead(20); dioxus.send(1)"
        };
        let _ = document::eval(set).recv::<i32>().await;
        let mut remote = api.open(&id, 999).await.expect("peer open");
        let since = remote.version();
        edit::apply(
            &mut remote,
            &Edit {
                pos: 0,
                del: 0,
                ins: "REMOTE ".into(),
            },
        )
        .unwrap();
        let t_remote = Instant::now();
        api.push(&id, &remote, &since).await.unwrap();
        // wait until the preview shows the change
        let mut tries = 0;
        while !self.body.read().starts_with("REMOTE ") && tries < 100 {
            sleep(10).await;
            tries += 1;
        }
        out.insert(
            "remote_to_state_ms".into(),
            (t_remote.elapsed().as_secs_f64() * 1e3).into(),
        );
        sleep(150).await; // let the caret fix-up land before reading it
        let get = if is_ta {
            "dioxus.send(document.getElementById('ta').selectionStart)"
        } else {
            "dioxus.send(window.l15cm.head())"
        };
        let caret: i64 = document::eval(get).recv().await.unwrap_or(-1);
        out.insert("caret_expected".into(), 27.into());
        out.insert("caret_after_remote_edit".into(), caret.into());

        // Typing: 100 programmatic keystrokes at end, time to preview updated.
        self.samples.write().clear();
        let mut ev = document::eval(TYPE_LOOP);
        let _ = ev.send(if is_ta { "ta" } else { "cm" });
        let mut js: Vec<f64> = ev.recv().await.unwrap_or_default();
        let mut rs = self.samples.read().clone();
        out.insert(
            "keystroke_to_preview_ms_p50".into(),
            pct(&mut js, 0.5).into(),
        );
        out.insert(
            "keystroke_to_preview_ms_p95".into(),
            pct(&mut js, 0.95).into(),
        );
        out.insert("rust_handler_ms_p50".into(), pct(&mut rs, 0.5).into());
        out.insert("rust_handler_ms_max".into(), pct(&mut rs, 1.0).into());
        sleep(500).await; // let the last async pushes land
        let server_body = api.open(&id, 1).await.map(|c| c.body()).unwrap_or_default();
        out.insert(
            "server_matches_local".into(),
            (Some(server_body) == self.doc.read().as_ref().map(Card::body)).into(),
        );
        let (own, total) = mem_tree_kb();
        out.insert("pss_kb_self".into(), own.into());
        out.insert("pss_kb_process_tree".into(), total.into());
        eprintln!("SELFTEST {}", serde_json::Value::Object(out));
        sleep(500).await;
        std::process::exit(0);
    }
}

/// (this process, this process + descendants) proportional set size in kB.
fn mem_tree_kb() -> (u64, u64) {
    let me = std::process::id();
    let mut procs: Vec<(u32, u32)> = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(st) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(rest) = st.rsplit_once(')').map(|x| x.1) else {
            continue;
        };
        if let Some(pp) = rest.split_whitespace().nth(1).and_then(|s| s.parse().ok()) {
            procs.push((pid, pp));
        }
    }
    let mut set = vec![me];
    loop {
        let more: Vec<u32> = procs
            .iter()
            .filter(|(p, pp)| set.contains(pp) && !set.contains(p))
            .map(|x| x.0)
            .collect();
        if more.is_empty() {
            break;
        }
        set.extend(more);
    }
    let pss = |pid: u32| -> u64 {
        std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Pss:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0)
    };
    (pss(me), set.iter().map(|p| pss(*p)).sum())
}

fn main() {
    // Scripts are served over a custom protocol: inlining the 3.5 MB mermaid bundle into
    // <head> left the WebView blank.
    let head = if std::env::var("L15_NOJS").is_ok() {
        format!("<style>{CSS}</style>")
    } else {
        format!(
            "<style>{CSS}</style><script src=\"l15://localhost/mermaid.js\"></script><script src=\"l15://localhost/cm.js\"></script><script src=\"l15://localhost/preview.js\"></script>"
        )
    };
    let cfg = Config::new()
        .with_window(WindowBuilder::new().with_title("level-15 — Dioxus spike"))
        .with_menu(None)
        .with_custom_head(head)
        .with_custom_protocol("l15", |_id, req| {
            let body: &str = match req.uri().path() {
                "/mermaid.js" => MERMAID,
                "/cm.js" => CM,
                _ => PREVIEW_JS,
            };
            dioxus::desktop::wry::http::Response::builder()
                .header("content-type", "text/javascript")
                .body(std::borrow::Cow::Borrowed(body.as_bytes()))
                .unwrap()
        });
    LaunchBuilder::desktop().with_cfg(cfg).launch(App);
}

#[component]
fn App() -> Element {
    let base = std::env::var("L15_API").unwrap_or_else(|_| "http://127.0.0.1:7415".into());
    let mode0 = if std::env::var("L15_MODE").as_deref() == Ok("cm") {
        Mode::CodeMirror
    } else {
        Mode::Textarea
    };
    let st = St {
        api: use_signal(|| Api::new(&base, "dioxus-spike")),
        doc: use_signal(|| None),
        body: use_signal(String::new),
        initial: use_signal(String::new),
        epoch: use_signal(|| 0),
        cur: use_signal(|| None),
        mode: use_signal(|| mode0),
        stats: use_signal(String::new),
        samples: use_signal(Vec::new),
        cards: use_signal(Vec::new),
    };
    let mut mode = st.mode;

    use_future(move || async move {
        st.refresh_list().await;
        if let Ok(id) = std::env::var("L15_OPEN") {
            st.open(id).await;
        }
        if std::env::var("L15_SELFTEST").is_ok() {
            st.selftest().await;
        }
    });
    // Change feed -> merge remote edits into the open card.
    use_future(move || async move {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let api = st.api.read().clone();
        spawn(async move {
            loop {
                let tx = tx.clone();
                let _ = api.watch(move |id| drop(tx.send(id))).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        while let Some(id) = rx.recv().await {
            if st.cur.read().as_deref() == Some(id.as_str()) {
                st.remote(id).await;
            } else {
                st.refresh_list().await;
            }
        }
    });

    let html = use_memo(move || md::render(&st.body.read()));
    use_effect(move || {
        let _ = html.read();
        document::eval("window.l15mermaid && window.l15mermaid()");
    });
    let len = st.body.read().chars().count();
    let epoch = *st.epoch.read();

    rsx! {
        div { class: "app",
            div { class: "bar",
                b { "level-15" }
                button {
                    class: if *mode.read() == Mode::Textarea { "on" },
                    onclick: move |_| {
                        mode.set(Mode::Textarea);
                        let mut i = st.initial;
                        i.set(st.body.read().clone());
                        let mut e = st.epoch;
                        *e.write() += 1;
                    },
                    "Textarea (Rust-driven)"
                }
                button {
                    class: if *mode.read() == Mode::CodeMirror { "on" },
                    onclick: move |_| {
                        mode.set(Mode::CodeMirror);
                        let mut e = st.epoch;
                        *e.write() += 1;
                    },
                    "CodeMirror island"
                }
                button {
                    onclick: move |_| {
                        spawn(async move {
                            let api = st.api.read().clone();
                            if let Ok(id) = api.create("New card", "").await {
                                st.refresh_list().await;
                                st.open(id).await;
                            }
                        });
                    },
                    "+ new"
                }
            }
            div { class: "list",
                for c in st.cards.read().iter().cloned() {
                    div {
                        key: "{c.id}",
                        class: if st.cur.read().as_deref() == Some(c.id.as_str()) { "sel" },
                        onclick: {
                            let id = c.id.clone();
                            move |_| {
                                let id = id.clone();
                                spawn(async move { st.open(id).await });
                            }
                        },
                        "{c.title}"
                    }
                }
            }
            div { class: "edit",
                if st.cur.read().is_some() {
                    match *mode.read() {
                        Mode::Textarea => rsx! {
                            textarea {
                                key: "ta{epoch}",
                                id: "ta",
                                spellcheck: false,
                                oninput: move |e| {
                                    let t0 = Instant::now();
                                    let old = st.doc.read().as_ref().map(Card::body).unwrap_or_default();
                                    if let Some(ed) = edit::diff(&old, &e.value()) {
                                        st.local_edit(ed, t0);
                                    }
                                },
                                "{st.initial}"
                            }
                        },
                        Mode::CodeMirror => rsx! {
                            div {
                                key: "cm{epoch}",
                                id: "cm",
                                onmounted: move |_| {
                                    spawn(async move { st.mount_cm().await });
                                },
                            }
                        },
                    }
                }
            }
            div { id: "pv", "data-len": "{len}", dangerous_inner_html: "{html}" }
            div { class: "status", "{st.stats} chars={len} mode={mode.read():?}" }
        }
    }
}
