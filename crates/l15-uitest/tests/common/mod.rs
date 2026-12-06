//! Shared fixtures for the field tests.
#![allow(dead_code)] // each test file uses a different part
use l15_uitest::{Client, Harness};

/// `n` cards that share only common garden words, so a paragraph without those words matches
/// none of them. Returns their ids.
pub async fn fillers(c: &Client, n: usize) -> Vec<String> {
    let mut ids = vec![];
    for i in 0..n {
        ids.push(
            c.create(
                &format!("Filler {i}"),
                &format!("compost soil mulch and seedlings, bed number {i}"),
            )
            .await
            .unwrap(),
        );
    }
    ids
}

/// Open the card titled `title`, click into its body and wait for the caret to be there.
pub fn start_writing(h: &Harness, title: &str) {
    h.open_card_by_title(title);
    h.wait_for("the editor", |s| s.element("body").is_some());
    h.click("body");
    h.wait_for("the body focused", |s| s.focus.as_deref() == Some("body"));
    h.key("ctrl+End");
}
