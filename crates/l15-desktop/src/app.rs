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

/// Reads the textarea: [epoch, value, selection start (UTF-16)].
const READ_JS: &str = r#"
  const t = document.getElementById('ta');
  dioxus.send(t ? [+t.dataset.epoch, t.value, t.selectionStart] : [-1, '', 0]);
"#;

/// Writes a merged body into the textarea, but only if the user has not typed since: replies
/// [true, '', 0] when done (or when the field is gone), else [false, current value, caret].
const WRITE_JS: &str = r#"
  const [epoch, expect, text, caret] = await dioxus.recv();
  const t = document.getElementById('ta');
  if (!t || +t.dataset.epoch !== epoch) {
    dioxus.send([true, '', 0]);
  } else if (t.value !== expect) {
    dioxus.send([false, t.value, t.selectionStart]);
  } else {
    t.value = text;
    t.setSelectionRange(caret, caret);
    dioxus.send([true, '', 0]);
  }
"#;

pub fn launch(api: String) {
    let _ = API.set(api);
    let cfg = Config::new()
        .with_window(WindowBuilder::new().with_title("level-15"))
        .with_menu(None)
        // The close button asks `Session` first; it closes the window itself when that is safe.
        .with_close_behaviour(WindowCloseBehaviour::WindowHides)
        .with_custom_head(format!("<style>{CSS}</style>"));
    LaunchBuilder::desktop().with_cfg(cfg).launch(Root);
}

/// Perform one UI event. False when the app is quitting.
async fn handle(s: &mut Session, msg: Msg) -> bool {
    for cmd in s.app.update(msg) {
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

/// Read the textarea.
async fn read_textarea() -> Option<(i64, String, usize)> {
    call(READ_JS).await
}

/// Feed the textarea's current text and caret into the session, so a merge starts from exactly
/// what the user sees.
async fn sync_textarea(s: &mut Session) {
    if s.app.editor.is_none() {
        return;
    }
    let Some((epoch, value, caret)) = read_textarea().await else {
        return;
    };
    if epoch != s.app.epoch as i64 {
        return;
    }
    absorb(s, value, caret).await;
}

/// The textarea holds `value` with its caret at `caret` (UTF-16).
async fn absorb(s: &mut Session, value: String, caret: usize) {
    let epoch = s.app.epoch;
    for cmd in s.app.update(Msg::Body { epoch, value }) {
        s.run(cmd).await;
    }
    if let Some(ed) = s.app.editor.as_mut() {
        ed.set_caret_utf16(caret);
    }
}

/// Show a pending merged body in the textarea. If the user typed in the meantime, take those
/// keystrokes into the session first (it moves them over the merge) and write again.
async fn settle(s: &mut Session) {
    for _ in 0..5 {
        let Some(ow) = s.app.editor.as_ref().and_then(|e| e.pending.clone()) else {
            return;
        };
        let caret = ow.caret_utf16();
        let args = (s.app.epoch, ow.expect, ow.text, caret);
        let Some((done, value, caret)) = call_with::<(bool, String, usize)>(WRITE_JS, args).await
        else {
            continue;
        };
        if done {
            if let Some(ed) = s.app.editor.as_mut() {
                ed.confirm();
            }
            return;
        }
        absorb(s, value, caret).await;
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
        }
        view.set(s.app.clone());
    }
}

fn key_input(e: &KeyboardEvent) -> KeyInput {
    let m = e.modifiers();
    KeyInput {
        key: match e.key() {
            Key::Character(c) => c,
            other => other.to_string(),
        },
        ctrl: m.contains(Modifiers::CONTROL),
        alt: m.contains(Modifiers::ALT),
        shift: m.contains(Modifiers::SHIFT),
        meta: m.contains(Modifiers::META),
    }
}

#[component]
fn Root() -> Element {
    let view = use_signal(State::default);
    let ui = use_coroutine(move |rx| {
        let api = API.get().cloned().unwrap_or_default();
        actor(rx, view, api)
    });
    use_future(|| async {
        if std::env::var_os("L15_SELFTEST").is_some() {
            crate::selftest::run(API.get().cloned().unwrap_or_default()).await;
        }
    });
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
            onkeydown: move |e| {
                let k = key_input(&e);
                if !view.read().key(&k).is_empty() {
                    e.prevent_default();
                    ui.send(Msg::Key(k));
                }
            },
            div { class: "side",
                div { class: "top",
                    input {
                        placeholder: "search",
                        oninput: move |e| ui.send(Msg::Query(e.value())),
                    }
                    button { onclick: move |_| ui.send(Msg::New), "+ new" }
                }
                div { class: "list",
                    for hit in st.list.hits.iter() {
                        div {
                            key: "{hit.id}",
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
                            "data-epoch": "{epoch}",
                            spellcheck: false,
                            initial_value: "{st.body_seed}",
                            oninput: move |e| ui.send(Msg::Body { epoch, value: e.value() }),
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
            div { class: "status", "{st.status}" }
        }
    }
}
