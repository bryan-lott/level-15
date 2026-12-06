//! UI-free state: card list, the open card's editor buffers, shortcuts. The Dioxus components
//! only show this and forward events; `session.rs` performs the `Cmd`s it asks for.
use crate::edit::{self, Edit, char_from_utf16, utf16_from_char};
use crate::field::Field;
use crate::md;
use l15_client::SearchHit;
use std::time::Instant;

/// Side effects requested by the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Search(String),
    Open(String),
    New,
    /// The textarea now holds this text: turn the difference into edits of the open card.
    Body(String),
    /// `Body`, with the textarea's selection (UTF-16 start and end) when it was read: the caret
    /// is recorded before the replica's text is compared with the textarea's.
    BodyAt {
        value: String,
        caret: usize,
        caret_end: usize,
    },
    /// The title buffer changed: replace the open card's title (pushed debounced).
    SetTitle(String),
    /// The title field lost focus: show the replica's title in it.
    TitleBlur,
    /// A link in the preview was clicked: open it in the system browser.
    OpenLink(String),
    /// Insert `[[id]]` at the caret of the open card.
    InsertLink(String),
    /// Push pending edits now.
    Flush,
    /// The window is closing: push, and only quit if that worked.
    Quit,
}

/// A key press, reduced to what the shortcuts need.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyInput {
    /// `KeyboardEvent.key`: "n", "Enter", ...
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Default, Clone)]
pub struct ListState {
    pub query: String,
    pub hits: Vec<SearchHit>,
}

/// A merged body the textarea does not show yet. The UI writes `text` into the textarea only if
/// it still holds `expect` (the user may have typed since), then puts the selection at `caret`
/// (to `sel_end`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overwrite {
    pub expect: String,
    pub text: String,
    /// Caret (selection start) as a char index into `text`.
    pub caret: usize,
    /// Selection end, a char index into `text`; equal to `caret` when nothing is selected.
    pub sel_end: usize,
    /// What turns `expect` into `text`, as one contiguous replacement.
    pub change: Edit,
}

impl Overwrite {
    /// The caret as a UTF-16 index, which is what `setSelectionRange` takes.
    pub fn caret_utf16(&self) -> usize {
        utf16_from_char(&self.text, self.caret)
    }

    /// The selection end as a UTF-16 index.
    pub fn sel_end_utf16(&self) -> usize {
        utf16_from_char(&self.text, self.sel_end)
    }

    /// `change` as what `setRangeText` takes: UTF-16 start and end in `expect`, and the new text.
    pub fn range_utf16(&self) -> (usize, usize, &str) {
        let start = utf16_from_char(&self.expect, self.change.pos);
        let end = utf16_from_char(&self.expect, self.change.pos + self.change.del);
        (start, end, &self.change.ins)
    }
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub id: String,
    pub title: String,
    /// What the textarea shows (as last reported or written by us).
    body: String,
    /// Caret (selection start) in `body`, a char index in `0..=len`. Exact after
    /// `set_selection_utf16`, otherwise the end of the last edit.
    pub cursor: usize,
    /// Selection end in `body`; `cursor` when nothing is selected.
    pub sel_end: usize,
    /// A merged body waiting to be shown (`None` when the textarea is up to date).
    pub pending: Option<Overwrite>,
}

