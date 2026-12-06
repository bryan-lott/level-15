//! Core types for level-15.
//!
//! A [`Card`] is a Loro CRDT document: the body is the text `"body"` (Markdown), the title the
//! last-writer-wins value `"title"` in the map `"meta"` (older cards: the text `"title"`).
//! Every local edit is committed immediately, so [`Card::export_since`] always includes it.
//! [`Card::body_cursor`] gives body positions that survive merges (for editors).
//! [`links`] extracts the `[[wiki-link]]` card ids a body refers to (used for backlinks).

use anyhow::Result;
use loro::cursor::{Cursor, Side};
use loro::{ExportMode, LoroDoc, LoroValue, ValueOrContainer, VersionVector};

/// A stable position in a card's body; see [`Card::body_cursor`]. Wraps a Loro cursor
/// anchored just after a char, or `None` for the start of the body.
#[derive(Debug, Clone)]
pub struct BodyCursor(Option<Cursor>);

pub struct Card {
    doc: LoroDoc,
}

impl Card {
    /// An empty card; `peer` must be unique per writer (it identifies who made each op).
    pub fn new(peer: u64) -> Self {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer).expect("valid peer id");
        Card { doc }
    }

    /// Rebuild a card from update/snapshot blobs in any order; duplicates are harmless.
    pub fn from_updates(peer: u64, updates: &[Vec<u8>]) -> Result<Card> {
        let mut c = Card::new(peer);
        for b in updates {
            c.import(b)?;
        }
        Ok(c)
    }

    /// The `"title"` value of the `"meta"` map; cards written before it existed fall back to
    /// their legacy root text `"title"`.
    pub fn title(&self) -> String {
        match self.doc.get_map("meta").get("title") {
            Some(ValueOrContainer::Value(LoroValue::String(s))) => s.to_string(),
            _ => self.doc.get_text("title").to_string(),
        }
    }

    pub fn body(&self) -> String {
        self.doc.get_text("body").to_string()
    }

    /// Replace the whole title. Last writer wins: concurrent renames converge to one of them
    /// (a text CRDT would keep both inserts). Setting it migrates a legacy card.
    pub fn set_title(&mut self, s: &str) -> Result<()> {
        self.doc.get_map("meta").insert("title", s)?;
        self.doc.commit();
        Ok(())
    }

    /// Insert into the body at `pos` (Unicode chars).
    pub fn insert(&mut self, pos: usize, s: &str) -> Result<()> {
        self.doc.get_text("body").insert(pos, s)?;
        self.doc.commit();
        Ok(())
    }

    /// Delete `len` chars of the body starting at `pos` (Unicode chars).
    pub fn delete(&mut self, pos: usize, len: usize) -> Result<()> {
        self.doc.get_text("body").delete(pos, len)?;
        self.doc.commit();
        Ok(())
    }

    /// A stable body position for char index `pos` that follows its logical spot through
    /// merged edits (see [`Card::cursor_pos`]). It sticks to the char before it, so text
    /// inserted exactly there lands after the cursor; at 0 it stays at the start.
    pub fn body_cursor(&self, pos: usize) -> Option<BodyCursor> {
        match pos.checked_sub(1) {
            Some(before) => self
                .doc
                .get_text("body")
                .get_cursor(before, Side::Right)
                .map(|c| BodyCursor(Some(c))),
            None => Some(BodyCursor(None)),
        }
    }

    /// The current char index of a [`Card::body_cursor`]; if its char was deleted, where it
    /// was. `None` if the cursor is not from this card.
    pub fn cursor_pos(&self, c: &BodyCursor) -> Option<usize> {
        let Some(c) = &c.0 else { return Some(0) };
        let at = self.doc.get_cursor_pos(c).ok()?.current;
        // A live anchor reports the char's index and the side of it the cursor is on.
        let pos = at.pos + usize::from(at.side == Side::Right);
        Some(pos.min(self.doc.get_text("body").len_unicode()))
    }

    pub fn version(&self) -> VersionVector {
        self.doc.oplog_vv()
    }

    /// Updates made after version `v` (an append-only blob for the store).
    pub fn export_since(&self, v: &VersionVector) -> Result<Vec<u8>> {
        Ok(self.doc.export(ExportMode::updates(v))?)
    }

    /// Merge an update or snapshot blob.
    pub fn import(&mut self, bytes: &[u8]) -> Result<()> {
        self.doc.import(bytes)?;
        Ok(())
    }

    /// Like [`import`](Self::import), and reports whether the blob is *complete*: `false` when
    /// some of its ops depend on history this card doesn't have, so Loro holds them back and
    /// they don't show in the card.
    pub fn import_complete(&mut self, bytes: &[u8]) -> Result<bool> {
        Ok(self.doc.import(bytes)?.pending.is_none())
    }

    /// The whole document as one blob (used by compaction).
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        Ok(self.doc.export(ExportMode::Snapshot)?)
    }

    pub fn links(&self) -> Vec<String> {
        links(&self.body())
    }
}

