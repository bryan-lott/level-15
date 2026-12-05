//! Glue between `App` state and the API: performs `Cmd`s, debounces pushes, merges remote edits.
use crate::state::{App, Cmd, Editor, Focus, Op};
use l15_client::{Change, Client, LiveCard};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(300);
pub const QUIT_CONFIRM: Duration = Duration::from_secs(3);
/// First delay before a failed resync pull is retried; doubles per failure up to the maximum.
pub const RESYNC_MIN: Duration = Duration::from_secs(1);
pub const RESYNC_MAX: Duration = Duration::from_secs(30);
const LIST_LIMIT: usize = 50;

pub struct Session {
    client: Client,
    pub app: App,
    live: Option<LiveCard>,
    /// When the pending local edits should be pushed.
    push_at: Option<Instant>,
    /// How long after a failed-flush `Cmd::Quit` a second one force-quits.
    pub quit_confirm: Duration,
    /// When the last `Cmd::Quit` was refused because its flush failed.
    quit_refused_at: Option<Instant>,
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
            push_at: None,
            quit_confirm: QUIT_CONFIRM,
            quit_refused_at: None,
            resync_at: None,
            resync_backoff: RESYNC_MIN,
        }
    }

    /// When `flush` is next due, if there are unpushed edits.
    pub fn push_deadline(&self) -> Option<Instant> {
        self.push_at
    }

    /// When `retry_resync` is next due, if the open card missed a pull.
    pub fn resync_deadline(&self) -> Option<Instant> {
        self.resync_at
    }

    /// Re-run the current search and refresh the list.
    pub async fn refresh_list(&mut self) {
        match self.client.search(&self.app.list.query, LIST_LIMIT).await {
            Ok(hits) => self.app.list.set_hits(hits),
            Err(e) => self.app.status = format!("search failed: {e}"),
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
            }
            Err(e) => self.app.status = format!("backlinks failed: {e}"),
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
            Ok(live) => {
                self.app.open(Editor::new(id, &live.title(), &live.body()));
                self.live = Some(live);
                self.refresh_backlinks(None).await;
                true
            }
            Err(e) => {
                self.app.status = format!("open failed: {e}");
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
                // Unpushed edits would be lost: only a second Ctrl-Q in time forces the exit.
                if self
                    .quit_refused_at
                    .is_some_and(|t| t.elapsed() < self.quit_confirm)
                {
                    return false;
                }
                self.quit_refused_at = Some(Instant::now());
                self.app.status = format!(
                    "{}; Ctrl-Q again within {}s to quit and lose them",
                    self.app.status,
                    self.quit_confirm.as_secs()
                );
            }
            Cmd::Search(_) => self.refresh_list().await,
            Cmd::Open(id) => {
                self.open(&id).await;
            }
            Cmd::New => match self.client.create("Untitled", "").await {
                Ok(id) => {
                    if self.open(&id).await {
                        self.app.begin_title(true);
                    }
                    self.refresh_list().await;
                }
                Err(e) => self.app.status = format!("create failed: {e}"),
            },
            Cmd::Edit(op) => {
                if let Some(live) = self.live.as_mut() {
                    let res = match op {
                        Op::Insert { pos, text } => live.insert(pos, &text),
                        Op::Delete { pos, len } => live.delete(pos, len),
                    };
                    match res {
                        Ok(()) => self.push_at = Some(Instant::now() + DEBOUNCE),
                        Err(e) => {
                            self.app.status = format!("edit failed: {e}");
                            // The editor drifted from the live body: show what is really there.
                            let body = live.body();
                            if let Some(ed) = self.app.editor.as_mut() {
                                ed.remote_update(&body, None);
                            }
                        }
                    }
                }
            }
            Cmd::SetTitle(t) => {
                if let Some(live) = self.live.as_mut() {
                    match live.set_title(&t) {
                        Ok(()) => self.push_at = Some(Instant::now() + DEBOUNCE),
                        Err(e) => self.app.status = format!("title failed: {e}"),
                    }
                }
            }
            Cmd::Flush => {
                self.flush().await;
            }
        }
        true
    }

    /// Push pending local edits now. Returns false if the push failed (a retry is scheduled).
    pub async fn flush(&mut self) -> bool {
        self.push_at = None;
        let Some(live) = self.live.as_mut() else {
            return true;
        };
        if live.title().trim().is_empty() {
            // Never push an empty title. A title being typed keeps showing as typed.
            if let Err(e) = live.set_title("Untitled") {
                self.app.status = format!("title failed: {e}");
            } else if self.app.focus != Focus::Title
                && let Some(ed) = self.app.editor.as_mut()
            {
                ed.title = "Untitled".into();
            }
        }
        match live.push().await {
            Ok(_) => true,
            Err(e) => {
                self.app.status = format!("push failed: {e}");
                // Retry later rather than lose the edit.
                self.push_at = Some(Instant::now() + DEBOUNCE * 5);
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
        // Pin the cursor to its logical spot before merging, then resolve it after.
        let cursor = self
            .app
            .editor
            .as_ref()
            .and_then(|ed| live.cursor(ed.cursor));
        match live.apply(change).await {
            Ok(true) => {
                let (body, title) = (live.body(), live.title());
                let pos = cursor.and_then(|c| live.cursor_pos(&c));
                let titling = self.app.focus == Focus::Title;
                if let Some(ed) = self.app.editor.as_mut() {
                    ed.remote_update(&body, pos);
                    if !titling {
                        ed.remote_title(&title);
                    }
                }
                self.resync_at = None;
                self.resync_backoff = RESYNC_MIN;
            }
            Ok(false) => {}
            Err(e) => {
                self.app.status = format!("sync failed: {e}");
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
