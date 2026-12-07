//! The field of related cards driven through `Session`, against an in-process API.
use l15_client::Client;
use l15_desktop::field::{self, DEBOUNCE, MAX_INTERVAL};
use l15_desktop::session::{Session, field_fetch};
use l15_desktop::state::{Cmd, Msg};
use l15_store::{Store, mem::Mem};
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn serve() -> String {
    let store: Arc<dyn Store> = Arc::new(Mem::new());
    let app = l15_api::app(store).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The textarea now holds `value` with the caret at its end.
async fn type_into(s: &mut Session, seq: u64, value: &str) {
    let end = value.encode_utf16().count();
    s.absorb(seq, value.into(), (end, end), false).await;
}

/// Run the request the session says is due at `at`, as the window does, and hand it the answer.
async fn ask(s: &mut Session, client: &Client, at: Instant) -> Option<field::Update> {
    let req = s.field_take(at)?;
    let seq = req.seq;
    let res = field_fetch(client.clone(), req).await;
    let u = res.as_ref().ok().cloned();
    s.field_answer(seq, res, at);
    u
}

#[tokio::test]
async fn typing_a_paragraph_ranks_the_card_that_shares_its_words_first() {
    let url = serve().await;
    let api = Client::new(&url);
    let b = api
        .create("Lighthouse", "The zanzibar lighthouse keeper logs storms")
        .await
        .unwrap();
    api.create("Other", "bread and butter and jam")
        .await
        .unwrap();
    let a = api.create("Draft", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a.clone())).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    type_into(
        &mut s,
        1,
        "Today I read about the zanzibar lighthouse and its keeper",
    )
    .await;
    s.field_sync(t0);
    let u = ask(&mut s, &api, t0 + ms(400))
        .await
        .expect("a request was due");
    assert!(!u.quiet);
    assert_eq!(u.hits[0].id, b);
    assert!(
        u.hits.iter().all(|h| h.id != a),
        "the open card is excluded"
    );
    assert_eq!(s.app.field.ids()[0], b);
    assert_eq!(s.app.field.cards[0].slot, 0);
}

#[tokio::test]
async fn too_few_words_ask_for_the_recent_cards_in_a_quiet_field() {
    let url = serve().await;
    let api = Client::new(&url);
    for i in 0..4 {
        api.create(&format!("Card {i}"), "some text").await.unwrap();
    }
    let a = api.create("New", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a.clone())).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    let u = ask(&mut s, &api, t0 + ms(400)).await.unwrap();
    assert!(u.quiet);
    assert_eq!(u.hits.len(), 4, "every other card, not the open one");
    assert!(u.hits.iter().all(|h| h.id != a));
    assert!(s.app.field.quiet);
    assert!(s.app.field.cards.iter().all(|c| c.slot >= field::FRONT));
}

#[tokio::test]
async fn a_request_waits_for_the_debounce_and_goes_out_at_most_once() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a)).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    assert_eq!(s.field_deadline(), Some(t0 + DEBOUNCE));
    assert!(s.field_take(t0 + DEBOUNCE - ms(1)).is_none(), "too early");
    let req = s.field_take(t0 + DEBOUNCE).expect("due");
    assert_eq!(s.field_in_flight(), Some(req.seq));
    // More typing while it is out: nothing new goes out until it is answered.
    type_into(&mut s, 1, "one two three four").await;
    s.field_sync(t0 + ms(400));
    assert!(s.field_take(t0 + ms(5000)).is_none());
    assert_eq!(s.field_deadline(), None);
    let res = field_fetch(api.clone(), req.clone()).await;
    s.field_answer(req.seq, res, t0 + ms(500));
    assert_eq!(s.field_deadline(), Some(t0 + ms(400) + DEBOUNCE));
}

#[tokio::test]
async fn steady_typing_is_asked_about_within_the_maximum_interval() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a)).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    let mut text = String::new();
    let mut deadline = None;
    for i in 1..=14u64 {
        text.push_str("word ");
        type_into(&mut s, i, &text).await;
        s.field_sync(t0 + ms(i * 100));
        deadline = s.field_deadline();
    }
    // 1.4 s of typing a word every 100 ms: still due by the 1.5 s mark, not 400 ms after the last.
    assert_eq!(deadline, Some(t0 + MAX_INTERVAL));
}

#[tokio::test]
async fn the_caret_moving_to_another_paragraph_asks_again_but_within_one_does_not() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api
        .create("A", "alpha beta gamma\n\ndelta epsilon zeta")
        .await
        .unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a)).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    let req = s.field_take(t0 + ms(400)).unwrap();
    let res = field_fetch(api.clone(), req.clone()).await;
    s.field_answer(req.seq, res, t0 + ms(400));
    assert_eq!(s.field_deadline(), None);
    // Same paragraph (the caret was at the start; the one before it is included either way).
    let epoch = s.app.epoch;
    for cmd in s.app.update(Msg::Caret {
        epoch,
        start: 3,
        end: 3,
    }) {
        s.run(cmd).await;
    }
    s.field_sync(t0 + ms(400));
    assert_eq!(s.field_deadline(), None, "same paragraph: same query");
    // Into the second paragraph: the query now also holds the first one.
    for cmd in s.app.update(Msg::Caret {
        epoch,
        start: 20,
        end: 20,
    }) {
        s.run(cmd).await;
    }
    s.field_sync(t0 + ms(500));
    assert_eq!(s.field_deadline(), Some(t0 + ms(500) + DEBOUNCE));
    let req = s.field_take(t0 + ms(1000)).unwrap();
    assert!(
        req.text.contains("alpha") && req.text.contains("delta"),
        "{}",
        req.text
    );
}