impl Editor {
    pub fn new(id: &str, title: &str, body: &str) -> Self {
        Editor {
            id: id.into(),
            title: title.into(),
            body: body.into(),
            cursor: 0,
            sel_end: 0,
            pending: None,
        }
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    /// The text the preview shows: the merged body if one is waiting, else the textarea's.
    pub fn preview(&self) -> &str {
        self.pending.as_ref().map_or(&self.body, |o| &o.text)
    }

    /// The textarea reports `value`. Returns the edit from the shown text to it, and moves the
    /// caret to where typing or pasting would have left it.
    pub fn input(&mut self, value: &str) -> Option<Edit> {
        let e = edit::diff(&self.body, value)?;
        self.cursor = e.pos + e.ins.chars().count();
        self.sel_end = self.cursor;
        self.body = value.into();
        Some(e)
    }

    /// The textarea's selection, in UTF-16 units.
    pub fn set_selection_utf16(&mut self, start: usize, end: usize) {
        self.cursor = char_from_utf16(&self.body, start);
        self.sel_end = char_from_utf16(&self.body, end).max(self.cursor);
    }

    /// The textarea's selection start, in UTF-16 units; nothing selected.
    pub fn set_caret_utf16(&mut self, at: usize) {
        self.set_selection_utf16(at, at);
    }

    /// The replica now says the body is `merged`. `caret` is where the replica put the caret
    /// (a stable cursor resolved after the merge); without one it is moved by the text diff.
    pub fn remote(&mut self, merged: &str, caret: Option<usize>) {
        self.remote_range(merged, caret, None);
    }

    /// `remote`, with `end` the resolved selection end. A selection (`sel_end` past `cursor`)
    /// keeps its extent: without a resolved end it is moved by the text diff like the caret.
    pub fn remote_range(&mut self, merged: &str, caret: Option<usize>, end: Option<usize>) {
        let Some(change) = edit::diff(&self.body, merged) else {
            self.pending = None;
            return;
        };
        let hs = edit::hunks(&self.body, merged);
        let caret = caret.unwrap_or_else(|| edit::map_cursor(self.cursor, &hs));
        let end = if self.sel_end > self.cursor {
            end.unwrap_or_else(|| edit::map_cursor(self.sel_end, &hs))
        } else {
            caret
        };
        let len = merged.chars().count();
        let caret = caret.min(len);
        self.pending = Some(Overwrite {
            expect: self.body.clone(),
            text: merged.into(),
            caret,
            sel_end: end.min(len).max(caret),
            change,
        });
    }

    /// The UI wrote the pending overwrite into the textarea.
    pub fn confirm(&mut self) {
        if let Some(o) = self.pending.take() {
            self.body = o.text;
            self.cursor = o.caret;
            self.sel_end = o.sel_end;
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct App {
    pub list: ListState,
    pub editor: Option<Editor>,
    /// Backlinks of the open card: (id, title).
    pub backlinks: Vec<(String, String)>,
    pub status: String,
    /// The title field has focus: remote title changes must not overwrite what is being typed.
    pub titling: bool,
    /// The title field should grab focus when it appears (a card just created).
    pub focus_title: bool,
    /// Counts opened cards; the UI re-creates its textarea and title field when it changes.
    pub epoch: u64,
    /// What the fields start with. They are uncontrolled while the user types, so these change
    /// only when a field is (re)created: on `open`, and for the title on `remote_title`.
    pub body_seed: String,
    pub title_seed: String,
    /// Counts title fields created for the open card (a remote rename re-creates the field).
    pub title_gen: u64,
    /// The newest textarea input event (by the page's sequence number) already taken in.
    pub body_seq: u64,
    /// The field of related cards behind the editor.
    pub field: Field,
    /// The search overlay (box and card list) is showing.
    pub search_open: bool,
    /// The Markdown preview is showing under the editor (Ctrl-P); hidden by default so the
    /// editor is small and covers less of the field.
    pub preview_open: bool,
}

impl App {
    pub fn open(&mut self, editor: Editor) {
        self.body_seed = editor.body().into();
        self.title_seed = editor.title.clone();
        self.editor = Some(editor);
        self.epoch += 1;
        self.title_gen = 0;
        self.titling = false;
        self.focus_title = false;
    }

    /// The card's title changed somewhere else (or was normalised on push). Not applied while
    /// the user is typing in the field.
    pub fn remote_title(&mut self, title: &str) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        if self.titling || ed.title == title {
            return;
        }
        ed.title = title.into();
        self.title_seed = title.into();
        self.title_gen += 1;
    }

    /// Ask for the title field to be focused (right after creating a card).
    pub fn begin_title(&mut self) {
        self.focus_title = true;
        self.titling = true;
    }

    pub fn set_query(&mut self, q: &str) -> Cmd {
        self.list.query = q.into();
        Cmd::Search(q.into())
    }

    /// The title field changed. `None` when no card is open.
    pub fn set_title(&mut self, t: &str) -> Option<Cmd> {
        let ed = self.editor.as_mut()?;
        ed.title = t.into();
        Some(Cmd::SetTitle(t.into()))
    }

    /// Ctrl-N (Cmd-N) new card, Ctrl-S (Cmd-S) push now. Other modifiers make it a different
    /// shortcut, which is not ours.
    pub fn key(&self, k: &KeyInput) -> Vec<Cmd> {
        if !(k.ctrl || k.meta) || k.alt || k.shift {
            return vec![];
        }
        match k.key.to_ascii_lowercase().as_str() {
            "n" => vec![Cmd::New],
            "s" => vec![Cmd::Flush],
            _ => vec![],
        }
    }

    /// A search box that was just opened starts empty (it is a new input element, so it shows
    /// no old text), and the list under it with it.
    fn fresh_search(&mut self) -> Vec<Cmd> {
        if self.search_open {
            vec![self.set_query("")]
        } else {
            vec![]
        }
    }

    /// Everything that is a key press and not a text edit: the shortcuts, the search overlay
    /// (Ctrl-K, `/`, Esc) and, while the keyboard is in the field, moving through its cards.
    /// The page only reports the keys it has a use for (`INSTALL_JS`).
    fn on_key(&mut self, k: &KeyInput) -> Vec<Cmd> {
        let plain = !(k.ctrl || k.meta || k.alt);
        if (k.ctrl || k.meta) && !k.alt && !k.shift && k.key.eq_ignore_ascii_case("p") {
            self.preview_open = !self.preview_open;
            return vec![];
        }
        if (k.ctrl || k.meta) && !k.alt && !k.shift && k.key.eq_ignore_ascii_case("k") {
            self.search_open = !self.search_open;
            return self.fresh_search();
        }
        if plain && !k.shift && k.key == "/" && !self.field.frozen_by_keys() {
            self.search_open = true;
            return self.fresh_search();
        }
        if plain && k.key == "Escape" && self.search_open {
            self.search_open = false;
            return vec![];
        }
        if plain && self.field.frozen_by_keys() {
            let focus = self.field.focus.clone();
            match (k.key.as_str(), focus) {
                ("ArrowRight" | "ArrowDown", _) => self.field.move_focus(1),
                ("ArrowLeft" | "ArrowUp", _) => self.field.move_focus(-1),
                ("Enter", Some(id)) => return vec![Cmd::Open(id)],
                ("l" | "L", Some(id)) => return vec![Cmd::InsertLink(id)],
                _ => {}
            }
            return vec![];
        }
        let cmds = self.key(k);
        if cmds.contains(&Cmd::New) {
            self.search_open = false;
        }
        cmds
    }

    /// Handle one UI event. Edits carry the epoch of the field they came from: one typed into
    /// the previous card's field while a switch was in flight must not touch the new card.
    /// They also carry a sequence number from the page: one the session already took from a
    /// later read of the textarea is stale and dropped, and one sent mid-composition (IME
    /// preedit text) is not committed until the composition ends.
    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Query(q) => vec![self.set_query(&q)],
            Msg::Title { epoch, value } if epoch == self.epoch => {
                self.set_title(&value).into_iter().collect()
            }
            Msg::Body {
                epoch,
                seq,
                value,
                composing,
                sel,
            } if epoch == self.epoch => {
                if seq <= self.body_seq || composing {
                    return vec![];
                }
                self.body_seq = seq;
                vec![match sel {
                    Some((caret, caret_end)) => Cmd::BodyAt {
                        value,
                        caret,
                        caret_end,
                    },
                    None => Cmd::Body(value),
                }]
            }
            Msg::Title { .. } | Msg::Body { .. } => vec![],
            Msg::Titling(on) => {
                self.titling = on;
                if on { vec![] } else { vec![Cmd::TitleBlur] }
            }
            Msg::Caret { epoch, start, end } => {
                if epoch == self.epoch
                    && let Some(ed) = self.editor.as_mut()
                {
                    ed.set_selection_utf16(start, end);
                }
                vec![]
            }
            Msg::Open(id) => {
                self.search_open = false;
                vec![Cmd::Open(id)]
            }
            Msg::New => {
                self.search_open = false;
                vec![Cmd::New]
            }
            Msg::Hover(on) => {
                self.field.set_hover(on, Instant::now());
                vec![]
            }
            Msg::FieldFocus(on) => {
                self.field.set_focus(on, Instant::now());
                vec![]
            }
            Msg::InsertLink(id) => vec![Cmd::InsertLink(id)],
            Msg::Key(k) => self.on_key(&k),
            Msg::Link(url) if md::is_external(&url) => vec![Cmd::OpenLink(url)],
            Msg::Link(_) => vec![],
            Msg::Close => vec![Cmd::Quit],
        }
    }
}

/// What the window reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// The search box changed.
    Query(String),
    /// The title field changed.
    Title { epoch: u64, value: String },
    /// The title field gained (true) or lost focus.
    Titling(bool),
    /// The textarea changed. `seq` counts the page's input events (and increases with every
    /// one); `composing` is true while an IME composition is open; `sel` is the selection
    /// (UTF-16) when the textarea was read for this message.
    Body {
        epoch: u64,
        seq: u64,
        value: String,
        composing: bool,
        sel: Option<(usize, usize)>,
    },
    /// The caret or selection moved without the text changing (UTF-16 offsets).
    Caret {
        epoch: u64,
        start: usize,
        end: usize,
    },
    /// The mouse entered (true) or left the field of cards.
    Hover(bool),
    /// Keyboard focus entered (true) or left the field of cards.
    FieldFocus(bool),
    /// Insert a link to this card at the caret (the card's link control, Ctrl-click, `l`).
    InsertLink(String),
    /// A card was clicked in the list, in the field or in the backlinks.
    Open(String),
    /// The "new card" button.
    New,
    /// A key press that may be one of our shortcuts.
    Key(KeyInput),
    /// A link in the preview was clicked.
    Link(String),
    /// The window's close button.
    Close,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> KeyInput {
        KeyInput {
            key: k.into(),
            ctrl,
            alt,
            shift,
            meta,
        }
    }
    fn ctrl(k: &str) -> KeyInput {
        key(k, true, false, false, false)
    }
    fn ed(body: &str) -> Editor {
        Editor::new("id", "T", body)
    }

