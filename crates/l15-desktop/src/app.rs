//! The window: thin Dioxus components over `Session`. Behaviour lives in the library; this file
//! only forwards events into it and shows its state. One task (`actor`) owns the session, like
//! the TUI's event loop, so edits, remote changes and pushes never interleave.
use dioxus::desktop::{
    Config, WindowBuilder, WindowCloseBehaviour, tao::event::Event, tao::event::WindowEvent,
    use_wry_event_handler, window,
};
use dioxus::prelude::*;
use futures::{StreamExt, channel::mpsc::UnboundedReceiver};
use l15_client::Client;
use l15_desktop::md;
use l15_desktop::session::Session;
use l15_desktop::state::{App as State, Cmd, KeyInput, Msg};
use std::sync::OnceLock;

const CSS: &str = include_str!("../assets/app.css");
static API: OnceLock<String> = OnceLock::new();

/// What the page may load. Nothing remote: the preview shows card text, and an image or frame
/// a card names must never be fetched (that would be a tracking beacon, or a GET to a loopback
/// service). Dioxus needs its inline interpreter and `eval`; its custom protocol is `dioxus:`.
const CSP: &str = "default-src 'self' dioxus:; \
    script-src 'self' dioxus: 'unsafe-inline' 'unsafe-eval'; \
    style-src 'self' dioxus: 'unsafe-inline'; \
    img-src 'self' dioxus: data:; \
    connect-src 'self' dioxus: ws://127.0.0.1:* ws://localhost:*; \
    object-src 'none'; base-uri 'none'; form-action 'none'";

/// Installed once. Reports every textarea input (and the end of an IME composition) to Rust
/// with a sequence number, so that events still queued when the session reads the textarea
/// can be told from newer ones, and whether a composition is open. Also turns clicks on
/// preview links into messages: the WebView itself never navigates.
const INSTALL_JS: &str = r#"
  if (!window.__l15) {
    const st = (window.__l15 = { seq: 0, composing: false });
    const ta = (e) => (e.target && e.target.id === 'ta' ? e.target : null);
    const send = (t, composing) =>
      dioxus.send({ k: 'in', epoch: +t.dataset.epoch, seq: ++st.seq, value: t.value,
                    composing, s: t.selectionStart, e: t.selectionEnd });
    document.addEventListener('compositionstart', (e) => { if (ta(e)) st.composing = true; }, true);
    document.addEventListener('compositionend', (e) => {
      const t = ta(e);
      if (t) { st.composing = false; send(t, false); }
    }, true);
    document.addEventListener('input', (e) => {
      const t = ta(e);
      if (t) send(t, st.composing || !!e.isComposing);
    }, true);
    const link = (e) => {
      const a = e.target && e.target.closest ? e.target.closest('#pv a') : null;
      if (!a) return;
      e.preventDefault();
      e.stopPropagation();
      dioxus.send({ k: 'link', href: a.getAttribute('href') || '' });
    };
    document.addEventListener('click', link, true);
    document.addEventListener('auxclick', link, true);
    // Shortcuts. On the document, not on a component: with nothing focused (after a click on
    // the list, or at start) key events go to <body>, which is outside every component. The
    // letters must match `state::App::key`, which decides what they do; they are listed here
    // because `preventDefault` has to happen before the event reaches Rust.
    document.addEventListener('keydown', (e) => {
      if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || !/^[ns]$/i.test(e.key)) return;
      e.preventDefault();
      dioxus.send({ k: 'key', key: e.key, ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey,
                    meta: e.metaKey });
    }, true);
  }
"#;

/// One thing the page reports through `INSTALL_JS`.
#[derive(serde::Deserialize)]
#[serde(tag = "k")]
enum Dom {
    #[serde(rename = "in")]
    Input {
        epoch: u64,
        seq: u64,
        value: String,
        composing: bool,
        s: usize,
        e: usize,
    },
    #[serde(rename = "link")]
    Link { href: String },
    #[serde(rename = "key")]
    Key {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    },
}

