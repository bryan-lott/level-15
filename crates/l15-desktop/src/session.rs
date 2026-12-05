//! Glue between `App` state and the API: performs `Cmd`s, debounces pushes, merges remote edits.
//! Same semantics as the TUI session: a failed push never drops an edit, switching cards and
//! quitting refuse to leave unpushed edits behind.
use crate::edit;
use crate::state::{App, Cmd, Editor, Msg};
use l15_client::{Change, Client, LiveCard};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// Typing never holds a push back past this long after the first unpushed edit.
pub const MAX_WAIT: Duration = Duration::from_secs(2);
pub const QUIT_CONFIRM: Duration = Duration::from_secs(3);
/// First delay before a failed resync pull is retried; doubles per failure up to the maximum.
pub const RESYNC_MIN: Duration = Duration::from_secs(1);
pub const RESYNC_MAX: Duration = Duration::from_secs(30);
const LIST_LIMIT: usize = 50;

/// When pending local edits are pushed: `DEBOUNCE` after the latest edit, but never more than
/// `MAX_WAIT` after the first one, so steady typing cannot hold a push back forever.
#[derive(Debug, Default)]
pub struct Debounce {
    due: Option<Instant>,
    first: Option<Instant>,
}

impl Debounce {
    /// A local edit was made at `now`.
    pub fn touch(&mut self, now: Instant) {
        let first = *self.first.get_or_insert(now);
        self.due = Some((now + DEBOUNCE).min(first + MAX_WAIT));
    }

    /// A push failed at `now`: try again later than a keystroke would.
    pub fn retry(&mut self, now: Instant) {
        self.first = None;
        self.due = Some(now + DEBOUNCE * 5);
    }

    /// Nothing is pending (the push is happening now).
    pub fn clear(&mut self) {
        *self = Debounce::default();
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }
}

/// Which operation set the status text, so that operation succeeding can clear it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Search,
    Backlinks,
    Push,
    Open,
    Edit,
    Title,
    Sync,
    Create,
}

pub struct Session {
    client: Client,
    pub app: App,
    live: Option<LiveCard>,
    /// When the pending local edits should be pushed.
    push: Debounce,
    /// How long after a failed-flush `Cmd::Quit` a second one force-quits.
    pub quit_confirm: Duration,
    /// When the last `Cmd::Quit` was refused because its flush failed.
    quit_refused_at: Option<Instant>,
    /// The operation whose failure the status text shows.
    fault: Option<Fault>,
    /// When a failed pull of the open card is retried.
    resync_at: Option<Instant>,
    /// The delay after the next failed retry.
    resync_backoff: Duration,
}

impl Session {
    pub fn new(client: Client) -> Self {
        Session {
            client,
            app: App::default(),
            live: None,
            push: Debounce::default(),
            quit_confirm: QUIT_CONFIRM,
            quit_refused_at: None,
            fault: None,
            resync_at: None,
            resync_backoff: RESYNC_MIN,
        }
    }

    /// When `flush` is next due, if there are unpushed edits.
    pub fn push_deadline(&self) -> Option<Instant> {
        self.push.due()
    }

    /// When `retry_resync` is next due, if the open card missed a pull.
    pub fn resync_deadline(&self) -> Option<Instant> {
        self.resync_at
    }

    fn fail(&mut self, kind: Fault, msg: String) {
        self.app.status = msg;
        self.fault = Some(kind);
    }

    /// `kind` worked: drop its error from the status text.
    fn recovered(&mut self, kind: Fault) {
        if self.fault == Some(kind) {
            self.app.status.clear();
            self.fault = None;
        }
    }

    /// Re-run the current search and refresh the list.
    pub async fn refresh_list(&mut self) {
        match self.client.search(&self.app.list.query, LIST_LIMIT).await {
            Ok(hits) => {
                self.app.list.hits = hits;
                self.recovered(Fault::Search);
            }
            Err(e) => self.fail(Fault::Search, format!("search failed: {e}")),
        }
    }

