//! Real-keyboard tests for the shortcuts. Each test gets its own window and empty store.
use l15_uitest::harness;

/// Ctrl-N with nothing focused: a fresh start, so keyboard focus is on `<body>`.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_n_with_nothing_focused_opens_a_new_card_with_the_title_focused() {
    let Some(h) = harness!("ctrl_n_nothing_focused") else {
        return;
    };
    let s = h.wait_for("an empty window", |s| s.element("new").is_some());
    assert_eq!(s.focus.as_deref(), Some("tag:body"), "precondition");
    assert!(s.open.is_none() && s.hits.is_empty(), "precondition");

    h.key("ctrl+n");

    let s = h.wait_for("a new card open with the title focused", |s| {
        s.open.is_some() && s.focus.as_deref() == Some("title")
    });
    let client = h.client();
    let card = client.get(s.open.as_deref().unwrap()).await.unwrap();
    assert_eq!(card.body, "");
    assert_eq!(client.search("", 10).await.unwrap().len(), 1);
}

/// Ctrl-N while typing in the body: a second card opens and the first one keeps its text.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_n_while_typing_in_the_body_saves_the_old_card_and_opens_a_new_one() {
    let Some(h) = harness!("ctrl_n_in_body") else {
        return;
    };
    let client = h.client();
    let old = client.create("old", "").await.unwrap();
    h.open_card_by_title("old");
    h.wait_for("the card open", |s| s.open.as_deref() == Some(&old));
    h.wait_for("the editor shown", |s| s.element("body").is_some());
    h.click("body");
    h.wait_for("the body focused", |s| s.focus.as_deref() == Some("body"));
    h.type_text("typed text");
    h.wait_for("the typed text in the body", |s| {
        s.body.as_deref() == Some("typed text")
    });

    h.key("ctrl+n");

    h.wait_for("a different card open with the title focused", |s| {
        s.open.as_deref().is_some_and(|id| id != old) && s.focus.as_deref() == Some("title")
    });
    let saved = h
        .until("the old card's text on the server", || async {
            let c = client.get(&old).await.ok()?;
            (c.body == "typed text").then_some(c)
        })
        .await;
    assert_eq!(saved.title, "old");
}

/// Ctrl-N while the search box has focus.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_n_in_the_search_box_opens_a_new_card() {
    let Some(h) = harness!("ctrl_n_in_search") else {
        return;
    };
    h.wait_for("the window", |s| s.element("new").is_some());
    h.open_search();
    h.wait_for("the search box focused", |s| {
        s.focus.as_deref() == Some("search")
    });

    h.key("ctrl+n");

    h.wait_for("a new card open with the title focused", |s| {
        s.open.is_some() && s.focus.as_deref() == Some("title")
    });
}

/// Clicking a list entry leaves keyboard focus on `<body>` (the entry is not focusable), so
/// this is the everyday way to hit the nothing-focused case with a card open.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_n_after_clicking_a_card_in_the_list_opens_a_new_card() {
    let Some(h) = harness!("ctrl_n_after_list_click") else {
        return;
    };
    let old = h.client().create("old", "text").await.unwrap();
    h.open_card_by_title("old");
    h.wait_for("the card open and the list gone", |s| {
        s.open.as_deref() == Some(&old) && s.element("overlay").is_none()
    });
    h.wait_for("nothing focused", |s| {
        s.focus.as_deref() == Some("tag:body")
    });

    h.key("ctrl+n");

    h.wait_for("a different card open with the title focused", |s| {
        s.open.as_deref().is_some_and(|id| id != old) && s.focus.as_deref() == Some("title")
    });
}
