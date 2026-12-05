use futures::stream::BoxStream;
use l15_client::{Change, Client};
use l15_desktop::session::{DEBOUNCE, Session};
use l15_desktop::state::Cmd;
use l15_store::{Blob, Store, mem::Mem};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// Apply `edit` to a fresh replica of card `id` and post it, as another writer would.
async fn remote_edit(api: &Client, id: &str, edit: impl FnOnce(&mut l15_core::Card)) {
    let mut remote = l15_core::Card::from_updates(99, &[api.snapshot(id).await.unwrap()]).unwrap();
    let v = remote.version();
    edit(&mut remote);
    api.post_update(id, &remote.export_since(&v).unwrap())
        .await
        .unwrap();
}

fn body(s: &Session) -> String {
    s.app.editor.as_ref().unwrap().body().to_string()
}

/// What the UI does with a pending overwrite once the textarea still holds what it expects.
fn show(s: &mut Session) {
    s.app.editor.as_mut().unwrap().confirm();
}

#[tokio::test]
async fn open_edit_debounced_push_and_remote_edit_keeps_caret() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello world").await.unwrap();
    let b = api
        .create("Beta", &format!("links to [[{a}]]"))
        .await
        .unwrap();

    let mut s = Session::new(Client::new(&url));
    let q = s.app.set_query("Alpha");
    s.run(q).await;
    assert_eq!(s.app.list.hits.len(), 1);
    assert_eq!(s.app.list.hits[0].id, a);

    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(body(&s), "hello world");
    assert_eq!(s.app.backlinks, vec![(b.clone(), "Beta".to_string())]);

    // Typing: local immediately, pushed only when the debounce deadline passes.
    s.run(Cmd::Body("hello world!".into())).await;
    let deadline = s.push_deadline().expect("push scheduled");
    assert!(deadline > Instant::now());
    assert!(deadline <= Instant::now() + DEBOUNCE);
    assert_eq!(api.get(&a).await.unwrap().body, "hello world");
    assert_eq!(s.app.editor.as_ref().unwrap().cursor, 12);
    assert!(s.app.editor.as_ref().unwrap().pending.is_none());
    s.flush().await;
    assert!(s.push_deadline().is_none());
    assert_eq!(api.get(&a).await.unwrap().body, "hello world!");

    // A remote edit before the caret shifts the caret with the text.
    remote_edit(&api, &a, |c| c.insert(0, ">>> ").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!(ow.text, ">>> hello world!");
    assert_eq!(ow.expect, "hello world!");
    assert_eq!(ow.caret, 16);
    // Until the UI shows it, the editor still holds the old text.
    assert_eq!(body(&s), "hello world!");
    show(&mut s);
    assert_eq!(body(&s), ">>> hello world!");
    assert_eq!(s.app.editor.as_ref().unwrap().cursor, 16);

    // Unpushed local edits survive an incoming remote edit.
    s.run(Cmd::Body(">>> hello world".into())).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(body(&s), ">>> hello world");
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, ">>> hello world");
}

#[tokio::test]
async fn caret_follows_its_char_through_a_remote_insert_among_repeats() {
    let url = serve().await;
    let api = Client::new(&url);
    let id = api.create("C", "aa").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(id.clone())).await;
    s.app.editor.as_mut().unwrap().cursor = 2;
    remote_edit(&api, &id, |c| c.insert(0, "a").unwrap()).await;
    s.on_change(&Change::CardChanged(id)).await;
    let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!((ow.text.as_str(), ow.caret), ("aaa", 3));
}

#[tokio::test]
async fn caret_inside_a_remote_delete_collapses_to_it_and_counts_chars() {
    let url = serve().await;
    let api = Client::new(&url);
    let id = api.create("C", "xx😀😀yy").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(id.clone())).await;
    s.app.editor.as_mut().unwrap().cursor = 2;
    remote_edit(&api, &id, |c| c.delete(1, 2).unwrap()).await;
    s.on_change(&Change::CardChanged(id)).await;
    let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!((ow.text.as_str(), ow.caret), ("x😀yy", 1));
    assert_eq!(ow.caret_utf16(), 1);
}