/// Card ids referenced as `[[id]]` or `[[id|label]]`, deduplicated in first-appearance order.
/// Links inside fenced code blocks (``` or ~~~) and inline code spans are ignored.
pub fn links(markdown: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut fence: Option<String> = None; // the opening fence marker while inside a block
    for line in markdown.lines() {
        let t = line.trim_start();
        let marker: String = t.chars().take_while(|&c| c == '`' || c == '~').collect();
        let is_fence =
            marker.len() >= 3 && marker.chars().all(|c| c == marker.chars().next().unwrap());
        match &fence {
            Some(open) => {
                // Close on a fence of the same char, at least as long, with nothing after it.
                if is_fence
                    && marker.starts_with(open.as_str())
                    && t[marker.len()..].trim().is_empty()
                {
                    fence = None;
                }
                continue;
            }
            None if is_fence => {
                fence = Some(marker);
                continue;
            }
            None => {}
        }
        for id in line_links(line) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// Offset just past the first backtick run of exactly `n` in `s` (no escapes inside code spans).
fn closing_run(s: &str, n: usize) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'`' {
            let len = s[i..].len() - s[i..].trim_start_matches('`').len();
            if len == n {
                return Some(i + len);
            }
            i += len;
        } else {
            i += 1;
        }
    }
    None
}

