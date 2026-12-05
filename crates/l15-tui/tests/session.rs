use futures::stream::BoxStream;
use l15_client::{Change, Client};
use l15_store::{Blob, Store, mem::Mem};
use l15_tui::session::{DEBOUNCE, Session};
use l15_tui::state::{Cmd, Focus, Op};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Store double whose `append` fails for one chosen card id.
struct Flaky {
    inner: Arc<dyn Store>,
    fail: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Store for Flaky {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    async fn reset(&self) -> anyhow::Result<()> {
        self.inner.reset().await
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> anyhow::Result<String> {
        if self.fail.lock().unwrap().as_deref() == Some(card) {
            anyhow::bail!("injected append failure");
        }
        self.inner.append(card, author, bytes).await
    }
    async fn load(&self, card: &str) -> anyhow::Result<Vec<Blob>> {
        self.inner.load(card).await
    }
    async fn compact(
        &self,
        card: &str,
        author: &str,
        snapshot: &[u8],
        covered: &[String],
    ) -> anyhow::Result<()> {
        self.inner.compact(card, author, snapshot, covered).await
    }
    async fn put_index(
        &self,
        card: &str,
        title: &str,
        body: &str,
        links: &[String],
    ) -> anyhow::Result<()> {
        self.inner.put_index(card, title, body, links).await
    }
    async fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<String>> {
        self.inner.search(query, limit).await
    }
    async fn backlinks(&self, card: &str) -> anyhow::Result<Vec<String>> {
        self.inner.backlinks(card).await
    }
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> anyhow::Result<Vec<String>> {
        self.inner.list_cards(after, limit).await
    }
    async fn subscribe(&self) -> anyhow::Result<BoxStream<'static, anyhow::Result<String>>> {
        self.inner.subscribe().await
    }
}

async fn serve_flaky() -> (String, Arc<Mutex<Option<String>>>) {
    let fail = Arc::new(Mutex::new(None));
    let store: Arc<dyn Store> = Arc::new(Flaky {
        inner: Arc::new(Mem::new()),
        fail: fail.clone(),
    });
    let app = l15_api::app(store).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, fail)
}

async fn serve() -> String {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

#[tokio::test]
async fn open_edit_debounced_push_and_remote_edit_keeps_cursor() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello world").await.unwrap();
    let b = api
        .create("Beta", &format!("links to [[{a}]]"))
        .await
        .unwrap();

    let mut s = Session::new(Client::new(&url));
    s.app.list.query = "Alpha".into();
    s.run(Cmd::Search("Alpha".into())).await;
    assert_eq!(s.app.list.selected_id(), Some(a.as_str()));

    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(s.app.focus, Focus::Editor);
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);

    // Typing: local immediately, pushed only when the debounce deadline passes.
    s.app.editor.as_mut().unwrap().cursor = 11;
    for c in "!".chars() {
        let cmds = s.app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char(c),
        ));
        for cmd in cmds {
            s.run(cmd).await;
        }
    }
    let deadline = s.push_deadline().expect("push scheduled");
    assert!(deadline > std::time::Instant::now());
    assert!(deadline <= std::time::Instant::now() + DEBOUNCE);
    assert_eq!(api.get(&a).await.unwrap().body, "hello world");
    s.flush().await;
    assert!(s.push_deadline().is_none());
    assert_eq!(api.get(&a).await.unwrap().body, "hello world!");

    // A remote edit before the cursor shifts the cursor with the text.
    let mut remote = l15_core::Card::from_updates(99, &[api.snapshot(&a).await.unwrap()]).unwrap();
    let v = remote.version();
    remote.insert(0, ">>> ").unwrap();
    api.post_update(&a, &remote.export_since(&v).unwrap())
        .await
        .unwrap();
    s.on_change(&Change::CardChanged(a.clone())).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!(ed.body(), ">>> hello world!");
    assert_eq!(ed.cursor, 16);

    // Unpushed local edits survive an incoming remote edit.
    s.run(Cmd::Edit(Op::Delete { pos: 15, len: 1 })).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().body(), ">>> hello world");
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, ">>> hello world");
}