#[tokio::test]
async fn typing_before_the_merge_is_shown_is_rebased_not_lost() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.app.editor.as_mut().unwrap().cursor = 5;

    remote_edit(&api, &a, |c| c.insert(0, ">>> ").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(
        s.app
            .editor
            .as_ref()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .text,
        ">>> hello"
    );

    // The textarea still shows "hello"; the user typed "!" before the overwrite landed.
    s.run(Cmd::Body("hello!".into())).await;
    let ed = s.app.editor.as_ref().unwrap();
    let ow = ed.pending.as_ref().unwrap();
    assert_eq!(ow.expect, "hello!");
    assert_eq!(ow.text, ">>> hello!");
    assert_eq!(ow.caret, 10);
    // The remote insert was not undone in the replica.
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, ">>> hello!");
    show(&mut s);
    assert_eq!(body(&s), ">>> hello!");
}

#[tokio::test]
async fn an_editor_that_drifted_from_the_replica_is_rebased_onto_it() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // The editor shows text the replica does not have; an edit at 8 would be past its end.
    s.app.editor.as_mut().unwrap().input("zzzzzzzz");
    s.run(Cmd::Body("zzzzzzzzY".into())).await;
    assert_eq!(s.app.status, "");
    let ow = s.app.editor.as_ref().unwrap().pending.as_ref().unwrap();
    assert_eq!(ow.text, "helloY");
}

#[tokio::test]
async fn apply_deletes_before_inserting_and_skips_what_is_empty() {
    use l15_desktop::edit::{Edit, apply};
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello world").await.unwrap();
    let mut live = l15_client::LiveCard::open(Client::new(&url), &a)
        .await
        .unwrap();
    let e = |pos, del, ins: &str| Edit {
        pos,
        del,
        ins: ins.into(),
    };
    apply(&mut live, &e(6, 5, "there")).unwrap();
    assert_eq!(live.body(), "hello there");
    apply(&mut live, &e(0, 0, ">> ")).unwrap();
    assert_eq!(live.body(), ">> hello there");
    apply(&mut live, &e(0, 3, "")).unwrap();
    assert_eq!(live.body(), "hello there");
    // Nothing to delete or insert: not even a position check.
    apply(&mut live, &e(999, 0, "")).unwrap();
    assert_eq!(live.body(), "hello there");
    // A range past the end is an error, not a panic.
    assert!(apply(&mut live, &e(50, 2, "")).is_err());
    assert!(apply(&mut live, &e(50, 0, "x")).is_err());
}

#[tokio::test]
async fn body_without_an_open_card_is_ignored() {
    let url = serve().await;
    let mut s = Session::new(Client::new(&url));
    assert!(s.run(Cmd::Body("x".into())).await);
    assert!(s.run(Cmd::SetTitle("x".into())).await);
    assert!(s.push_deadline().is_none());
    assert!(s.app.editor.is_none());
}

#[tokio::test]
async fn emoji_and_deletes_round_trip_to_the_server() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "héllo").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("héllo 😀 wörld".into())).await;
    s.run(Cmd::Body("hllo 😀 wörld".into())).await;
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, "hllo 😀 wörld");
}

#[tokio::test]
async fn title_edits_push_and_remote_titles_respect_a_focused_field() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let cmd = s.app.set_title("Alpha 2").unwrap();
    s.run(cmd).await;
    let due = s.push_deadline().expect("push scheduled");
    assert!(due > Instant::now());
    assert!(due <= Instant::now() + DEBOUNCE);
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().title, "Alpha 2");

    // Remote title change: shown when the field is not focused ...
    remote_edit(&api, &a, |c| c.set_title("Remote").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Remote");
    // ... kept off the field while the user types in it.
    s.app.titling = true;
    remote_edit(&api, &a, |c| c.set_title("Remote 2").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Remote");
}

#[tokio::test]
async fn emptied_title_is_pushed_as_untitled() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let cmd = s.app.set_title("  ").unwrap();
    s.run(cmd).await;
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().title, "Untitled");
    // Not focused: the field shows what was pushed.
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Untitled");

    // Focused: the field stays as typed.
    let cmd = s.app.set_title("").unwrap();
    s.app.titling = true;
    s.run(cmd).await;
    s.flush().await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "");
    assert_eq!(api.get(&a).await.unwrap().title, "Untitled");
}

#[tokio::test]
async fn new_card_opens_in_editor_with_the_title_focused_and_is_listed() {
    let url = serve().await;
    let mut s = Session::new(Client::new(&url));
    assert!(s.run(Cmd::New).await);
    assert!(s.app.focus_title && s.app.titling);
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Untitled");
    assert_eq!(s.app.list.hits.len(), 1);
    assert!(!s.run(Cmd::Quit).await);
}

