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

/// Every contiguous change turning `old` into `new`, in `old` coordinates, ascending.
/// Found with Myers' O(ND) algorithm on the text between the common prefix and suffix; past
/// `MAX_HUNK_COST` changed chars it gives up and returns the single span `diff` finds.
pub fn hunks(old: &str, new: &str) -> Vec<Edit> {
    let Some(span) = diff(old, new) else {
        return vec![];
    };
    let (o, n): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let (a, b) = (
        &o[span.pos..span.pos + span.del],
        &n[span.pos..][..span.ins.chars().count()],
    );
    match myers(a, b) {
        Some(mut hs) => {
            for h in &mut hs {
                h.pos += span.pos;
            }
            hs
        }
        None => vec![span],
    }
}

/// Most inserted plus deleted chars `hunks` will look for.
const MAX_HUNK_COST: usize = 512;

/// One char of an edit script: delete `a[x]`, or insert `b[y]` at old index `x`.
enum Step {
    Del(usize),
    Ins(usize, usize),
}

fn myers(a: &[char], b: &[char]) -> Option<Vec<Edit>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (n + m).min(MAX_HUNK_COST as isize);
    let off = max + 1;
    let at = |k: isize| (k + off) as usize;
    let mut v = vec![0isize; 2 * max as usize + 3];
    let mut trace: Vec<Vec<isize>> = vec![];
    let mut found = None;
    'search: for d in 0..=max {
        trace.push(v.clone());
        for k in (-d..=d).step_by(2) {
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)]
            } else {
                v[at(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'search;
            }
        }
    }
    let d_end = found?;
    let (mut x, mut y) = (n, m);
    let mut steps = vec![];
    for d in (0..=d_end).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let (prev_x, prev_y) = (v[at(prev_k)], v[at(prev_k)] - prev_k);
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            steps.push(if x == prev_x {
                Step::Ins(prev_x as usize, prev_y as usize)
            } else {
                Step::Del(prev_x as usize)
            });
            (x, y) = (prev_x, prev_y);
        }
    }
    let mut out: Vec<Edit> = vec![];
    for step in steps.into_iter().rev() {
        let (p, ins, del) = match step {
            Step::Del(x) => (x, None, 1),
            Step::Ins(x, y) => (x, Some(b[y]), 0),
        };
        match out.last_mut() {
            Some(h) if h.pos + h.del == p => {
                h.del += del;
                h.ins.extend(ins);
            }
            _ => out.push(Edit {
                pos: p,
                del,
                ins: ins.map(String::from).unwrap_or_default(),
            }),
        }
    }
    Some(out)
}

/// Where `cursor` (a char index into the text `hs` was found against) ends up once every hunk
/// of `hs` is applied.
pub fn map_cursor(cursor: usize, hs: &[Edit]) -> usize {
    let mut at = cursor;
    let mut delta: isize = 0;
    for h in hs {
        // Earlier hunks are already applied: this one sits `delta` chars further on.
        let here = Edit {
            pos: (h.pos as isize + delta) as usize,
            ..h.clone()
        };
        at = shift_cursor(at, &here);
        delta += here.ins.chars().count() as isize - here.del as isize;
    }
    at
}

/// `local` (an edit against `old`) moved over everything that turned `old` into `new`: each
/// separate remote change is stepped over, so a local edit between two of them keeps its place.
pub fn rebase_over(local: &Edit, old: &str, new: &str) -> Edit {
    let hs = hunks(old, new);
    let pos = map_cursor(local.pos, &hs);
    let end = map_cursor(local.pos + local.del, &hs);
    Edit {
        pos,
        del: end - pos,
        ins: local.ins.clone(),
    }
}

