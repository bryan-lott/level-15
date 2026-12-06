//! The field of index cards behind the editor: which cards, in which depth slot, where they sit,
//! and when to ask the server again. All pure (no clock, no I/O: `now` is passed in), so the
//! rules are unit-tested; `session.rs` runs the requests and `app.rs` draws the result.
//!
//! The idea: the text around the caret is sent to `GET /related`; the better a card matches,
//! the nearer to the front it sits. Twenty *slots* (`slot_pos`), fixed for a given window size,
//! hold the cards best-first: slots `0..FRONT` are the foreground, the rest the background.
//! A card moves only when its slot changes, and slots are handed out with hysteresis so that
//! near-ties never swap while you write.
use l15_client::RelatedHit;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Cards in the field, and how many of them are in the foreground.
pub const SLOTS: usize = 20;
pub const FRONT: usize = 5;
/// A quiet field (nothing to go on yet): the most recent cards, background slots only.
pub const QUIET_SLOTS: usize = SLOTS - FRONT;
/// Ask again this long after typing stops, but at least this often while it goes on.
pub const DEBOUNCE: Duration = Duration::from_millis(400);
/// Hold a ranking that keeps the foreground cards while the user types (`apply_while_typing`)
/// only when `L15_FIELD_HOLD=1`. Off by default: once moving cards are cheap to draw, holding
/// them made no measurable difference to keystroke latency (README, "Measured").
pub fn hold_while_typing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("L15_FIELD_HOLD").is_ok_and(|v| v == "1"))
}
pub const MAX_INTERVAL: Duration = Duration::from_millis(1500);
/// How long cards take to slide, rescale and fade (CSS `--move`); a leaving card is kept this long.
pub const MOVE: Duration = Duration::from_millis(400);
/// Two cards trade slots only when their scores differ by more than this share of the top score.
pub const MARGIN: f64 = 0.15;
/// The query is the current paragraph and the one before it, at most this many words.
pub const MAX_WORDS: usize = 300;
/// Fewer body words than this and there is nothing to match: the field goes quiet.
pub const MIN_WORDS: usize = 3;
/// The server refuses text over 4 KiB; stay below.
const MAX_BYTES: usize = 3800;

// ---- what to ask -----------------------------------------------------------------------

/// What `query_text` found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    /// Title and paragraph text, whitespace-normalised: what to send.
    pub text: String,
    /// Words of body text in it (the title does not count): too few means a quiet field.
    pub words: usize,
}

impl Query {
    pub fn quiet(&self) -> bool {
        self.words < MIN_WORDS
    }
}

/// Byte ranges of the paragraphs of `body` (runs of lines that are not blank).
fn paragraphs(body: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut start: Option<usize> = None;
    let mut end = 0;
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        let blank = line.trim().is_empty();
        match (blank, start) {
            (false, None) => start = Some(at),
            (true, Some(s)) => {
                out.push((s, end));
                start = None;
            }
            _ => {}
        }
        at += line.len();
        if !blank {
            end = at;
        }
    }
    if let Some(s) = start {
        out.push((s, end));
    }
    out
}

/// The text to look related cards up with: the card's `title`, then the paragraph around the
/// caret (a char index into `body`) and the one before it, at most `MAX_WORDS` words of body.
/// A caret in the gap between paragraphs counts as being in the one above; a long paragraph is
/// cut to the words around the caret, and the paragraph before fills what is left.
pub fn query_text(body: &str, caret: usize, title: &str) -> Query {
    let caret_byte = body
        .char_indices()
        .nth(caret)
        .map_or(body.len(), |(i, _)| i);
    let paras = paragraphs(body);
    let cur = paras
        .iter()
        .rposition(|&(s, _)| s <= caret_byte)
        .or(if paras.is_empty() { None } else { Some(0) });
    let mut words: Vec<&str> = vec![];
    if let Some(c) = cur {
        let (s, e) = paras[c];
        let before = body[s..caret_byte.clamp(s, e)].split_whitespace().count();
        let mut mine: Vec<&str> = body[s..e].split_whitespace().collect();
        if mine.len() > MAX_WORDS {
            let from = before
                .saturating_sub(MAX_WORDS / 2)
                .min(mine.len() - MAX_WORDS);
            mine = mine[from..from + MAX_WORDS].to_vec();
        }
        if c > 0 {
            let (ps, pe) = paras[c - 1];
            let prev: Vec<&str> = body[ps..pe].split_whitespace().collect();
            let room = MAX_WORDS - mine.len();
            words.extend(&prev[prev.len().saturating_sub(room)..]);
        }
        words.extend(mine);
    }
    let title: Vec<&str> = title.split_whitespace().take(30).collect();
    // Under the byte limit by dropping the oldest words, never the title.
    let mut skip = 0;
    let join = |skip: usize| {
        title
            .iter()
            .chain(&words[skip..])
            .copied()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut text = join(0);
    while text.len() > MAX_BYTES && skip < words.len() {
        skip += 1;
        text = join(skip);
    }
    Query {
        text,
        words: words.len() - skip,
    }
}

// ---- where the cards go ------------------------------------------------------------------

/// The editor panel as shares of the window (CSS: left, top, width, height). The layout keeps
/// the foreground cards in the gutters beside it.
pub const EDITOR: Rect = Rect {
    x: 0.27,
    y: 0.08,
    w: 0.46,
    h: 0.84,
};
/// A card is this share of the window's width, 5:3.
pub const CARD_W: f64 = 0.22;
/// What the window draws over the field, as shares (CSS: the button bar at the top left, the
/// status line along the bottom): no card's title may sit under them.
pub const CHROME: [Rect; 2] = [
    Rect {
        x: 0.0,
        y: 0.0,
        w: 0.2,
        h: 0.045,
    },
    Rect {
        x: 0.0,
        y: 0.96,
        w: 1.0,
        h: 0.04,
    },
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn area(&self) -> f64 {
        self.w * self.h
    }
    /// The part of `self` that `o` does not cover, as an area (exact when `o` spans `self`'s
    /// full height or width, otherwise a bound: it assumes the overlap is one rectangle).
    pub fn uncovered(&self, o: &Rect) -> f64 {
        let w = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let h = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        self.area() - w.max(0.0) * h.max(0.0)
    }
}

/// Where a card sits: the middle of its top edge as a share of the window and a slight tilt in
/// degrees. Cards hang from their top edge (so the title is where the layout says whatever the
/// window's shape); a card's size comes from its depth (`look`), not from where it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pos {
    pub x: f64,
    pub y: f64,
    pub tilt: f64,
}

/// The five foreground slots: in the gutters beside the editor, best first.
const FRONT_AT: [(f64, f64); FRONT] = [
    (0.13, 0.16),
    (0.87, 0.20),
    (0.125, 0.47),
    (0.875, 0.56),
    (0.13, 0.76),
];