#[tokio::test]
async fn new_card_with_a_failed_open_leaves_the_old_card_alone() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());
    s.run(Cmd::New).await;
    assert!(!s.app.focus_title && !s.app.titling);
    assert_eq!(s.app.editor.as_ref().unwrap().id, a);
    assert_eq!(body(&s), "hello!");
}

#[tokio::test]
async fn failed_push_blocks_card_switch_and_keeps_the_edit() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let b = api.create("Beta", "other").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;

    *fail.lock().unwrap() = Some(a.clone());
    s.run(Cmd::Open(b.clone())).await;
    assert_eq!(
        s.app.editor.as_ref().unwrap().id,
        a,
        "still on the edited card"
    );
    assert_eq!(body(&s), "hello!");
    assert!(s.app.status.starts_with("push failed"), "{}", s.app.status);
    // A retry is scheduled well after the debounce, not immediately.
    let due = s.push_deadline().expect("retry scheduled");
    assert!(due > Instant::now() + DEBOUNCE * 2);

    // The store recovers: the switch goes through and nothing was lost.
    *fail.lock().unwrap() = None;
    s.run(Cmd::Open(b.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().id, b);
    assert_eq!(api.get(&a).await.unwrap().body, "hello!");
}

#[tokio::test]
async fn opening_a_missing_card_keeps_the_current_one() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let epoch = s.app.epoch;
    s.run(Cmd::Open("nope".into())).await;
    assert!(s.app.status.starts_with("open failed"), "{}", s.app.status);
    assert_eq!(s.app.editor.as_ref().unwrap().id, a);
    assert_eq!(s.app.epoch, epoch);
}

#[tokio::test]
async fn failed_quit_flush_stays_open_until_a_second_close() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());

    assert!(s.run(Cmd::Quit).await, "first close is refused");
    assert!(s.app.status.contains("close again"), "{}", s.app.status);
    assert!(!s.run(Cmd::Quit).await, "a second close in time quits");
}

#[tokio::test]
async fn a_late_second_close_is_refused_again() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.quit_confirm = Duration::from_millis(20);
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());
    assert!(s.run(Cmd::Quit).await);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(s.run(Cmd::Quit).await, "the confirm window has passed");
}

#[tokio::test]
async fn quit_pushes_pending_edits() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    assert!(!s.run(Cmd::Quit).await);
    assert_eq!(api.get(&a).await.unwrap().body, "hello!");
}

#[tokio::test]
async fn flush_command_pushes_now() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    assert!(s.run(Cmd::Flush).await);
    assert!(s.push_deadline().is_none());
    assert_eq!(api.get(&a).await.unwrap().body, "hello!");
}

#[tokio::test]
async fn clicking_a_backlink_opens_it() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let b = api.create("Beta", &format!("see [[{a}]]")).await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let (id, title) = s.app.backlinks[0].clone();
    assert_eq!((id.as_str(), title.as_str()), (b.as_str(), "Beta"));
    s.run(Cmd::Open(id)).await;
    assert_eq!(s.app.editor.as_ref().unwrap().id, b);
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Beta");
    // Beta links to Alpha, nothing links to Beta.
    assert!(s.app.backlinks.is_empty());
}

#[tokio::test]
async fn search_as_you_type_narrows_the_list() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "one").await.unwrap();
    api.create("Beta", "two").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.refresh_list().await;
    assert_eq!(s.app.list.hits.len(), 2);
    for q in ["A", "Alp", "Alpha"] {
        let cmd = s.app.set_query(q);
        s.run(cmd).await;
    }
    let ids: Vec<&str> = s.app.list.hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, vec![a.as_str()]);
    let cmd = s.app.set_query("");
    s.run(cmd).await;
    assert_eq!(s.app.list.hits.len(), 2);
}

#[tokio::test]
async fn search_failure_is_reported() {
    let mut s = Session::new(Client::new("http://127.0.0.1:1"));
    s.refresh_list().await;
    assert!(
        s.app.status.starts_with("search failed"),
        "{}",
        s.app.status
    );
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
        remote_edit(&api, &a, |c| {
            let at = c.body().chars().count();
            c.insert(at, "!").unwrap()
        })
        .await;
        let fresh = api.create("Fresh", "").await.unwrap();
        let server = api.get(&a).await.unwrap().body;
        assert_ne!(body(&s), server, "session is stale before the gap signal");
        s.on_change(&gap).await;
        let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
        assert_eq!(ow.text, server, "{gap:?}");
        assert!(s.app.list.hits.iter().any(|h| h.id == fresh), "{gap:?}");
    }
}