#[tokio::test]
async fn new_card_opens_in_editor_and_appears_in_list() {
    let url = serve().await;
    let mut s = Session::new(Client::new(&url));
    assert!(s.run(Cmd::New).await);
    assert_eq!(s.app.focus, Focus::Title);
    assert_eq!(s.app.list.hits.len(), 1);
    assert!(!s.run(Cmd::Quit).await);
}

#[tokio::test]
async fn resync_and_reconnect_repull_open_card_and_list() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    for gap in [Change::Resync, Change::Reconnected] {
        let mut s = Session::new(Client::new(&url));
        s.run(Cmd::Open(a.clone())).await;
        // Remote edit whose change event the session never sees.
        let mut remote =
            l15_core::Card::from_updates(99, &[api.snapshot(&a).await.unwrap()]).unwrap();
        let v = remote.version();
        let at = remote.body().chars().count();
        remote.insert(at, "!").unwrap();
        api.post_update(&a, &remote.export_since(&v).unwrap())
            .await
            .unwrap();
        let fresh = api.create("Fresh", "").await.unwrap();
        let before = s.app.editor.as_ref().unwrap().body();
        let server = api.get(&a).await.unwrap().body;
        assert_ne!(before, server, "session is stale before the gap signal");
        s.on_change(&gap).await;
        let body = s.app.editor.as_ref().unwrap().body();
        assert_eq!(body, server, "{gap:?}");
        assert!(s.app.list.hits.iter().any(|h| h.id == fresh), "{gap:?}");
    }
}
/// Apply `edit` to a fresh replica of card `id` and post it, as another writer would.
async fn remote_edit(api: &Client, id: &str, edit: impl FnOnce(&mut l15_core::Card)) {
    let mut remote = l15_core::Card::from_updates(99, &[api.snapshot(id).await.unwrap()]).unwrap();
    let v = remote.version();
    edit(&mut remote);
    api.post_update(id, &remote.export_since(&v).unwrap())
        .await
        .unwrap();
}

/// Open a card with `body`, put the cursor at `cursor`, apply a remote edit, and return the
/// merged body and the cursor afterwards.
async fn cursor_after_remote(
    body: &str,
    cursor: usize,
    edit: impl FnOnce(&mut l15_core::Card),
) -> (String, usize) {
    let url = serve().await;
    let api = Client::new(&url);
    let id = api.create("C", body).await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(id.clone())).await;
    s.app.editor.as_mut().unwrap().cursor = cursor;
    remote_edit(&api, &id, edit).await;
    s.on_change(&Change::CardChanged(id)).await;
    let ed = s.app.editor.as_ref().unwrap();
    (ed.body(), ed.cursor)
}

#[tokio::test]
async fn cursor_follows_its_char_through_remote_insert_among_repeats() {
    // "aa|" + remote "a" at 0: a prefix/suffix diff can't tell where the "a" went.
    let got = cursor_after_remote("aa", 2, |c| c.insert(0, "a").unwrap()).await;
    assert_eq!(got, ("aaa".to_string(), 3));
    // Same with the cursor in the middle: "a|a" -> "aa|a".
    let got = cursor_after_remote("aa", 1, |c| c.insert(0, "a").unwrap()).await;
    assert_eq!(got, ("aaa".to_string(), 2));
    // An insert exactly at the cursor stays after it: "ab|c" + "X" at 2 -> "ab|Xc".
    let got = cursor_after_remote("abc", 2, |c| c.insert(2, "X").unwrap()).await;
    assert_eq!(got, ("abXc".to_string(), 2));
    // At the end, a remote append lands after the cursor: "ab|" -> "ab|X".
    let got = cursor_after_remote("ab", 2, |c| c.insert(2, "X").unwrap()).await;
    assert_eq!(got, ("abX".to_string(), 2));
}

