//! Mapping between textarea text and CRDT edits. Positions are Unicode chars (what Loro uses);
//! the WebView speaks UTF-16 code units, so the conversions live here too.

use l15_client::{Error, LiveCard};

/// A single contiguous replacement: delete `del` chars at `pos`, then insert `ins` there.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Edit {
    pub pos: usize,
    pub del: usize,
    pub ins: String,
}

/// Smallest single edit turning `old` into `new` (common prefix/suffix trimmed). `None` if equal.
pub fn diff(old: &str, new: &str) -> Option<Edit> {
    if old == new {
        return None;
    }
    let (o, n): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let pre = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let max_suf = o.len().min(n.len()) - pre;
    let suf = o
        .iter()
        .rev()
        .zip(n.iter().rev())
        .take(max_suf)
        .take_while(|(a, b)| a == b)
        .count();
    Some(Edit {
        pos: pre,
        del: o.len() - pre - suf,
        ins: n[pre..n.len() - suf].iter().collect(),
    })
}

/// Apply an edit to the body of a live card. The delete runs first, so a failure after it can
/// leave the replica with the deletion only; the caller resyncs from the replica.
pub fn apply(live: &mut LiveCard, e: &Edit) -> Result<(), Error> {
    if e.del != 0 {
        live.delete(e.pos, e.del)?;
    }
    if !e.ins.is_empty() {
        live.insert(e.pos, &e.ins)?;
    }
    Ok(())
}

/// Where a cursor at `cursor` ends up after `e` was applied to the text it points into.
/// A cursor inside a replaced range collapses to the end of the inserted text; a cursor at the
/// edit position stays before it, so a remote insert at the cursor does not push the caret.
pub fn shift_cursor(cursor: usize, e: &Edit) -> usize {
    let ins = e.ins.chars().count();
    if cursor <= e.pos {
        cursor
    } else if cursor >= e.pos + e.del {
        cursor - e.del + ins
    } else {
        e.pos + ins
    }
}

/// `local`, an edit against some text, moved to apply after `remote` (an edit that turned that
/// text into the one the result applies to). Exact when the two do not overlap, approximate
/// when they do (the local range is clamped to what is left of it).
pub fn rebase(local: &Edit, remote: &Edit) -> Edit {
    let pos = shift_cursor(local.pos, remote);
    let end = shift_cursor(local.pos + local.del, remote);
    Edit {
        pos,
        del: end - pos,
        ins: local.ins.clone(),
    }
}

/// Char index -> UTF-16 code-unit index (what JS strings and textarea selections use).
pub fn utf16_from_char(text: &str, char_idx: usize) -> usize {
    text.chars().take(char_idx).map(char::len_utf16).sum()
}