#[tokio::test]
async fn a_change_to_another_card_only_refreshes_the_list() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let other = api.create("Other", "x").await.unwrap();
    s.on_change(&Change::CardChanged(other.clone())).await;
    assert!(s.app.editor.as_ref().unwrap().pending.is_none());
    assert!(s.app.list.hits.iter().any(|h| h.id == other));
}

// ---- Review 2 -------------------------------------------------------------------------------

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use l15_desktop::session::{MAX_WAIT, RESYNC_MAX, RESYNC_MIN};
use l15_desktop::state::Msg;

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
    fn count_prefix(&self, prefix: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with(prefix))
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

fn body_msg(s: &Session, seq: u64, value: &str) -> Msg {
    Msg::Body {
        epoch: s.app.epoch,
        seq,
        value: value.into(),
        composing: false,
        sel: None,
    }
}

#[tokio::test]
async fn queued_input_events_older_than_an_absorbed_read_do_not_undo_a_merge() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // A peer inserts "R" at 0; the merge is pending in the editor.
    remote_edit(&api, &a, |c| c.insert(0, "R").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    // The user typed "ab" meanwhile; settle read the textarea (event 2): "Rxab".
    s.absorb(2, "Rxab".into(), (4, 4), false).await;
    assert_eq!(body(&s), "Rxab");
    // The oninput events for those same keystrokes are still queued, with older values.
    for (seq, value) in [(1, "xa"), (2, "xab")] {
        let msg = body_msg(&s, seq, value);
        for cmd in s.app.update(msg) {
            s.run(cmd).await;
        }
    }
    assert_eq!(
        body(&s),
        "Rxab",
        "the editor still shows the textarea's text"
    );
    s.flush().await;
    assert_eq!(
        api.get(&a).await.unwrap().body,
        "Rxab",
        "the peer's R survived"
    );
    // A newer event is taken in as before.
    let msg = body_msg(&s, 3, "Rxabc");
    for cmd in s.app.update(msg) {
        s.run(cmd).await;
    }
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, "Rxabc");
}

#[tokio::test]
async fn text_composed_with_an_ime_is_not_pushed_until_the_composition_ends() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.absorb(1, "xに".into(), (2, 2), true).await;
    assert_eq!(body(&s), "x");
    assert!(s.push_deadline().is_none());
    s.absorb(2, "x日本".into(), (3, 3), false).await;
    assert_eq!(body(&s), "x日本");
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, "x日本");
}

#[tokio::test]
async fn the_overwrite_caret_comes_from_the_recorded_caret_not_the_end_of_the_edit() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "abcdef").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // A peer appends "Z"; it is merged into the replica but the textarea does not show it.
    remote_edit(&api, &a, |c| c.insert(6, "Z").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(body(&s), "abcdef");
    // The user types "X" at 2 and has moved the caret to 1 by the time the event is handled:
    // the overwrite that shows the merge keeps that caret, not the end of the edit (3).
    s.run(Cmd::BodyAt {
        value: "abXcdef".into(),
        caret: 1,
        caret_end: 1,
    })
    .await;
    let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!(ow.text, "abXcdefZ");
    assert_eq!(ow.caret, 1);
}

#[tokio::test]
async fn a_local_edit_between_two_remote_edits_keeps_its_place() {
    let url = serve().await;
    let api = Client::new(&url);
    let shown = format!("a{}b", "x".repeat(98));
    let a = api.create("A", &shown).await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // Two peers' edits, at the start and at the end, are in the replica but not yet shown ...
    remote_edit(&api, &a, |c| c.insert(0, "X").unwrap()).await;
    remote_edit(&api, &a, |c| {
        let end = c.body().chars().count();
        c.insert(end, "Y").unwrap()
    })
    .await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    // ... and the user types Q at 50 in the textarea that still shows `shown`.
    let mut typed = shown.chars().collect::<Vec<_>>();
    typed.insert(50, 'Q');
    s.run(Cmd::Body(typed.into_iter().collect())).await;
    s.flush().await;
    let want = format!("Xa{}Q{}bY", "x".repeat(49), "x".repeat(49));
    assert_eq!(api.get(&a).await.unwrap().body, want);
}