    #[test]
    fn ctrl_n_creates_and_ctrl_s_flushes() {
        let app = App::default();
        assert_eq!(app.key(&ctrl("n")), vec![Cmd::New]);
        assert_eq!(app.key(&ctrl("s")), vec![Cmd::Flush]);
    }
    #[test]
    fn shortcut_letters_ignore_case() {
        let app = App::default();
        assert_eq!(app.key(&ctrl("N")), vec![Cmd::New]);
        assert_eq!(app.key(&ctrl("S")), vec![Cmd::Flush]);
    }
    #[test]
    fn cmd_is_ctrl_on_macs() {
        let app = App::default();
        assert_eq!(
            app.key(&key("n", false, false, false, true)),
            vec![Cmd::New]
        );
        assert_eq!(
            app.key(&key("s", false, false, false, true)),
            vec![Cmd::Flush]
        );
    }
    #[test]
    fn plain_keys_are_not_shortcuts() {
        let app = App::default();
        assert!(app.key(&key("n", false, false, false, false)).is_empty());
        assert!(app.key(&key("s", false, false, false, false)).is_empty());
    }
    #[test]
    fn extra_modifiers_are_not_our_shortcuts() {
        let app = App::default();
        for k in ["n", "s"] {
            assert!(app.key(&key(k, true, true, false, false)).is_empty(), "alt");
            assert!(
                app.key(&key(k, true, false, true, false)).is_empty(),
                "shift"
            );
            assert!(app.key(&key(k, false, true, false, true)).is_empty());
            assert!(app.key(&key(k, false, false, true, true)).is_empty());
        }
    }
    #[test]
    fn other_ctrl_keys_do_nothing() {
        let app = App::default();
        for k in ["a", "x", "Enter", "", "nn", "Escape"] {
            assert!(app.key(&ctrl(k)).is_empty(), "{k}");
        }
    }

