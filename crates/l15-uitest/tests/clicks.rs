//! Real-mouse tests: clicking buttons and list entries, then typing with real keystrokes.
use l15_uitest::harness;

/// Control case for the Ctrl-N tests: the button works.
#[tokio::test(flavor = "multi_thread")]
async fn clicking_new_opens_a_new_card_with_the_title_focused() {
    let Some(h) = harness!("click_new") else {
        return;
    };
    h.wait_for("the window", |s| s.element("new").is_some());

    h.click("new");

    h.wait_for("a new card open with the title focused", |s| {
        s.open.is_some() && s.focus.as_deref() == Some("title")
    });
    assert_eq!(h.client().search("", 10).await.unwrap().len(), 1);
}

/// Clicking a card opens it; keystrokes typed into its body reach the server.
#[tokio::test(flavor = "multi_thread")]
async fn clicking_a_card_opens_it_and_typing_reaches_the_server() {
    let Some(h) = harness!("click_card_type") else {
        return;
    };
    let client = h.client();
    client.create("other", "not this one").await.unwrap();
    let id = client.create("alpha", "first line").await.unwrap();
    h.wait_for("both cards listed", |s| s.hit("alpha").is_some());

    h.click_hit("alpha");

    let s = h.wait_for("alpha open", |s| {
        s.open.as_deref() == Some(&id) && s.body.as_deref() == Some("first line")
    });
    assert_eq!(s.title.as_deref(), Some("alpha"));
    h.click("body");
    h.key("ctrl+End");
    h.type_text(" and more");

    let card = h
        .until("the typed text on the server", || async {
            let c = client.get(&id).await.ok()?;
            c.body.contains("and more").then_some(c)
        })
        .await;
    assert_eq!(card.body, "first line and more");
    assert_eq!(card.title, "alpha");
}