    /// Refresh the backlinks of the open card. Titles already known are kept; only new rows,
    /// and `changed` (a card that was just edited), are fetched. A card whose title cannot be
    /// fetched shows its id, never an empty row.
    async fn refresh_backlinks(&mut self, changed: Option<&str>) {
        let Some(id) = self.live.as_ref().map(|l| l.id().to_string()) else {
            return;
        };
        match self.client.backlinks(&id).await {
            Ok(ids) => {
                let known = std::mem::take(&mut self.app.backlinks);
                let mut out = Vec::new();
                for b in ids {
                    let cached = known.iter().find(|(i, t)| *i == b && *t != b);
                    let title = match cached {
                        Some((_, t)) if changed != Some(b.as_str()) => t.clone(),
                        _ => match self.client.get(&b).await {
                            Ok(c) if !c.title.trim().is_empty() => c.title,
                            _ => cached.map_or_else(|| b.clone(), |(_, t)| t.clone()),
                        },
                    };
                    out.push((b, title));
                }
                self.app.backlinks = out;
                self.recovered(Fault::Backlinks);
            }
            Err(e) => self.fail(Fault::Backlinks, format!("backlinks failed: {e}")),
        }
    }

    /// Whether a change to card `changed` can alter the open card's backlinks: it is the open
    /// card, a card listed as linking to it, or a card that links to it now. One GET decides;
    /// if that fails, assume yes.
    async fn touches_backlinks(&self, open: &str, changed: &str) -> bool {
        if changed == open || self.app.backlinks.iter().any(|(id, _)| id == changed) {
            return true;
        }
        match self.client.get(changed).await {
            Ok(c) => c.links.iter().any(|l| l == open),
            Err(_) => true,
        }
    }

    /// Open card `id`. Returns false (current card kept, error shown) if the current card's
    /// edits could not be pushed or the new card could not be opened.
    async fn open(&mut self, id: &str) -> bool {
        if !self.flush().await {
            return false;
        }
        match LiveCard::open(self.client.clone(), id).await {
            Ok(mut live) => {
                // A textarea reports every newline as LF; a body with CRs would differ from
                // what it shows, and each keystroke would diff as one big replacement. Fix it
                // once, as a single edit.
                let raw = live.body();
                let body = edit::normalize_newlines(&raw);
                let fixed = match edit::diff(&raw, &body) {
                    Some(e) => Some(edit::apply(&mut live, &e)),
                    None => None,
                };
                self.app.open(Editor::new(id, &live.title(), &live.body()));
                self.live = Some(live);
                self.resync_at = None;
                self.resync_backoff = RESYNC_MIN;
                self.recovered(Fault::Open);
                match fixed {
                    Some(Ok(())) => self.push.touch(Instant::now()),
                    Some(Err(e)) => self.fail(Fault::Edit, format!("edit failed: {e}")),
                    None => {}
                }
                self.refresh_backlinks(None).await;
                true
            }
            Err(e) => {
                self.fail(Fault::Open, format!("open failed: {e}"));
                false
            }
        }
    }

