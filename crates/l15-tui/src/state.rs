//! Terminal-free UI state: list, selection, editor buffer, key handling.
//! `App::handle_key` turns keys into `Cmd`s; the runtime in `main.rs` performs them.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use l15_client::SearchHit;

/// A local edit to apply to the open `LiveCard` (positions are char indices).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Insert { pos: usize, text: String },
    Delete { pos: usize, len: usize },
}

/// Side effects requested by the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Search(String),
    Open(String),
    New,
    Edit(Op),
    /// The title buffer changed: replace the open card's title (pushed debounced).
    SetTitle(String),
    /// Leaving the editor: push pending edits now.
    Flush,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    List,
    Search,
    Editor,
    /// Single-line title edit of the open card (Ctrl-T, or right after Ctrl-N).
    Title,
}

#[derive(Debug, Default)]
pub struct ListState {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub selected: usize,
}

impl ListState {
    /// Replace the hits; the selection follows the same card id if it is still listed.
    pub fn set_hits(&mut self, hits: Vec<SearchHit>) {
        let keep = self.selected_id().map(str::to_string);
        self.hits = hits;
        self.selected = keep
            .and_then(|id| self.hits.iter().position(|h| h.id == id))
            .unwrap_or(self.selected)
            .min(self.hits.len().saturating_sub(1));
    }
    pub fn move_by(&mut self, delta: isize) {
        let last = self.hits.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }
    pub fn selected_id(&self) -> Option<&str> {
        self.hits.get(self.selected).map(|h| h.id.as_str())
    }
}

#[derive(Debug)]
pub struct Editor {
    pub id: String,
    pub title: String,
    text: Vec<char>,
    /// Char index in `0..=text.len()`.
    pub cursor: usize,
}

impl Editor {
    pub fn new(id: &str, title: &str, body: &str) -> Self {
        Editor {
            id: id.into(),
            title: title.into(),
            text: body.chars().collect(),
            cursor: 0,
        }
    }
    pub fn body(&self) -> String {
        self.text.iter().collect()
    }
    /// (line, column) of the cursor, both zero-based, in chars.
    pub fn line_col(&self) -> (usize, usize) {
        let before = &self.text[..self.cursor];
        let line = before.iter().filter(|&&c| c == '\n').count();
        let col = before.iter().rev().take_while(|&&c| c != '\n').count();
        (line, col)
    }
    pub fn insert(&mut self, s: &str) -> Op {
        let pos = self.cursor;
        let chars: Vec<char> = s.chars().collect();
        self.cursor += chars.len();
        self.text.splice(pos..pos, chars);
        Op::Insert {
            pos,
            text: s.into(),
        }
    }
    pub fn backspace(&mut self) -> Option<Op> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.text.remove(self.cursor);
        Some(Op::Delete {
            pos: self.cursor,
            len: 1,
        })
    }
    pub fn delete(&mut self) -> Option<Op> {
        if self.cursor >= self.text.len() {
            return None;
        }
        self.text.remove(self.cursor);
        Some(Op::Delete {
            pos: self.cursor,
            len: 1,
        })
    }
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.len());
    }
    fn line_start(&self, from: usize) -> usize {
        self.text[..from]
            .iter()
            .rposition(|&c| c == '\n')
            .map_or(0, |i| i + 1)
    }
    fn line_end(&self, from: usize) -> usize {
        self.text[from..]
            .iter()
            .position(|&c| c == '\n')
            .map_or(self.text.len(), |i| from + i)
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start(self.cursor);
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end(self.cursor);
    }
    pub fn up(&mut self) {
        let start = self.line_start(self.cursor);
        if start == 0 {
            return;
        }
        let col = self.cursor - start;
        let prev_start = self.line_start(start - 1);
        self.cursor = prev_start + col.min(start - 1 - prev_start);
    }
    pub fn down(&mut self) {
        let end = self.line_end(self.cursor);
        if end >= self.text.len() {
            return;
        }
        let col = self.cursor - self.line_start(self.cursor);
        let next_start = end + 1;
        let next_end = self.line_end(next_start);
        self.cursor = next_start + col.min(next_end - next_start);
    }
    /// Adopt a title changed elsewhere.
    pub fn remote_title(&mut self, title: &str) {
        self.title = title.into();
    }
    /// Adopt the body after a remote edit was merged. `cursor` is where the cursor's stable
    /// position now resolves (`LiveCard::cursor_pos`); without one the old index is kept.
    /// Either way it is clamped to the new body.
    pub fn remote_update(&mut self, new_body: &str, cursor: Option<usize>) {
        self.text = new_body.chars().collect();
        self.cursor = cursor.unwrap_or(self.cursor).min(self.text.len());
    }
}