    #[test]
    fn update_routes_each_event() {
        let mut app = App::default();
        assert_eq!(
            app.update(Msg::Query("q".into())),
            vec![Cmd::Search("q".into())]
        );
        assert_eq!(app.list.query, "q");
        assert_eq!(
            app.update(Msg::Open("id".into())),
            vec![Cmd::Open("id".into())]
        );
        assert_eq!(app.update(Msg::Close), vec![Cmd::Quit]);
        assert_eq!(app.update(Msg::New), vec![Cmd::New]);
        assert_eq!(app.update(Msg::Key(ctrl("n"))), vec![Cmd::New]);
        assert!(app.update(Msg::Key(ctrl("x"))).is_empty());
    }
    #[test]
    fn update_titling_tracks_focus() {
        let mut app = App::default();
        assert!(app.update(Msg::Titling(true)).is_empty());
        assert!(app.titling);
        app.update(Msg::Titling(false));
        assert!(!app.titling);
    }
    #[test]
    fn update_ignores_edits_from_a_previous_cards_fields() {
        let mut app = App::default();
        app.open(ed("a"));
        app.open(ed("b"));
        assert_eq!(app.epoch, 2);
        let body = |epoch| Msg::Body {
            epoch,
            seq: 1,
            value: "x".into(),
            composing: false,
            sel: None,
        };
        let title = |epoch| Msg::Title {
            epoch,
            value: "T2".into(),
        };
        assert!(app.update(body(1)).is_empty());
        assert!(app.update(body(3)).is_empty());
        assert_eq!(app.update(body(2)), vec![Cmd::Body("x".into())]);
        assert!(app.update(title(1)).is_empty());
        assert_eq!(app.editor.as_ref().unwrap().title, "T");
        assert_eq!(app.update(title(2)), vec![Cmd::SetTitle("T2".into())]);
    }
    #[test]
    fn update_title_without_a_card_does_nothing() {
        let mut app = App::default();
        let m = Msg::Title {
            epoch: 0,
            value: "x".into(),
        };
        assert!(app.update(m).is_empty());
    }

    #[test]
    fn set_query_remembers_it_and_searches() {
        let mut app = App::default();
        assert_eq!(app.set_query("rust"), Cmd::Search("rust".into()));
        assert_eq!(app.list.query, "rust");
        assert_eq!(app.set_query(""), Cmd::Search(String::new()));
        assert_eq!(app.list.query, "");
    }

    #[test]
    fn set_title_needs_an_open_card() {
        let mut app = App::default();
        assert_eq!(app.set_title("x"), None);
        app.open(ed("b"));
        assert_eq!(app.set_title("New"), Some(Cmd::SetTitle("New".into())));
        assert_eq!(app.editor.as_ref().unwrap().title, "New");
    }

    #[test]
    fn open_counts_epochs_and_resets_title_focus() {
        let mut app = App::default();
        app.begin_title();
        assert!(app.focus_title && app.titling);
        app.open(ed("a"));
        assert_eq!(app.epoch, 1);
        assert!(!app.focus_title && !app.titling);
        app.open(ed("b"));
        assert_eq!(app.epoch, 2);
        assert_eq!(app.editor.as_ref().unwrap().body(), "b");
    }

    #[test]
    fn input_returns_the_edit_and_moves_the_caret_to_its_end() {
        let mut e = ed("abcd");
        assert_eq!(
            e.input("abXYcd"),
            Some(Edit {
                pos: 2,
                del: 0,
                ins: "XY".into()
            })
        );
        assert_eq!(e.body(), "abXYcd");
        assert_eq!(e.cursor, 4);
    }
    #[test]
    fn input_deleting_puts_the_caret_at_the_deletion() {
        let mut e = ed("abcd");
        e.input("ad");
        assert_eq!(e.cursor, 1);
        assert_eq!(e.body(), "ad");
    }
    #[test]
    fn input_of_the_same_text_is_no_edit() {
        let mut e = ed("abcd");
        e.cursor = 3;
        assert_eq!(e.input("abcd"), None);
        assert_eq!(e.cursor, 3);
    }
    #[test]
    fn input_counts_chars() {
        let mut e = ed("a😀");
        e.input("a😀é");
        assert_eq!(e.cursor, 3);
    }
    #[test]
    fn caret_report_is_utf16() {
        let mut e = ed("a😀b");
        e.set_caret_utf16(3);
        assert_eq!(e.cursor, 2);
        e.set_caret_utf16(99);
        assert_eq!(e.cursor, 3);
        e.set_caret_utf16(0);
        assert_eq!(e.cursor, 0);
    }