/// Reads the textarea: [epoch, input events so far, value, selection start and end (UTF-16),
/// composing].
const READ_JS: &str = r#"
  const t = document.getElementById('ta');
  const st = window.__l15 || { seq: 0, composing: false };
  dioxus.send(t ? [+t.dataset.epoch, st.seq, t.value, t.selectionStart, t.selectionEnd, st.composing]
                : [-1, st.seq, '', 0, 0, false]);
"#;

/// Writes a merged body into the textarea, but only if the user has not typed since. Only the
/// changed span is replaced (`setRangeText`), so the rest of the text keeps its place and
/// selection and the field's undo history is not thrown away more than it has to be, and the
/// selection is put back. Replies [status, current value, selection start, selection end,
/// input events so far]: status 0 done (or the field is gone), 1 the user typed (the reply
/// holds what the field has now), 2 an IME composition is open (try again after it).
const WRITE_JS: &str = r#"
  const [epoch, expect, text, from, to, repl, caret, selEnd] = await dioxus.recv();
  const t = document.getElementById('ta');
  const st = window.__l15 || { seq: 0, composing: false };
  const reply = (status) =>
    dioxus.send([status, t ? t.value : '', t ? t.selectionStart : 0, t ? t.selectionEnd : 0, st.seq]);
  if (!t || +t.dataset.epoch !== epoch) {
    reply(0);
  } else if (st.composing) {
    reply(2);
  } else if (t.value !== expect) {
    reply(1);
  } else {
    t.setRangeText(repl, from, to, 'preserve');
    if (t.value !== text) t.value = text;
    t.setSelectionRange(caret, selEnd);
    reply(0);
  }
"#;

pub fn launch(api: String) {
    let _ = API.set(api);
    let cfg = Config::new()
        .with_window(WindowBuilder::new().with_title("level-15"))
        .with_menu(None)
        // The close button asks `Session` first; it closes the window itself when that is safe.
        .with_close_behaviour(WindowCloseBehaviour::WindowHides)
        // Dioxus sends http(s) and mailto links to the system browser and lets the app's own
        // pages load once; anything else (file:, ftp:, ...) must not navigate the WebView either.
        .with_navigation_handler(|_| false)
        .with_custom_head(format!(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"{CSP}\"><style>{CSS}</style>"
        ));
    LaunchBuilder::desktop().with_cfg(cfg).launch(Root);
}

/// Perform one UI event. False when the app is quitting.
async fn handle(s: &mut Session, msg: Msg) -> bool {
    for cmd in s.app.update(msg) {
        if let Cmd::OpenLink(url) = &cmd {
            // Only absolute http(s)/mailto URLs get here (`state::update` checks).
            if let Err(e) = webbrowser::open(url) {
                s.app.status = format!("could not open link: {e}");
            }
            continue;
        }
        let closing = cmd == Cmd::Quit;
        if !s.run(cmd).await {
            let w = window();
            w.set_close_behavior(WindowCloseBehaviour::WindowCloses);
            w.close();
            return false;
        }
        if closing {
            // Refused (unpushed edits): the close button hid the window, bring it back.
            window().set_visible(true);
        }
    }
    true
}

/// Handle everything the UI sent while the actor was busy. False when the app is quitting.
async fn drain(s: &mut Session, rx: &mut UnboundedReceiver<Msg>) -> bool {
    while let Ok(msg) = rx.try_recv() {
        if !handle(s, msg).await {
            return false;
        }
    }
    true
}

/// Run `code` in the WebView and return what it `dioxus.send`s. Dioxus drops an eval's channel
/// as soon as its script finishes, even with a message still queued, so the script is kept
/// alive until we have read the reply (it ends with an `await dioxus.recv()` that `ack`s).
pub(crate) async fn call<T: serde::de::DeserializeOwned>(code: &str) -> Option<T> {
    let mut ev = document::eval(&format!("{code}\nawait dioxus.recv();"));
    let out = ev.recv::<T>().await.ok();
    let _ = ev.send(true);
    out
}

