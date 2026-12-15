//! The window: thin Dioxus components over `Session`. Behaviour lives in the library; this file
//! only forwards events into it and shows its state. One task (`actor`) owns the session, like
//! the TUI's event loop, so edits, remote changes and pushes never interleave.
use dioxus::desktop::{
    Config, WindowBuilder, WindowCloseBehaviour, tao::event::Event, tao::event::WindowEvent,
    use_wry_event_handler, window,
};
use dioxus::prelude::*;
use futures::{FutureExt, StreamExt, channel::mpsc::UnboundedReceiver, future::LocalBoxFuture};
use l15_client::{Client, Error};
use l15_desktop::field::{self, Update};
use l15_desktop::md;
use l15_desktop::session::{Session, field_fetch};
use l15_desktop::state::{App as State, Cmd, Fill, KeyInput, Msg, fill};
use std::sync::OnceLock;
use std::time::Instant;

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
    // The caret moved without typing (a click, an arrow key): the text around it, and so the
    // related cards, may have changed. Typing already reports its selection with the text.
    document.addEventListener('selectionchange', () => {
      const t = document.getElementById('ta');
      if (!t || document.activeElement !== t || st.composing) return;
      const at = t.selectionStart + ',' + t.selectionEnd;
      if (st.seq !== st.caretSeq) { st.caretSeq = st.seq; st.caretAt = at; return; }
      if (at === st.caretAt) return;
      st.caretAt = at;
      dioxus.send({ k: 'caret', epoch: +t.dataset.epoch, s: t.selectionStart, e: t.selectionEnd });
    });
    // A mouse press on the field must not take keyboard focus from the editor: the field has
    // keyboard focus only when Esc put it there.
    document.addEventListener('mousedown', (e) => {
      if (e.target && e.target.closest && e.target.closest('#field')) e.preventDefault();
    }, true);
    const sendKey = (e) => dioxus.send({ k: 'key', key: e.key, ctrl: e.ctrlKey, alt: e.altKey,
                                         shift: e.shiftKey, meta: e.metaKey });
    const toEditor = () => {
      const t = document.getElementById('ta');
      if (t) t.focus(); else if (document.activeElement) document.activeElement.blur();
    };
    // Shortcuts. On the document, not on a component: with nothing focused (after a click on
    // the list, or at start) key events go to <body>, which is outside every component. The
    // letters must match `state::App::on_key`, which decides what they do; they are listed
    // here because `preventDefault` has to happen before the event reaches Rust.
    document.addEventListener('keydown', (e) => {
      // An IME composition owns the keys (Esc cancels it): leave them alone.
      if (e.isComposing || e.keyCode === 229 || st.composing) return;
      const act = document.activeElement;
      const plain = !(e.ctrlKey || e.metaKey || e.altKey);
      if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && /^[nskp]$/i.test(e.key)) {
        e.preventDefault();
        sendKey(e);
        return;
      }
      const inField = !!act && act.id === 'field';
      if (e.key === 'Escape' && plain) {
        if (document.getElementById('overlay')) {
          e.preventDefault();
          sendKey(e);
          setTimeout(toEditor, 30);
        } else if (act && act.id === 'ta') {
          // Editor -> field. Not in the title field or the search box: Esc is theirs.
          const f = document.getElementById('field');
          if (f) { e.preventDefault(); f.focus(); }
        } else if (inField) {
          e.preventDefault();
          toEditor();
        }
        return;
      }
      if (inField && plain) {
        if (/^(Arrow(Left|Right|Up|Down)|Enter|[lL])$/.test(e.key)) {
          e.preventDefault();
          sendKey(e);
        } else if (e.key.length === 1) {
          toEditor(); // typing goes back to the editor; the key lands there
        }
        return;
      }
      if (e.key === '/' && plain && !e.shiftKey && !inField &&
          !(act && /^(INPUT|TEXTAREA)$/.test(act.tagName))) {
        e.preventDefault();
        sendKey(e);
      }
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
    #[serde(rename = "caret")]
    Caret { epoch: u64, s: usize, e: usize },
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
    #[allow(unused_mut)]
    let mut size = (1280.0, 800.0);
    // Selftest only: `L15_SELFTEST_SIZE=640x400` measures another window size (the paint cost on
    // native Wayland follows the window's area, see the README).
    #[cfg(feature = "selftest")]
    if let Some((w, h)) = std::env::var("L15_SELFTEST_SIZE")
        .ok()
        .and_then(|v| {
            v.split_once('x')
                .map(|(w, h)| (w.to_string(), h.to_string()))
        })
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
    {
        size = (w, h);
    }
    #[allow(unused_mut)]
    let mut window = WindowBuilder::new()
        .with_title("level-15")
        .with_inner_size(dioxus::desktop::LogicalSize::new(size.0, size.1));
    // Selftest only, an experiment: `L15_SELFTEST_APP_PAINTABLE=1` stops GTK 3 painting the
    // window's own background under the WebView every frame (wry issue 890 reports a full-window
    // software fill per frame on Wayland from that). The page's body is opaque.
    #[cfg(feature = "selftest")]
    if std::env::var("L15_SELFTEST_APP_PAINTABLE").as_deref() == Ok("1") {
        use dioxus::desktop::tao::platform::unix::WindowBuilderExtUnix;
        window = window.with_app_paintable(true);
    }
    let cfg = Config::new()
        .with_window(window)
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
        if matches!(cmd, Cmd::InsertLink(_)) {
            // The caret may have moved since the session last heard of it.
            sync_textarea(s).await;
        }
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
    s.field_sync(Instant::now());
    view.set(s.app.clone());
    let changes = client.changes();
    futures::pin_mut!(changes);
    // The request for the field of cards, awaited here beside everything else (never in front
    // of it): typing, pushes and remote edits go on while it is out.
    let mut fetch: Option<(u64, LocalBoxFuture<Result<Update, Error>>)> = None;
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
        let field_due = async {
            match s.field_deadline() {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        let answer = async {
            match fetch.as_mut() {
                Some((seq, f)) => (*seq, f.await),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            msg = rx.next() => {
                let Some(msg) = msg else { return };
                #[cfg(feature = "selftest")]
                if let Msg::Body { seq, .. } = &msg {
                    crate::trace::mark("actor_start", *seq);
                }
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
            _ = field_due => {
                let now = Instant::now();
                s.field_prune(now);
                if fetch.is_none()
                    && let Some(req) = s.field_take(now)
                {
                    fetch = Some((req.seq, field_fetch(client.clone(), req).boxed_local()));
                }
            }
            (seq, res) = answer => {
                fetch = None;
                s.field_answer(seq, res, Instant::now());
            }
        }
        s.field_sync(Instant::now());
        // Opening another card made the request still out for the old one stale: drop it.
        if fetch.as_ref().map(|f| f.0) != s.field_in_flight() {
            fetch = None;
        }
        view.set(s.app.clone());
        #[cfg(feature = "selftest")]
        crate::trace::mark("actor_done", 0);
    }
}

/// Install `INSTALL_JS` and pass what it reports on to the actor.
async fn forward_dom(ui: Coroutine<Msg>) {
    let mut ev = document::eval(&format!("{INSTALL_JS}\nawait dioxus.recv();"));
    while let Ok(dom) = ev.recv::<Dom>().await {
        #[cfg(feature = "selftest")]
        if let Dom::Input { seq, .. } = &dom {
            crate::trace::mark("rust_recv", *seq);
        }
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
            Dom::Caret { epoch, s, e } => Msg::Caret {
                epoch,
                start: s,
                end: e,
            },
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
        let v = view.read();
        if !v.preview_open {
            return String::new();
        }
        v.editor
            .as_ref()
            .map(|e| md::render(e.preview()))
            .unwrap_or_default()
    });
    let linked = use_memo(move || {
        view.read()
            .editor
            .as_ref()
            .map(|e| field::linked(e.preview()))
            .unwrap_or_default()
    });
    let st = view.read();
    let epoch = st.epoch;
    let open_id = st.editor.as_ref().map(|e| e.id.clone());
    let focus_title = st.focus_title;
    let fld = &st.field;
    let linked = linked.read();
    #[cfg(feature = "selftest")]
    crate::trace::mark("render", 0);
    let (body_len, title_len) = st.editor.as_ref().map_or((0, 0), |e| {
        (
            l15_core::visible_len(e.preview()),
            l15_core::visible_title_len(&e.title),
        )
    });

    rsx! {
        div { class: "app",
            // The field of cards fills the window; the editor floats above it.
            div {
                id: "field",
                class: if fld.quiet { "field quiet" } else { "field" },
                "data-test": "field",
                "data-frozen": "{fld.frozen()}",
                "data-queued": "{fld.has_queued()}",
                tabindex: "-1",
                onmouseenter: move |_| ui.send(Msg::Hover(true)),
                onmouseleave: move |_| ui.send(Msg::Hover(false)),
                onfocus: move |_| ui.send(Msg::FieldFocus(true)),
                onblur: move |_| ui.send(Msg::FieldFocus(false)),
                for c in fld.cards.iter() {
                    {
                        let id = c.id.clone();
                        let id_link = c.id.clone();
                        let is_linked = linked.contains(&c.id);
                        let focused = fld.focus.as_deref() == Some(c.id.as_str());
                        rsx! {
                            div {
                                key: "{c.id}",
                                class: if c.leaving { "card leaving" } else { "card" },
                                style: field::card_style(c, fld.quiet),
                                "data-test": "card",
                                "data-id": "{c.id}",
                                "data-depth": "{c.depth:.1}",
                                "data-slot": "{c.slot}",
                                "data-tier": if c.slot < field::FRONT { "front" } else { "back" },
                                "data-leaving": "{c.leaving}",
                                "data-linked": "{is_linked}",
                                "data-focused": "{focused}",
                                onclick: move |e| {
                                    let m = e.modifiers();
                                    if m.ctrl() || m.meta() {
                                        ui.send(Msg::InsertLink(id.clone()));
                                    } else {
                                        ui.send(Msg::Open(id.clone()));
                                    }
                                },
                                div { class: if focused { "paper focus" } else { "paper" },
                                    if is_linked {
                                        div { class: "tab", "linked" }
                                    }
                                    div { class: "ctitle", "{c.title}" }
                                    div { class: "cbody", "{field::shown_body(c)}" }
                                    button {
                                        class: "linkbtn",
                                        "data-test": "link",
                                        "data-id": "{c.id}",
                                        title: "insert a link to this card at the caret",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            ui.send(Msg::InsertLink(id_link.clone()));
                                        },
                                        "link"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "bar",
                button {
                    "data-test": "search-open",
                    title: "search (Ctrl-K or /)",
                    onclick: move |_| {
                        ui.send(Msg::Key(KeyInput {
                            key: "k".into(),
                            ctrl: true,
                            ..KeyInput::default()
                        }))
                    },
                    "search"
                }
                button {
                    "data-test": "new",
                    onclick: move |_| ui.send(Msg::New),
                    "+ new"
                }
            }
            div { class: "panel",
                if st.editor.is_some() {
                    {
                        let b = fill(body_len, l15_core::BODY_LIMIT);
                        let (cls, txt) = match b {
                            Fill::Quiet => ("count", format!("{body_len} / {}", l15_core::BODY_LIMIT)),
                            Fill::Amber => ("count amber", format!("{body_len} / {}", l15_core::BODY_LIMIT)),
                            Fill::Over(n) => ("count over", format!("{body_len} / {} +{n}", l15_core::BODY_LIMIT)),
                        };
                        rsx! { div { class: "{cls}", "data-test": "count", "data-level": "{cls}", "{txt}" } }
                    }
                    if title_len + 20 >= l15_core::TITLE_LIMIT {
                        {
                            let t = fill(title_len, l15_core::TITLE_LIMIT);
                            let (cls, txt) = match t {
                                Fill::Over(n) => ("tcount over", format!("{title_len} / {} +{n}", l15_core::TITLE_LIMIT)),
                                Fill::Amber => ("tcount amber", format!("{title_len} / {}", l15_core::TITLE_LIMIT)),
                                Fill::Quiet => ("tcount", format!("{title_len} / {}", l15_core::TITLE_LIMIT)),
                            };
                            rsx! { div { class: "{cls}", "data-test": "title-count", "{txt}" } }
                        }
                    }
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
                    div { class: if st.preview_open { "right open" } else { "right" },
                        if st.preview_open { div { id: "pv", "data-test": "preview", dangerous_inner_html: "{html}" } }
                        div { class: if st.backlinks.is_empty() { "backlinks none" } else { "backlinks" }, "data-test": "backlinks",
                            h4 { if st.backlinks.is_empty() { "No backlinks" } else { "Backlinks" } }
                            for (id, title) in st.backlinks.iter() {
                                div {
                                    key: "{id}",
                                    class: "bl",
                                    "data-test": "backlink",
                                    "data-id": "{id}",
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
                    div { class: "empty", "Pick a card (Ctrl-K), or press Ctrl-N for a new one." }
                }
            }
            if st.search_open {
                div {
                    id: "overlay",
                    class: "overlay",
                    "data-test": "overlay",
                    onmousedown: move |_| {
                        ui.send(Msg::Key(KeyInput {
                            key: "Escape".into(),
                            ..KeyInput::default()
                        }))
                    },
                    div {
                        class: "sheet",
                        onmousedown: move |e| e.stop_propagation(),
                        input {
                            "data-test": "search",
                            placeholder: "search",
                            onmounted: move |e| {
                                spawn(async move {
                                    let _ = e.set_focus(true).await;
                                });
                            },
                            oninput: move |e| ui.send(Msg::Query(e.value())),
                            onkeydown: {
                                let first = st.list.hits.first().map(|h| h.id.clone());
                                move |e| {
                                    if e.key() == Key::Enter
                                        && let Some(id) = first.clone()
                                    {
                                        ui.send(Msg::Open(id));
                                    }
                                }
                            },
                        }
                        div { class: "list",
                            for hit in st.list.hits.iter() {
                                div {
                                    key: "{hit.id}",
                                    "data-test": "hit",
                                    "data-id": "{hit.id}",
                                    tabindex: "0",
                                    class: if open_id.as_deref() == Some(hit.id.as_str()) { "sel" },
                                    onclick: {
                                        let id = hit.id.clone();
                                        move |_| ui.send(Msg::Open(id.clone()))
                                    },
                                    onkeydown: {
                                        let id = hit.id.clone();
                                        move |e| {
                                            if e.key() == Key::Enter {
                                                ui.send(Msg::Open(id.clone()));
                                            }
                                        }
                                    },
                                    "{hit.title}"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "status", "data-test": "status", "{st.status}" }
        }
    }
}