#[tokio::test]
async fn a_selection_is_kept_through_a_merge() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "hello world").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.app.editor.as_mut().unwrap().set_selection_utf16(6, 11);
    remote_edit(&api, &a, |c| c.insert(0, ">>> ").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    let o = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!((o.caret, o.sel_end), (10, 15));
    assert_eq!(o.range_utf16(), (0, 0, ">>> "));
}

#[tokio::test]
async fn an_emptied_title_shows_untitled_after_the_field_loses_focus() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.app.update(Msg::Titling(true));
    let cmd = s.app.set_title("").unwrap();
    s.run(cmd).await;
    s.flush().await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "", "kept as typed");
    for cmd in s.app.update(Msg::Titling(false)) {
        s.run(cmd).await;
    }
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Untitled");
    assert_eq!(s.app.title_seed, "Untitled");
}

#[tokio::test]
async fn a_remote_rename_that_came_in_while_the_title_had_focus_shows_on_blur() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.app.update(Msg::Titling(true));
    remote_edit(&api, &a, |c| c.set_title("Renamed").unwrap()).await;
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Alpha");
    for cmd in s.app.update(Msg::Titling(false)) {
        s.run(cmd).await;
    }
    assert_eq!(s.app.editor.as_ref().unwrap().title, "Renamed");
}

#[tokio::test]
async fn a_push_error_is_cleared_once_a_push_works() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());
    s.run(Cmd::Flush).await;
    assert!(s.app.status.starts_with("push failed"), "{}", s.app.status);
    *fail.lock().unwrap() = None;
    s.run(Cmd::Flush).await;
    assert_eq!(s.app.status, "");
}

#[tokio::test]
async fn the_quit_refusal_is_not_appended_to_again_and_goes_when_the_push_works() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.quit_confirm = Duration::from_millis(20);
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());
    assert!(s.run(Cmd::Quit).await);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(s.run(Cmd::Quit).await);
    assert_eq!(
        s.app.status.matches("close again").count(),
        1,
        "{}",
        s.app.status
    );
    assert_eq!(
        s.app.status.matches("push failed").count(),
        1,
        "{}",
        s.app.status
    );
    *fail.lock().unwrap() = None;
    s.run(Cmd::Flush).await;
    assert_eq!(s.app.status, "");
}

#[tokio::test]
async fn other_errors_are_cleared_by_their_own_recovery_only() {
    let (url, spy) = serve_spy().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "x").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    spy.fail("GET /search".into(), 1);
    s.refresh_list().await;
    assert!(
        s.app.status.starts_with("search failed"),
        "{}",
        s.app.status
    );
    // Something else working does not hide it ...
    s.run(Cmd::Open(a.clone())).await;
    assert!(
        s.app.status.starts_with("search failed"),
        "{}",
        s.app.status
    );
    // ... the search working does.
    s.refresh_list().await;
    assert_eq!(s.app.status, "");
    spy.fail(format!("GET /cards/{a}/backlinks"), 1);
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert!(
        s.app.status.starts_with("backlinks failed"),
        "{}",
        s.app.status
    );
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.app.status, "");
    s.run(Cmd::Open("zzz".into())).await;
    assert!(s.app.status.starts_with("open failed"), "{}", s.app.status);
    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(s.app.status, "");
}

#[tokio::test]
async fn new_card_pushes_the_old_one_first_and_creates_nothing_if_that_fails() {
    let (url, fail) = serve_flaky().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::Body("hello!".into())).await;
    *fail.lock().unwrap() = Some(a.clone());
    let before = api.search("", 50).await.unwrap().len();
    s.run(Cmd::New).await;
    assert_eq!(
        api.search("", 50).await.unwrap().len(),
        before,
        "no orphan card"
    );
    assert!(s.app.status.starts_with("push failed"), "{}", s.app.status);
    assert_eq!(s.app.editor.as_ref().unwrap().id, a);
    *fail.lock().unwrap() = None;
    s.run(Cmd::New).await;
    assert_eq!(api.search("", 50).await.unwrap().len(), before + 1);
    assert_eq!(api.get(&a).await.unwrap().body, "hello!");
}