/// `\r\n` and lone `\r` as `\n`, which is what a textarea reports.
pub fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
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

    /// Apply hunks (old coordinates) in order.
    fn run_all(old: &str, hs: &[Edit]) -> String {
        let mut text = old.to_string();
        let mut delta: isize = 0;
        for h in hs {
            let at = Edit {
                pos: (h.pos as isize + delta) as usize,
                ..h.clone()
            };
            text = run(&text, &at);
            delta += h.ins.chars().count() as isize - h.del as isize;
        }
        text
    }

    #[test]
    fn hunks_split_two_separate_changes() {
        let old = format!("a{}b", "x".repeat(98));
        let new = format!("X{old}Y");
        assert_eq!(hunks(&old, &new), vec![e(0, 0, "X"), e(100, 0, "Y")]);
    }
    #[test]
    fn hunks_of_equal_text_are_none() {
        assert!(hunks("same", "same").is_empty());
    }
    #[test]
    fn hunks_reproduce_the_new_text() {
        for (old, new) in [
            ("", "abc"),
            ("abc", ""),
            ("héllo wörld", "héllo big wörld!"),
            ("abcabcabc", "bcabcab"),
            ("a😀b😀c", "😀b😀"),
            ("one\ntwo\nthree", "ONE\ntwo\nthree\nfour"),
            ("kitten", "sitting"),
        ] {
            let hs = hunks(old, new);
            assert_eq!(run_all(old, &hs), new, "{old:?} -> {new:?}: {hs:?}");
        }
    }
    #[test]
    fn hunks_fall_back_to_one_span_when_the_texts_are_too_different() {
        let old = "a".repeat(600);
        let new = "b".repeat(600);
        let hs = hunks(&old, &new);
        assert_eq!(hs, vec![e(0, 600, &new)]);
        assert_eq!(run_all(&old, &hs), new);
    }
    #[test]
    fn rebase_over_keeps_a_local_edit_between_two_remote_edits() {
        let shown = format!("a{}b", "x".repeat(98));
        let merged = format!("X{shown}Y");
        let local = e(50, 0, "Q");
        let r = rebase_over(&local, &shown, &merged);
        assert_eq!(r, e(51, 0, "Q"));
        let got = run(&merged, &r);
        let want = format!("Xa{}Q{}bY", "x".repeat(49), "x".repeat(49));
        assert_eq!(got, want);
    }
    #[test]
    fn rebase_over_equal_texts_is_the_edit() {
        assert_eq!(rebase_over(&e(3, 1, "z"), "abcdef", "abcdef"), e(3, 1, "z"));
    }
    #[test]
    fn normalize_newlines_turns_cr_and_crlf_into_lf() {
        assert_eq!(normalize_newlines("a\r\nb\rc\n\r\nd"), "a\nb\nc\n\nd");
        assert_eq!(normalize_newlines("plain"), "plain");
    }

    #[test]
    fn map_cursor_steps_over_every_hunk_in_turn() {
        // Two inserts: "XX" at 0 and "YY" at 5 (old coordinates).
        let hs = [e(0, 0, "XX"), e(5, 0, "YY")];
        let got: Vec<usize> = (0..=8).map(|c| map_cursor(c, &hs)).collect();
        // A cursor at an insert point stays before it: 0 stays, 5 -> 7 (after the first).
        assert_eq!(got, vec![0, 3, 4, 5, 6, 7, 10, 11, 12]);
        // A delete then an insert: "ab" deleted at 0, "Z" inserted at 5.
        let hs = [e(0, 2, ""), e(5, 0, "Z")];
        let got: Vec<usize> = (0..=8).map(|c| map_cursor(c, &hs)).collect();
        assert_eq!(got, vec![0, 0, 0, 1, 2, 3, 5, 6, 7]);
        assert_eq!(map_cursor(4, &[]), 4);
    }

    /// Fewest inserted + deleted chars that turn `a` into `b`: n + m - 2 * LCS.
    fn optimal_cost(a: &str, b: &str) -> usize {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 0..a.len() {
            for j in 0..b.len() {
                lcs[i + 1][j + 1] = if a[i] == b[j] {
                    lcs[i][j] + 1
                } else {
                    lcs[i][j + 1].max(lcs[i + 1][j])
                };
            }
        }
        a.len() + b.len() - 2 * lcs[a.len()][b.len()]
    }

    #[test]
    fn hunks_are_minimal_and_reproduce_the_text_for_many_small_strings() {
        // A fixed pseudo-random sequence (an LCG) over a three-letter alphabet.
        let mut seed = 12345u32;
        fn next(seed: &mut u32, m: u32) -> u32 {
            *seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (*seed >> 16) % m
        }
        fn word(seed: &mut u32, len: u32) -> String {
            (0..len)
                .map(|_| ['a', 'b', 'c'][next(seed, 3) as usize])
                .collect()
        }
        for _ in 0..600 {
            let (la, lb) = (next(&mut seed, 13), next(&mut seed, 13));
            let (a, b) = (word(&mut seed, la), word(&mut seed, lb));
            let hs = hunks(&a, &b);
            assert_eq!(run_all(&a, &hs), b, "{a:?} -> {b:?}: {hs:?}");
            let cost: usize = hs.iter().map(|h| h.del + h.ins.chars().count()).sum();
            assert_eq!(cost, optimal_cost(&a, &b), "{a:?} -> {b:?}: {hs:?}");
            // Hunks are ascending and apart (a kept char between neighbours).
            assert!(
                hs.windows(2).all(|w| w[0].pos + w[0].del < w[1].pos),
                "{a:?} -> {b:?}: {hs:?}"
            );
        }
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