/// UTF-16 code-unit index -> char index (an index inside a surrogate pair rounds down).
pub fn char_from_utf16(text: &str, utf16_idx: usize) -> usize {
    let mut units = 0;
    for (n, c) in text.chars().enumerate() {
        if units + c.len_utf16() > utf16_idx {
            return n;
        }
        units += c.len_utf16();
    }
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(pos: usize, del: usize, ins: &str) -> Edit {
        Edit {
            pos,
            del,
            ins: ins.into(),
        }
    }

    /// Apply `e` to a string, in chars.
    fn run(text: &str, e: &Edit) -> String {
        let c: Vec<char> = text.chars().collect();
        let mut out: String = c[..e.pos].iter().collect();
        out.push_str(&e.ins);
        out.extend(&c[e.pos + e.del..]);
        out
    }

    #[test]
    fn diff_equal_is_none() {
        assert_eq!(diff("abc", "abc"), None);
        assert_eq!(diff("", ""), None);
    }
    #[test]
    fn diff_insert_middle() {
        assert_eq!(diff("abcd", "abXYcd"), Some(e(2, 0, "XY")));
    }
    #[test]
    fn diff_insert_into_empty_and_at_ends() {
        assert_eq!(diff("", "ab"), Some(e(0, 0, "ab")));
        assert_eq!(diff("ab", "Xab"), Some(e(0, 0, "X")));
        assert_eq!(diff("ab", "abX"), Some(e(2, 0, "X")));
    }
    #[test]
    fn diff_delete() {
        assert_eq!(diff("abcd", "ad"), Some(e(1, 2, "")));
        assert_eq!(diff("ab", ""), Some(e(0, 2, "")));
    }
    #[test]
    fn diff_replace() {
        assert_eq!(diff("abcd", "aZd"), Some(e(1, 2, "Z")));
    }
    #[test]
    fn diff_repeated_chars_prefix_wins() {
        assert_eq!(diff("aa", "aaa"), Some(e(2, 0, "a")));
        assert_eq!(diff("aaa", "aa"), Some(e(2, 1, "")));
    }
    #[test]
    fn diff_prefix_and_suffix_never_overlap() {
        // "abab" -> "ab": the shared prefix is all of "ab"; the suffix must not reuse it.
        assert_eq!(diff("abab", "ab"), Some(e(2, 2, "")));
        assert_eq!(diff("ab", "abab"), Some(e(2, 0, "ab")));
    }
    #[test]
    fn diff_counts_chars_not_bytes() {
        assert_eq!(diff("héllo", "héXllo"), Some(e(2, 0, "X")));
        assert_eq!(diff("a😀b", "ab"), Some(e(1, 1, "")));
    }
    #[test]
    fn diff_result_reproduces_the_new_text() {
        for (old, new) in [
            ("héllo wörld", "héllo big wörld!"),
            ("abcabc", "abc"),
            ("x", "😀x😀"),
            ("one\ntwo", "one\n\ntwo"),
        ] {
            let d = diff(old, new).unwrap();
            assert_eq!(run(old, &d), new);
        }
    }

    #[test]
    fn cursor_after_earlier_insert_moves_right() {
        assert_eq!(shift_cursor(5, &e(2, 0, "xyz")), 8);
    }
    #[test]
    fn cursor_before_edit_unchanged() {
        assert_eq!(shift_cursor(1, &e(2, 3, "q")), 1);
    }
    #[test]
    fn cursor_after_delete_moves_left() {
        assert_eq!(shift_cursor(10, &e(2, 3, "")), 7);
    }
    #[test]
    fn cursor_after_a_replaced_range_moves_by_the_length_difference() {
        // Far enough past the range that start + length and start * length differ.
        assert_eq!(shift_cursor(7, &e(3, 3, "x")), 5);
        assert_eq!(shift_cursor(6, &e(3, 3, "x")), 4);
    }
    #[test]
    fn cursor_at_the_end_of_a_replaced_range_moves_with_it() {
        assert_eq!(shift_cursor(5, &e(2, 3, "ab")), 4);
    }
    #[test]
    fn cursor_inside_replaced_range_collapses_after_the_insert() {
        assert_eq!(shift_cursor(4, &e(2, 5, "")), 2);
        assert_eq!(shift_cursor(4, &e(2, 5, "ab")), 4);
        assert_eq!(shift_cursor(3, &e(2, 5, "abc")), 5);
    }
    #[test]
    fn insert_exactly_at_cursor_keeps_cursor() {
        assert_eq!(shift_cursor(3, &e(3, 0, "zz")), 3);
    }
    #[test]
    fn insert_counts_chars_not_bytes() {
        assert_eq!(shift_cursor(5, &e(0, 0, "é😀")), 7);
    }

    #[test]
    fn rebase_after_an_earlier_remote_insert_shifts_right() {
        assert_eq!(rebase(&e(4, 1, "x"), &e(0, 0, "abc")), e(7, 1, "x"));
    }
    #[test]
    fn rebase_before_a_remote_edit_is_unchanged() {
        assert_eq!(rebase(&e(1, 1, "x"), &e(5, 2, "yy")), e(1, 1, "x"));
    }
    #[test]
    fn rebase_after_a_remote_delete_shifts_left() {
        assert_eq!(rebase(&e(6, 0, "x"), &e(1, 3, "")), e(3, 0, "x"));
    }
    #[test]
    fn rebase_clamps_a_range_that_a_remote_delete_ate_into() {
        // local deletes 2..6; remote deleted 4..8 -> only 2..4 is left of it.
        assert_eq!(rebase(&e(2, 4, ""), &e(4, 4, "")), e(2, 2, ""));
    }
    #[test]
    fn rebase_keeps_the_inserted_text() {
        assert_eq!(rebase(&e(9, 0, "héé"), &e(0, 2, "")).ins, "héé");
    }
    #[test]
    fn rebase_of_a_spanning_range_grows_with_a_remote_insert_inside() {
        // local deletes 2..6; remote inserts "abc" at 4: the range now covers the insert.
        assert_eq!(rebase(&e(2, 4, ""), &e(4, 0, "abc")), e(2, 7, ""));
    }

    #[test]
    fn utf16_conversions() {
        let t = "a😀é";
        assert_eq!(utf16_from_char(t, 0), 0);
        assert_eq!(utf16_from_char(t, 2), 3);
        assert_eq!(utf16_from_char(t, 3), 4);
        assert_eq!(char_from_utf16(t, 0), 0);
        assert_eq!(char_from_utf16(t, 1), 1);
        assert_eq!(char_from_utf16(t, 3), 2);
        assert_eq!(char_from_utf16(t, 2), 1);
        assert_eq!(char_from_utf16(t, 4), 3);
        assert_eq!(char_from_utf16(t, 99), 3);
        assert_eq!(utf16_from_char(t, 99), 4);
    }
}