#[tokio::test]
async fn cursor_inside_remote_delete_collapses_to_the_deletion_point() {
    // "ab|cd|ef" style: delete "bcde" around a cursor at 3 -> "a|f".
    let got = cursor_after_remote("abcdef", 3, |c| c.delete(1, 4).unwrap()).await;
    assert_eq!(got, ("af".to_string(), 1));
    // Repeated chars: "xx|xx", remote deletes the first two -> "|xx".
    let got = cursor_after_remote("xxxx", 2, |c| c.delete(0, 2).unwrap()).await;
    assert_eq!(got, ("xx".to_string(), 0));
    // Delete of everything leaves the cursor at 0.
    let got = cursor_after_remote("abc", 2, |c| c.delete(0, 3).unwrap()).await;
    assert_eq!(got, (String::new(), 0));
}

#[tokio::test]
async fn cursor_counts_chars_across_multibyte_remote_edits() {
    // "é|é" + "日本" at 0 -> "日本é|é" (cursor in chars, not bytes).
    let got = cursor_after_remote("éé", 1, |c| c.insert(0, "日本").unwrap()).await;
    assert_eq!(got, ("日本éé".to_string(), 3));
    // "🙂🙂|🙂" minus the first emoji -> "🙂|🙂".
    let got = cursor_after_remote("🙂🙂🙂", 2, |c| c.delete(0, 1).unwrap()).await;
    assert_eq!(got, ("🙂🙂".to_string(), 1));
}

fn key(c: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::from(c)
}

async fn press(s: &mut Session, k: crossterm::event::KeyEvent) {
    for cmd in s.app.handle_key(k) {
        s.run(cmd).await;
    }
}

async fn type_text(s: &mut Session, text: &str) {
    for c in text.chars() {
        press(s, key(crossterm::event::KeyCode::Char(c))).await;
    }
}

