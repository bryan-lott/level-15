//! `GET /related?text=..&exclude=<id>&limit=<n>[&include_body=1]` -> `[{id, title, snippet, score[, body]}, ...]`, the cards that
//! best connect to `text` (typically what the user is writing), best first. An OR search: any
//! word may match, rarer and more words rank higher. `exclude` (usually the card being edited)
//! never appears. `limit` defaults to 10 and is clamped to 1..=50. `text` over 4 KiB is a 400.
use crate::{ApiError, AppState, load_card};
use axum::{
    Json,
    extract::{Query, State},
};
use l15_core::BODY_LIMIT;
use l15_store::related_words;
use serde::Deserialize;
use serde_json::{Value, json};

/// Largest `text`, in bytes.
pub const MAX_TEXT: usize = 4096;
/// Characters of body in a snippet.
pub const SNIPPET_CHARS: usize = 160;
/// Characters of context kept before the first matching word.
const LEAD_CHARS: usize = 40;

#[derive(Deserialize)]
pub struct Params {
    pub text: String,
    #[serde(default)]
    pub exclude: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// `1` or `true`: each hit also carries `body`, the card's visible text cut at
    /// [`BODY_LIMIT`] characters (see `l15_core::visible_excerpt`).
    #[serde(default)]
    pub include_body: Option<String>,
}

fn default_limit() -> usize {
    10
}

pub async fn handler(
    State(st): State<AppState>,
    Query(p): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    if p.text.len() > MAX_TEXT {
        return Err(ApiError::BadRequest(format!(
            "text is over {MAX_TEXT} bytes"
        )));
    }
    let limit = p.limit.clamp(1, 50);
    let with_body = matches!(p.include_body.as_deref(), Some("1" | "true"));
    let words = related_words(&p.text);
    let mut out = Vec::new();
    for hit in st.store.related(&p.text, &p.exclude, limit).await? {
        // A card can vanish between the search and the load; skip it rather than fail.
        if let Some(card) = load_card(st.store.as_ref(), &hit.id).await? {
            let mut item = json!({
                "id": hit.id,
                "title": card.title(),
                "snippet": snippet(&card.body(), &words),
                "score": hit.score,
            });
            if with_body {
                item["body"] = json!(l15_core::visible_excerpt(&card.body(), BODY_LIMIT));
            }
            out.push(item);
        }
    }
    Ok(Json(Value::Array(out)))
}