/// The background slots, best first. Each shows its title strip where nothing nearer covers
/// it: along the top edge above the editor, and in the gaps between the foreground cards in
/// the gutters. Where cards stack, the upper one is farther back, so the lower one only
/// covers the upper one's body.
const BACK_AT: [(f64, f64); SLOTS - FRONT] = [
    (0.34, 0.015),
    (0.15, 0.105),
    (0.84, 0.14),
    (0.66, 0.015),
    (0.15, 0.385),
    (0.86, 0.49),
    (0.5, 0.015),
    (0.13, 0.69),
    (0.87, 0.90),
    (0.9, 0.425),
    (0.83, 0.085),
    (0.92, 0.84),
    (0.07, 0.055),
    (0.91, 0.03),
    (0.88, 0.78),
];

/// Where slot `slot` is. The same slot always has the same place, so the same ranking always
/// gives the same picture.
pub fn slot_pos(slot: usize) -> Pos {
    let slot = slot.min(SLOTS - 1);
    let tilt = if slot < FRONT {
        ((slot * 37 % 11) as f64 - 5.0) * 0.5
    } else {
        0.0
    };
    let (x, y) = if slot < FRONT {
        FRONT_AT[slot]
    } else {
        BACK_AT[slot - FRONT]
    };
    Pos { x, y, tilt }
}

/// The card's rectangle in window shares, for a window `aspect` (width / height) wide.
pub fn card_rect(p: &Pos, scale: f64, aspect: f64) -> Rect {
    let w = CARD_W * scale;
    let h = w * 3.0 / 5.0 * aspect;
    Rect {
        x: p.x - w / 2.0,
        y: p.y,
        w,
        h,
    }
}

/// How far back a card is, 0 (front) to 1 (back), from its score relative to the best in the
/// same response, in steps of a tenth so small score changes don't move anything. A card in a
/// foreground slot is never further back than 0.4, a background one never nearer than 0.6:
/// the slot decides the layer, the score only how far into it.
pub fn depth(score: f64, top: f64, slot: usize) -> f64 {
    let rel = if top > 0.0 {
        (score / top).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let d = ((1.0 - rel) * 10.0).round() / 10.0;
    if slot < FRONT { d.min(0.4) } else { d.max(0.6) }
}

/// Scale and opacity for a depth. Front 1.0 / 1.0 .. back 0.6 / 0.45.
pub fn look(depth: f64) -> (f64, f64) {
    (1.0 - 0.4 * depth, 1.0 - 0.55 * depth)
}

/// The inline CSS that puts `c` in its place: only `transform` and `opacity` change from one
/// ranking to the next, so the page can slide, rescale and fade cards on the GPU. `z-index`
/// follows the slot, so nearer cards overlap farther ones; a card on its way out goes under
/// everything and fades to nothing.
pub fn card_style(c: &Card, quiet: bool) -> String {
    let p = slot_pos(c.slot);
    let (scale, opacity) = look(c.depth);
    let opacity = match (c.leaving, quiet) {
        (true, _) => 0.0,
        (false, true) => opacity * 0.55,
        (false, false) => opacity,
    };
    let z = if c.leaving { 1 } else { 100 - c.slot };
    format!(
        "transform: translate(calc({:.1}vw - 50%), {:.1}vh) rotate({:.1}deg) scale({:.2}); opacity: {:.2}; z-index: {z};",
        p.x * 100.0,
        p.y * 100.0,
        p.tilt,
        scale,
        opacity
    )
}

// ---- who sits where ----------------------------------------------------------------------

/// The new order of `hits` (indices, best first as the server returns them) given the order
/// the cards are in now. Cards in both keep their places unless a card below scores more than
/// `margin * top` above the one over it (then they swap); cards not seen before start at the
/// end and climb the same way. Cards not in `hits` are gone; at most `cap` are kept.
pub fn order(current: &[String], hits: &[RelatedHit], margin: f64, cap: usize) -> Vec<usize> {
    let top = hits.iter().map(|h| h.score).fold(0.0, f64::max);
    let mut idx: Vec<usize> = current
        .iter()
        .filter_map(|id| hits.iter().position(|h| h.id == *id))
        .collect();
    let seen: HashSet<usize> = idx.iter().copied().collect();
    idx.extend((0..hits.len()).filter(|i| !seen.contains(i)));
    // Bubble up; every swap removes an inversion, so it ends.
    let mut moved = true;
    while moved {
        moved = false;
        for i in 1..idx.len() {
            if hits[idx[i]].score - hits[idx[i - 1]].score > margin * top {
                idx.swap(i, i - 1);
                moved = true;
            }
        }
    }
    idx.truncate(cap);
    idx
}

/// One card in the field.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub body: String,
    pub slot: usize,
    pub depth: f64,
    /// Fading out: kept `MOVE` long, then dropped.
    pub leaving: bool,
    left_at: Option<Instant>,
}

/// The first characters of a card's body that a card in the background lays out: it shows two lines
/// (about 60 characters each), and laying out all of a 600-character body for it is wasted work.
pub const BACK_CHARS: usize = 140;

/// The body text a card's page element holds: all of it in the foreground, the start of it behind.
pub fn shown_body(c: &Card) -> &str {
    if c.slot < FRONT {
        return &c.body;
    }
    c.body
        .char_indices()
        .nth(BACK_CHARS)
        .map_or(&c.body, |(i, _)| &c.body[..i])
}

/// A ranking waiting to be shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub hits: Vec<RelatedHit>,
    /// Nothing to match yet: these are the most recent cards, shown dimmed in the background.
    pub quiet: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Field {
    /// Every card on the page, entering, settled or leaving, in the order they first appeared
    /// (a stable order, so the page never re-orders its elements and restarts a transition).
    pub cards: Vec<Card>,
    pub quiet: bool,
    hover: bool,
    /// Keyboard focus is in the field: the card you are about to open must not move either.
    kbd: bool,
    /// The card with keyboard focus (while `kbd`).
    pub focus: Option<String>,
    queued: Option<Update>,
}

impl Field {
    /// Frozen while the mouse is over the field or the keyboard is in it.
    pub fn frozen(&self) -> bool {
        self.hover || self.kbd
    }

    /// The keyboard is in the field (so its keys move through the cards).
    pub fn frozen_by_keys(&self) -> bool {
        self.kbd
    }

    /// Whether a ranking is waiting for the field to thaw.
    pub fn has_queued(&self) -> bool {
        self.queued.is_some()
    }

    /// Ids of the cards in the field, nearest first (leaving ones not counted).
    pub fn ids(&self) -> Vec<String> {
        let mut v: Vec<&Card> = self.cards.iter().filter(|c| !c.leaving).collect();
        v.sort_by_key(|c| c.slot);
        v.into_iter().map(|c| c.id.clone()).collect()
    }

    /// Show `u` while the user is still typing. A card sliding under the fingers makes every
    /// keystroke wait for a frame, so unless the foreground cards would change, `u` waits for
    /// the ranking asked for when typing pauses (which replaces it).
    pub fn apply_while_typing(&mut self, u: Update, now: Instant) {
        if self.front_changes(&u) {
            self.apply(u, now);
        } else {
            self.queued = Some(u);
        }
    }