#[tokio::test]
async fn new_card_gets_typed_title_and_existing_title_is_edited() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let url = serve().await;
    let api = Client::new(&url);
    let mut s = Session::new(Client::new(&url));

    // Ctrl-N lands in title editing; typing sets a non-default title.
    s.run(Cmd::New).await;
    assert_eq!(s.app.focus, Focus::Title);
    type_text(&mut s, "Shopping").await;
    assert!(s.push_deadline().is_some());
    s.flush().await;
    let id = s.app.list.selected_id().unwrap().to_string();
    assert_eq!(api.get(&id).await.unwrap().title, "Shopping");

    // Enter -> body; body typing still works.
    press(&mut s, key(KeyCode::Enter)).await;
    type_text(&mut s, "milk").await;
    s.flush().await;
    let got = api.get(&id).await.unwrap();
    assert_eq!(
        (got.title.as_str(), got.body.as_str()),
        ("Shopping", "milk")
    );

    // Edit the existing title with Ctrl-T: backspace 3, append.
    press(
        &mut s,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(s.app.focus, Focus::Title);
    for _ in 0..3 {
        press(&mut s, key(KeyCode::Backspace)).await;
    }
    type_text(&mut s, "list").await;
    s.flush().await;
    let got = api.get(&id).await.unwrap();
    assert_eq!(
        (got.title.as_str(), got.body.as_str()),
        ("Shopplist", "milk")
    );
    assert_eq!(s.app.editor.as_ref().unwrap().cursor, 4);

    // A title changed elsewhere shows up in the editor.
    let mut remote = l15_core::Card::from_updates(99, &[api.snapshot(&id).await.unwrap()]).unwrap();
    let v = remote.version();
    remote.set_title("Remote").unwrap();
    api.post_update(&id, &remote.export_since(&v).unwrap())
        .await
        .unwrap();
    press(&mut s, key(KeyCode::Enter)).await;
    s.on_change(&Change::CardChanged(id.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Remote");
}

fn ins(pos: usize, text: &str) -> Cmd {
    Cmd::Edit(Op::Insert {
        pos,
        text: text.into(),
    })
}

#[tokio::test]
async fn failed_push_blocks_card_switch_and_keeps_edit() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let b = api.create("Beta", "other").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(ins(5, "!")).await;
    *fail.lock().unwrap() = Some(a.clone());
    s.run(Cmd::Open(b.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().id, a, "stays on card a");
    assert!(s.app.status.contains("push failed"), "{}", s.app.status);
    assert!(s.push_deadline().is_some(), "retry stays scheduled");
    // Once the store recovers the edit is not lost and the switch works.
    *fail.lock().unwrap() = None;
    s.run(Cmd::Open(b.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().id, b);
    assert_eq!(api.get(&a).await.unwrap().body, "hello!");
}

#[tokio::test]
async fn failed_quit_flush_stays_open_until_second_quit() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(ins(5, "!")).await;
    *fail.lock().unwrap() = Some(a.clone());
    assert!(s.run(Cmd::Quit).await, "first Ctrl-Q stays open");
    assert!(s.app.status.contains("push failed"), "{}", s.app.status);
    assert!(s.app.status.contains("Ctrl-Q"), "{}", s.app.status);
    assert!(!s.run(Cmd::Quit).await, "second Ctrl-Q force-quits");

    // A second Ctrl-Q after the window has lapsed only re-warns.
    let mut s = Session::new(Client::new(&url));
    s.quit_confirm = Duration::ZERO;
    s.run(Cmd::Open(a.clone())).await;
    s.run(ins(5, "?")).await;
    assert!(s.run(Cmd::Quit).await);
    assert!(s.run(Cmd::Quit).await, "window lapsed");

    // With the store back, Quit flushes and exits at once.
    *fail.lock().unwrap() = None;
    assert!(!s.run(Cmd::Quit).await);
    assert_eq!(api.get(&a).await.unwrap().body, "hello?");
}

#[tokio::test]
async fn new_card_with_failed_open_leaves_old_title_alone() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(ins(5, "!")).await;
    *fail.lock().unwrap() = Some(a.clone());
    assert!(s.run(Cmd::New).await);
    assert_eq!(s.app.focus, Focus::Editor);
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!((ed.id.as_str(), ed.title.as_str()), (a.as_str(), "Alpha"));
    type_text(&mut s, "xyz").await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Alpha");
}

#[tokio::test]
async fn emptied_title_is_pushed_as_untitled() {
    use crossterm::event::KeyCode;
    let url = serve().await;
    let api = Client::new(&url);
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::New).await;
    type_text(&mut s, "a").await;
    press(&mut s, key(KeyCode::Backspace)).await;
    assert_eq!(s.app.focus, Focus::Title);
    // Ctrl-Q straight from the empty title field.
    assert!(!s.run(Cmd::Quit).await, "{}", s.app.status);
    let id = s.app.list.selected_id().unwrap().to_string();
    assert_eq!(api.get(&id).await.unwrap().title, "Untitled");
}

#[tokio::test]
async fn out_of_range_edit_reports_and_resyncs_instead_of_panicking() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    for op in [
        Op::Insert {
            pos: 99,
            text: "x".into(),
        },
        Op::Delete { pos: 3, len: 99 },
    ] {
        // Editor and live body disagree: the editor thinks it has more text.
        s.app
            .editor
            .as_mut()
            .unwrap()
            .remote_update("hello, stale", None);
        s.app.status.clear();
        s.run(Cmd::Edit(op)).await;
        assert!(s.app.status.contains("edit failed"), "{}", s.app.status);
        assert_eq!(s.app.editor.as_ref().unwrap().body(), "hello");
    }
}

#[tokio::test]
async fn set_title_schedules_a_future_push() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a)).await;
    s.run(Cmd::SetTitle("Beta".into())).await;
    assert!(s.push_deadline().unwrap() > std::time::Instant::now());
}