    #[test]
    fn remote_with_a_resolved_caret_uses_it() {
        let mut e = ed("hello");
        e.cursor = 5;
        e.remote(">>> hello", Some(9));
        assert_eq!(
            e.pending,
            Some(Overwrite {
                expect: "hello".into(),
                text: ">>> hello".into(),
                caret: 9,
                sel_end: 9,
                change: Edit {
                    pos: 0,
                    del: 0,
                    ins: ">>> ".into()
                },
            })
        );
        // Nothing is shown until the UI confirms.
        assert_eq!(e.body(), "hello");
        assert_eq!(e.cursor, 5);
    }
    #[test]
    fn remote_without_a_caret_shifts_it_by_the_diff() {
        let mut e = ed("hello");
        e.cursor = 3;
        e.remote(">>> hello", None);
        assert_eq!(e.pending.as_ref().unwrap().caret, 7);
    }
    #[test]
    fn remote_caret_is_clamped_to_the_text() {
        let mut e = ed("hello");
        e.remote("hi", Some(40));
        assert_eq!(e.pending.as_ref().unwrap().caret, 2);
    }
    #[test]
    fn remote_with_the_same_text_has_nothing_to_show() {
        let mut e = ed("hello");
        e.remote("hello!", None);
        assert!(e.pending.is_some());
        e.remote("hello", Some(2));
        assert_eq!(e.pending, None);
    }
    #[test]
    fn confirm_adopts_the_overwrite() {
        let mut e = ed("hello");
        e.remote("oh hello", Some(8));
        e.confirm();
        assert_eq!(e.body(), "oh hello");
        assert_eq!(e.cursor, 8);
        assert_eq!(e.pending, None);
        e.confirm();
        assert_eq!(e.body(), "oh hello");
    }
    #[test]
    fn preview_shows_the_merged_body_once_there_is_one() {
        let mut e = ed("hello");
        assert_eq!(e.preview(), "hello");
        e.remote("oh hello", None);
        assert_eq!(e.preview(), "oh hello");
        assert_eq!(e.body(), "hello");
        e.confirm();
        assert_eq!(e.preview(), "oh hello");
    }
    #[test]
    fn overwrite_caret_is_reported_in_utf16() {
        let o = Overwrite {
            expect: String::new(),
            text: "a😀b".into(),
            caret: 2,
            sel_end: 3,
            change: Edit {
                pos: 0,
                del: 0,
                ins: "a😀b".into(),
            },
        };
        assert_eq!(o.caret_utf16(), 3);
        assert_eq!(o.sel_end_utf16(), 4);
    }
    #[test]
    fn overwrite_change_is_reported_in_utf16_of_the_old_text() {
        let mut e = ed("😀a😀b");
        e.remote("😀aXY😀b", None);
        let o = e.pending.unwrap();
        // The change is the insert of "XY" after "😀a" (3 UTF-16 units).
        assert_eq!(o.range_utf16(), (3, 3, "XY"));
        let mut e = ed("😀a😀b");
        e.remote("😀b", None);
        // "a😀" (3 units) deleted, starting after the first emoji (2 units).
        assert_eq!(e.pending.unwrap().range_utf16(), (2, 5, ""));
    }

    fn body_msg(epoch: u64, seq: u64, value: &str, composing: bool) -> Msg {
        Msg::Body {
            epoch,
            seq,
            value: value.into(),
            composing,
            sel: None,
        }
    }
    #[test]
    fn stale_body_events_are_dropped_once_a_later_read_was_taken() {
        let mut app = App::default();
        app.open(ed("x"));
        // The session read the textarea at event 2 ...
        assert_eq!(
            app.update(body_msg(1, 2, "Rxab", false)),
            vec![Cmd::Body("Rxab".into())]
        );
        // ... so the older events still queued behind it are stale.
        assert!(app.update(body_msg(1, 1, "xa", false)).is_empty());
        assert!(app.update(body_msg(1, 2, "xab", false)).is_empty());
        // Newer ones are not.
        assert_eq!(
            app.update(body_msg(1, 3, "Rxabc", false)),
            vec![Cmd::Body("Rxabc".into())]
        );
        assert_eq!(app.body_seq, 3);
    }
    #[test]
    fn body_events_carry_the_selection_when_known() {
        let mut app = App::default();
        app.open(ed("x"));
        let m = Msg::Body {
            epoch: 1,
            seq: 1,
            value: "xy".into(),
            composing: false,
            sel: Some((1, 2)),
        };
        assert_eq!(
            app.update(m),
            vec![Cmd::BodyAt {
                value: "xy".into(),
                caret: 1,
                caret_end: 2
            }]
        );
    }
    #[test]
    fn nothing_is_committed_while_composing_and_the_end_of_it_commits() {
        let mut app = App::default();
        app.open(ed("x"));
        // Preedit text: not committed, and not counted as taken in.
        assert!(app.update(body_msg(1, 1, "xに", true)).is_empty());
        assert!(app.update(body_msg(1, 2, "xにほ", true)).is_empty());
        assert_eq!(app.body_seq, 0);
        // compositionend: the final text is.
        assert_eq!(
            app.update(body_msg(1, 3, "x日本", false)),
            vec![Cmd::Body("x日本".into())]
        );
    }
    #[test]
    fn leaving_the_title_field_asks_for_the_replicas_title() {
        let mut app = App::default();
        assert!(app.update(Msg::Titling(true)).is_empty());
        assert_eq!(app.update(Msg::Titling(false)), vec![Cmd::TitleBlur]);
        assert!(!app.titling);
    }
    #[test]
    fn only_external_links_are_opened() {
        let mut app = App::default();
        assert_eq!(
            app.update(Msg::Link("https://a.example/x".into())),
            vec![Cmd::OpenLink("https://a.example/x".into())]
        );
        for u in ["#frag", "//a.example", "javascript:alert(1)", "rel.md"] {
            assert!(app.update(Msg::Link(u.into())).is_empty(), "{u}");
        }
    }

