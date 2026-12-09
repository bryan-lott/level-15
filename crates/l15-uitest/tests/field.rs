//! The field of index cards behind the editor, with a real window and real input.
mod common;

use common::{fillers, start_writing};
use l15_uitest::{contrast, harness, rgb};
use std::time::{Duration, Instant};

/// Cards B (zanzibar) and C (quokka) among a dozen fillers, and the empty card "Draft" to
/// write in. Returns (draft, b, c).
async fn setup(h: &l15_uitest::Harness) -> (String, String, String) {
    let client = h.client();
    fillers(&client, 12).await;
    let b = client
        .create(
            "Zanzibar notes",
            "The zanzibar archipelago grows cloves on small plantations",
        )
        .await
        .unwrap();
    let c = client
        .create(
            "Quokka sightings",
            "A quokka is a small marsupial found on Rottnest Island",
        )
        .await
        .unwrap();
    let a = client.create("Draft", "").await.unwrap();
    (a, b, c)
}

/// Typing a paragraph that mentions a word only card B has brings B to the foreground.
#[tokio::test(flavor = "multi_thread")]
async fn typing_a_word_from_card_b_brings_b_to_the_foreground() {
    let Some(h) = harness!("field_brings_b_forward") else {
        return;
    };
    let (a, b, _c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.wait_for("the draft open", |s| s.open.as_deref() == Some(&a));
    // Nothing to go on yet: the field is quiet, the cards are in the background.
    let s = h.wait_for("a quiet field of recent cards", |s| {
        s.cards().filter(|c| !c.front()).count() >= 5 && s.cards().all(|c| !c.front())
    });
    let own = |s: &l15_uitest::State| s.card(&a).is_none_or(|c| c.attr("leaving") == Some("true"));
    // The field was asked about before the draft was open; its answer for the draft drops it.
    let s = if own(&s) {
        s
    } else {
        h.wait_for("the open card gone from its own field", own)
    };
    assert!(own(&s), "the open card is not in its own field");

    h.type_text("I keep thinking about the zanzibar clove harvest");
    let t0 = Instant::now();

    let s = h.wait_for("B in the foreground", |s| {
        s.card(&b).is_some_and(|c| c.front())
    });
    eprintln!("B in the foreground {:?} after the last key", t0.elapsed());
    assert_eq!(
        s.card(&b).unwrap().slot(),
        0,
        "the only match is the nearest card"
    );
    assert!(s.card(&b).unwrap().depth() <= 0.4);
    // The editor still has what was typed (the field never took the keys).
    assert!(
        s.body
            .as_deref()
            .unwrap()
            .ends_with("zanzibar clove harvest"),
        "{:?}",
        s.body
    );
}

/// Clicking a card in the field opens it in the editor.
#[tokio::test(flavor = "multi_thread")]
async fn clicking_a_card_in_the_field_opens_it() {
    let Some(h) = harness!("field_click_opens") else {
        return;
    };
    let (_a, b, _c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.type_text("I keep thinking about the zanzibar clove harvest");
    h.wait_for("B in the foreground", |s| {
        s.card(&b).is_some_and(|c| c.front())
    });
    h.settle();

    h.click_card(&b);

    let s = h.wait_for("B open", |s| {
        s.open.as_deref() == Some(&b) && s.title.as_deref() == Some("Zanzibar notes")
    });
    assert!(
        s.body
            .as_deref()
            .is_some_and(|t| t.starts_with("The zanzibar archipelago")),
        "{:?}",
        s.body
    );
}

/// The link control inserts `[[B]]` at the caret without leaving the card, and the server's
/// backlinks of B then list the card being written.
#[tokio::test(flavor = "multi_thread")]
async fn the_link_control_inserts_a_link_and_b_gets_a_backlink() {
    let Some(h) = harness!("field_link_control") else {
        return;
    };
    let (a, b, c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.type_text("I keep thinking about the zanzibar clove harvest");
    h.wait_for("B in the foreground", |s| {
        s.card(&b).is_some_and(|c| c.front())
    });
    h.settle();

    h.click_for("link", &b);

    let s = h.wait_for("the link in the body", |s| {
        s.body
            .as_deref()
            .is_some_and(|t| t.contains(&format!("[[{b}]]")))
    });
    assert_eq!(
        s.open.as_deref(),
        Some(a.as_str()),
        "still in the same card"
    );
    assert!(
        s.body
            .as_deref()
            .unwrap()
            .starts_with("I keep thinking about the zanzibar clove harvest"),
        "the text typed is untouched: {:?}",
        s.body
    );
    let client = h.client();
    let backlinks = h
        .until("B's backlinks to list the draft", || async {
            let l = client.backlinks(&b).await.ok()?;
            l.contains(&a).then_some(l)
        })
        .await;
    assert_eq!(backlinks, vec![a.clone()]);
    // The card is marked as linked.
    h.wait_for("B marked as linked", |s| {
        s.card(&b).and_then(|c| c.attr("linked")) == Some("true")
    });

    // Ctrl-click does the same for another card, and does not open it. (The mouse is over the
    // field after the click, which froze it: take it away so the new ranking can show.)
    h.hover_editor();
    h.type_text(" and a quokka");
    h.wait_for("C in the field", |s| {
        s.card(&c)
            .is_some_and(|c| !c.attr("leaving").eq(&Some("true")))
    });
    h.settle();
    let card = h.state().unwrap().card(&c).unwrap().clone();
    h.ctrl_click_at(&card);
    let s = h.wait_for("the second link", |s| {
        s.body
            .as_deref()
            .is_some_and(|t| t.contains(&format!("[[{c}]]")))
    });
    assert_eq!(
        s.open.as_deref(),
        Some(a.as_str()),
        "ctrl-click does not open"
    );
}

/// Esc moves focus to the field; arrows walk the cards; Enter opens one.
#[tokio::test(flavor = "multi_thread")]
async fn escape_arrows_and_enter_work_the_field_from_the_keyboard() {
    let Some(h) = harness!("field_keyboard") else {
        return;
    };
    let (a, b, c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.type_text("zanzibar clove harvest and a quokka on the island");
    h.wait_for("B and C in the foreground", |s| {
        s.card(&b).is_some_and(|c| c.front()) && s.card(&c).is_some_and(|c| c.front())
    });
    let s = h.settle();
    let order = {
        let mut v: Vec<_> = s.cards().filter(|c| c.front()).collect();
        v.sort_by_key(|c| c.slot());
        v.iter().map(|c| c.id.clone().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(order.len(), 2, "{order:?}");

    h.key("Escape");

    let s = h.wait_for("the field focused on a card", |s| {
        s.focus.as_deref() == Some("field") && s.focused_card().is_some() && s.frozen()
    });
    assert_eq!(
        s.focused_card().unwrap().id.as_deref(),
        Some(order[0].as_str()),
        "the nearest card first"
    );
    assert!(s.frozen(), "the keyboard in the field freezes it");
    h.key("Right");
    h.wait_for("the second card focused", |s| {
        s.focused_card().and_then(|c| c.id.clone()).as_deref() == Some(order[1].as_str())
    });
    h.key("Left");
    h.wait_for("the first card focused again", |s| {
        s.focused_card().and_then(|c| c.id.clone()).as_deref() == Some(order[0].as_str())
    });
    h.key("Right");
    h.wait_for("the second card focused", |s| {
        s.focused_card().and_then(|c| c.id.clone()).as_deref() == Some(order[1].as_str())
    });

    h.key("Return");

    h.wait_for("the focused card open", |s| {
        s.open.as_deref() == Some(order[1].as_str())
    });
    assert_ne!(order[1], a);
}

/// From the field, `l` links the focused card, and typing sends the keys back to the editor.
#[tokio::test(flavor = "multi_thread")]
async fn in_the_field_l_links_and_typing_returns_to_the_editor() {
    let Some(h) = harness!("field_keyboard_link") else {
        return;
    };
    let (_a, b, _c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.type_text("a note on the zanzibar clove harvest");
    h.wait_for("B in the foreground", |s| {
        s.card(&b).is_some_and(|c| c.front())
    });
    h.settle();

    h.key("Escape");
    h.wait_for("the field focused", |s| s.focus.as_deref() == Some("field"));
    h.key("l");
    let s = h.wait_for("the link in the body", |s| {
        s.body
            .as_deref()
            .is_some_and(|t| t.ends_with(&format!("[[{b}]]")))
    });
    assert_eq!(
        s.focus.as_deref(),
        Some("field"),
        "linking leaves focus where it is"
    );

    // Typing a letter goes back to the editor, and the letter lands there.
    h.key("q");
    let s = h.wait_for("the editor focused with the letter", |s| {
        s.focus.as_deref() == Some("body")
            && !s.frozen()
            && s.body.as_deref().is_some_and(|t| t.ends_with("]]q"))
    });
    assert!(!s.frozen());

    // Esc in the field also goes back to the editor.
    h.key("Escape");
    h.wait_for("the field focused", |s| s.focus.as_deref() == Some("field"));
    h.key("Escape");
    h.wait_for("the editor focused", |s| s.focus.as_deref() == Some("body"));
}

/// Esc keeps doing nothing in the title field, and closes the search overlay.
#[tokio::test(flavor = "multi_thread")]
async fn escape_leaves_the_title_alone_and_closes_the_search_overlay() {
    let Some(h) = harness!("field_escape_elsewhere") else {
        return;
    };
    let (_a, _b, _c) = setup(&h).await;
    h.wait_for("the cards listed", |s| s.hits.len() >= 15);
    // `/` opens the search from a page with nothing focused; Enter opens the first hit.
    h.key("slash");
    h.wait_for("the overlay open", |s| s.element("search").is_some());
    h.wait_for("the search box focused", |s| {
        s.focus.as_deref() == Some("search")
    });
    h.type_text("Zanzibar");
    h.wait_for("the one hit", |s| {
        s.hit("Zanzibar notes").is_some()
            && s.elements.iter().filter(|e| e.test == "hit").count() == 1
    });
    h.key("Return");
    h.wait_for("the card open", |s| {
        s.title.as_deref() == Some("Zanzibar notes")
    });
    assert!(h.state().unwrap().element("overlay").is_none());

    // Esc in the title field does what it did before: nothing.
    h.click("title");
    h.wait_for("the title focused", |s| s.focus.as_deref() == Some("title"));
    h.key("Escape");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        h.state().unwrap().focus.as_deref(),
        Some("title"),
        "Esc in the title does nothing"
    );

    // Ctrl-K opens the overlay from anywhere, and Esc closes it.
    h.open_search();
    h.wait_for("the search box focused", |s| {
        s.focus.as_deref() == Some("search")
    });
    h.key("Escape");
    h.wait_for("the overlay closed", |s| s.element("overlay").is_none());
    h.key("ctrl+k");
    h.wait_for("the overlay open", |s| s.element("overlay").is_some());
    h.key("ctrl+k");
    h.wait_for("the overlay toggled closed", |s| {
        s.element("overlay").is_none()
    });
}

/// While the mouse is over the field nothing moves: an update that arrives meanwhile is
/// held, and shown when the mouse leaves.
#[tokio::test(flavor = "multi_thread")]
async fn hovering_the_field_freezes_it_until_the_mouse_leaves() {
    let Some(h) = harness!("field_hover_freezes") else {
        return;
    };
    let (_a, b, c) = setup(&h).await;
    start_writing(&h, "Draft");
    h.type_text("I saw a quokka near the beach today");
    h.wait_for("C in the foreground", |s| {
        s.card(&c).is_some_and(|c| c.front())
    });
    let before = h.settle();
    assert!(
        before
            .card(&b)
            .is_none_or(|b| b.attr("leaving") == Some("true"))
    );

    h.hover_card(&c);
    h.wait_for("the field frozen", |s| s.frozen());
    // A new paragraph about B: the ranking changes, but the field must not.
    h.type_text("\n\nthen the zanzibar clove harvest");
    h.wait_for("an update waiting", |s| s.queued());
    let held = h.state().unwrap().positions();
    assert_eq!(
        held,
        before.positions(),
        "nothing moved when the update arrived"
    );
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1500) {
        let s = h.state().unwrap();
        assert_eq!(
            s.positions(),
            held,
            "a card moved while the mouse was over the field"
        );
        assert!(s.card(&b).is_none(), "a new card appeared while frozen");
        std::thread::sleep(Duration::from_millis(40));
    }

    h.hover_editor();

    let s = h.wait_for("the field thawed with B in front", |s| {
        !s.frozen() && !s.queued() && s.card(&b).is_some_and(|c| c.front())
    });
    assert_ne!(s.positions(), held);
}

/// A screenshot for the operator: the field with the editor over it.
#[tokio::test(flavor = "multi_thread")]
async fn screenshot_of_the_field_with_the_editor_over_it() {
    let Some(h) = harness!("field_screenshot") else {
        return;
    };
    let client = h.client();
    let notes: [(&str, &str); 26] = [
        (
            "Sourdough starter",
            "Feed the starter twice a day with flour and water; a warm kitchen makes it rise faster and sour.",
        ),
        (
            "Rust lifetimes",
            "A lifetime names how long a borrow of a value stays valid; the borrow checker compares them at compile time.",
        ),
        (
            "Index cards",
            "Zettelkasten notes live on index cards: one idea per card, linked to the cards it connects with.",
        ),
        (
            "Garden plan",
            "Plant tomatoes and basil in the south bed, beans along the fence, and keep compost near the shed.",
        ),
        (
            "Loro CRDT",
            "A CRDT document merges edits from every replica without a server deciding the order of keystrokes.",
        ),
        (
            "Bike repair",
            "Check the chain for wear, grease the derailleur and true the rear wheel before the long ride.",
        ),
        (
            "Coffee brewing",
            "Grind fresh, water just off the boil, a four minute pour over; weigh the beans every time.",
        ),
        (
            "Reading list",
            "Notes from the book on memory and attention: spaced repetition beats rereading the same chapter.",
        ),
        (
            "Travel Lisbon",
            "Trams, tiled walls and custard tarts; stay near Alfama and walk the hills in the early morning.",
        ),
        (
            "BM25 ranking",
            "BM25 scores a document by term frequency and rarity of each query word, with length normalisation.",
        ),
        (
            "Weekly review",
            "Every Friday read the open cards, link the loose ones and decide what to write next week.",
        ),
        (
            "Piano practice",
            "Slow hands separate, then together; a metronome at sixty and one hard bar until it is easy.",
        ),
        (
            "Home network",
            "The router hands out addresses, the switch carries the cables and the printer keeps losing its address.",
        ),
        (
            "Soup recipes",
            "Onion, carrot, celery and a bay leaf; simmer the stock for an hour and season at the very end.",
        ),
        (
            "Local first",
            "Software that keeps working offline and syncs later: the data lives on the device, not on a server.",
        ),
        (
            "Moving house",
            "Book the van early, label every box by room and keep the kettle and the tools in the car.",
        ),
        (
            "Photography",
            "Shoot in the hour after sunrise; expose for the highlights and raise the shadows later.",
        ),
        (
            "Chess openings",
            "Control the centre, develop the knights before the bishops and castle before the middlegame starts.",
        ),
        (
            "Budget",
            "Fixed costs first, then savings, then everything else; check the numbers on the first of the month.",
        ),
        (
            "Linux desktop",
            "The compositor draws windows, the shell launches programs and the notes app opens in a floating window.",
        ),
        (
            "Marathon plan",
            "Long run on Sunday, easy miles on Tuesday and Thursday, rest on Friday and taper three weeks out.",
        ),
        (
            "Interview notes",
            "Ask about the team, the on-call rotation and how decisions about the architecture actually get made.",
        ),
        (
            "Bread recipes",
            "Flour, water, salt and a long cold rise in the fridge give a crust that crackles when it cools.",
        ),
        (
            "Sleep",
            "Same time every night, no screens in the last hour and a cool dark room; coffee before noon only.",
        ),
        (
            "Typography",
            "Set body text at sixty five characters a line with generous leading; use one family and two weights.",
        ),
        (
            "Card field idea",
            "Cards that match what you are writing sit in front and the rest recede: a field of index cards behind the editor.",
        ),
    ];
    // Real cards are a few sentences: some short, some close to the 600 character limit.
    const MORE: [&str; 4] = [
        "I wrote this down after a long conversation, and the details are still fresh enough to be useful.",
        "The main point is to keep it small: one idea, in plain words, with a pointer to the next card.",
        "Later I want to link this to the cards on the same subject and see which ones turn out to be related.",
        "If the card grows past a few paragraphs it is really two ideas, and the right thing is to split it.",
    ];
    for (i, (t, b)) in notes.into_iter().enumerate() {
        let b = format!("{b} {}", MORE[..1 + i % 4].join(" "));
        let b = b.as_str();
        client.create(t, b).await.unwrap();
    }
    let draft = client.create("Writing about notes", "").await.unwrap();
    start_writing(&h, "Writing about notes");
    h.wait_for("the draft open", |s| s.open.as_deref() == Some(&draft));
    h.type_text(
        "Index cards and linked notes keep my ideas findable: each card holds one idea, and a good \
         ranking shows the cards that connect with what I am writing now, so the sourdough, the \
         garden plan and the weekly review notes stay at hand while I write about the editor.",
    );
    h.wait_for("a few cards in the foreground", |s| {
        s.cards().filter(|c| c.front()).count() >= 3
    });
    h.hover_editor();
    h.wait_for("the field thawed", |s| !s.frozen() && !s.queued());
    let s = h.settle();
    let front = s.cards().filter(|c| c.front()).count();
    let back = s
        .cards()
        .filter(|c| !c.front() && c.attr("leaving") != Some("true"))
        .count();
    eprintln!("screenshot field: {front} in front, {back} behind");
    let png = h.artifact("field-with-editor.png");
    assert!(h.screenshot(&png), "needs ImageMagick's `import`");
    eprintln!("screenshot: {}", png.display());
}

/// The body counter turns red past 600 visible characters, and everything typed is still saved.
#[tokio::test(flavor = "multi_thread")]
async fn typing_past_600_visible_characters_turns_the_counter_red_and_saves_everything() {
    let Some(h) = harness!("counter_over_limit") else {
        return;
    };
    let client = h.client();
    let a = client.create("Long card", "").await.unwrap();
    start_writing(&h, "Long card");
    h.wait_for("a quiet counter", |s| {
        s.element("count").and_then(|c| c.attr("level")) == Some("count")
    });
    let text = "abcdefgh ".repeat(72); // 647 visible characters once the last space is trimmed
    h.type_text(&text);
    let s = h.wait_for("the counter red with the overflow", |s| {
        s.element("count")
            .is_some_and(|c| c.attr("level") == Some("count over") && c.text.contains("+47"))
    });
    assert!(
        s.element("count").unwrap().text.starts_with("647 / 600"),
        "{:?}",
        s.element("count").map(|c| &c.text)
    );
    let saved = h
        .until("all of it on the server", || async {
            let c = client.get(&a).await.ok()?;
            (c.body == text).then_some(c)
        })
        .await;
    assert_eq!(saved.body.len(), text.len(), "nothing was truncated");
}

// ---- whole cards, ruled lines, reduced motion ------------------------------------------------

/// About `n` characters of plain prose (words of ordinary length, single spaces, ending in a
/// whole word), starting with `lead`.
fn prose(lead: &str, n: usize) -> String {
    const WORDS: [&str; 16] = [
        "the",
        "garden",
        "needs",
        "water",
        "every",
        "morning",
        "and",
        "a",
        "little",
        "shade",
        "when",
        "summer",
        "afternoons",
        "turn",
        "unusually",
        "hot",
    ];
    let mut s = lead.to_string();
    let mut i = 0;
    while s.chars().count() < n {
        s.push(' ');
        s.push_str(WORDS[i % WORDS.len()]);
        i += 1;
    }
    let mut s: String = s.chars().take(n - 1).collect();
    s.push('.');
    s
}

/// Foreground cards show their whole body; one over 600 visible characters shows the first 600
/// and "…"; a card in the background shows at most two lines of it. Every foreground body fits
/// inside its card.
#[tokio::test(flavor = "multi_thread")]
async fn foreground_cards_show_their_whole_body_and_background_cards_a_line_or_two() {
    let opts = l15_uitest::Options {
        metrics: true,
        ..Default::default()
    };
    let Some(h) = harness!("field_whole_cards", opts) else {
        return;
    };
    let client = h.client();
    fillers(&client, 8).await;
    // Exactly 600 visible characters: shown whole. 700: cut at 600 and an ellipsis.
    let whole = prose("Wombat burrows", 600);
    assert_eq!(whole.chars().count(), 600);
    let long = prose("Narwhal tusks", 700);
    let w = client.create("Wombat card", &whole).await.unwrap();
    let n = client.create("Narwhal card", &long).await.unwrap();
    client.create("Draft", "").await.unwrap();
    start_writing(&h, "Draft");
    h.type_text("Today I read about the wombat burrows and the narwhal tusks, near the compost soil mulch and seedlings");
    let s = h.wait_for("both cards in front, measured", |s| {
        [&w, &n]
            .iter()
            .all(|id| s.card(id).is_some_and(|c| c.front() && c.m.is_some()))
    });
    drop(s);
    h.hover_editor();
    h.wait_for("the field thawed", |s| !s.frozen() && !s.queued());
    h.settle();
    // The typing may still be taking effect in the app: wait for the whole picture, front and back.
    let s = h.wait_for("front and background cards measured", |s| {
        [&w, &n]
            .iter()
            .all(|id| s.card(id).is_some_and(|c| c.front() && c.m.is_some()))
            && s.cards()
                .any(|c| !c.front() && c.attr("leaving") != Some("true") && c.m.is_some())
    });
    let mw = s.card(&w).unwrap().m.clone().unwrap();
    let mn = s.card(&n).unwrap().m.clone().unwrap();
    assert_eq!(mw.body, whole, "a 600 character card is shown whole");
    let cut: String = long.chars().take(600).collect();
    assert_eq!(mn.body, format!("{cut}…"), "600 characters and an ellipsis");
    for (name, m) in [("whole", &mw), ("long", &mn)] {
        assert!(
            m.room >= 0.0,
            "{name}: the text overflows its card by {}px",
            -m.room
        );
        assert!(m.lines.len() >= 6, "{name}: {} lines", m.lines.len());
        // The size at 1280 wide: eprintln for the operator's report.
        eprintln!(
            "{name}: {} lines, font {:.1}px, {:.1}px to spare, card {}x{}",
            m.lines.len(),
            m.font,
            m.room,
            m.w,
            m.h
        );
        assert!(m.font >= 7.0, "{name}: font {}px", m.font);
    }
    // Background cards: at most two lines.
    let back: Vec<_> = s
        .cards()
        .filter(|c| !c.front() && c.attr("leaving") != Some("true"))
        .filter_map(|c| c.m.as_ref())
        .collect();
    assert!(!back.is_empty());
    for m in back {
        assert!(m.ch <= 2.0 * m.lh + 0.5, "{}px tall, line {}", m.ch, m.lh);
    }
}

/// Cards are drawn like the rest of the app, not as index cards: an opaque flat panel with a
/// visible border that stands apart from the backdrop, and a title set apart from the body by a
/// rule. Front and back cards alike.
#[tokio::test(flavor = "multi_thread")]
async fn cards_are_app_panels_with_the_title_set_apart() {
    let Some(h) = harness!("field_look") else {
        return;
    };
    let client = h.client();
    fillers(&client, 12).await;
    client.create("Draft", "").await.unwrap();
    start_writing(&h, "Draft");
    h.type_text("compost soil mulch and seedlings for the beds");
    let s = h.wait_for("front and back cards", |s| {
        s.cards().any(|c| c.front()) && s.cards().any(|c| !c.front())
    });
    for c in s.cards().filter(|c| c.attr("leaving") != Some("true")) {
        let l = c.look.as_ref().expect("card look");
        let who = format!("{} card {:?}", c.attr("tier").unwrap_or("?"), c.id);
        assert_eq!(
            l.face_image, "none",
            "{who}: a picture on the face (index-card paper?)"
        );
        assert!(!l.face.contains("0)"), "{who}: transparent face {}", l.face);
        assert!(
            contrast(&l.face, &l.field) >= 1.15,
            "{who}: face {} too close to the field {}",
            l.face,
            l.field
        );
        assert!(l.border_px >= 1.0, "{who}: border {}px", l.border_px);
        assert!(
            contrast(&l.border, &l.face) >= 1.5,
            "{who}: border {} lost on the face {}",
            l.border,
            l.face
        );
        assert!(l.title_rule_px >= 1.0, "{who}: no rule under the title");
        assert!(
            contrast(&l.title, &l.face) >= 7.0,
            "{who}: title {} on {}",
            l.title,
            l.face
        );
        assert!(
            contrast(&l.body, &l.face) >= 4.5,
            "{who}: body {} on {}",
            l.body,
            l.face
        );
    }
    // The front is brighter than the back, so depth still reads.
    let face = |front: bool| {
        let c = s.cards().find(|c| c.front() == front).unwrap();
        rgb(&c.look.as_ref().unwrap().face).iter().sum::<f64>()
    };
    assert!(face(true) > face(false));
}

/// With animations off in the desktop settings the page matches `prefers-reduced-motion` and no
/// card has a transition; with them on, cards slide for the whole `--move`.
#[tokio::test(flavor = "multi_thread")]
async fn reduced_motion_turns_the_cards_transition_off() {
    let still = l15_uitest::Options {
        reduced_motion: true,
        ..Default::default()
    };
    let Some(h) = harness!("field_reduced_motion", still) else {
        return;
    };
    let client = h.client();
    fillers(&client, 6).await;
    client.create("Draft", "").await.unwrap();
    start_writing(&h, "Draft");
    let s = h.wait_for("cards in the field", |s| s.cards().count() >= 3);
    assert!(s.reduced_motion, "the page does not see reduced motion");
    for c in s.cards() {
        assert_eq!(c.transition, "0s", "card {:?}", c.id);
    }
    drop(h);
    let Some(h) = harness!("field_normal_motion") else {
        return;
    };
    let client = h.client();
    fillers(&client, 6).await;
    client.create("Draft", "").await.unwrap();
    start_writing(&h, "Draft");
    let s = h.wait_for("cards in the field", |s| s.cards().count() >= 3);
    assert!(!s.reduced_motion);
    for c in s.cards() {
        assert!(
            c.transition.split(',').all(|d| d.trim() == "0.4s"),
            "card {:?}: {}",
            c.id,
            c.transition
        );
    }
}

/// Typing without a pause for longer than the maximum re-rank interval (1.5 s) loses no keystroke, and
/// once typing stops the field catches up: the card the text is about comes to the front.
#[tokio::test(flavor = "multi_thread")]
async fn typing_through_a_due_rerank_loses_nothing_and_the_field_follows_afterwards() {
    let Some(h) = harness!("field_typing_through") else {
        return;
    };
    let client = h.client();
    fillers(&client, 6).await;
    let a = client
        .create("Wombat card", &prose("Wombat burrows", 200))
        .await
        .unwrap();
    client.create("Draft", "").await.unwrap();
    start_writing(&h, "Draft");
    // About 4 seconds of typing at xdotool's pace: a re-rank is due at least twice meanwhile.
    let text = "wombat burrows ".repeat(20);
    h.type_text(&text);
    let s = h.wait_for("every keystroke in the editor", |s| {
        s.body.as_deref() == Some(text.as_str())
    });
    assert_eq!(s.body.as_deref(), Some(text.as_str()));
    h.wait_for("the wombat card in front after typing stops", |s| {
        s.card(&a).is_some_and(|c| c.front())
    });
}
