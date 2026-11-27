//! Mapping between UI text changes and CRDT operations. Positions are Unicode chars (Loro).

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

/// Apply an edit to a card body.
pub fn apply(card: &mut l15_core::Card, e: &Edit) -> anyhow::Result<()> {
    if e.del > 0 {
        card.delete(e.pos, e.del)?;
    }
    if !e.ins.is_empty() {
        card.insert(e.pos, &e.ins)?;
    }
    Ok(())
}

/// Where a cursor at `cursor` ends up after `e` was applied to the text it points into.
/// A cursor inside a replaced range collapses to the end of the inserted text; a cursor at the
/// edit position stays before it only if the edit is a pure insertion by someone else (we keep it
/// before, so a remote insert at the cursor does not push the caret).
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

/// Char index -> UTF-16 code-unit index (what JS strings, textarea selections and CodeMirror use).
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

/// An edit expressed in UTF-16 units (CodeMirror / JS) converted to a char-based [`Edit`] against `text`.
pub fn edit_from_utf16(text: &str, pos16: usize, del16: usize, ins: &str) -> Edit {
    let pos = char_from_utf16(text, pos16);
    let end = char_from_utf16(text, pos16 + del16);
    Edit {
        pos,
        del: end - pos,
        ins: ins.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use l15_core::Card;

    fn e(pos: usize, del: usize, ins: &str) -> Edit {
        Edit {
            pos,
            del,
            ins: ins.into(),
        }
    }

    #[test]
    fn diff_equal_is_none() {
        assert_eq!(diff("abc", "abc"), None);
    }
    #[test]
    fn diff_insert_middle() {
        assert_eq!(diff("abcd", "abXYcd"), Some(e(2, 0, "XY")));
    }
    #[test]
    fn diff_delete() {
        assert_eq!(diff("abcd", "ad"), Some(e(1, 2, "")));
    }
    #[test]
    fn diff_replace() {
        assert_eq!(diff("abcd", "aZd"), Some(e(1, 2, "Z")));
    }
    #[test]
    fn diff_repeated_chars_prefix_wins() {
        assert_eq!(diff("aa", "aaa"), Some(e(2, 0, "a")));
    }
    #[test]
    fn diff_counts_chars_not_bytes() {
        assert_eq!(diff("héllo", "héXllo"), Some(e(2, 0, "X")));
        assert_eq!(diff("a😀b", "ab"), Some(e(1, 1, "")));
    }
    #[test]
    fn apply_roundtrip() {
        let mut c = Card::new(1);
        c.insert(0, "héllo wörld").unwrap();
        let new = "héllo big wörld!";
        let ed = diff(&c.body(), new).unwrap();
        apply(&mut c, &ed).unwrap();
        assert_eq!(c.body(), new);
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
    fn cursor_inside_deleted_range_collapses() {
        assert_eq!(shift_cursor(4, &e(2, 5, "")), 2);
        assert_eq!(shift_cursor(4, &e(2, 5, "ab")), 4);
    }
    #[test]
    fn insert_exactly_at_cursor_keeps_cursor() {
        assert_eq!(shift_cursor(3, &e(3, 0, "zz")), 3);
    }
    #[test]
    fn utf16_conversions() {
        let t = "a😀é";
        assert_eq!(utf16_from_char(t, 0), 0);
        assert_eq!(utf16_from_char(t, 2), 3);
        assert_eq!(utf16_from_char(t, 3), 4);
        assert_eq!(char_from_utf16(t, 3), 2);
        assert_eq!(char_from_utf16(t, 2), 1);
        assert_eq!(char_from_utf16(t, 99), 3);
        assert_eq!(utf16_from_char(t, 99), 4);
    }
    #[test]
    fn edit_from_utf16_maps_units() {
        assert_eq!(edit_from_utf16("a😀b", 3, 1, "Z"), e(2, 1, "Z"));
        assert_eq!(edit_from_utf16("a😀b", 1, 2, ""), e(1, 1, ""));
    }
}
