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
