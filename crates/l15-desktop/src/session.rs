//! Glue between `App` state and the API: performs `Cmd`s, debounces pushes, merges remote edits.
//! Same semantics as the TUI session: a failed push never drops an edit, switching cards and
//! quitting refuse to leave unpushed edits behind.
use crate::edit::{self, Edit};
use crate::field::{self, Query, Scheduler, Update};
use crate::state::{App, Cmd, Editor, Msg};
use l15_client::{Change, Client, Error, LiveCard, RelatedHit};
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
    Related,
}

/// One request for the field of related cards, as `Session::field_take` hands it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRequest {
    pub seq: u64,
    pub text: String,
    /// The open card's id (or empty): it is not its own candidate.
    pub exclude: String,
    /// Too few words to match on: ask for the most recent cards instead.
    pub quiet: bool,
}

/// Run `req`. A free function owning nothing of the session, so the window can await it next
/// to its other work instead of in front of it: keystrokes are never held up by it.
pub async fn field_fetch(client: Client, req: FieldRequest) -> Result<Update, Error> {
    if !req.quiet {
        let hits = client
            .related_with_bodies(&req.text, &req.exclude, field::SLOTS)
            .await?;
        return Ok(Update { hits, quiet: false });
    }
    // The most recent cards (the list's order for an empty search), minus the open one.
    let hits = client.search("", field::QUIET_SLOTS + 1).await?;
    let hits = hits
        .into_iter()
        .filter(|h| h.id != req.exclude)
        .take(field::QUIET_SLOTS)
        .map(|h| RelatedHit {
            id: h.id,
            title: h.title,
            snippet: String::new(),
            body: String::new(),
            score: 0.0,
        })
        .collect();
    Ok(Update { hits, quiet: true })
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
    /// When to ask for related cards next (see `field.rs`).
    field_sched: Scheduler,
    /// What the field was last found to depend on: the open card's id and the query text.
    field_want: Option<(String, Query)>,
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
            field_sched: Scheduler::default(),
            field_want: None,
        }
    }

    /// Note what the field depends on now (the open card, the text around its caret, its
    /// title); if that changed since the last look, a request becomes due. Opening another card
    /// also drops the request still out for the old one.
    pub fn field_sync(&mut self, now: Instant) {
        let want = match &self.app.editor {
            Some(ed) => (
                ed.id.clone(),
                field::query_text(ed.body(), ed.cursor, &ed.title),
            ),
            None => (String::new(), Query::default()),
        };
        if self.field_want.as_ref() == Some(&want) {
            return;
        }
        if self
            .field_want
            .as_ref()
            .is_some_and(|(id, _)| *id != want.0)
        {
            self.field_sched.invalidate();
        }
        self.field_want = Some(want);
        self.field_sched.touch(now);
    }

    /// When the window next has to call `field_take` or `field_prune`.
    pub fn field_deadline(&self) -> Option<Instant> {
        [self.field_sched.due(), self.app.field.prune_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// The request to run now, if one is due and none is out.
    pub fn field_take(&mut self, now: Instant) -> Option<FieldRequest> {
        let seq = self.field_sched.start(now)?;
        let (exclude, q) = self.field_want.clone()?;
        Some(FieldRequest {
            seq,
            quiet: q.quiet(),
            text: q.text,
            exclude,
        })
    }

    /// The request `seq` the window was running (`Session::field_in_flight` says which one it
    /// should be running; a different one is dropped, not awaited).
    pub fn field_in_flight(&self) -> Option<u64> {
        self.field_sched.in_flight()
    }

    /// Request `seq` finished. An answer to a request that is no longer wanted is dropped.
    pub fn field_answer(&mut self, seq: u64, res: Result<Update, Error>, now: Instant) {
        if !self.field_sched.finish(seq) {
            return;
        }
        match res {
            Ok(u) => {
                if field::hold_while_typing() && self.field_sched.typing(now) {
                    self.app.field.apply_while_typing(u, now);
                } else {
                    self.app.field.apply(u, now);
                }
                self.recovered(Fault::Related);
            }
            Err(e) => self.fail(Fault::Related, format!("related cards failed: {e}")),
        }
    }

    /// Drop the cards that finished fading out.
    pub fn field_prune(&mut self, now: Instant) {
        self.app.field.prune(now);
    }

    /// Insert `[[id]]` at the caret (not in place of a selection) and show it.
    fn insert_link(&mut self, id: &str) {
        let (Some(live), Some(ed)) = (self.live.as_mut(), self.app.editor.as_mut()) else {
            return;
        };
        let text = field::link_text(id);
        let at = ed.cursor.min(ed.body().chars().count());
        let shown = ed.body().to_string();
        let e = edit::rebase_over(
            &Edit {
                pos: at,
                del: 0,
                ins: text.clone(),
            },
            &shown,
            &live.body(),
        );
        let caret = e.pos + text.chars().count();
        match edit::apply(live, &e) {
            Ok(()) => {
                ed.remote(&live.body(), Some(caret));
                self.push.touch(Instant::now());
                self.recovered(Fault::Edit);
            }
            Err(err) => self.fail(Fault::Edit, format!("edit failed: {err}")),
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
                let fixed = edit::diff(&raw, &body).map(|e| edit::apply(&mut live, &e));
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
            Cmd::InsertLink(id) => self.insert_link(&id),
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
                // (`remote_title` leaves a field that has focus as typed.)
                Ok(()) => self.app.remote_title("Untitled"),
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
        // Another card changed (or the feed lost its place): the cards that relate to what is
        // being written may be different now. The open card's own pushes come back here too,
        // and change nothing the field has not seen.
        let open = self.live.as_ref().map(|l| l.id().to_string());
        match change {
            Change::CardChanged(id) if open.as_deref() == Some(id.as_str()) => {}
            _ => self.field_sched.touch(Instant::now()),
        }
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

    fn hit(id: &str, score: f64) -> RelatedHit {
        RelatedHit {
            id: id.into(),
            title: id.into(),
            snippet: String::new(),
            body: String::new(),
            score,
        }
    }
    #[test]
    fn an_answer_while_typing_is_shown_at_once_unless_holding_is_on() {
        // L15_FIELD_HOLD is unset: a ranking that keeps the foreground cards still shows
        // while the user types (it is not parked for the pause).
        let t = Instant::now();
        let mut s = Session::new(Client::new("http://127.0.0.1:1"));
        let ranking = |sc| Update {
            hits: vec![hit("a", 10.0), hit("b", sc)],
            quiet: false,
        };
        s.field_sched.touch(t);
        let n = s.field_sched.start(t + ms(400)).unwrap();
        s.field_answer(n, Ok(ranking(9.0)), t + ms(400));
        s.field_sched.touch(t + ms(450));
        let n = s.field_sched.start(t + ms(1950)).unwrap();
        s.field_sched.touch(t + ms(1960));
        assert!(s.field_sched.typing(t + ms(2000)));
        s.field_answer(n, Ok(ranking(8.0)), t + ms(2000));
        assert!(!s.app.field.has_queued());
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