#[tokio::test]
async fn failed_push_retries_well_after_the_debounce() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(ins(5, "!")).await;
    *fail.lock().unwrap() = Some(a);
    assert!(!s.flush().await);
    let due = s.push_deadline().unwrap();
    assert!(
        due > std::time::Instant::now() + DEBOUNCE,
        "retry backs off"
    );
}

#[tokio::test]
async fn empty_title_shows_untitled_unless_being_typed() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // Body focus: the editor adopts the fallback.
    s.run(Cmd::SetTitle(String::new())).await;
    assert!(s.flush().await);
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Untitled");
    // Title focus: the field stays as typed while the pushed title is the fallback.
    s.app.begin_title(true);
    s.run(Cmd::SetTitle(String::new())).await;
    assert!(s.flush().await);
    assert_eq!(s.app.editor.as_ref().unwrap().title, "");
    assert_eq!(api.get(&a).await.unwrap().title, "Untitled");
}

// ---- Review 2: a failed resync pull is retried ---------------------------------------------

/// An API whose next `n` snapshot GETs (any card) answer 500; `n` is the returned counter.
async fn serve_failing_snapshots() -> (String, Arc<Mutex<usize>>) {
    use axum::extract::{Request, State};
    use axum::middleware::{self, Next};
    use axum::response::IntoResponse;
    let left = Arc::new(Mutex::new(0usize));
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store)
        .await
        .layer(middleware::from_fn_with_state(
            left.clone(),
            |State(left): State<Arc<Mutex<usize>>>, req: Request, next: Next| async move {
                let fail = req.uri().path().ends_with("/snapshot") && {
                    let mut n = left.lock().unwrap();
                    let hit = *n > 0;
                    if hit {
                        *n -= 1;
                    }
                    hit
                };
                if fail {
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()
                } else {
                    next.run(req).await
                }
            },
        ));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, left)
}

#[tokio::test]
async fn a_failed_resync_pull_is_retried_with_backoff_until_it_works() {
    use l15_tui::session::RESYNC_MIN;
    use std::time::Instant;
    let (url, left) = serve_failing_snapshots().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    remote_edit(&api, &a, |c| c.insert(5, "!").unwrap()).await;

    // The first two snapshots after the reconnect fail.
    *left.lock().unwrap() = 2;
    let t0 = Instant::now();
    s.on_change(&Change::Reconnected).await;
    assert!(s.app.status.starts_with("sync failed"), "{}", s.app.status);
    assert_eq!(s.app.editor.as_ref().unwrap().body(), "hello");
    let due = s.resync_deadline().expect("a retry is scheduled");
    assert!(due >= t0 + RESYNC_MIN && due < t0 + RESYNC_MIN * 2);

    // The retry fails too: the next one waits twice as long.
    let t1 = Instant::now();
    s.retry_resync().await;
    let due2 = s.resync_deadline().expect("still scheduled");
    assert!(due2 >= t1 + RESYNC_MIN * 2 && due2 < t1 + RESYNC_MIN * 3);

    // The third try works.
    s.retry_resync().await;
    assert_eq!(s.resync_deadline(), None);
    assert_eq!(s.app.editor.as_ref().unwrap().body(), "hello!");
}

#[tokio::test]
async fn the_resync_backoff_is_capped() {
    use l15_tui::session::RESYNC_MAX;
    use std::time::Instant;
    let (url, left) = serve_failing_snapshots().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    *left.lock().unwrap() = 100;
    s.on_change(&Change::Resync).await;
    let mut last = Duration::ZERO;
    for _ in 0..8 {
        let t = Instant::now();
        s.retry_resync().await;
        last = s.resync_deadline().unwrap() - t;
    }
    assert!(
        last >= RESYNC_MAX && last < RESYNC_MAX + Duration::from_secs(1),
        "{last:?}"
    );
}

// ---- Backlink refresh (ported from the desktop session tests) ----

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};