#[tokio::test]
async fn opening_another_card_drops_the_answer_to_the_request_for_the_old_one() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let b = api.create("B", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a.clone())).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    let old = s.field_take(t0 + ms(400)).unwrap();
    assert_eq!(old.exclude, a);
    let stale = field_fetch(api.clone(), old.clone()).await;
    s.run(Cmd::Open(b.clone())).await;
    s.field_sync(t0 + ms(410));
    assert_eq!(s.field_in_flight(), None, "the old request is cancelled");
    s.field_answer(old.seq, stale, t0 + ms(420));
    assert!(s.app.field.cards.is_empty(), "its answer is dropped");
    // The new card gets its own request, excluding itself.
    let new = s.field_take(t0 + ms(900)).unwrap();
    assert_eq!(new.exclude, b);
    assert!(new.seq > old.seq);
}

#[tokio::test]
async fn a_failed_request_is_reported_and_clears_when_the_next_works() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a)).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    let req = s.field_take(t0 + ms(400)).unwrap();
    let dead = Client::new("http://127.0.0.1:9");
    let res = field_fetch(dead, req.clone()).await;
    assert!(res.is_err());
    s.field_answer(req.seq, res, t0 + ms(400));
    assert!(
        s.app.status.starts_with("related cards failed"),
        "{}",
        s.app.status
    );
    type_into(&mut s, 1, "a few more words").await;
    s.field_sync(t0 + ms(400));
    ask(&mut s, &api, t0 + ms(900)).await.unwrap();
    assert_eq!(s.app.status, "");
}

#[tokio::test]
async fn a_frozen_field_shows_the_new_ranking_only_after_it_thaws() {
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let x = api
        .create("X", "mango smoothie recipe with ice")
        .await
        .unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a)).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    ask(&mut s, &api, t0 + ms(400)).await.unwrap();
    assert!(s.app.field.cards.iter().any(|c| c.id == x));
    s.app.update(Msg::Hover(true));
    type_into(&mut s, 1, "completely unrelated words about astronomy").await;
    s.field_sync(t0 + ms(400));
    ask(&mut s, &api, t0 + ms(900)).await.unwrap();
    assert!(s.app.field.has_queued());
    s.app.update(Msg::Hover(false));
    assert!(!s.app.field.has_queued());
}

#[tokio::test]
async fn insert_link_puts_the_id_at_the_caret_and_the_server_gets_it() {
    let url = serve().await;
    let api = Client::new(&url);
    let b = api.create("B", "target").await.unwrap();
    let a = api.create("A", "hello world").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a.clone())).await;
    let epoch = s.app.epoch;
    for cmd in s.app.update(Msg::Caret {
        epoch,
        start: 5,
        end: 5,
    }) {
        s.run(cmd).await;
    }
    for cmd in s.app.update(Msg::InsertLink(b.clone())) {
        s.run(cmd).await;
    }
    let want = format!("hello[[{b}]] world");
    let ed = s.app.editor.as_ref().unwrap();
    let pending = ed.pending.as_ref().expect("the textarea has to show it");
    assert_eq!(pending.text, want);
    assert_eq!(pending.caret, 5 + field::link_text(&b).chars().count());
    s.flush().await;
    assert_eq!(api.get(&a).await.unwrap().body, want);
    assert_eq!(api.backlinks(&b).await.unwrap(), vec![a.clone()]);
    // The card now counts as linked.
    let ed = s.app.editor.as_ref().unwrap();
    assert!(field::linked(ed.preview()).contains(&b));
}

#[tokio::test]
async fn insert_link_at_the_end_and_start_and_without_a_card() {
    let url = serve().await;
    let api = Client::new(&url);
    let b = api.create("B", "").await.unwrap();
    let a = api.create("A", "héllo").await.unwrap();
    let mut s = Session::new(api.clone());
    // No card open: nothing happens.
    for cmd in s.app.update(Msg::InsertLink(b.clone())) {
        s.run(cmd).await;
    }
    assert!(s.app.editor.is_none());
    s.run(Cmd::Open(a.clone())).await;
    s.run(Cmd::InsertLink(b.clone())).await; // caret 0
    let l = field::link_text(&b);
    assert_eq!(
        s.app
            .editor
            .as_ref()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .text,
        format!("{l}héllo")
    );
    s.app.editor.as_mut().unwrap().confirm();
    let at = l.chars().count() + 5;
    s.app.editor.as_mut().unwrap().cursor = at;
    s.run(Cmd::InsertLink(b.clone())).await;
    assert_eq!(
        s.app
            .editor
            .as_ref()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .text,
        format!("{l}héllo{l}")
    );
}

#[tokio::test]
async fn a_change_to_another_card_asks_again_but_the_open_cards_own_push_does_not() {
    use l15_client::Change;
    let url = serve().await;
    let api = Client::new(&url);
    let a = api.create("A", "").await.unwrap();
    let other = api.create("Other", "new words arrive").await.unwrap();
    let mut s = Session::new(api.clone());
    s.run(Cmd::Open(a.clone())).await;
    let t0 = Instant::now();
    s.field_sync(t0);
    ask(&mut s, &api, t0 + ms(400)).await.unwrap();
    assert_eq!(s.field_deadline(), None);
    // The open card's own push echoes back: nothing to ask.
    s.on_change(&Change::CardChanged(a.clone())).await;
    assert_eq!(s.field_deadline(), None, "own echo");
    // Another card changed: the field may look different now.
    s.on_change(&Change::CardChanged(other)).await;
    assert!(s.field_deadline().is_some(), "another card");
    ask(&mut s, &api, Instant::now() + ms(400)).await.unwrap();
    assert_eq!(s.field_deadline(), None);
    s.on_change(&Change::Resync).await;
    assert!(s.field_deadline().is_some(), "resync");
}