    /// Would `u` put different cards in the foreground slots?
    fn front_changes(&self, u: &Update) -> bool {
        if u.quiet || self.quiet {
            return true;
        }
        let now = self.ids();
        let next: Vec<&str> = order(&now, &u.hits, MARGIN, SLOTS)
            .into_iter()
            .map(|i| u.hits[i].id.as_str())
            .collect();
        let front = |ids: &[&str]| -> HashSet<String> {
            ids.iter().take(FRONT).map(|s| s.to_string()).collect()
        };
        let now: Vec<&str> = now.iter().map(String::as_str).collect();
        front(&now) != front(&next)
    }

    /// Show `u` now, or after the mouse has left if the field is frozen.
    pub fn apply(&mut self, u: Update, now: Instant) {
        if self.frozen() {
            self.queued = Some(u);
        } else {
            self.queued = None;
            self.commit(u, now);
        }
    }

    fn thaw(&mut self, now: Instant) {
        if !self.frozen()
            && let Some(u) = self.queued.take()
        {
            self.commit(u, now);
        }
    }

    pub fn set_hover(&mut self, on: bool, now: Instant) {
        self.hover = on;
        self.thaw(now);
    }

    /// Keyboard focus entered (`true`: on the best card) or left the field.
    pub fn set_focus(&mut self, on: bool, now: Instant) {
        self.kbd = on;
        self.focus = if on {
            self.focus
                .clone()
                .filter(|f| self.ids().contains(f))
                .or_else(|| self.ids().into_iter().next())
        } else {
            None
        };
        self.thaw(now);
    }

    /// Move keyboard focus `by` cards through the depth order (stays at the ends).
    pub fn move_focus(&mut self, by: isize) {
        let ids = self.ids();
        if !self.kbd || ids.is_empty() {
            return;
        }
        let at = self
            .focus
            .as_ref()
            .and_then(|f| ids.iter().position(|i| i == f))
            .map_or(0, |p| p.saturating_add_signed(by).min(ids.len() - 1));
        self.focus = Some(ids[at].clone());
    }

    fn commit(&mut self, u: Update, now: Instant) {
        let current = self.ids();
        let (first, cap) = if u.quiet {
            (FRONT, QUIET_SLOTS)
        } else {
            (0, SLOTS)
        };
        let order = if u.quiet {
            (0..u.hits.len().min(cap)).collect()
        } else {
            order(&current, &u.hits, MARGIN, cap)
        };
        let top = u.hits.iter().map(|h| h.score).fold(0.0, f64::max);
        let keep: HashSet<&str> = order.iter().map(|&i| u.hits[i].id.as_str()).collect();
        for c in &mut self.cards {
            if !c.leaving && !keep.contains(c.id.as_str()) {
                c.leaving = true;
                c.left_at = Some(now);
            }
        }
        for (n, &i) in order.iter().enumerate() {
            let h = &u.hits[i];
            let slot = first + n;
            let d = depth(h.score, top, slot);
            match self.cards.iter_mut().find(|c| c.id == h.id) {
                Some(c) => {
                    c.title = h.title.clone();
                    c.body = h.body.clone();
                    c.slot = slot;
                    c.depth = d;
                    c.leaving = false;
                    c.left_at = None;
                }
                None => self.cards.push(Card {
                    id: h.id.clone(),
                    title: h.title.clone(),
                    body: h.body.clone(),
                    slot,
                    depth: d,
                    leaving: false,
                    left_at: None,
                }),
            }
        }
        self.quiet = u.quiet;
        if self.focus.as_ref().is_some_and(|f| !self.ids().contains(f)) {
            self.focus = self.ids().into_iter().next();
        }
    }

    /// Drop the cards that have finished fading out.
    pub fn prune(&mut self, now: Instant) {
        self.cards
            .retain(|c| c.left_at.is_none_or(|t| now < t + MOVE));
    }

    /// When the next leaving card is done fading.
    pub fn prune_deadline(&self) -> Option<Instant> {
        self.cards
            .iter()
            .filter_map(|c| c.left_at)
            .min()
            .map(|t| t + MOVE)
    }
}

// ---- when to ask -------------------------------------------------------------------------

/// Decides when the next request goes out: `DEBOUNCE` after the last change, but at most
/// `MAX_INTERVAL` after the first one nobody has asked about yet; never while one is out; and
/// a response is only accepted if it is the one still wanted.
#[derive(Debug, Default)]
pub struct Scheduler {
    first: Option<Instant>,
    last: Option<Instant>,
    in_flight: Option<u64>,
    seq: u64,
}

