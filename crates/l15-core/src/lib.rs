//! Core types for level-15.
//!
//! A [`Card`] is a Loro CRDT document holding two texts, `"title"` and `"body"` (Markdown).
//! Every local edit is committed immediately, so [`Card::export_since`] always includes it.
//! [`links`] extracts the `[[wiki-link]]` card ids a body refers to (used for backlinks).

use anyhow::Result;
use loro::{ExportMode, LoroDoc, VersionVector};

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

    pub fn title(&self) -> String {
        self.doc.get_text("title").to_string()
    }

    pub fn body(&self) -> String {
        self.doc.get_text("body").to_string()
    }

    /// Replace the whole title.
    pub fn set_title(&mut self, s: &str) -> Result<()> {
        let t = self.doc.get_text("title");
        t.delete(0, t.len_unicode())?;
        t.insert(0, s)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(from: &Card, to: &mut Card) {
        to.import(&from.export_since(&to.version()).unwrap())
            .unwrap();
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