    #[test]
    fn the_caret_recorded_before_a_merge_is_the_one_the_overwrite_keeps() {
        let mut e = ed("abcdef");
        e.cursor = 2;
        e.input("abXcdef");
        e.set_caret_utf16(1);
        e.remote("abXcdefZ", None);
        assert_eq!(e.pending.as_ref().unwrap().caret, 1);
    }
    #[test]
    fn set_selection_records_both_ends_in_chars() {
        let mut e = ed("a😀bc");
        e.set_selection_utf16(1, 4);
        assert_eq!((e.cursor, e.sel_end), (1, 3));
        // A reversed or past-the-end range is clamped, not wrapped.
        e.set_selection_utf16(3, 1);
        assert_eq!((e.cursor, e.sel_end), (2, 2));
        e.set_selection_utf16(0, 99);
        assert_eq!((e.cursor, e.sel_end), (0, 4));
        e.set_caret_utf16(2);
        assert_eq!((e.cursor, e.sel_end), (1, 1));
    }
    #[test]
    fn input_collapses_the_selection() {
        let mut e = ed("abcd");
        e.set_selection_utf16(0, 3);
        e.input("abcdX");
        assert_eq!((e.cursor, e.sel_end), (5, 5));
    }
    #[test]
    fn a_selection_survives_a_remote_edit_before_it() {
        let mut e = ed("hello world");
        e.set_selection_utf16(6, 11);
        e.remote(">>> hello world", None);
        let o = e.pending.clone().unwrap();
        assert_eq!((o.caret, o.sel_end), (10, 15));
        e.confirm();
        assert_eq!((e.cursor, e.sel_end), (10, 15));
    }
    #[test]
    fn a_selection_grows_with_a_remote_insert_inside_it() {
        let mut e = ed("hello world");
        e.set_selection_utf16(0, 11);
        e.remote("hello big world", None);
        let o = e.pending.unwrap();
        assert_eq!((o.caret, o.sel_end), (0, 15));
    }
    #[test]
    fn a_selection_stays_put_for_a_remote_edit_after_it() {
        let mut e = ed("hello world");
        e.set_selection_utf16(0, 5);
        e.remote("hello world!!", None);
        let o = e.pending.unwrap();
        assert_eq!((o.caret, o.sel_end), (0, 5));
    }
    #[test]
    fn a_selection_follows_two_separate_remote_edits() {
        let mut e = ed("a1234567b");
        e.set_selection_utf16(3, 6);
        e.remote("XXa1234567bY", None);
        let o = e.pending.unwrap();
        assert_eq!((o.caret, o.sel_end), (5, 8));
    }
    #[test]
    fn a_resolved_selection_end_wins_over_the_diff() {
        let mut e = ed("hello world");
        e.set_selection_utf16(0, 5);
        e.remote_range("hello world", Some(0), Some(4));
        assert!(e.pending.is_none());
        e.remote_range("hello brave world", Some(2), Some(9));
        let o = e.pending.unwrap();
        assert_eq!((o.caret, o.sel_end), (2, 9));
        // A collapsed selection ignores `end`, and the end never precedes the caret.
        let mut c = ed("hello");
        c.set_caret_utf16(3);
        c.remote_range("hello!", Some(3), Some(5));
        assert_eq!(c.pending.unwrap().sel_end, 3);
        let mut s = ed("hello");
        s.set_selection_utf16(1, 3);
        s.remote_range("hello!", Some(4), Some(2));
        assert_eq!(s.pending.unwrap().sel_end, 4);
    }
    #[test]
    fn remote_title_recreates_the_field_unless_typing_or_unchanged() {
        let mut app = App::default();
        app.remote_title("nobody home");
        app.open(ed(""));
        assert_eq!(app.title_seed, "T");
        app.remote_title("T");
        assert_eq!(app.title_gen, 0);
        app.remote_title("Other");
        assert_eq!(app.editor.as_ref().unwrap().title, "Other");
        assert_eq!((app.title_seed.as_str(), app.title_gen), ("Other", 1));
        app.titling = true;
        app.remote_title("Third");
        assert_eq!(app.editor.as_ref().unwrap().title, "Other");
        assert_eq!((app.title_seed.as_str(), app.title_gen), ("Other", 1));
        app.titling = false;
        app.open(ed("x"));
        assert_eq!((app.title_seed.as_str(), app.title_gen), ("T", 0));
        assert_eq!(app.body_seed, "x");
    }
    #[test]
    fn typing_in_the_fields_leaves_their_seeds_alone() {
        let mut app = App::default();
        app.open(ed("start"));
        app.editor.as_mut().unwrap().input("start!");
        app.set_title("T!");
        assert_eq!(app.body_seed, "start");
        assert_eq!(app.title_seed, "T");
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod field_tests {
    use super::*;
    use crate::field::Update;
    use l15_client::RelatedHit;

    fn k(key: &str) -> Msg {
        Msg::Key(KeyInput {
            key: key.into(),
            ..KeyInput::default()
        })
    }
    fn ctrl(key: &str) -> Msg {
        Msg::Key(KeyInput {
            key: key.into(),
            ctrl: true,
            ..KeyInput::default()
        })
    }
    fn with_cards() -> App {
        let mut app = App::default();
        let hits = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, id)| RelatedHit {
                id: id.to_string(),
                title: id.to_string(),
                snippet: String::new(),
                body: String::new(),
                score: 10.0 - i as f64 * 3.0,
            })
            .collect();
        app.field
            .apply(Update { hits, quiet: false }, Instant::now());
        app
    }