/// About [`SNIPPET_CHARS`] characters of `body` around its first word that is one of `words`
/// (lowercase), whitespace runs collapsed to one space, cut on character boundaries, with `…`
/// marking each cut end. With no literal match (the store may match stems) it is the start of
/// the body.
pub fn snippet(body: &str, words: &[String]) -> String {
    let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = text.chars().collect();
    let mut hit = 0;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect::<String>().to_lowercase();
        if words.contains(&word) {
            hit = start;
            break;
        }
    }
    let mut from = hit.saturating_sub(LEAD_CHARS);
    if from > 0 && chars[from - 1] != ' ' {
        // Landed inside a word (the text has single spaces only): start at the next word, which
        // is no later than the match; if the match is glued to the word before it (`a-needle`),
        // at the start of that word instead.
        from = (from..=hit)
            .find(|&i| chars[i - 1] == ' ')
            .or_else(|| (1..from).rev().find(|&i| chars[i - 1] == ' '))
            .unwrap_or(0);
    }
    let to = (from + SNIPPET_CHARS).min(chars.len());
    let mut s = String::new();
    if from > 0 {
        s.push('…');
    }
    s.extend(&chars[from..to]);
    if to < chars.len() {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn short_body_is_whole() {
        assert_eq!(
            snippet("hello  big\nworld", &w(&["big"])),
            "hello big world"
        );
        assert_eq!(snippet("", &w(&["big"])), "");
    }

    #[test]
    fn long_body_is_centred_on_the_first_match() {
        let body = format!("{}needle {}needle", "aaa ".repeat(30), "bbb ".repeat(80));
        let s = snippet(&body, &w(&["needle"]));
        // 40 chars of lead, then the word, 160 chars in all, a mark on each cut end.
        assert_eq!(s.chars().count(), SNIPPET_CHARS + 2);
        assert!(
            s.starts_with(&format!("…{}needle", "aaa ".repeat(10))),
            "{s}"
        );
        assert!(s.ends_with('…'));
        assert_eq!(s.matches("needle").count(), 1);
    }

    #[test]
    fn a_long_lead_never_starts_in_the_middle_of_a_word() {
        // Whatever the offset of the match, the cut lands on a word: every snippet's first word
        // is a whole one.
        for pad in 0..12 {
            let words: Vec<String> = (0..40).map(|i| format!("word{i:02}")).collect();
            let body = format!("{}{} needle tail", "q".repeat(pad), words.join(" "));
            let s = snippet(&body, &w(&["needle"]));
            let first = s.trim_start_matches('…').split(' ').next().unwrap();
            assert!(
                first.starts_with("word") && first.len() == 6 || first.starts_with('q'),
                "pad {pad}: {s}"
            );
            assert!(s.contains("needle"), "pad {pad}");
        }
        let body = format!("{}needle tail", "ab cd ef ".repeat(30));
        let s = snippet(&body, &w(&["needle"]));
        let first = s.trim_start_matches('…').split(' ').next().unwrap();
        assert!(["ab", "cd", "ef"].contains(&first), "{s}");
    }

    #[test]
    fn a_match_glued_to_a_long_word_starts_at_that_words_start() {
        let body = format!("start {}-needle tail", "x".repeat(60));
        let s = snippet(&body, &w(&["needle"]));
        assert!(s.starts_with("…xxxx"), "{s}");
        assert!(s.contains("-needle tail"), "{s}");
        // With no word break before the match at all, it starts at the beginning of the body.
        let body = format!("{}-needle tail", "x".repeat(60));
        let s = snippet(&body, &w(&["needle"]));
        assert!(s.starts_with("xxxx"), "{s}");
    }

    #[test]
    fn a_match_near_the_start_has_no_leading_mark() {
        let body = format!("x needle {}", "b".repeat(300));
        let s = snippet(&body, &w(&["needle"]));
        assert!(s.starts_with("x needle b"));
        assert!(s.ends_with('…'));
        assert_eq!(s.chars().count(), SNIPPET_CHARS + 1);
    }

    #[test]
    fn a_match_at_the_end_has_no_trailing_mark() {
        let body = format!("{} needle", "bbb ".repeat(75));
        let s = snippet(&body, &w(&["needle"]));
        assert!(s.starts_with('…'));
        assert!(s.ends_with("needle"));
    }

    #[test]
    fn matching_is_case_insensitive_and_whole_word() {
        let body = format!("needles {} Needle tail", "b ".repeat(60));
        let s = snippet(&body, &w(&["needle"]));
        assert!(s.starts_with('…'), "skipped 'needles', found 'Needle': {s}");
        assert!(s.contains("Needle tail"));
    }

    #[test]
    fn no_match_is_the_start_of_the_body() {
        let body = "c".repeat(300);
        let s = snippet(&body, &w(&["needle"]));
        assert_eq!(s, format!("{}…", "c".repeat(SNIPPET_CHARS)));
    }

    #[test]
    fn multibyte_text_is_cut_on_char_boundaries() {
        let body = format!("{} été {}", "éé ".repeat(40), "日本 ".repeat(100));
        let s = snippet(&body, &w(&["été"]));
        assert!(s.contains("été"));
        assert_eq!(s.chars().count(), SNIPPET_CHARS + 2);
        let s = snippet(&"日".repeat(500), &[]);
        assert_eq!(s.chars().count(), SNIPPET_CHARS + 1);
    }
}