/// `call`, for a script that starts with `const args = await dioxus.recv();`.
async fn call_with<T: serde::de::DeserializeOwned>(
    code: &str,
    args: impl serde::Serialize,
) -> Option<T> {
    let mut ev = document::eval(&format!("{code}\nawait dioxus.recv();"));
    ev.send(args).ok()?;
    let out = ev.recv::<T>().await.ok();
    let _ = ev.send(true);
    out
}

/// Feed the textarea's current text and selection into the session, so a merge starts from
/// exactly what the user sees. Not during an IME composition: that text is not committed yet.
async fn sync_textarea(s: &mut Session) {
    if s.app.editor.is_none() {
        return;
    }
    let Some((epoch, seq, value, start, end, composing)) =
        call::<(i64, u64, String, usize, usize, bool)>(READ_JS).await
    else {
        return;
    };
    if epoch != s.app.epoch as i64 || composing {
        return;
    }
    s.absorb(seq, value, (start, end), false).await;
}

/// Show a pending merged body in the textarea. If the user typed in the meantime, take those
/// keystrokes into the session first (it moves them over the merge) and write again. While an
/// IME composition is open nothing is written: the merge stays pending until it ends.
async fn settle(s: &mut Session) {
    for _ in 0..5 {
        let Some(ow) = s.app.editor.as_ref().and_then(|e| e.pending.clone()) else {
            return;
        };
        let (from, to, repl) = ow.range_utf16();
        let args = (
            s.app.epoch,
            &ow.expect,
            &ow.text,
            from,
            to,
            repl,
            ow.caret_utf16(),
            ow.sel_end_utf16(),
        );
        let Some((status, value, start, end, seq)) =
            call_with::<(u8, String, usize, usize, u64)>(WRITE_JS, args).await
        else {
            continue;
        };
        match status {
            0 => {
                if let Some(ed) = s.app.editor.as_mut() {
                    ed.confirm();
                }
                return;
            }
            2 => return,
            _ => s.absorb(seq, value, (start, end), false).await,
        }
    }
}

