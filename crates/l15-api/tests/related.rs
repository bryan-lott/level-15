mod common;
use axum::http::StatusCode;
use common::*;
use serde_json::json;
use std::time::Instant;

/// Percent-encode everything but unreserved characters.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn ranks_by_words_matched_and_returns_title_and_snippet() {
    let (app, _) = app().await;
    let rare = create(
        &app,
        "Quasar notes",
        "Some filler first. A quasar is bright.",
    )
    .await;
    let common = create(&app, "Gardening", "Plants need water, far away from light.").await;
    create(&app, "Unrelated", "Nothing shared here at all.").await;
    // Gardening shares three words (water, far, away), Quasar notes one.
    let text = "Writing about water, and a quasar far away.";
    let (s, mut v) = get_json(&app, &format!("/related?text={}", enc(text))).await;
    assert_eq!(s, StatusCode::OK);
    // Each hit carries its relevance score (the desktop maps it to depth): positive, best first.
    let scores: Vec<f64> = v
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|h| {
            h.as_object_mut()
                .unwrap()
                .remove("score")
                .unwrap()
                .as_f64()
                .unwrap()
        })
        .collect();
    assert_eq!(scores.len(), 2, "{v}");
    assert!(scores[0] > scores[1] && scores[1] > 0.0, "{scores:?}");
    assert_eq!(
        v,
        json!([
            {"id": common, "title": "Gardening", "snippet": "Plants need water, far away from light."},
            {"id": rare, "title": "Quasar notes", "snippet": "Some filler first. A quasar is bright."},
        ])
    );
}

#[tokio::test]
async fn include_body_adds_the_cards_visible_text_cut_at_600_characters() {
    let (app, _) = app().await;
    let short = create(&app, "Short", "# Head\n\nSome **bold** quasar words.").await;
    let long = create(&app, "Long", &format!("quasar {}", "x".repeat(700))).await;
    // Off by default: the body is not sent unless asked for.
    let (_, v) = get_json(&app, "/related?text=quasar").await;
    assert!(v[0].get("body").is_none(), "{v}");
    let (s, v) = get_json(&app, "/related?text=quasar&include_body=1").await;
    assert_eq!(s, StatusCode::OK);
    let body_of = |id: &str| {
        v.as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == id)
            .map(|h| h["body"].as_str().unwrap().to_string())
            .unwrap()
    };
    assert_eq!(body_of(&short), "Head Some bold quasar words.");
    let long_body = body_of(&long);
    assert_eq!(
        long_body.chars().count(),
        601,
        "600 characters and an ellipsis"
    );
    assert!(long_body.starts_with("quasar xxx") && long_body.ends_with("x…"));
    let (_, v) = get_json(&app, "/related?text=quasar&include_body=0").await;
    assert!(v[0].get("body").is_none());
}

#[tokio::test]
async fn exclude_hides_the_card_being_edited() {
    let (app, _) = app().await;
    let me = create(&app, "Me", "quasar quasar quasar").await;
    let other = create(&app, "Other", "a quasar").await;
    let uri = format!("/related?text=quasar&exclude={me}");
    let (s, v) = get_json(&app, &uri).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [other.as_str()]
    );
    let (_, v) = get_json(&app, "/related?text=quasar").await;
    assert_eq!(v.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn limit_defaults_to_10_and_is_clamped_to_1_through_50() {
    let (app, _) = app().await;
    for i in 0..60 {
        create(&app, &format!("Card {i}"), "shared quasar").await;
    }
    let n = |v: serde_json::Value| v.as_array().unwrap().len();
    let (_, v) = get_json(&app, "/related?text=quasar").await;
    assert_eq!(n(v), 10);
    let (_, v) = get_json(&app, "/related?text=quasar&limit=3").await;
    assert_eq!(n(v), 3);
    let (_, v) = get_json(&app, "/related?text=quasar&limit=0").await;
    assert_eq!(n(v), 1);
    let (_, v) = get_json(&app, "/related?text=quasar&limit=50").await;
    assert_eq!(n(v), 50);
    let (_, v) = get_json(&app, "/related?text=quasar&limit=51").await;
    assert_eq!(n(v), 50);
    let (_, v) = get_json(&app, "/related?text=quasar&limit=100000").await;
    assert_eq!(n(v), 50);
    let (s, _) = get_json(&app, "/related?text=quasar&limit=-1").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn text_is_required_capped_at_4_kib_and_may_be_empty() {
    let (app, _) = app().await;
    create(&app, "Card", "quasar").await;
    let (s, _) = get_json(&app, "/related").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let at_cap = format!("quasar{}", " ".repeat(4096 - 6));
    let (s, v) = get_json(&app, &format!("/related?text={}", enc(&at_cap))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v.as_array().unwrap().len(), 1);
    let over = format!("quasar{}", " ".repeat(4096 - 5));
    let (s, _) = get_json(&app, &format!("/related?text={}", enc(&over))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Nothing usable in the text: no cards, not every card.
    for t in ["", "%20", "a%20the%20of"] {
        let (s, v) = get_json(&app, &format!("/related?text={t}")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v, json!([]), "text {t:?}");
    }
}

/// Deterministic pseudo-prose: a few thousand distinct words with a skewed frequency.
fn prose(seed: &mut u64, words: usize) -> String {
    const SYL: [&str; 12] = [
        "ka", "lo", "mi", "ra", "te", "vu", "zo", "ni", "pa", "se", "du", "fi",
    ];
    let mut out = Vec::with_capacity(words);
    for _ in 0..words {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let r = (*seed >> 33) as usize;
        // Squaring skews toward low numbers, so some words are common and most are rare.
        let n = (r % 1700) * (r % 1700) / 1700 + r % 7;
        out.push(format!(
            "{}{}{}x",
            SYL[n % 12],
            SYL[(n / 12) % 12],
            SYL[(n / 144) % 12]
        ));
    }
    out.join(" ")
}

#[tokio::test]
async fn answers_a_paragraph_over_2000_cards_fast_enough_to_run_while_typing() {
    let (app, _) = app().await;
    let mut seed = 7;
    for i in 0..2000 {
        let body = prose(&mut seed, 60);
        create(&app, &format!("Card {i}"), &body).await;
    }
    let paragraph = prose(&mut seed, 300);
    assert!(paragraph.len() < 4096, "{} bytes", paragraph.len());
    let uri = format!("/related?text={}", enc(&paragraph));
    // Budget: 50 ms in release, 250 ms in a debug build. Best of 3 absorbs a scheduler hiccup.
    let budget = if cfg!(debug_assertions) { 250 } else { 50 };
    let mut best = u128::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let (s, v) = get_json(&app, &uri).await;
        best = best.min(t.elapsed().as_millis());
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v.as_array().unwrap().len(), 10, "paragraph found no cards");
    }
    eprintln!("related over 2000 cards, 300-word paragraph: {best} ms (budget {budget} ms)");
    assert!(best < budget, "{best} ms, budget {budget} ms");
}