impl Scheduler {
    /// What the query depends on (text around the caret, the open card) changed at `now`.
    pub fn touch(&mut self, now: Instant) {
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    /// When a request is due; `None` if nothing changed or one is already out.
    pub fn due(&self) -> Option<Instant> {
        if self.in_flight.is_some() {
            return None;
        }
        let (first, last) = (self.first?, self.last?);
        Some((last + DEBOUNCE).min(first + MAX_INTERVAL))
    }

    /// A change was seen less than `DEBOUNCE` ago: the user is still typing.
    pub fn typing(&self, now: Instant) -> bool {
        self.last.is_some_and(|l| now < l + DEBOUNCE)
    }

    /// Start the request if it is due: returns its number.
    pub fn start(&mut self, now: Instant) -> Option<u64> {
        if self.due()? > now {
            return None;
        }
        self.seq += 1;
        self.in_flight = Some(self.seq);
        self.first = None;
        self.last = None;
        Some(self.seq)
    }

    /// Request `seq` answered. True if it is the one still wanted; false if it was dropped
    /// (see `invalidate`) or superseded, and its answer must be ignored.
    pub fn finish(&mut self, seq: u64) -> bool {
        if self.in_flight == Some(seq) {
            self.in_flight = None;
            true
        } else {
            false
        }
    }

    /// The request in flight asks about something that is no longer open (another card was
    /// opened): forget it, so its answer is dropped and the next request may go.
    pub fn invalidate(&mut self) {
        self.in_flight = None;
    }

    pub fn in_flight(&self) -> Option<u64> {
        self.in_flight
    }
}

// ---- links -------------------------------------------------------------------------------

/// The text that links to card `id`.
pub fn link_text(id: &str) -> String {
    format!("[[{id}]]")
}

/// The cards `body` links to.
pub fn linked(body: &str) -> HashSet<String> {
    l15_core::links(body).into_iter().collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(super) fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    pub(super) fn hit(id: &str, score: f64) -> RelatedHit {
        RelatedHit {
            id: id.into(),
            title: format!("T{id}"),
            snippet: format!("S{id}"),
            body: format!("B{id}"),
            score,
        }
    }
    pub(super) fn hits(v: &[(&str, f64)]) -> Vec<RelatedHit> {
        v.iter().map(|(i, s)| hit(i, *s)).collect()
    }
    pub(super) fn upd(v: &[(&str, f64)]) -> Update {
        Update {
            hits: hits(v),
            quiet: false,
        }
    }
    fn slot_of(f: &Field, id: &str) -> usize {
        f.cards.iter().find(|c| c.id == id).unwrap().slot
    }
    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // -- query extraction --

    #[test]
    fn the_query_is_the_title_the_previous_and_the_current_paragraph() {
        let body = "first para\n\nsecond para here\nstill second\n\nthird para";
        let caret = body.find("still").unwrap();
        let q = query_text(body, caret, "My Title");
        assert_eq!(q.text, "My Title first para second para here still second");
        assert_eq!(q.words, 7);
    }
    #[test]
    fn a_caret_in_the_first_paragraph_has_no_previous_one() {
        let body = "one two\n\nthree four";
        assert_eq!(query_text(body, 2, "").text, "one two");
    }
    #[test]
    fn a_caret_in_the_gap_belongs_to_the_paragraph_above() {
        let body = "one two\n\n\n\nthree four";
        let q = query_text(body, 9, "");
        assert_eq!(q.text, "one two");
        // At the very end the last paragraph is current and the one before it is added.
        assert_eq!(
            query_text(body, body.chars().count(), "").text,
            "one two three four"
        );
    }
    #[test]
    fn a_blank_line_with_spaces_still_separates_paragraphs() {
        let body = "aa bb\n   \ncc dd";
        assert_eq!(query_text(body, 0, "").text, "aa bb");
    }
    #[test]
    fn the_caret_is_a_char_index_not_a_byte_index() {
        let body = "ééé ééé\n\nxx yy";
        assert_eq!(query_text(body, 12, "").text, "ééé ééé xx yy");
        assert_eq!(query_text(body, 2, "").text, "ééé ééé");
    }
    #[test]
    fn an_empty_body_has_only_the_title_and_no_words() {
        let q = query_text("", 0, "Just a title");
        assert_eq!(q.text, "Just a title");
        assert_eq!(q.words, 0);
        assert!(q.quiet());
    }
    #[test]
    fn a_few_words_are_enough_to_leave_quiet() {
        assert!(query_text("one two", 7, "t").quiet());
        assert!(!query_text("one two three", 13, "t").quiet());
    }
    #[test]
    fn the_query_is_capped_at_300_words_keeping_the_current_paragraph_first() {
        let prev = (0..200)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let cur = (0..200)
            .map(|i| format!("c{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let body = format!("{prev}\n\n{cur}");
        let q = query_text(&body, body.chars().count(), "");
        assert_eq!(q.words, 300);
        let w: Vec<&str> = q.text.split(' ').collect();
        assert_eq!(w.len(), 300);
        assert_eq!(
            w[0], "p100",
            "the older paragraph gives up its oldest words"
        );
        assert_eq!(w[299], "c199");
    }
    #[test]
    fn a_long_paragraph_is_cut_around_the_caret() {
        let cur = (0..1000)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let caret = cur.find("w500 ").unwrap();
        let q = query_text(&cur, caret, "");
        let w: Vec<&str> = q.text.split(' ').collect();
        assert_eq!(w.len(), 300);
        assert_eq!((w[0], w[299]), ("w350", "w649"));
        // Near the start and the end the window stays inside the paragraph.
        assert_eq!(query_text(&cur, 0, "").text.split(' ').next(), Some("w0"));
        let end = query_text(&cur, cur.len(), "");
        assert_eq!(end.text.split(' ').next_back(), Some("w999"));
        assert_eq!(end.words, 300);
    }
    #[test]
    fn the_title_is_not_counted_and_capped_at_30_words() {
        let title = (0..50)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let q = query_text("a b c", 0, &title);
        assert_eq!(q.words, 3);
        assert_eq!(q.text.split(' ').count(), 33);
    }
    #[test]
    fn the_query_stays_under_the_servers_size_limit() {
        let word = "x".repeat(50);
        let body = vec![word.as_str(); 290].join(" ");
        let q = query_text(&body, body.len(), "Title");
        assert!(q.text.len() <= 3800, "{}", q.text.len());
        assert!(q.text.starts_with("Title "));
        assert!(q.words < 290 && q.words > 0);
    }

    // -- depth and layout --

    #[test]
    fn depth_is_the_score_relative_to_the_top_one() {
        assert_eq!(depth(10.0, 10.0, 0), 0.0);
        assert_eq!(depth(8.0, 10.0, 0), 0.2);
        assert_eq!(depth(5.0, 10.0, 7), 0.6);
        assert_eq!(depth(1.0, 10.0, 7), 0.9);
        assert_eq!(depth(0.0, 10.0, 7), 1.0);
    }
    #[test]
    fn depth_is_quantised_clamped_and_split_by_layer() {
        assert_eq!(depth(8.04, 10.0, 0), 0.2, "steps of a tenth");
        assert_eq!(
            depth(2.0, 10.0, 1),
            0.4,
            "foreground is never further back than .4"
        );
        assert_eq!(
            depth(9.5, 10.0, FRONT),
            0.6,
            "background is never nearer than .6"
        );
        assert_eq!(depth(12.0, 10.0, 0), 0.0, "above the top is the top");
        assert_eq!(depth(-1.0, 10.0, 9), 1.0);
        assert_eq!(depth(3.0, 0.0, 0), 0.4, "no top score: everything is far");
    }
    #[test]
    fn look_runs_from_front_to_back() {
        assert_eq!(look(0.0), (1.0, 1.0));
        let (s, o) = look(1.0);
        assert!((s - 0.6).abs() < 1e-9 && (o - 0.45).abs() < 1e-9);
    }
    #[test]
    fn the_layout_is_deterministic_and_every_slot_has_its_own_place() {
        let a: Vec<Pos> = (0..SLOTS).map(slot_pos).collect();
        let b: Vec<Pos> = (0..SLOTS).map(slot_pos).collect();
        assert_eq!(a, b);
        for i in 0..SLOTS {
            for j in i + 1..SLOTS {
                assert!(
                    (a[i].x - a[j].x).abs() > 1e-3 || (a[i].y - a[j].y).abs() > 1e-3,
                    "{i} and {j} share a place"
                );
            }
        }
        assert_eq!(
            slot_pos(SLOTS + 5),
            slot_pos(SLOTS - 1),
            "out of range is the last slot"
        );
    }
    #[test]
    fn everything_is_on_screen_and_the_tilt_is_slight() {
        for s in 0..SLOTS {
            let p = slot_pos(s);
            assert!(
                (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y),
                "{s}: {p:?}"
            );
            assert!(p.tilt.abs() <= 2.5, "{s}: {}", p.tilt);
        }
        let tilts: HashSet<i64> = (0..SLOTS)
            .map(|s| (slot_pos(s).tilt * 10.0) as i64)
            .collect();
        assert!(tilts.len() > 3, "cards are not all tilted alike");
    }
    #[test]
    fn no_foreground_card_is_hidden_behind_the_editor() {
        for aspect in [1.2, 4.0 / 3.0, 1.6, 16.0 / 9.0, 2.4] {
            for s in 0..FRONT {
                // At its biggest (depth 0) and at the foreground's farthest (depth .4).
                for d in [0.0, 0.4] {
                    let r = card_rect(&slot_pos(s), look(d).0, aspect);
                    let seen = r.uncovered(&EDITOR) / r.area();
                    assert!(
                        seen >= 0.9,
                        "slot {s} at aspect {aspect}, depth {d}: {seen:.2} visible"
                    );
                }
            }
        }
    }
    #[test]
    fn foreground_cards_stay_inside_the_window() {
        for s in 0..FRONT {
            let r = card_rect(&slot_pos(s), 1.0, 1.6);
            assert!(r.x >= 0.0 && r.x + r.w <= 1.0, "{s}: {r:?}");
        }
    }
    #[test]
    fn background_cards_are_spread_wider_than_the_foreground() {
        let spread = |r: std::ops::Range<usize>| {
            let xs: Vec<f64> = r.map(|s| slot_pos(s).x).collect();
            xs.iter().cloned().fold(0.0, f64::max) - xs.iter().cloned().fold(1.0, f64::min)
        };
        assert!(spread(FRONT..SLOTS) >= 0.6);
    }
    /// The share of slot `slot`'s title band (its top 30%) that is inside the window and not
    /// under the editor, the window's own controls (`CHROME`) or, with `stacked`, any card in a
    /// nearer slot (`scales[i]` is slot i's scale), sampled on a grid.
    fn title_band_visible(slot: usize, scales: &[f64], aspect: f64, stacked: bool) -> f64 {
        let rects: Vec<Rect> = (0..=slot)
            .map(|s| card_rect(&slot_pos(s), scales[s], aspect))
            .collect();
        let r = rects[slot];
        let inside =
            |q: &Rect, x: f64, y: f64| x >= q.x && x <= q.x + q.w && y >= q.y && y <= q.y + q.h;
        let (nx, ny) = (24, 4);
        let mut seen = 0;
        for i in 0..nx {
            for j in 0..ny {
                let x = r.x + r.w * (i as f64 + 0.5) / nx as f64;
                let y = r.y + r.h * 0.3 * (j as f64 + 0.5) / ny as f64;
                let hidden = !(0.0..=1.0).contains(&x)
                    || !(0.0..=1.0).contains(&y)
                    || inside(&EDITOR, x, y)
                    || CHROME.iter().any(|c| inside(c, x, y))
                    || (stacked && rects[..slot].iter().any(|q| inside(q, x, y)));
                seen += usize::from(!hidden);
            }
        }
        seen as f64 / (nx * ny) as f64
    }
    /// The scales the field can be in: every card as near as its layer allows, as far, and the
    /// two mixes (the foreground big and the background small covers the most).
    fn scale_sets() -> Vec<Vec<f64>> {
        let (fn_, ff) = (look(0.0).0, look(0.4).0);
        let (bn, bf) = (look(0.6).0, look(1.0).0);
        [(fn_, bn), (ff, bf), (fn_, bf), (ff, bn)]
            .iter()
            .map(|&(f, b)| (0..SLOTS).map(|s| if s < FRONT { f } else { b }).collect())
            .collect()
    }
    #[test]
    fn every_cards_title_band_shows_at_the_usual_window_sizes() {
        // Not under the editor, off the window, under the window's controls or under any card
        // in front of it: 1280x800, 1920x1080 and 1024x768, every scale combination.
        for (w, h) in [(1280.0, 800.0), (1920.0, 1080.0), (1024.0, 768.0)] {
            for scales in scale_sets() {
                for s in 0..SLOTS {
                    let seen = title_band_visible(s, &scales, w / h, true);
                    assert!(
                        seen >= 0.5,
                        "slot {s} at {w}x{h}, scale {}: {seen:.2} of the title band",
                        scales[s]
                    );
                }
            }
        }
    }
    #[test]
    fn every_cards_title_band_clears_the_editor_in_other_window_shapes_too() {
        for aspect in [1.2, 4.0 / 3.0, 16.0 / 10.0, 16.0 / 9.0, 21.0 / 9.0] {
            for scales in scale_sets() {
                for s in 0..SLOTS {
                    let seen = title_band_visible(s, &scales, aspect, false);
                    assert!(seen >= 0.5, "slot {s} at aspect {aspect:.2}: {seen:.2}");
                }
            }
        }
    }
    #[test]
    fn a_title_band_hidden_by_the_editor_or_off_screen_counts_as_hidden() {
        // The helper itself: a card dead centre is under the editor.
        assert!(
            Rect {
                x: 0.3,
                y: 0.3,
                w: 0.1,
                h: 0.1
            }
            .uncovered(&EDITOR)
            .abs()
                < 1e-9
        );
    }
    #[test]
    fn uncovered_is_the_area_the_other_rect_leaves() {
        let a = Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
        let half = Rect {
            x: 0.5,
            y: -1.0,
            w: 1.0,
            h: 3.0,
        };
        assert!((a.uncovered(&half) - 0.5).abs() < 1e-9);
        let away = Rect {
            x: 2.0,
            y: 2.0,
            w: 1.0,
            h: 1.0,
        };
        assert_eq!(a.uncovered(&away), 1.0);
        assert_eq!(a.uncovered(&a), 0.0);
    }

    // -- hysteresis --

    #[test]
    fn near_ties_keep_their_places_and_clear_changes_swap() {
        let h = hits(&[("b", 10.0), ("a", 9.0), ("c", 3.0)]);
        // Currently a, b, c: b is better by 1.0 = 10% of top, under the 15% margin.
        assert_eq!(order(&ids(&["a", "b", "c"]), &h, MARGIN, 20), vec![1, 0, 2]);
        let h = hits(&[("b", 10.0), ("a", 8.0), ("c", 3.0)]);
        // 2.0 = 20% > 15%: they swap.
        assert_eq!(order(&ids(&["a", "b", "c"]), &h, MARGIN, 20), vec![0, 1, 2]);
    }
    #[test]
    fn a_swap_needs_more_than_the_margin_not_exactly_the_margin() {
        let h = hits(&[("b", 10.0), ("a", 8.5)]);
        assert_eq!(order(&ids(&["a", "b"]), &h, 0.15, 20), vec![1, 0]);
        let h = hits(&[("b", 10.0), ("a", 8.4)]);
        assert_eq!(order(&ids(&["a", "b"]), &h, 0.15, 20), vec![0, 1]);
    }
    #[test]
    fn a_first_ranking_is_in_the_servers_order() {
        let h = hits(&[("a", 10.0), ("b", 9.9), ("c", 5.0), ("d", 1.0)]);
        assert_eq!(order(&[], &h, MARGIN, 20), vec![0, 1, 2, 3]);
    }
    #[test]
    fn a_new_card_climbs_only_past_clearly_worse_cards() {
        // x is new with 9.0 (a near-tie with a's 10.0, clearly above b's 5.0 and c's 4.0).
        let h = hits(&[("a", 10.0), ("x", 9.0), ("b", 5.0), ("c", 4.0)]);
        assert_eq!(
            order(&ids(&["a", "b", "c"]), &h, MARGIN, 20),
            vec![0, 1, 2, 3]
        );
        // A new top card does not leap over a near-tie either, but over the rest.
        let h = hits(&[("x", 10.0), ("a", 9.0), ("b", 5.0), ("c", 4.0)]);
        assert_eq!(
            order(&ids(&["a", "b", "c"]), &h, MARGIN, 20),
            vec![1, 0, 2, 3]
        );
    }
    #[test]
    fn cards_missing_from_the_ranking_leave_and_the_cap_applies() {
        let h = hits(&[("a", 10.0), ("c", 9.0)]);
        assert_eq!(order(&ids(&["a", "b", "c"]), &h, MARGIN, 20), vec![0, 1]);
        let h = hits(&[("a", 10.0), ("b", 9.0), ("c", 8.0)]);
        assert_eq!(order(&[], &h, MARGIN, 2), vec![0, 1]);
    }
    #[test]
    fn ordering_is_stable_when_nothing_changed() {
        let h = hits(&[("a", 10.0), ("b", 6.0), ("c", 2.0)]);
        let cur = ids(&["a", "b", "c"]);
        assert_eq!(order(&cur, &h, MARGIN, 20), vec![0, 1, 2]);
        assert_eq!(order(&cur, &h, MARGIN, 20), vec![0, 1, 2]);
    }

    // -- the field --

    #[test]
    fn the_first_five_are_foreground_and_the_rest_background() {
        let t = Instant::now();
        let mut f = Field::default();
        let v: Vec<(String, f64)> = (0..20)
            .map(|i| (format!("c{i}"), 20.0 - i as f64))
            .collect();
        let v: Vec<(&str, f64)> = v.iter().map(|(s, x)| (s.as_str(), *x)).collect();
        f.apply(upd(&v), t);
        assert_eq!(f.cards.len(), 20);
        for (i, c) in f.cards.iter().enumerate() {
            assert_eq!(c.slot, i);
            assert_eq!(c.depth <= 0.4, i < FRONT, "{i}");
            assert!(!c.leaving);
        }
        assert_eq!(f.ids()[0], "c0");
    }
    #[test]
    fn a_card_that_drops_out_fades_and_is_pruned_after_the_move_time() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0)]), t);
        f.apply(upd(&[("a", 10.0)]), t + ms(1000));
        let b = f.cards.iter().find(|c| c.id == "b").unwrap();
        assert!(b.leaving);
        assert_eq!(f.ids(), vec!["a"], "a leaving card is not a candidate");
        assert_eq!(f.prune_deadline(), Some(t + ms(1000) + MOVE));
        f.prune(t + ms(1399));
        assert_eq!(f.cards.len(), 2);
        f.prune(t + ms(1400));
        assert_eq!(f.cards.len(), 1);
        assert_eq!(f.prune_deadline(), None);
    }
    #[test]
    fn a_returning_card_is_the_same_card_not_a_new_one() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0)]), t);
        f.apply(upd(&[("a", 10.0)]), t + ms(100));
        f.apply(upd(&[("a", 10.0), ("b", 9.5)]), t + ms(200));
        assert_eq!(f.cards.len(), 2);
        assert!(!f.cards[1].leaving);
        assert_eq!(f.prune_deadline(), None);
    }
    #[test]
    fn cards_never_change_their_place_in_the_list() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 5.0), ("c", 1.0)]), t);
        f.apply(upd(&[("c", 10.0), ("b", 5.0), ("a", 1.0), ("d", 0.5)]), t);
        let order: Vec<&str> = f.cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(order, ["a", "b", "c", "d"]);
        assert_eq!(slot_of(&f, "c"), 0);
        assert_eq!(slot_of(&f, "a"), 2);
    }
    #[test]
    fn a_near_tie_in_the_field_does_not_swap_cards() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.5)]), t);
        f.apply(upd(&[("b", 10.0), ("a", 9.5)]), t);
        assert_eq!((slot_of(&f, "a"), slot_of(&f, "b")), (0, 1));
        f.apply(upd(&[("b", 10.0), ("a", 5.0)]), t);
        assert_eq!((slot_of(&f, "a"), slot_of(&f, "b")), (1, 0));
    }
    #[test]
    fn a_quiet_field_is_the_recent_cards_in_background_slots_only() {
        let t = Instant::now();
        let mut f = Field::default();
        let recent: Vec<RelatedHit> = (0..30).map(|i| hit(&format!("r{i}"), 0.0)).collect();
        f.apply(
            Update {
                hits: recent,
                quiet: true,
            },
            t,
        );
        assert!(f.quiet);
        assert_eq!(f.cards.len(), 15, "the 15 background slots");
        assert_eq!(QUIET_SLOTS, 15);
        assert!(f.cards.iter().all(|c| c.slot >= FRONT && c.depth >= 0.6));
        assert_eq!(slot_of(&f, "r0"), FRONT);
        // Words arrive: the same cards move forward as a ranking, and the field is not quiet.
        f.apply(upd(&[("r3", 10.0), ("r0", 2.0)]), t);
        assert!(!f.quiet);
        assert_eq!(slot_of(&f, "r3"), 0);
    }
    #[test]
    fn the_depth_of_a_card_follows_its_score() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 7.0)]), t);
        assert_eq!(f.cards[0].depth, 0.0);
        assert_eq!(f.cards[1].depth, 0.3);
        assert_eq!(f.cards[1].title, "Tb");
        assert_eq!(f.cards[1].body, "Bb");
    }

    // -- freezing --

    #[test]
    fn a_hovered_field_does_not_move_and_catches_up_when_the_mouse_leaves() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 5.0)]), t);
        f.set_hover(true, t);
        assert!(f.frozen());
        f.apply(upd(&[("b", 10.0), ("a", 1.0), ("c", 3.0)]), t);
        assert!(f.has_queued());
        assert_eq!((slot_of(&f, "a"), slot_of(&f, "b")), (0, 1));
        assert_eq!(f.cards.len(), 2);
        f.set_hover(false, t + ms(10));
        assert!(!f.has_queued());
        assert_eq!(
            (slot_of(&f, "a"), slot_of(&f, "b"), slot_of(&f, "c")),
            (2, 0, 1)
        );
        assert_eq!(f.cards.len(), 3);
    }
    #[test]
    fn only_the_latest_queued_ranking_is_shown() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0)]), t);
        f.set_hover(true, t);
        f.apply(upd(&[("x", 10.0)]), t);
        f.apply(upd(&[("y", 10.0)]), t);
        f.set_hover(false, t);
        assert_eq!(f.ids(), vec!["y"]);
        assert!(f.cards.iter().all(|c| c.id != "x"));
    }
    #[test]
    fn leaving_the_field_with_nothing_queued_changes_nothing() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0)]), t);
        f.set_hover(true, t);
        f.set_hover(false, t);
        assert_eq!(f.ids(), vec!["a"]);
    }
    #[test]
    fn keyboard_focus_freezes_too_and_the_mouse_leaving_does_not_thaw_it() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0)]), t);
        f.set_focus(true, t);
        f.set_hover(true, t);
        f.apply(upd(&[("b", 10.0)]), t);
        f.set_hover(false, t);
        assert!(f.frozen() && f.has_queued());
        assert_eq!(f.ids(), vec!["a"]);
        f.set_focus(false, t);
        assert_eq!(f.ids(), vec!["b"]);
    }
    #[test]
    fn keyboard_focus_walks_the_depth_order_and_stays_at_the_ends() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 8.0), ("c", 1.0)]), t);
        f.move_focus(1);
        assert_eq!(f.focus, None, "not in the field: nothing to move");
        f.set_focus(true, t);
        assert_eq!(f.focus.as_deref(), Some("a"));
        f.move_focus(1);
        assert_eq!(f.focus.as_deref(), Some("b"));
        f.move_focus(1);
        f.move_focus(1);
        assert_eq!(f.focus.as_deref(), Some("c"));
        f.move_focus(-1);
        assert_eq!(f.focus.as_deref(), Some("b"));
        f.move_focus(-5);
        assert_eq!(f.focus.as_deref(), Some("a"));
        f.set_focus(false, t);
        assert_eq!(f.focus, None);
        f.set_focus(true, t);
        assert_eq!(f.focus.as_deref(), Some("a"));
    }
    #[test]
    fn focus_on_an_empty_field_is_nowhere() {
        let t = Instant::now();
        let mut f = Field::default();
        f.set_focus(true, t);
        f.move_focus(1);
        assert_eq!(f.focus, None);
    }
    #[test]
    fn a_focused_card_that_leaves_hands_focus_to_the_best_one() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 8.0)]), t);
        f.set_focus(true, t);
        f.move_focus(1);
        f.set_focus(false, t);
        f.set_focus(true, t);
        f.move_focus(1);
        assert_eq!(f.focus.as_deref(), Some("b"));
        // Frozen by focus: the new ranking waits, so the focused card is still there.
        f.apply(upd(&[("a", 10.0)]), t);
        assert_eq!(f.focus.as_deref(), Some("b"));
        f.set_hover(true, t);
        f.set_focus(false, t);
        f.set_hover(false, t);
        assert_eq!(f.ids(), vec!["a"]);
    }

    // -- scheduling --

    #[test]
    fn nothing_is_due_until_something_changes() {
        let s = Scheduler::default();
        assert_eq!(s.due(), None);
    }
    #[test]
    fn holding_rankings_while_typing_is_off_unless_asked_for() {
        // L15_FIELD_HOLD is not set in the test environment.
        assert!(!hold_while_typing());
    }
    #[test]
    fn a_request_is_due_400_ms_after_typing_stops() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        assert_eq!(s.due(), Some(t + ms(400)));
        s.touch(t + ms(100));
        assert_eq!(s.due(), Some(t + ms(500)));
        assert_eq!(s.start(t + ms(499)), None);
        assert_eq!(s.start(t + ms(500)), Some(1));
    }
    #[test]
    fn typing_is_a_change_less_than_the_debounce_ago() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        assert!(!s.typing(t), "nothing changed yet");
        s.touch(t);
        assert!(s.typing(t + ms(399)));
        assert!(!s.typing(t + ms(400)));
        s.touch(t + ms(450));
        assert!(s.typing(t + ms(500)));
        let n = s.start(t + ms(850)).unwrap();
        assert!(!s.typing(t + ms(850)), "a request answers what was typed");
        s.finish(n);
    }
    #[test]
    fn while_typing_a_ranking_that_keeps_the_foreground_waits() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0), ("c", 3.0)]), t);
        // Same foreground cards, only the scores moved: nothing slides under the fingers.
        f.apply_while_typing(upd(&[("a", 10.0), ("b", 9.0), ("c", 5.0)]), t);
        assert!(f.has_queued());
        assert_eq!(f.cards[2].depth, depth(3.0, 10.0, 2));
        // The ranking asked for after the pause replaces the waiting one, and shows.
        f.apply(upd(&[("a", 10.0), ("b", 9.0), ("c", 6.0)]), t + ms(400));
        assert!(!f.has_queued());
        assert_eq!(f.cards[2].depth, depth(6.0, 10.0, 2));
    }
    #[test]
    fn while_typing_a_new_foreground_card_shows_at_once() {
        let t = Instant::now();
        let mut f = Field::default();
        let old: Vec<(String, f64)> = (0..6).map(|i| (format!("o{i}"), 10.0 - i as f64)).collect();
        let old: Vec<(&str, f64)> = old.iter().map(|(a, b)| (a.as_str(), *b)).collect();
        f.apply(upd(&old), t);
        f.apply_while_typing(
            upd(&[
                ("n", 30.0),
                ("o0", 10.0),
                ("o1", 9.0),
                ("o2", 8.0),
                ("o3", 7.0),
            ]),
            t,
        );
        assert!(!f.has_queued());
        assert!(f.ids().contains(&"n".to_string()));
        assert_eq!(slot_of(&f, "n"), 0);
    }
    #[test]
    fn while_typing_a_swap_inside_the_foreground_waits() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 5.0)]), t);
        f.apply_while_typing(upd(&[("b", 10.0), ("a", 5.0)]), t);
        // Same five cards in front, different order: depth changes but nobody enters or leaves.
        assert!(f.has_queued());
        assert_eq!(slot_of(&f, "a"), 0);
    }
    #[test]
    fn a_quiet_ranking_shows_even_while_typing() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0)]), t);
        let mut q = upd(&[("r", 1.0)]);
        q.quiet = true;
        f.apply_while_typing(q, t);
        assert!(!f.has_queued());
        assert!(f.quiet);
    }
    #[test]
    fn either_side_being_quiet_is_enough_to_show_at_once() {
        let t = Instant::now();
        // A quiet field meeting a real ranking over the same cards.
        let mut f = Field::default();
        let mut q = upd(&[("a", 1.0), ("b", 1.0)]);
        q.quiet = true;
        f.apply(q, t);
        f.apply_while_typing(upd(&[("a", 10.0), ("b", 9.0)]), t);
        assert!(!f.has_queued(), "a quiet field takes the first ranking");
        // A real field meeting a quiet ranking over the same cards.
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0)]), t);
        let mut q = upd(&[("a", 1.0), ("b", 1.0)]);
        q.quiet = true;
        f.apply_while_typing(q, t);
        assert!(!f.has_queued());
        assert!(f.quiet);
    }
    #[test]
    fn a_ranking_shown_after_a_held_one_drops_the_held_one() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0)]), t);
        f.apply_while_typing(upd(&[("a", 10.0), ("b", 8.0)]), t);
        f.apply(upd(&[("a", 10.0), ("b", 7.0)]), t + ms(400));
        f.set_hover(true, t + ms(450));
        f.set_hover(false, t + ms(460));
        assert_eq!(
            f.cards[1].depth,
            depth(7.0, 10.0, 1),
            "the stale one stayed dropped"
        );
    }
    #[test]
    fn continuous_typing_is_asked_about_every_1500_ms() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        let mut asked = vec![];
        for i in 0..=60u64 {
            let now = t + ms(i * 100);
            if s.start(now).is_some() {
                asked.push(i * 100);
                s.finish(s.in_flight().unwrap());
            }
            s.touch(now);
        }
        assert_eq!(asked, vec![1500, 3000, 4500, 6000], "{asked:?}");
    }
    #[test]
    fn the_deadline_never_passes_the_first_change_plus_the_maximum() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        s.touch(t + ms(1400));
        assert_eq!(s.due(), Some(t + ms(1500)));
        s.touch(t + ms(1450));
        assert_eq!(s.due(), Some(t + ms(1500)));
    }
    #[test]
    fn never_two_requests_at_once() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        let n = s.start(t + ms(400)).unwrap();
        s.touch(t + ms(400));
        assert_eq!(s.due(), None, "one is out");
        assert_eq!(s.start(t + ms(5000)), None);
        assert!(s.finish(n));
        assert_eq!(
            s.due(),
            Some(t + ms(800)),
            "the change made meanwhile is still wanted"
        );
        assert_eq!(s.start(t + ms(800)), Some(n + 1));
    }
    #[test]
    fn an_answer_is_accepted_once() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        let n = s.start(t + ms(400)).unwrap();
        assert!(s.finish(n));
        assert!(!s.finish(n));
    }
    #[test]
    fn the_answer_to_a_dropped_request_is_ignored() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        let old = s.start(t + ms(400)).unwrap();
        s.invalidate();
        assert_eq!(s.in_flight(), None);
        s.touch(t + ms(410));
        let new = s.start(t + ms(900)).unwrap();
        assert!(!s.finish(old), "stale");
        assert_eq!(s.in_flight(), Some(new), "the newer request is untouched");
        assert!(s.finish(new));
    }
    #[test]
    fn a_dropped_request_is_ignored_even_if_no_new_one_started() {
        let t = Instant::now();
        let mut s = Scheduler::default();
        s.touch(t);
        let old = s.start(t + ms(400)).unwrap();
        s.invalidate();
        assert!(!s.finish(old));
    }

    // -- links --

    #[test]
    fn a_link_is_the_id_in_double_brackets() {
        assert_eq!(link_text("abc"), "[[abc]]");
    }
    #[test]
    fn linked_cards_are_found_in_the_body() {
        let l = linked("see [[a]] and [[b|label]] but not `[[c]]`");
        assert_eq!(l, ["a", "b"].iter().map(|s| s.to_string()).collect());
        assert!(linked("").is_empty());
    }
}

