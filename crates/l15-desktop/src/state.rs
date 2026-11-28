//! UI-free state: card list, the open card's editor buffers, shortcuts. The Dioxus components
//! only show this and forward events; `session.rs` performs the `Cmd`s it asks for.
use crate::edit::{self, Edit, char_from_utf16, utf16_from_char};
use l15_client::SearchHit;

/// Side effects requested by the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Search(String),
    Open(String),
    New,
    /// The textarea now holds this text: turn the difference into edits of the open card.
    Body(String),
    /// The title buffer changed: replace the open card's title (pushed debounced).
    SetTitle(String),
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
/// it still holds `expect` (the user may have typed since), then puts the caret at `caret`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overwrite {
    pub expect: String,
    pub text: String,
    /// Caret as a char index into `text`.
    pub caret: usize,
}

impl Overwrite {
    /// The caret as a UTF-16 index, which is what `setSelectionRange` takes.
    pub fn caret_utf16(&self) -> usize {
        utf16_from_char(&self.text, self.caret)
    }
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub id: String,
    pub title: String,
    /// What the textarea shows (as last reported or written by us).
    body: String,
    /// Caret in `body`, a char index in `0..=len`. Exact after `set_caret_utf16`, otherwise the
    /// end of the last edit.
    pub cursor: usize,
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
        self.body = value.into();
        Some(e)
    }

    /// The textarea's selection start, in UTF-16 units.
    pub fn set_caret_utf16(&mut self, at: usize) {
        self.cursor = char_from_utf16(&self.body, at);
    }

    /// The replica now says the body is `merged`. `caret` is where the replica put the caret
    /// (a stable cursor resolved after the merge); without one it is moved by the text diff.
    pub fn remote(&mut self, merged: &str, caret: Option<usize>) {
        let Some(e) = edit::diff(&self.body, merged) else {
            self.pending = None;
            return;
        };
        let caret = caret.unwrap_or_else(|| edit::shift_cursor(self.cursor, &e));
        self.pending = Some(Overwrite {
            expect: self.body.clone(),
            text: merged.into(),
            caret: caret.min(merged.chars().count()),
        });
    }

    /// The UI wrote the pending overwrite into the textarea.
    pub fn confirm(&mut self) {
        if let Some(o) = self.pending.take() {
            self.body = o.text;
            self.cursor = o.caret;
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

    /// Handle one UI event. Edits carry the epoch of the field they came from: one typed into
    /// the previous card's field while a switch was in flight must not touch the new card.
    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Query(q) => vec![self.set_query(&q)],
            Msg::Title { epoch, value } if epoch == self.epoch => {
                self.set_title(&value).into_iter().collect()
            }
            Msg::Body { epoch, value } if epoch == self.epoch => vec![Cmd::Body(value)],
            Msg::Title { .. } | Msg::Body { .. } => vec![],
            Msg::Titling(on) => {
                self.titling = on;
                vec![]
            }
            Msg::Open(id) => vec![Cmd::Open(id)],
            Msg::New => vec![Cmd::New],
            Msg::Key(k) => self.key(&k),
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
    /// The textarea changed.
    Body { epoch: u64, value: String },
    /// A card was clicked in the list or in the backlinks.
    Open(String),
    /// The "new card" button.
    New,
    /// A key press that may be one of our shortcuts.
    Key(KeyInput),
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
            value: "x".into(),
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
                caret: 9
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
        };
        assert_eq!(o.caret_utf16(), 3);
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