    /// Perform one command. Returns false when the app should quit.
    pub async fn run(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Quit => {
                if self.flush().await {
                    return false;
                }
                // Unpushed edits would be lost: only a second close in time forces the exit.
                if self
                    .quit_refused_at
                    .is_some_and(|t| t.elapsed() < self.quit_confirm)
                {
                    return false;
                }
                self.quit_refused_at = Some(Instant::now());
                // `flush` just wrote a fresh "push failed" status: add to that, once.
                let msg = format!(
                    "{}; close again within {}s to quit and lose them",
                    self.app.status,
                    self.quit_confirm.as_secs()
                );
                self.fail(Fault::Push, msg);
            }
            Cmd::Search(_) => self.refresh_list().await,
            Cmd::Open(id) => {
                self.open(&id).await;
            }
            Cmd::New => {
                // Push the old card first: if that fails nothing is created, so no stray
                // "Untitled" card is left behind.
                if !self.flush().await {
                    return true;
                }
                match self.client.create("Untitled", "").await {
                    Ok(id) => {
                        self.recovered(Fault::Create);
                        if self.open(&id).await {
                            self.app.begin_title();
                        }
                        self.refresh_list().await;
                    }
                    Err(e) => self.fail(Fault::Create, format!("create failed: {e}")),
                }
            }
            Cmd::Body(value) => self.body_input(&value, None),
            Cmd::BodyAt {
                value,
                caret,
                caret_end,
            } => self.body_input(&value, Some((caret, caret_end))),
            Cmd::SetTitle(t) => {
                if let Some(live) = self.live.as_mut() {
                    match live.set_title(&t) {
                        Ok(()) => {
                            self.push.touch(Instant::now());
                            self.recovered(Fault::Title);
                        }
                        Err(e) => self.fail(Fault::Title, format!("title failed: {e}")),
                    }
                }
            }
            Cmd::TitleBlur => {
                // The field stops being "as typed": show the replica's title (a remote rename
                // that came in while it had focus, or "Untitled" for an emptied one).
                if let Some(live) = self.live.as_ref() {
                    self.app.remote_title(&live.title());
                }
            }
            // The window opens links itself.
            Cmd::OpenLink(_) => {}
            Cmd::Flush => {
                self.flush().await;
            }
        }
        true
    }

    /// The textarea read `value` with its selection at `sel` (UTF-16), as of input event
    /// `seq`: take it in unless a later read already did, or an IME composition is open.
    pub async fn absorb(&mut self, seq: u64, value: String, sel: (usize, usize), composing: bool) {
        let msg = Msg::Body {
            epoch: self.app.epoch,
            seq,
            value: value.clone(),
            composing,
            sel: Some(sel),
        };
        let cmds = self.app.update(msg);
        if cmds.is_empty() && !composing && seq == self.app.body_seq {
            // Nothing new was typed, but the selection may have moved (a click, an arrow key).
            if let Some(ed) = self.app.editor.as_mut()
                && ed.body() == value
            {
                ed.set_selection_utf16(sel.0, sel.1);
            }
        }
        for cmd in cmds {
            self.run(cmd).await;
        }
    }

    /// The textarea holds `value`: apply the difference to the replica. `sel` is its selection
    /// (UTF-16), recorded before the replica's text is compared with the textarea's so that the
    /// caret the merge keeps is the real one.
    fn body_input(&mut self, value: &str, sel: Option<(usize, usize)>) {
        let (Some(live), Some(ed)) = (self.live.as_mut(), self.app.editor.as_mut()) else {
            return;
        };
        let shown = ed.body().to_string();
        let Some(mut e) = ed.input(value) else {
            return;
        };
        if let Some((start, end)) = sel {
            ed.set_selection_utf16(start, end);
        }
        // A merge the textarea has not shown yet (the user typed meanwhile): the edit is in the
        // textarea's coordinates, so move it over what the merge changed.
        e = edit::rebase_over(&e, &shown, &live.body());
        let applied = edit::apply(live, &e);
        // Show what is really in the replica when it differs from the textarea.
        ed.remote(&live.body(), None);
        match applied {
            Ok(()) => {
                self.push.touch(Instant::now());
                self.recovered(Fault::Edit);
            }
            Err(err) => self.fail(Fault::Edit, format!("edit failed: {err}")),
        }
    }

    /// Push pending local edits now. Returns false if the push failed (a retry is scheduled).
    pub async fn flush(&mut self) -> bool {
        self.push.clear();
        let Some(live) = self.live.as_mut() else {
            return true;
        };
        let mut title_fault = None;
        if live.title().trim().is_empty() {
            // Never push an empty title. A title being typed keeps showing as typed.
            match live.set_title("Untitled") {
                Err(e) => title_fault = Some(e),
                Ok(()) if !self.app.titling => self.app.remote_title("Untitled"),
                Ok(()) => {}
            }
        }
        let pushed = live.push().await;
        if let Some(e) = title_fault {
            self.fail(Fault::Title, format!("title failed: {e}"));
        }
        match pushed {
            Ok(_) => {
                self.recovered(Fault::Push);
                true
            }
            Err(e) => {
                self.fail(Fault::Push, format!("push failed: {e}"));
                // Retry later rather than lose the edit.
                self.push.retry(Instant::now());
                false
            }
        }
    }

    /// Merge `change` into the open card and show the result. A failed pull is remembered
    /// (`resync_deadline`) and retried with backoff; one that worked forgets it.
    async fn merge(&mut self, change: &Change) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        // Pin the selection to its logical spot before merging, then resolve it after.
        let (start, end) = self
            .app
            .editor
            .as_ref()
            .map_or((0, 0), |ed| (ed.cursor, ed.sel_end));
        let (c_start, c_end) = (live.cursor(start), live.cursor(end));
        match live.apply(change).await {
            Ok(true) => {
                let (body, title) = (live.body(), live.title());
                let pos = c_start.and_then(|c| live.cursor_pos(&c));
                let end = c_end.and_then(|c| live.cursor_pos(&c));
                if let Some(ed) = self.app.editor.as_mut() {
                    ed.remote_range(&body, pos, end);
                }
                self.app.remote_title(&title);
                self.resync_at = None;
                self.resync_backoff = RESYNC_MIN;
                self.recovered(Fault::Sync);
            }
            Ok(false) => {}
            Err(e) => {
                self.fail(Fault::Sync, format!("sync failed: {e}"));
                self.resync_at = Some(Instant::now() + self.resync_backoff);
                self.resync_backoff = (self.resync_backoff * 2).min(RESYNC_MAX);
            }
        }
    }

    /// Handle an item from the change stream: merge into the open card, refresh views. A gap
    /// or reconnect re-pulls the open card even if no event names it. The backlinks are only
    /// refreshed when the change can alter them.
    pub async fn on_change(&mut self, change: &Change) {
        self.merge(change).await;
        self.refresh_list().await;
        let Some(open) = self.live.as_ref().map(|l| l.id().to_string()) else {
            return;
        };
        match change {
            Change::CardChanged(id) => {
                if self.touches_backlinks(&open, id).await {
                    self.refresh_backlinks(Some(id)).await;
                }
            }
            Change::Resync | Change::Reconnected => self.refresh_backlinks(None).await,
        }
    }

    /// Pull the open card again after a pull failed (`resync_deadline` has passed).
    pub async fn retry_resync(&mut self) {
        if self.resync_at.take().is_none() {
            return;
        }
        self.merge(&Change::Resync).await;
        if self.resync_at.is_none() {
            self.refresh_backlinks(None).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_single_edit_is_pushed_after_the_debounce() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        assert_eq!(d.due(), None);
        d.touch(t0);
        assert_eq!(d.due(), Some(t0 + DEBOUNCE));
    }
    #[test]
    fn each_keystroke_pushes_the_deadline_back() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        d.touch(t0);
        d.touch(t0 + ms(200));
        assert_eq!(d.due(), Some(t0 + ms(500)));
    }
    #[test]
    fn steady_typing_is_pushed_within_the_maximum_wait() {
        // An input every 200 ms for 5 s (each one inside the 300 ms debounce of the last).
        let t0 = Instant::now();
        let mut d = Debounce::default();
        let mut pushed_at = vec![];
        for i in 0..=25u64 {
            let now = t0 + ms(i * 200);
            if d.due().is_some_and(|due| due <= now) {
                pushed_at.push(i * 200);
                d.clear();
            }
            d.touch(now);
        }
        assert_eq!(pushed_at.first(), Some(&2000), "{pushed_at:?}");
        // And it keeps pushing about every 2 s, not once.
        assert!(pushed_at.len() >= 2, "{pushed_at:?}");
        assert!(
            pushed_at.windows(2).all(|w| w[1] - w[0] <= 2200),
            "{pushed_at:?}"
        );
    }
    #[test]
    fn the_deadline_never_passes_first_edit_plus_max_wait() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        d.touch(t0);
        d.touch(t0 + ms(1900));
        assert_eq!(d.due(), Some(t0 + MAX_WAIT));
        d.touch(t0 + ms(1950));
        assert_eq!(d.due(), Some(t0 + MAX_WAIT));
    }
    #[test]
    fn clear_forgets_the_first_edit() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        d.touch(t0);
        d.clear();
        assert_eq!(d.due(), None);
        d.touch(t0 + ms(5000));
        assert_eq!(d.due(), Some(t0 + ms(5300)));
    }
    #[test]
    fn a_failed_push_retries_later_than_a_keystroke_would() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        d.touch(t0);
        d.retry(t0 + ms(100));
        assert_eq!(d.due(), Some(t0 + ms(100) + DEBOUNCE * 5));
        // The retry starts a new wait window.
        d.touch(t0 + ms(2500));
        assert_eq!(d.due(), Some(t0 + ms(2800)));
    }
}