#[cfg(test)]
mod style_tests {
    use super::tests::{ms, upd};
    use super::*;

    fn card(slot: usize, depth: f64, leaving: bool) -> Card {
        Card {
            id: "c".into(),
            title: "t".into(),
            body: "s".into(),
            slot,
            depth,
            leaving,
            left_at: None,
        }
    }

    #[test]
    fn a_card_in_the_background_holds_only_the_start_of_its_body() {
        let mut c = card(5, 0.6, false);
        c.body = "é".repeat(BACK_CHARS + 50);
        assert_eq!(shown_body(&c).chars().count(), BACK_CHARS);
        c.body = "é".repeat(BACK_CHARS);
        assert_eq!(shown_body(&c), c.body, "exactly the limit is not cut");
        c.slot = FRONT - 1;
        c.body = "x".repeat(600);
        assert_eq!(shown_body(&c).len(), 600, "the foreground holds it all");
        assert!(slot_pos(FRONT).tilt == 0.0 && slot_pos(0).tilt != 0.0);
    }
    #[test]
    fn a_card_is_placed_with_transform_and_opacity_only() {
        let css = card_style(&card(0, 0.0, false), false);
        let p = slot_pos(0);
        assert!(css.contains(&format!("{:.1}vw", p.x * 100.0)), "{css}");
        assert!(css.contains(&format!("{:.1}vh", p.y * 100.0)), "{css}");
        assert!(css.contains("scale(1.00)"), "{css}");
        assert!(css.contains("opacity: 1.00"), "{css}");
        assert!(css.contains("z-index: 100;"), "{css}");
        let props: Vec<&str> = css
            .split(';')
            .filter_map(|d| d.split(':').next())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        assert_eq!(props, ["transform", "opacity", "z-index"]);
    }
    #[test]
    fn a_deeper_card_is_smaller_fainter_and_lower() {
        let near = card_style(&card(1, 0.2, false), false);
        let far = card_style(&card(12, 0.9, false), false);
        assert!(
            near.contains("scale(0.92)") && far.contains("scale(0.64)"),
            "{near} {far}"
        );
        assert!(
            near.contains("opacity: 0.89") && far.contains("opacity: 0.50"),
            "{near} {far}"
        );
        assert!(
            near.contains("z-index: 99;") && far.contains("z-index: 88;"),
            "{near} {far}"
        );
    }
    #[test]
    fn a_leaving_card_fades_out_under_everything() {
        let css = card_style(&card(0, 0.0, true), false);
        assert!(
            css.contains("opacity: 0.00") && css.contains("z-index: 1;"),
            "{css}"
        );
    }
    #[test]
    fn a_quiet_field_is_dimmed() {
        let css = card_style(&card(7, 1.0, false), true);
        assert!(css.contains("opacity: 0.25"), "{css}");
        let css = card_style(&card(7, 1.0, false), false);
        assert!(css.contains("opacity: 0.45"), "{css}");
    }