/// Wiki links in one line, skipping inline code spans (a run of N backticks closed by N).
fn line_links(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix('\\') {
            // Backslash escapes the next char (`\[[x]]`, `\``); a lone trailing one is literal.
            let mut chars = tail.chars();
            chars.next();
            rest = chars.as_str();
        } else if rest.starts_with('`') {
            let n = rest.len() - rest.trim_start_matches('`').len();
            match closing_run(&rest[n..], n) {
                Some(end) => rest = &rest[n + end..],
                None => rest = &rest[n..], // unclosed: the backticks are literal
            }
        } else if let Some(after) = rest.strip_prefix("[[") {
            match after.find("]]") {
                // A `[[` before the close means this one is unclosed; rescan from there.
                Some(end) if after[..end].contains("[[") => rest = after,
                Some(end) => {
                    let id = after[..end].split('|').next().unwrap_or("").trim();
                    if !id.is_empty() {
                        out.push(id.to_string());
                    }
                    rest = &after[end + 2..];
                }
                None => rest = after,
            }
        } else {
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    out
}

/// The Loro peer id for a new writer, from 64 random bits (e.g. a v4 UUID's first half).
/// Every writer (each server-side create, each client replica) needs its own peer id: two
/// writers sharing one would produce conflicting ops. The top bit is cleared so the id also fits
/// an `i64`, which is how peer ids round-trip through JSON in some Loro tooling.
pub fn peer_id(random: u64) -> u64 {
    random >> 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(from: &Card, to: &mut Card) {
        to.import(&from.export_since(&to.version()).unwrap())
            .unwrap();
    }

    #[test]
    fn import_complete_flags_updates_with_missing_dependencies() {
        let mut a = Card::new(1);
        a.insert(0, "one").unwrap();
        let v1 = a.version();
        a.insert(3, " two").unwrap();
        let v2 = a.version();
        a.insert(7, " three").unwrap();
        let (first, second, third) = (
            a.export_since(&Card::new(9).version()).unwrap(),
            a.export_since(&v1).unwrap(),
            a.export_since(&v2).unwrap(),
        );
        let mut b = Card::new(2);
        assert!(!b.import_complete(&third).unwrap(), "needs the middle edit");
        assert_eq!(b.body(), "");
        assert!(b.import_complete(&first).unwrap());
        assert!(b.import_complete(&second).unwrap());
        assert_eq!(b.body(), "one two three");
    }

    #[test]
    fn concurrent_edits_converge() {
        let mut a = Card::new(1);
        let mut b = Card::new(2);
        a.insert(0, "Hello world").unwrap();
        sync(&a, &mut b);
        a.insert(5, ",").unwrap();
        b.insert(11, "!").unwrap();
        sync(&a, &mut b);
        sync(&b, &mut a);
        assert_eq!(a.body(), b.body());
        assert_eq!(a.body(), "Hello, world!");
    }

    #[test]
    fn from_updates_ignores_order_and_duplicates() {
        let mut c = Card::new(1);
        let v0 = c.version();
        c.insert(0, "Hello").unwrap();
        let blob1 = c.export_since(&v0).unwrap();
        let v1 = c.version();
        c.insert(5, " world").unwrap();
        let blob2 = c.export_since(&v1).unwrap();
        let r = Card::from_updates(9, &[blob2.clone(), blob1.clone(), blob2, blob1]).unwrap();
        assert_eq!(r.body(), "Hello world");
    }

    #[test]
    fn snapshot_roundtrip() {
        let mut c = Card::new(1);
        c.insert(0, "snap test").unwrap();
        c.set_title("Title").unwrap();
        let r = Card::from_updates(2, &[c.snapshot().unwrap()]).unwrap();
        assert_eq!((r.title(), r.body()), ("Title".into(), "snap test".into()));
    }

    #[test]
    fn title_replace_and_delete() {
        let mut c = Card::new(1);
        assert_eq!(c.title(), "");
        c.set_title("First").unwrap();
        c.set_title("Second").unwrap();
        assert_eq!(c.title(), "Second");
        c.insert(0, "héllo wörld").unwrap();
        c.delete(5, 6).unwrap();
        assert_eq!(c.body(), "héllo");
        assert_eq!(c.links(), Vec::<String>::new());
    }

    #[test]
    fn concurrent_set_title_is_last_writer_wins() {
        let mut a = Card::new(1);
        a.set_title("Old").unwrap();
        let mut b = Card::from_updates(2, &[a.snapshot().unwrap()]).unwrap();
        a.set_title("A").unwrap();
        b.set_title("B").unwrap();
        sync(&a, &mut b);
        sync(&b, &mut a);
        assert_eq!(a.title(), b.title());
        assert!(["A", "B"].contains(&a.title().as_str()), "{}", a.title());
    }

    /// A card written before titles moved to the map: the title is the root text "title".
    fn legacy_card(title: &str) -> Vec<u8> {
        let doc = LoroDoc::new();
        doc.set_peer_id(7).unwrap();
        doc.get_text("title").insert(0, title).unwrap();
        doc.get_text("body").insert(0, "old body").unwrap();
        doc.commit();
        doc.export(ExportMode::Snapshot).unwrap()
    }

    #[test]
    fn legacy_text_title_loads_and_migrates_on_set() {
        let mut c = Card::from_updates(1, &[legacy_card("Legacy")]).unwrap();
        assert_eq!((c.title(), c.body()), ("Legacy".into(), "old body".into()));
        c.set_title("New").unwrap();
        assert_eq!(c.title(), "New");
        // The migrated title survives a round trip, and concurrent renames of a legacy card
        // still converge to one of them.
        let r = Card::from_updates(2, &[c.snapshot().unwrap()]).unwrap();
        assert_eq!(r.title(), "New");
        let mut a = Card::from_updates(3, &[legacy_card("Old")]).unwrap();
        let mut b = Card::from_updates(4, &[legacy_card("Old")]).unwrap();
        a.set_title("A").unwrap();
        b.set_title("B").unwrap();
        sync(&a, &mut b);
        sync(&b, &mut a);
        assert_eq!(a.title(), b.title());
        assert!(["A", "B"].contains(&a.title().as_str()), "{}", a.title());
    }

    #[test]
    fn body_cursor_follows_its_logical_position() {
        let mut a = Card::new(1);
        a.insert(0, "aa").unwrap();
        let mut b = Card::from_updates(2, &[a.snapshot().unwrap()]).unwrap();
        let (start, mid, end) = (
            a.body_cursor(0).unwrap(),
            a.body_cursor(1).unwrap(),
            a.body_cursor(2).unwrap(),
        );
        assert_eq!(
            [&start, &mid, &end].map(|c| a.cursor_pos(c)),
            [Some(0), Some(1), Some(2)]
        );
        b.insert(0, "a").unwrap(); // remote insert at the start, among repeated chars
        sync(&b, &mut a);
        assert_eq!(
            [&start, &mid, &end].map(|c| a.cursor_pos(c)),
            [Some(0), Some(2), Some(3)]
        );
        // An insert exactly at a cursor lands after it, also at the end.
        a.insert(3, "Z").unwrap();
        a.insert(2, "Y").unwrap();
        assert_eq!(a.body(), "aaYaZ");
        assert_eq!([&mid, &end].map(|c| a.cursor_pos(c)), [Some(2), Some(4)]);
        // Deleting the anchor collapses to where it was.
        a.delete(1, 3).unwrap();
        assert_eq!(a.body(), "aZ");
        assert_eq!([&mid, &end].map(|c| a.cursor_pos(c)), [Some(1), Some(1)]);
        // Multi-byte chars count once; a past-the-end position clamps to the end.
        let mut m = Card::new(3);
        m.insert(0, "日本🙂").unwrap();
        let c = m.body_cursor(2).unwrap();
        m.insert(0, "é").unwrap();
        assert_eq!(m.cursor_pos(&c), Some(3));
        assert_eq!(m.cursor_pos(&m.body_cursor(99).unwrap()), Some(4));
        // A cursor from another card's body does not resolve here.
        assert_eq!(Card::new(4).cursor_pos(&c), None);
    }

    #[test]
    fn peer_id_keeps_the_random_bits_and_clears_the_top_one() {
        assert_eq!(peer_id(u64::MAX), i64::MAX as u64);
        assert_eq!(peer_id(0b110), 0b11);
        assert_eq!(peer_id(1 << 63), 1 << 62);
    }

    #[test]
    fn card_links_reads_the_body() {
        let mut c = Card::new(1);
        c.insert(0, "see [[a]] and `[[code]]` then [[b|B]]")
            .unwrap();
        assert_eq!(c.links(), ["a", "b"]);
    }

    #[test]
    fn version_tracks_edits_so_exports_are_incremental() {
        let mut c = Card::new(1);
        assert_eq!(c.version(), VersionVector::default());
        c.insert(0, "abc").unwrap();
        let v = c.version();
        assert_ne!(v, VersionVector::default());
        // Nothing new since `v`: importing that export into an empty card adds no text.
        let none = Card::from_updates(2, &[c.export_since(&v).unwrap()]).unwrap();
        assert_eq!(none.body(), "");
        // Only the ops after `v` are exported, and they need the earlier ones to apply.
        c.insert(3, "def").unwrap();
        let tail = c.export_since(&v).unwrap();
        let full = c.export_since(&VersionVector::default()).unwrap();
        assert!(tail.len() < full.len());
        assert_eq!(Card::from_updates(2, &[full]).unwrap().body(), "abcdef");
    }

    fn l(md: &str) -> Vec<String> {
        links(md)
    }

    #[test]
    fn links_escapes_and_exact_backtick_runs() {
        // A longer run does not close a shorter one; the span ends at the exact-length run.
        assert_eq!(l("``code ``` [[no]] `` [[yes]]"), ["yes"]);
        // With no exact-length closer the backticks are literal (CommonMark), as for a lone `.
        assert_eq!(l("``code ``` [[lit]]"), ["lit"]);
        assert_eq!(l("``a ``` b`` [[1]]"), ["1"]);
        assert_eq!(l(r"\[[escaped]]"), Vec::<String>::new());
        assert_eq!(l(r"\[[escaped]] [[2]]"), ["2"]);
        assert_eq!(l(r"\\[[3]]"), ["3"]);
        assert_eq!(l(r"\`[[4]]`"), ["4"]);
        assert_eq!(l("`a` [[5]] ``b`c`` [[6]]"), ["5", "6"]);
    }

    #[test]
    fn links_cases() {
        assert_eq!(l("See [[42]] and [[99]]."), ["42", "99"]);
        assert_eq!(l("[[42|My Card]] [[ 99 | x]]"), ["42", "99"]);
        assert_eq!(l("[[3]] [[1]] [[3]] [[2]] [[1]]"), ["3", "1", "2"]);
        assert_eq!(l("[[1]]\n```\n[[2]]\n```\n[[3]]"), ["1", "3"]);
        assert_eq!(
            l("[[1]]\n~~~rust\n[[2]]\n```\n[[4]]\n~~~\n[[3]]"),
            ["1", "3"]
        );
        assert_eq!(l("[[1]] `[[2]]` ``a ` [[5]]`` [[3]]"), ["1", "3"]);
        assert_eq!(l("[[42]] [[]] [[ |x]] [[99]]"), ["42", "99"]);
        assert_eq!(l("See [[café|coffee]] and [[日本語]]."), ["café", "日本語"]);
        assert_eq!(l("unclosed [[x and `tick [[7]]"), ["7"]);
    }
}

/// What a reader sees of `s` once `[[id|label]]` links show their label (a bare `[[id]]` shows
/// the id).
fn show_wiki_links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        match after.find("]]") {
            Some(end) if !after[..end].contains("[[") => {
                out.push_str(&rest[..start]);
                let inner = &after[..end];
                out.push_str(inner.split_once('|').map_or(inner, |(_, label)| label));
                rest = &after[end + 2..];
            }
            _ => {
                out.push_str(&rest[..start + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The number of characters (Unicode scalar values) a reader sees in a Markdown card body (see
/// [`visible_text`]). The soft limit for a card body is [`BODY_LIMIT`] of these.
pub fn visible_len(markdown: &str) -> usize {
    visible_text(markdown).chars().count()
}

/// [`visible_text`] cut to at most `max` characters; a longer text ends in `…` after its first
/// `max` characters.
pub fn visible_excerpt(markdown: &str, max: usize) -> String {
    let text = visible_text(markdown);
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

/// What a reader sees of a Markdown card body, as plain text: Markdown syntax (`#`, `*`, `_`,
/// backticks, list markers, link URLs) is dropped, a link shows as its text, `[[id|label]]` as
/// its label and `[[id]]` as the id, inline and fenced code as their content, and every run of
/// whitespace (including line and paragraph breaks) becomes one space; leading and trailing
/// whitespace is dropped.
pub fn visible_text(markdown: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser};
    let mut seen = String::new();
    let mut text = String::new(); // adjacent plain text, so a `[[a|b]]` split by the parser is whole
    for ev in Parser::new_ext(markdown, Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Text(t) => text.push_str(&t),
            Event::Code(c) => {
                seen.push_str(&show_wiki_links(&text));
                text.clear();
                seen.push_str(&c);
            }
            Event::SoftBreak | Event::HardBreak | Event::End(_) | Event::Rule => {
                text.push(' ');
            }
            _ => {}
        }
    }
    seen.push_str(&show_wiki_links(&text));
    seen.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A title's visible length: its characters, whitespace runs as one, ends trimmed.
pub fn visible_title_len(title: &str) -> usize {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .count()
}

/// The soft limits: one card is one simple idea. Nothing is blocked or truncated by them yet.
pub const BODY_LIMIT: usize = 600;
pub const TITLE_LIMIT: usize = 80;

#[cfg(test)]
mod visible_tests {
    use super::*;

    #[test]
    fn visible_text_is_what_a_reader_sees_on_one_line() {
        assert_eq!(
            visible_text("# Hi\n\n**bold** [a link](http://x.y)\n- one\n- two"),
            "Hi bold a link one two"
        );
        assert_eq!(
            visible_text("see [[7|Seven]] and `code`"),
            "see Seven and code"
        );
        assert_eq!(visible_text("  \n "), "");
    }
    #[test]
    fn an_excerpt_is_cut_at_max_characters_with_an_ellipsis() {
        assert_eq!(visible_excerpt("abcdef", 6), "abcdef");
        assert_eq!(visible_excerpt("abcdef", 5), "abcde…");
        assert_eq!(visible_excerpt("abcdef", 0), "…");
        assert_eq!(visible_excerpt("", 0), "");
        assert_eq!(visible_excerpt("ééé", 2), "éé…");
        assert_eq!(visible_excerpt("a\n\nb", 3), "a b");
    }
    #[test]
    fn plain_text_counts_its_characters_and_collapses_whitespace() {
        assert_eq!(visible_len("hello world"), 11);
        assert_eq!(visible_len("  a   b \n\n c  "), 5);
        assert_eq!(visible_len(""), 0);
        assert_eq!(visible_len(" \n\t "), 0);
    }
    #[test]
    fn markdown_syntax_does_not_count() {
        assert_eq!(visible_len("# Title"), 5);
        assert_eq!(visible_len("**bold** and _it_ and *em*"), 18);
        assert_eq!(visible_len("~~gone~~ text"), 9);
        assert_eq!(visible_len("> quoted"), 6);
        assert_eq!(visible_len("---"), 0);
    }
    #[test]
    fn inline_and_fenced_code_count_their_content() {
        assert_eq!(visible_len("use `foo()` here"), 14);
        assert_eq!(visible_len("```rust\nlet x = 1;\n```"), 10);
    }
    #[test]
    fn links_count_their_text_not_their_url() {
        assert_eq!(visible_len("[click](https://example.com/a/long/path)"), 5);
        assert_eq!(visible_len("see [docs](http://x.y) now"), 12);
        assert_eq!(visible_len("![alt text](img.png)"), 8);
    }
    #[test]
    fn wiki_links_count_their_label_or_their_id() {
        assert_eq!(visible_len("[[b|B]]"), 1);
        assert_eq!(visible_len("[[abc123]]"), 6);
        assert_eq!(visible_len("go to [[a|the start]] now"), 19);
        assert_eq!(visible_len("[[unclosed and more"), 19);
        assert_eq!(visible_len("`[[code]]`"), 8, "in code it is literal");
    }
    #[test]
    fn lists_count_items_not_markers() {
        assert_eq!(visible_len("- one\n- two\n- three"), 13);
        assert_eq!(visible_len("1. one\n2. two"), 7);
    }
    #[test]
    fn paragraph_breaks_are_one_space() {
        assert_eq!(visible_len("one\n\ntwo"), 7);
        assert_eq!(visible_len("one  \ntwo"), 7);
    }
    #[test]
    fn unicode_scalar_values_not_bytes_or_utf16() {
        assert_eq!(visible_len("héllo"), 5);
        assert_eq!(visible_len("日本語"), 3);
        assert_eq!(
            visible_len("👍🏽"),
            2,
            "an emoji with a modifier is two scalar values"
        );
        assert_eq!(visible_len("a😀b"), 3);
    }
    #[test]
    fn titles_count_characters_with_whitespace_collapsed() {
        assert_eq!(visible_title_len("  A  title "), 7);
        assert_eq!(visible_title_len("日本"), 2);
        assert_eq!(visible_title_len(""), 0);
        assert_eq!((BODY_LIMIT, TITLE_LIMIT), (600, 80));
    }
}