/// An API in front of which every request is logged ("GET /cards/x") and chosen ones fail.
#[derive(Default)]
struct Spy {
    log: Mutex<Vec<String>>,
    /// (request line, how many more times it fails).
    fail: Mutex<Vec<(String, usize)>>,
}

impl Spy {
    fn count(&self, line: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| *l == line)
            .count()
    }
    fn clear(&self) {
        self.log.lock().unwrap().clear();
    }
    fn fail(&self, line: String, times: usize) {
        self.fail.lock().unwrap().push((line, times));
    }
}

async fn spy_mw(State(spy): State<Arc<Spy>>, req: Request, next: Next) -> Response {
    let line = format!("{} {}", req.method(), req.uri().path());
    let fails = {
        spy.log.lock().unwrap().push(line.clone());
        let mut fail = spy.fail.lock().unwrap();
        match fail.iter_mut().find(|(l, n)| *l == line && *n > 0) {
            Some((_, n)) => {
                *n -= 1;
                true
            }
            None => false,
        }
    };
    if fails {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    next.run(req).await
}

async fn serve_spy() -> (String, Arc<Spy>) {
    let spy = Arc::new(Spy::default());
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store)
        .await
        .layer(middleware::from_fn_with_state(spy.clone(), spy_mw));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, spy)
}

#[tokio::test]
async fn a_change_that_cannot_touch_the_backlinks_does_not_refetch_them() {
    let (url, spy) = serve_spy().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let b = api.create("Beta", &format!("see [[{a}]]")).await.unwrap();
    let z = api.create("Zed", "unrelated").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);

    spy.clear();
    s.on_change(&Change::CardChanged(z.clone())).await;
    assert_eq!(spy.count(&format!("GET /cards/{a}/backlinks")), 0);
    assert_eq!(spy.count(&format!("GET /cards/{b}")), 0);
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);

    // A card that now links to the open one refreshes them; known titles are not refetched.
    let c = api.create("Gamma", &format!("also [[{a}]]")).await.unwrap();
    spy.clear();
    s.on_change(&Change::CardChanged(c.clone())).await;
    assert_eq!(spy.count(&format!("GET /cards/{a}/backlinks")), 1);
    assert_eq!(spy.count(&format!("GET /cards/{b}")), 0);
    assert_eq!(s.app.backlinks.len(), 2);
    assert!(s.app.backlinks.contains(&(c.clone(), "Gamma".to_string())));

    // A listed backlink changing (it may have been renamed or unlinked) is refetched.
    remote_edit(&api, &b, |c| c.set_title("Beta 2").unwrap()).await;
    spy.clear();
    s.on_change(&Change::CardChanged(b.clone())).await;
    assert!(s.app.backlinks.contains(&(b.clone(), "Beta 2".to_string())));

    // A gap refreshes them whatever changed.
    spy.clear();
    s.on_change(&Change::Resync).await;
    assert_eq!(spy.count(&format!("GET /cards/{a}/backlinks")), 1);
}

#[tokio::test]
async fn a_backlink_whose_title_cannot_be_fetched_is_not_shown_blank() {
    let (url, spy) = serve_spy().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let b = api.create("Beta", &format!("see [[{a}]]")).await.unwrap();
    let mut s = Session::new(Client::new(&url));
    spy.fail(format!("GET /cards/{b}"), 1);
    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(s.app.backlinks, vec![(b.clone(), b.clone())]);
    // Next time the title is fetched (the id is a placeholder, not a cached title).
    s.on_change(&Change::Resync).await;
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);
    // And a failure after a good fetch keeps the good title.
    spy.fail(format!("GET /cards/{b}"), 1);
    remote_edit(&api, &b, |c| c.set_title("Beta 2").unwrap()).await;
    s.on_change(&Change::CardChanged(b.clone())).await;
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);
    // A title that comes back blank is no title either.
    remote_edit(&api, &b, |c| c.set_title("").unwrap()).await;
    s.on_change(&Change::CardChanged(b.clone())).await;
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);
}