#[tokio::test]
async fn a_body_with_carriage_returns_is_normalised_once_when_opened() {
    use l15_desktop::edit::{Edit, diff};
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "a\r\nb\r\nc").await.unwrap();
    assert_eq!(api.get(&a).await.unwrap().body, "a\r\nb\r\nc");
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    assert_eq!(body(&s), "a\nb\nc");
    // The textarea's text now differs from the editor's only by what was typed.
    assert_eq!(
        diff(&body(&s), "a\nb\nc!"),
        Some(Edit {
            pos: 5,
            del: 0,
            ins: "!".into()
        })
    );
    s.run(Cmd::Body("a\nb\nc!".into())).await;
    assert!(s.app.editor.as_ref().unwrap().pending.is_none());
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, "a\nb\nc!");
}

#[tokio::test]
async fn steady_typing_is_pushed_within_the_maximum_wait() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    let mut text = String::from("k");
    s.run(Cmd::Body(text.clone())).await;
    // The first unpushed edit was made just before `t0`.
    let t0 = Instant::now();
    for _ in 0..30 {
        text.push('k');
        s.run(Cmd::Body(text.clone())).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Not a single keystroke gap reached the debounce, yet the deadline is capped.
    let due = s.push_deadline().unwrap();
    assert!(
        due <= t0 + MAX_WAIT,
        "{:?}",
        due.saturating_duration_since(t0)
    );
}

#[tokio::test]
async fn a_failed_resync_pull_is_retried_with_backoff_until_it_works() {
    let (url, spy) = serve_spy().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    remote_edit(&api, &a, |c| c.insert(5, "!").unwrap()).await;

    spy.fail(format!("GET /cards/{a}/snapshot"), 2);
    let t0 = Instant::now();
    s.on_change(&Change::Reconnected).await;
    assert!(s.app.status.starts_with("sync failed"), "{}", s.app.status);
    assert!(s.app.editor.as_ref().unwrap().pending.is_none());
    let due = s.resync_deadline().expect("a retry is scheduled");
    assert!(
        due >= t0 + RESYNC_MIN && due < t0 + RESYNC_MIN * 2,
        "{:?}",
        due - t0
    );

    // The retry fails too: the next one waits twice as long.
    let t1 = Instant::now();
    s.retry_resync().await;
    let due2 = s.resync_deadline().expect("still scheduled");
    assert!(
        due2 >= t1 + RESYNC_MIN * 2 && due2 < t1 + RESYNC_MIN * 3,
        "{:?}",
        due2 - t1
    );

    // The third try works: the card is current, and nothing is scheduled.
    s.retry_resync().await;
    assert_eq!(s.resync_deadline(), None);
    let ow = s.app.editor.as_ref().unwrap().pending.clone().unwrap();
    assert_eq!(ow.text, "hello!");
    assert_eq!(s.app.status, "");
    // With nothing scheduled a retry does nothing.
    spy.clear();
    s.retry_resync().await;
    assert_eq!(spy.count_prefix("GET"), 0);
    assert!(RESYNC_MAX > RESYNC_MIN);
}

#[tokio::test]
async fn the_resync_backoff_is_capped() {
    let (url, spy) = serve_spy().await;
    let api = Client::new(&url);
    let a = api.create("Alpha", "hello").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    spy.fail(format!("GET /cards/{a}/snapshot"), 100);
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

#[tokio::test]
async fn a_read_with_no_new_input_still_records_where_the_selection_is() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "hello world").await.unwrap();
    let mut s = Session::new(Client::new(&url));
    s.run(Cmd::Open(a.clone())).await;
    // The user clicked and selected "world": no input event, so the read has seq 0.
    s.absorb(0, "hello world".into(), (6, 11), false).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!((ed.cursor, ed.sel_end), (6, 11));
    // A later read of the same text moves it again.
    s.absorb(0, "hello world".into(), (2, 2), false).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!((ed.cursor, ed.sel_end), (2, 2));
    // A stale read (older than what was taken in) does not.
    s.absorb(4, "hello world!".into(), (12, 12), false).await;
    s.absorb(3, "hello world".into(), (0, 0), false).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!(ed.body(), "hello world!");
    assert_eq!((ed.cursor, ed.sel_end), (12, 12));
    // Nor does a read whose text is not the editor's (it is not the same state).
    s.absorb(4, "other".into(), (1, 1), false).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!((ed.cursor, ed.sel_end), (12, 12));
    // Nor one taken mid-composition.
    s.absorb(4, "hello world!".into(), (0, 0), true).await;
    let ed = s.app.editor.as_ref().unwrap();
    assert_eq!((ed.cursor, ed.sel_end), (12, 12));
}