    #[test]
    fn ctrl_k_toggles_the_search_overlay_and_ctrl_k_with_other_modifiers_does_not() {
        let mut app = App::default();
        app.list.query = "old".into();
        assert_eq!(
            app.update(ctrl("k")),
            vec![Cmd::Search(String::new())],
            "a box opened fresh lists everything"
        );
        assert!(app.search_open);
        assert_eq!(app.list.query, "");
        assert!(app.update(ctrl("K")).is_empty());
        assert!(!app.search_open);
        for (alt, shift) in [(true, false), (false, true)] {
            app.update(Msg::Key(KeyInput {
                key: "k".into(),
                ctrl: true,
                alt,
                shift,
                ..KeyInput::default()
            }));
            assert!(!app.search_open, "alt={alt} shift={shift}");
        }
        app.update(Msg::Key(KeyInput {
            key: "k".into(),
            meta: true,
            ..KeyInput::default()
        }));
        assert!(app.search_open, "Cmd-K");
        app.update(k("k"));
        assert!(app.search_open, "a plain k is not a shortcut");
    }
    #[test]
    fn slash_opens_search_and_escape_closes_it() {
        let mut app = App::default();
        assert_eq!(app.update(k("/")), vec![Cmd::Search(String::new())]);
        assert!(app.search_open);
        assert!(app.update(k("Escape")).is_empty());
        assert!(!app.search_open);
        // Escape with nothing open does nothing.
        assert!(app.update(k("Escape")).is_empty());
        assert!(!app.search_open);
    }
    #[test]
    fn slash_inside_the_field_is_not_a_search_shortcut() {
        let mut app = with_cards();
        app.update(Msg::FieldFocus(true));
        app.update(k("/"));
        assert!(!app.search_open);
    }
    #[test]
    fn opening_or_creating_a_card_closes_the_overlay() {
        let mut app = App::default();
        app.search_open = true;
        assert_eq!(
            app.update(Msg::Open("x".into())),
            vec![Cmd::Open("x".into())]
        );
        assert!(!app.search_open);
        app.search_open = true;
        assert_eq!(app.update(Msg::New), vec![Cmd::New]);
        assert!(!app.search_open);
    }
    #[test]
    fn arrows_walk_the_cards_in_depth_order_and_enter_opens_the_focused_one() {
        let mut app = with_cards();
        app.update(Msg::FieldFocus(true));
        assert_eq!(app.field.focus.as_deref(), Some("a"));
        assert!(app.update(k("ArrowRight")).is_empty());
        assert_eq!(app.field.focus.as_deref(), Some("b"));
        app.update(k("ArrowDown"));
        assert_eq!(app.field.focus.as_deref(), Some("c"));
        app.update(k("ArrowLeft"));
        assert_eq!(app.field.focus.as_deref(), Some("b"));
        app.update(k("ArrowUp"));
        assert_eq!(app.field.focus.as_deref(), Some("a"));
        app.update(k("ArrowDown"));
        assert_eq!(app.update(k("Enter")), vec![Cmd::Open("b".into())]);
    }
    #[test]
    fn l_links_the_focused_card_in_either_case() {
        let mut app = with_cards();
        app.update(Msg::FieldFocus(true));
        app.update(k("ArrowRight"));
        assert_eq!(app.update(k("l")), vec![Cmd::InsertLink("b".into())]);
        assert_eq!(app.update(k("L")), vec![Cmd::InsertLink("b".into())]);
    }
    #[test]
    fn field_keys_do_nothing_when_the_keyboard_is_not_in_the_field() {
        let mut app = with_cards();
        assert!(app.update(k("Enter")).is_empty());
        assert!(app.update(k("l")).is_empty());
        app.update(k("ArrowRight"));
        assert_eq!(app.field.focus, None);
        app.update(Msg::FieldFocus(true));
        app.update(Msg::FieldFocus(false));
        assert!(app.update(k("Enter")).is_empty());
    }
    #[test]
    fn ctrl_chords_in_the_field_are_not_field_keys() {
        let mut app = with_cards();
        app.update(Msg::FieldFocus(true));
        assert!(
            app.update(Msg::Key(KeyInput {
                key: "Enter".into(),
                ctrl: true,
                ..KeyInput::default()
            }))
            .is_empty()
        );
        // ... but the app's own shortcuts still work from the field.
        assert_eq!(app.update(ctrl("n")), vec![Cmd::New]);
        assert_eq!(app.update(ctrl("s")), vec![Cmd::Flush]);
    }
    #[test]
    fn hover_freezes_the_field_and_leaving_applies_what_was_queued() {
        let mut app = with_cards();
        app.update(Msg::Hover(true));
        assert!(app.field.frozen());
        app.field.apply(
            Update {
                hits: vec![RelatedHit {
                    id: "z".into(),
                    title: "z".into(),
                    snippet: String::new(),
                    body: String::new(),
                    score: 1.0,
                }],
                quiet: false,
            },
            Instant::now(),
        );
        assert_eq!(app.field.ids(), ["a", "b", "c"]);
        app.update(Msg::Hover(false));
        assert!(!app.field.frozen());
        assert_eq!(app.field.ids(), ["z"]);
    }
    #[test]
    fn the_caret_message_moves_the_caret_of_the_current_epoch_only() {
        let mut app = App::default();
        app.open(Editor::new("id", "T", "hello world"));
        let epoch = app.epoch;
        app.update(Msg::Caret {
            epoch,
            start: 3,
            end: 5,
        });
        let ed = app.editor.as_ref().unwrap();
        assert_eq!((ed.cursor, ed.sel_end), (3, 5));
        app.update(Msg::Caret {
            epoch: epoch + 1,
            start: 9,
            end: 9,
        });
        let ed = app.editor.as_ref().unwrap();
        assert_eq!(
            (ed.cursor, ed.sel_end),
            (3, 5),
            "an old field's caret is ignored"
        );
    }
    #[test]
    fn a_caret_message_without_an_open_card_is_ignored() {
        let mut app = App::default();
        assert!(
            app.update(Msg::Caret {
                epoch: 0,
                start: 1,
                end: 1
            })
            .is_empty()
        );
    }
    #[test]
    fn insert_link_asks_the_session_to_insert() {
        let mut app = App::default();
        assert_eq!(
            app.update(Msg::InsertLink("x".into())),
            vec![Cmd::InsertLink("x".into())]
        );
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod search_overlay_tests {
    use super::*;

    #[test]
    fn ctrl_n_with_the_search_open_closes_it_as_it_opens_the_new_card() {
        let mut app = App::default();
        app.search_open = true;
        let cmds = app.update(Msg::Key(KeyInput {
            key: "n".into(),
            ctrl: true,
            ..KeyInput::default()
        }));
        assert_eq!(cmds, vec![Cmd::New]);
        assert!(!app.search_open);
    }
    #[test]
    fn ctrl_s_leaves_the_search_open() {
        let mut app = App::default();
        app.search_open = true;
        let cmds = app.update(Msg::Key(KeyInput {
            key: "s".into(),
            ctrl: true,
            ..KeyInput::default()
        }));
        assert_eq!(cmds, vec![Cmd::Flush]);
        assert!(app.search_open);
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    fn ctrl_p() -> Msg {
        Msg::Key(KeyInput {
            key: "p".into(),
            ctrl: true,
            ..KeyInput::default()
        })
    }
    #[test]
    fn the_preview_is_hidden_until_ctrl_p_and_ctrl_p_toggles_it() {
        let mut app = App::default();
        assert!(!app.preview_open);
        assert!(app.update(ctrl_p()).is_empty());
        assert!(app.preview_open);
        app.update(ctrl_p());
        assert!(!app.preview_open);
    }
    #[test]
    fn other_ctrl_p_chords_and_a_plain_p_do_not_toggle() {
        let mut app = App::default();
        for k in [
            KeyInput {
                key: "p".into(),
                ctrl: true,
                shift: true,
                ..KeyInput::default()
            },
            KeyInput {
                key: "p".into(),
                ctrl: true,
                alt: true,
                ..KeyInput::default()
            },
            KeyInput {
                key: "p".into(),
                ..KeyInput::default()
            },
        ] {
            app.update(Msg::Key(k));
            assert!(!app.preview_open);
        }
    }
}

/// How full a soft length limit is: quiet below 90%, amber from 90%, over (with the overflow)
/// past the limit. Nothing is ever blocked by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Quiet,
    Amber,
    Over(usize),
}

pub fn fill(len: usize, limit: usize) -> Fill {
    if len > limit {
        Fill::Over(len - limit)
    } else if len * 10 >= limit * 9 {
        Fill::Amber
    } else {
        Fill::Quiet
    }
}

#[cfg(test)]
mod fill_tests {
    use super::*;

    #[test]
    fn quiet_below_ninety_percent_amber_from_it_red_past_the_limit() {
        assert_eq!(fill(0, 600), Fill::Quiet);
        assert_eq!(fill(539, 600), Fill::Quiet);
        assert_eq!(fill(540, 600), Fill::Amber);
        assert_eq!(fill(600, 600), Fill::Amber);
        assert_eq!(fill(601, 600), Fill::Over(1));
        assert_eq!(fill(637, 600), Fill::Over(37));
        assert_eq!(fill(72, 80), Fill::Amber);
        assert_eq!(fill(71, 80), Fill::Quiet);
    }
}