    // -- boundaries found by mutation testing --

    #[test]
    fn a_query_of_exactly_the_byte_limit_is_not_cut() {
        let mut words = vec!["x".repeat(18); 199];
        words.push("y".repeat(19));
        let body = words.join(" ");
        let q = query_text(&body, body.len(), "");
        assert_eq!(q.text.len(), 3800);
        assert_eq!(q.words, 200);
    }
    #[test]
    fn a_title_alone_over_the_byte_limit_drops_every_body_word_and_stops() {
        let title = vec!["t".repeat(150); 30].join(" ");
        let q = query_text("a b c", 5, &title);
        assert_eq!(q.words, 0);
        assert!(q.text.starts_with("ttt"));
    }
    #[test]
    fn slots_have_fixed_tilts() {
        assert_eq!(slot_pos(0).tilt, -2.5);
        assert_eq!(slot_pos(1).tilt, -0.5);
        assert_eq!(slot_pos(2).tilt, 1.5);
    }
    #[test]
    fn a_card_is_five_by_three_in_pixels() {
        let p = Pos {
            x: 0.5,
            y: 0.1,
            tilt: 0.0,
        };
        let r = card_rect(&p, 0.5, 1.6);
        assert!((r.w - 0.11).abs() < 1e-9, "{r:?}");
        assert!((r.h - 0.11 * 0.6 * 1.6).abs() < 1e-9, "{r:?}");
        assert!((r.x - 0.445).abs() < 1e-9 && r.y == 0.1);
    }
    #[test]
    fn a_leaving_card_is_not_given_a_new_exit_time_by_later_rankings() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 9.0)]), t);
        f.apply(upd(&[("a", 10.0)]), t + ms(1000));
        f.apply(upd(&[("a", 10.0)]), t + ms(1300));
        f.prune(t + ms(1400));
        assert_eq!(f.cards.len(), 1, "b left at 1000 and is gone at 1400");
    }
    #[test]
    fn a_commit_hands_a_vanished_focus_to_the_best_card_and_keeps_a_present_one() {
        let t = Instant::now();
        let mut f = Field::default();
        f.apply(upd(&[("a", 10.0), ("b", 8.0)]), t);
        f.focus = Some("b".into());
        f.commit(upd(&[("a", 10.0), ("b", 8.0)]), t);
        assert_eq!(f.focus.as_deref(), Some("b"));
        f.commit(upd(&[("a", 10.0)]), t);
        assert_eq!(f.focus.as_deref(), Some("a"));
    }
}