async fn actor(mut rx: UnboundedReceiver<Msg>, mut view: Signal<State>, api: String) {
    let client = Client::new(&api);
    let mut s = Session::new(client.clone());
    s.refresh_list().await;
    view.set(s.app.clone());
    let changes = client.changes();
    futures::pin_mut!(changes);
    loop {
        let due = async {
            match s.push_deadline() {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        let resync_due = async {
            match s.resync_deadline() {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            msg = rx.next() => {
                let Some(msg) = msg else { return };
                if !handle(&mut s, msg).await {
                    return;
                }
                settle(&mut s).await;
            }
            Some(change) = changes.next() => {
                if !drain(&mut s, &mut rx).await {
                    return;
                }
                sync_textarea(&mut s).await;
                s.on_change(&change).await;
                settle(&mut s).await;
            }
            _ = due => { s.flush().await; }
            _ = resync_due => {
                if !drain(&mut s, &mut rx).await {
                    return;
                }
                sync_textarea(&mut s).await;
                s.retry_resync().await;
                settle(&mut s).await;
            }
        }
        view.set(s.app.clone());
    }
}

/// Install `INSTALL_JS` and pass what it reports on to the actor.
async fn forward_dom(ui: Coroutine<Msg>) {
    let mut ev = document::eval(&format!("{INSTALL_JS}\nawait dioxus.recv();"));
    while let Ok(dom) = ev.recv::<Dom>().await {
        ui.send(match dom {
            Dom::Input {
                epoch,
                seq,
                value,
                composing,
                s,
                e,
            } => Msg::Body {
                epoch,
                seq,
                value,
                composing,
                sel: Some((s, e)),
            },
            Dom::Link { href } => Msg::Link(href),
            Dom::Key {
                key,
                ctrl,
                alt,
                shift,
                meta,
            } => Msg::Key(KeyInput {
                key,
                ctrl,
                alt,
                shift,
                meta,
            }),
        });
    }
}

#[component]
fn Root() -> Element {
    let view = use_signal(State::default);
    let ui = use_coroutine(move |rx| {
        let api = API.get().cloned().unwrap_or_default();
        actor(rx, view, api)
    });
    #[cfg(feature = "selftest")]
    use_future(|| async {
        if std::env::var_os("L15_SELFTEST").is_some() {
            crate::selftest::run(API.get().cloned().unwrap_or_default()).await;
        }
    });
    use_future(move || forward_dom(ui));
    #[cfg(feature = "uitest")]
    use_future(move || crate::uitest::run(view));
    use_wry_event_handler(move |event, _| {
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            ui.send(Msg::Close);
        }
    });

    let html = use_memo(move || {
        view.read()
            .editor
            .as_ref()
            .map(|e| md::render(e.preview()))
            .unwrap_or_default()
    });
    let st = view.read();
    let epoch = st.epoch;
    let open_id = st.editor.as_ref().map(|e| e.id.clone());
    let focus_title = st.focus_title;

    rsx! {
        div {
            class: "app",
            div { class: "side",
                div { class: "top",
                    input {
                        "data-test": "search",
                        placeholder: "search",
                        oninput: move |e| ui.send(Msg::Query(e.value())),
                    }
                    button {
                        "data-test": "new",
                        onclick: move |_| ui.send(Msg::New),
                        "+ new"
                    }
                }
                div { class: "list",
                    for hit in st.list.hits.iter() {
                        div {
                            key: "{hit.id}",
                            "data-test": "hit",
                            "data-id": "{hit.id}",
                            class: if open_id.as_deref() == Some(hit.id.as_str()) { "sel" },
                            onclick: {
                                let id = hit.id.clone();
                                move |_| ui.send(Msg::Open(id.clone()))
                            },
                            "{hit.title}"
                        }
                    }
                }
            }
            if st.editor.is_some() {
                // One-element loops: a keyed list is what makes Dioxus re-create the fields
                // (a lone element with a new key is only updated).
                for e in std::iter::once(epoch) {
                    div { key: "{e}", class: "edit",
                        for g in std::iter::once(st.title_gen) {
                            input {
                                key: "{g}",
                                class: "title",
                                "data-test": "title",
                                initial_value: "{st.title_seed}",
                                onmounted: move |e| {
                                    if focus_title {
                                        spawn(async move {
                                            let _ = e.set_focus(true).await;
                                        });
                                    }
                                },
                                onfocus: move |_| ui.send(Msg::Titling(true)),
                                onblur: move |_| ui.send(Msg::Titling(false)),
                                oninput: move |e| ui.send(Msg::Title { epoch, value: e.value() }),
                            }
                        }
                        textarea {
                            id: "ta",
                            "data-test": "body",
                            "data-epoch": "{epoch}",
                            spellcheck: false,
                            initial_value: "{st.body_seed}",
                        }
                    }
                }
                div { class: "right",
                    div { id: "pv", dangerous_inner_html: "{html}" }
                    div { class: "backlinks",
                        h4 { "Backlinks" }
                        for (id, title) in st.backlinks.iter() {
                            div {
                                key: "{id}",
                                class: "bl",
                                onclick: {
                                    let id = id.clone();
                                    move |_| ui.send(Msg::Open(id.clone()))
                                },
                                "{title}"
                            }
                        }
                    }
                }
            } else {
                div { class: "empty", "Pick a card, or press Ctrl-N for a new one." }
            }
            div { class: "status", "data-test": "status", "{st.status}" }
        }
    }
}