#[derive(Debug)]
pub struct App {
    pub focus: Focus,
    pub list: ListState,
    pub editor: Option<Editor>,
    /// (id, title) of cards linking to the open card.
    pub backlinks: Vec<(String, String)>,
    pub status: String,
}

impl Default for App {
    fn default() -> Self {
        App {
            focus: Focus::List,
            list: ListState::default(),
            editor: None,
            backlinks: Vec::new(),
            status: String::new(),
        }
    }
}

impl App {
    /// Start editing the open card's title. `fresh` (a just-created card) clears the placeholder
    /// so typing replaces it; leaving with nothing typed restores `Untitled`.
    pub fn begin_title(&mut self, fresh: bool) {
        if let Some(ed) = self.editor.as_mut() {
            if fresh {
                ed.title.clear();
            }
            self.focus = Focus::Title;
        }
    }

    pub fn open(&mut self, editor: Editor) {
        self.editor = Some(editor);
        self.backlinks.clear();
        self.focus = Focus::Editor;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            match key.code {
                KeyCode::Char('q') => return vec![Cmd::Quit],
                KeyCode::Char('n') => return vec![Cmd::New],
                KeyCode::Char('t') if self.editor.is_some() => {
                    // Toggle: leaving the title keeps the empty-title fallback.
                    if self.focus == Focus::Title {
                        return self.leave_title();
                    }
                    self.begin_title(false);
                    return vec![];
                }
                _ => {}
            }
        }
        match self.focus {
            Focus::List => self.list_key(key),
            Focus::Search => self.search_key(key),
            Focus::Editor => self.editor_key(key),
            Focus::Title => self.title_key(key),
        }
    }

    /// Back to the body. An empty title falls back to `Untitled`.
    fn leave_title(&mut self) -> Vec<Cmd> {
        self.focus = Focus::Editor;
        match self.editor.as_mut() {
            Some(ed) if ed.title.trim().is_empty() => {
                ed.title = "Untitled".into();
                vec![Cmd::SetTitle(ed.title.clone())]
            }
            _ => vec![],
        }
    }

    fn title_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        if key.code == KeyCode::Esc {
            let mut cmds = self.leave_title();
            self.focus = Focus::List;
            cmds.push(Cmd::Flush);
            return cmds;
        }
        let Some(ed) = self.editor.as_mut() else {
            self.focus = Focus::List;
            return vec![];
        };
        match key.code {
            KeyCode::Enter => self.leave_title(),
            KeyCode::Backspace => {
                if ed.title.pop().is_some() {
                    vec![Cmd::SetTitle(ed.title.clone())]
                } else {
                    vec![]
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                ed.title.push(c);
                vec![Cmd::SetTitle(ed.title.clone())]
            }
            _ => vec![],
        }
    }

    fn list_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        match key.code {
            KeyCode::Char('/') => self.focus = Focus::Search,
            KeyCode::Up | KeyCode::Char('k') => self.list.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.list.move_by(1),
            KeyCode::Enter => {
                if let Some(id) = self.list.selected_id() {
                    return vec![Cmd::Open(id.into())];
                }
            }
            _ => {}
        }
        vec![]
    }

    fn search_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        match key.code {
            KeyCode::Esc => self.focus = Focus::List,
            KeyCode::Enter => {
                self.focus = Focus::List;
                if let Some(id) = self.list.selected_id() {
                    return vec![Cmd::Open(id.into())];
                }
            }
            KeyCode::Up => self.list.move_by(-1),
            KeyCode::Down => self.list.move_by(1),
            KeyCode::Backspace => {
                if self.list.query.pop().is_some() {
                    return vec![Cmd::Search(self.list.query.clone())];
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.list.query.push(c);
                return vec![Cmd::Search(self.list.query.clone())];
            }
            _ => {}
        }
        vec![]
    }

    fn editor_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        if key.code == KeyCode::Esc {
            self.focus = Focus::List;
            return vec![Cmd::Flush];
        }
        let Some(ed) = self.editor.as_mut() else {
            self.focus = Focus::List;
            return vec![];
        };
        let op = match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(ed.insert(&c.to_string()))
            }
            KeyCode::Enter => Some(ed.insert("\n")),
            KeyCode::Backspace => ed.backspace(),
            KeyCode::Delete => ed.delete(),
            KeyCode::Left => {
                ed.left();
                None
            }
            KeyCode::Right => {
                ed.right();
                None
            }
            KeyCode::Up => {
                ed.up();
                None
            }
            KeyCode::Down => {
                ed.down();
                None
            }
            KeyCode::Home => {
                ed.home();
                None
            }
            KeyCode::End => {
                ed.end();
                None
            }
            _ => None,
        };
        op.map(Cmd::Edit).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: &str) -> SearchHit {
        SearchHit {
            id: id.into(),
            title: format!("t{id}"),
        }
    }
    fn k(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }
    #[test]
    fn title_edit_keys() {
        let mut app = App::default();
        app.open(Editor::new("a", "Old", "body"));
        app.editor.as_mut().unwrap().cursor = 2;
        assert!(app.handle_key(ctrl('t')).is_empty());
        assert_eq!(app.focus, Focus::Title);
        assert_eq!(
            app.handle_key(k(KeyCode::Char('!'))),
            vec![Cmd::SetTitle("Old!".into())]
        );
        assert_eq!(
            app.handle_key(k(KeyCode::Backspace)),
            vec![Cmd::SetTitle("Old".into())]
        );
        // Enter returns to the body; body and cursor untouched.
        assert!(app.handle_key(k(KeyCode::Enter)).is_empty());
        assert_eq!(app.focus, Focus::Editor);
        let ed = app.editor.as_ref().unwrap();
        assert_eq!((ed.body().as_str(), ed.cursor), ("body", 2));
        // Ctrl-T without an open card does nothing.
        let mut empty = App::default();
        assert!(empty.handle_key(ctrl('t')).is_empty());
        assert_eq!(empty.focus, Focus::List);
    }

    #[test]
    fn fresh_title_clears_placeholder_and_empty_falls_back() {
        let mut app = App::default();
        app.open(Editor::new("a", "Untitled", ""));
        app.begin_title(true);
        assert_eq!(app.editor.as_ref().unwrap().title, "");
        assert_eq!(
            app.handle_key(k(KeyCode::Esc)),
            vec![Cmd::SetTitle("Untitled".into()), Cmd::Flush]
        );
        assert_eq!(app.focus, Focus::List);
    }

    #[test]
    fn remote_update_takes_the_resolved_cursor_clamped() {
        let mut ed = Editor::new("a", "A", "hello world");
        ed.cursor = 8;
        ed.remote_update("well, hello world", Some(14));
        assert_eq!((ed.body().as_str(), ed.cursor), ("well, hello world", 14));
        // No resolved cursor: the old index stays, clamped to the shorter body.
        ed.remote_update("well", None);
        assert_eq!(ed.cursor, 4);
        ed.cursor = 2;
        ed.remote_update("wel", None);
        assert_eq!(ed.cursor, 2);
        ed.remote_update("w", Some(3));
        assert_eq!(ed.cursor, 1);
    }

    #[test]
    fn typing_produces_ops_and_moves_cursor() {
        let mut app = App::default();
        app.open(Editor::new("a", "A", "ac"));
        app.editor.as_mut().unwrap().cursor = 1;
        let cmds = app.handle_key(k(KeyCode::Char('b')));
        assert_eq!(
            cmds,
            vec![Cmd::Edit(Op::Insert {
                pos: 1,
                text: "b".into()
            })]
        );
        let ed = app.editor.as_ref().unwrap();
        assert_eq!((ed.body().as_str(), ed.cursor), ("abc", 2));
        let cmds = app.handle_key(k(KeyCode::Backspace));
        assert_eq!(cmds, vec![Cmd::Edit(Op::Delete { pos: 1, len: 1 })]);
        assert_eq!(app.editor.as_ref().unwrap().body(), "ac");
        // Backspace at start does nothing.
        app.editor.as_mut().unwrap().cursor = 0;
        assert!(app.handle_key(k(KeyCode::Backspace)).is_empty());
    }

    #[test]
    fn vertical_movement_and_line_col() {
        let mut ed = Editor::new("a", "A", "abcd\nx\nefgh");
        ed.cursor = 3;
        ed.down();
        assert_eq!(ed.cursor, 6); // clamped to end of "x"
        assert_eq!(ed.line_col(), (1, 1));
        ed.down();
        assert_eq!(ed.line_col(), (2, 1));
        ed.up();
        ed.up();
        assert_eq!(ed.line_col(), (0, 1));
        ed.end();
        assert_eq!(ed.cursor, 4);
        ed.home();
        assert_eq!(ed.cursor, 0);
    }

    #[test]
    fn search_as_you_type_emits_queries() {
        let mut app = App::default();
        assert!(app.handle_key(k(KeyCode::Char('/'))).is_empty());
        assert_eq!(app.focus, Focus::Search);
        assert_eq!(
            app.handle_key(k(KeyCode::Char('r'))),
            vec![Cmd::Search("r".into())]
        );
        assert_eq!(
            app.handle_key(k(KeyCode::Char('s'))),
            vec![Cmd::Search("rs".into())]
        );
        assert_eq!(
            app.handle_key(k(KeyCode::Backspace)),
            vec![Cmd::Search("r".into())]
        );
        app.handle_key(k(KeyCode::Esc));
        assert_eq!(app.focus, Focus::List);
        // 'j' in list focus moves, it is not typed into the query.
        app.handle_key(k(KeyCode::Char('j')));
        assert_eq!(app.list.query, "r");
    }

    #[test]
    fn selection_follows_card_across_result_changes() {
        let mut l = ListState::default();
        l.set_hits(vec![hit("a"), hit("b"), hit("c")]);
        l.move_by(1);
        assert_eq!(l.selected_id(), Some("b"));
        l.set_hits(vec![hit("z"), hit("a"), hit("b")]);
        assert_eq!(l.selected_id(), Some("b"));
        // Selected card gone: clamp.
        l.set_hits(vec![hit("a")]);
        assert_eq!(l.selected_id(), Some("a"));
        l.move_by(5);
        assert_eq!(l.selected, 0);
        l.set_hits(vec![]);
        assert_eq!(l.selected_id(), None);
        l.move_by(-1);
        assert_eq!(l.selected, 0);
    }

    #[test]
    fn enter_opens_esc_returns_and_global_keys() {
        let mut app = App::default();
        app.list.set_hits(vec![hit("a"), hit("b")]);
        app.handle_key(k(KeyCode::Down));
        assert_eq!(
            app.handle_key(k(KeyCode::Enter)),
            vec![Cmd::Open("b".into())]
        );
        app.open(Editor::new("b", "B", ""));
        assert_eq!(app.focus, Focus::Editor);
        assert_eq!(app.handle_key(k(KeyCode::Esc)), vec![Cmd::Flush]);
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.handle_key(ctrl('n')), vec![Cmd::New]);
        assert_eq!(app.handle_key(ctrl('q')), vec![Cmd::Quit]);
        // Ctrl-N / Ctrl-Q also work while editing, without typing a char.
        app.open(Editor::new("b", "B", ""));
        assert_eq!(app.handle_key(ctrl('q')), vec![Cmd::Quit]);
        assert_eq!(app.editor.as_ref().unwrap().body(), "");
    }

    fn open_at(body: &str, cursor: usize) -> App {
        let mut app = App::default();
        app.open(Editor::new("a", "A", body));
        app.editor.as_mut().unwrap().cursor = cursor;
        app
    }
    fn cursor(app: &App) -> usize {
        app.editor.as_ref().unwrap().cursor
    }
    fn body(app: &App) -> String {
        app.editor.as_ref().unwrap().body()
    }
    fn press(app: &mut App, c: KeyCode) -> Vec<Cmd> {
        app.handle_key(k(c))
    }

    #[test]
    fn editor_left_right_clamp_and_count_chars() {
        let mut app = open_at("aéb", 0);
        assert!(press(&mut app, KeyCode::Left).is_empty());
        assert_eq!(cursor(&app), 0);
        for want in [1, 2, 3, 3] {
            assert!(press(&mut app, KeyCode::Right).is_empty());
            assert_eq!(cursor(&app), want);
        }
        for want in [2, 1, 0] {
            press(&mut app, KeyCode::Left);
            assert_eq!(cursor(&app), want);
        }
        // Empty body: nowhere to go.
        let mut empty = open_at("", 0);
        press(&mut empty, KeyCode::Right);
        assert_eq!(cursor(&empty), 0);
    }

    #[test]
    fn editor_delete_removes_char_under_cursor() {
        let mut app = open_at("aéb", 1);
        assert_eq!(
            press(&mut app, KeyCode::Delete),
            vec![Cmd::Edit(Op::Delete { pos: 1, len: 1 })]
        );
        assert_eq!((body(&app).as_str(), cursor(&app)), ("ab", 1));
        // Delete the last char, then at end of text: nothing happens.
        assert_eq!(
            press(&mut app, KeyCode::Delete),
            vec![Cmd::Edit(Op::Delete { pos: 1, len: 1 })]
        );
        assert_eq!(body(&app), "a");
        assert!(press(&mut app, KeyCode::Delete).is_empty());
        assert_eq!((body(&app).as_str(), cursor(&app)), ("a", 1));
        // Delete at the start of a non-empty body.
        let mut app = open_at("xy", 0);
        assert_eq!(
            press(&mut app, KeyCode::Delete),
            vec![Cmd::Edit(Op::Delete { pos: 0, len: 1 })]
        );
        assert_eq!(body(&app), "y");
        // Delete joins lines.
        let mut app = open_at("a\nb", 1);
        press(&mut app, KeyCode::Delete);
        assert_eq!(body(&app), "ab");
    }

    #[test]
    fn editor_enter_inserts_newline() {
        let mut app = open_at("ab", 1);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![Cmd::Edit(Op::Insert {
                pos: 1,
                text: "\n".into()
            })]
        );
        assert_eq!((body(&app).as_str(), cursor(&app)), ("a\nb", 2));
    }

    #[test]
    fn editor_home_end_work_per_line() {
        let mut app = open_at("ab\n\ncde", 7);
        assert!(press(&mut app, KeyCode::Home).is_empty());
        assert_eq!(cursor(&app), 4);
        assert!(press(&mut app, KeyCode::End).is_empty());
        assert_eq!(cursor(&app), 7);
        // Empty line: both stay put.
        app.editor.as_mut().unwrap().cursor = 3;
        press(&mut app, KeyCode::Home);
        assert_eq!(cursor(&app), 3);
        press(&mut app, KeyCode::End);
        assert_eq!(cursor(&app), 3);
        // First line.
        app.editor.as_mut().unwrap().cursor = 1;
        press(&mut app, KeyCode::Home);
        assert_eq!(cursor(&app), 0);
        press(&mut app, KeyCode::End);
        assert_eq!(cursor(&app), 2);
    }

    #[test]
    fn editor_up_keeps_column_and_clamps_to_short_lines() {
        // Lines: "abcd" (0..4), "x" (5), "efgh" (7..11), "" at 12.
        let mut app = open_at("abcd\nx\nefgh\n", 10);
        assert!(press(&mut app, KeyCode::Up).is_empty());
        assert_eq!(cursor(&app), 6); // col 3 clamped to end of "x"
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 1); // col 1 of "abcd"
        // First line: up does nothing.
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 1);
        // Column is kept when the previous line is long enough.
        let mut app = open_at("abcdef\nxyz", 9);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 2);
        // From column 0 to an empty previous line, and from the line after it.
        let mut app = open_at("\nab", 1);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 0);
        let mut app = open_at("ab\n\ncd", 4);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 3);
        // Previous line ends exactly at the column.
        let mut app = open_at("ab\ncdef", 6);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 2);
        // Multi-byte chars count as one column each.
        let mut app = open_at("éé\nüüü", 5);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 2);
    }

    #[test]
    fn editor_down_keeps_column_and_clamps_to_short_lines() {
        let mut app = open_at("abcd\nx\nefgh", 3);
        assert!(press(&mut app, KeyCode::Down).is_empty());
        assert_eq!(cursor(&app), 6);
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 8);
        // Last line: down does nothing.
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 8);
        // Onto an empty last line.
        let mut app = open_at("ab\n", 1);
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 3);
        // Onto the final line with no trailing newline: column kept, clamped at the end.
        let mut app = open_at("abcd\nef", 3);
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 7);
        let mut app = open_at("ab\ncdef", 1);
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 4);
        // Multi-byte.
        let mut app = open_at("üüü\néé", 2);
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 6);
        // Empty document.
        let mut empty = open_at("", 0);
        press(&mut empty, KeyCode::Down);
        press(&mut empty, KeyCode::Up);
        assert_eq!(cursor(&empty), 0);
    }

    #[test]
    fn ctrl_chars_are_not_typed_in_any_text_focus() {
        // Editor
        let mut app = open_at("ab", 1);
        assert!(app.handle_key(ctrl('x')).is_empty());
        assert_eq!((body(&app).as_str(), cursor(&app)), ("ab", 1));
        // Title
        app.begin_title(false);
        assert!(app.handle_key(ctrl('x')).is_empty());
        assert_eq!(app.editor.as_ref().unwrap().title, "A");
        // Search
        let mut app = App::default();
        app.handle_key(k(KeyCode::Char('/')));
        assert!(app.handle_key(ctrl('x')).is_empty());
        assert_eq!(app.list.query, "");
    }

    #[test]
    fn ctrl_t_needs_an_open_card_in_every_focus() {
        // No editor: Ctrl-T is not a toggle; in Search focus it must not type 't' either.
        let mut app = App::default();
        app.handle_key(k(KeyCode::Char('/')));
        assert!(app.handle_key(ctrl('t')).is_empty());
        assert_eq!(app.focus, Focus::Search);
        assert_eq!(app.list.query, "");
        // Title focus without a card (stale state): Ctrl-T falls through to the title handler,
        // which drops back to the list rather than into the editor.
        let mut stale = App {
            focus: Focus::Title,
            ..App::default()
        };
        assert!(stale.handle_key(ctrl('t')).is_empty());
        assert_eq!(stale.focus, Focus::List);
        // With a card it toggles Title <-> Editor.
        let mut app = open_at("b", 0);
        app.handle_key(ctrl('t'));
        assert_eq!(app.focus, Focus::Title);
        app.handle_key(ctrl('t'));
        assert_eq!(app.focus, Focus::Editor);
    }

    #[test]
    fn list_navigation_up_down_and_vim_keys() {
        let mut app = App::default();
        app.list.set_hits(vec![hit("a"), hit("b"), hit("c")]);
        assert!(press(&mut app, KeyCode::Up).is_empty());
        assert_eq!(app.list.selected, 0);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.list.selected, 1);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.list.selected, 2);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.list.selected, 2);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.list.selected, 1);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.list.selected, 0);
        // Enter on an empty list opens nothing.
        let mut empty = App::default();
        assert!(press(&mut empty, KeyCode::Enter).is_empty());
        assert!(press(&mut empty, KeyCode::Char('k')).is_empty());
        assert_eq!(empty.list.selected, 0);
    }

    #[test]
    fn search_navigation_enter_and_esc() {
        let mut app = App::default();
        app.list.set_hits(vec![hit("a"), hit("b"), hit("c")]);
        app.handle_key(k(KeyCode::Char('/')));
        assert!(press(&mut app, KeyCode::Down).is_empty());
        assert!(press(&mut app, KeyCode::Down).is_empty());
        assert_eq!(app.list.selected, 2);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.list.selected, 2);
        assert!(press(&mut app, KeyCode::Up).is_empty());
        assert_eq!(app.list.selected, 1);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.list.selected, 0);
        assert_eq!(app.focus, Focus::Search);
        // Arrow keys never touch the query.
        assert_eq!(app.list.query, "");
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), vec![Cmd::Open("b".into())]);
        assert_eq!(app.focus, Focus::List);
        // Enter with no hits: back to the list, nothing opened.
        let mut empty = App::default();
        empty.handle_key(k(KeyCode::Char('/')));
        assert!(press(&mut empty, KeyCode::Enter).is_empty());
        assert_eq!(empty.focus, Focus::List);
        // Backspace on an empty query emits nothing.
        empty.handle_key(k(KeyCode::Char('/')));
        assert!(press(&mut empty, KeyCode::Backspace).is_empty());
    }

    #[test]
    fn text_focus_without_an_editor_falls_back_to_list() {
        let mut app = App {
            focus: Focus::Editor,
            ..App::default()
        };
        assert!(press(&mut app, KeyCode::Char('x')).is_empty());
        assert_eq!(app.focus, Focus::List);
        let mut app = App {
            focus: Focus::Title,
            ..App::default()
        };
        assert!(press(&mut app, KeyCode::Char('x')).is_empty());
        assert_eq!(app.focus, Focus::List);
    }
}
