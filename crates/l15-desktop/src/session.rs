//! Glue between `App` state and the API: performs `Cmd`s, debounces pushes, merges remote edits.
//! Same semantics as the TUI session: a failed push never drops an edit, switching cards and
//! quitting refuse to leave unpushed edits behind.
use crate::edit;
use crate::state::{App, Cmd, Editor};
use l15_client::{Change, Client, LiveCard};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(300);
pub const QUIT_CONFIRM: Duration = Duration::from_secs(3);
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
        }
    }

    /// When `flush` is next due, if there are unpushed edits.
    pub fn push_deadline(&self) -> Option<Instant> {
        self.push_at
    }

    /// Re-run the current search and refresh the list.
    pub async fn refresh_list(&mut self) {
        match self.client.search(&self.app.list.query, LIST_LIMIT).await {
            Ok(hits) => self.app.list.hits = hits,
            Err(e) => self.app.status = format!("search failed: {e}"),
        }
    }

    async fn refresh_backlinks(&mut self) {
        let Some(id) = self.live.as_ref().map(|l| l.id().to_string()) else {
            return;
        };
        match self.client.backlinks(&id).await {
            Ok(ids) => {
                let mut out = Vec::new();
                for b in ids {
                    let title = self
                        .client
                        .get(&b)
                        .await
                        .map(|c| c.title)
                        .unwrap_or_default();
                    out.push((b, title));
                }
                self.app.backlinks = out;
            }
            Err(e) => self.app.status = format!("backlinks failed: {e}"),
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
                self.refresh_backlinks().await;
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
                // Unpushed edits would be lost: only a second close in time forces the exit.
                if self
                    .quit_refused_at
                    .is_some_and(|t| t.elapsed() < self.quit_confirm)
                {
                    return false;
                }
                self.quit_refused_at = Some(Instant::now());
                self.app.status = format!(
                    "{}; close again within {}s to quit and lose them",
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
                        self.app.begin_title();
                    }
                    self.refresh_list().await;
                }
                Err(e) => self.app.status = format!("create failed: {e}"),
            },
            Cmd::Body(value) => self.body_input(&value),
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

    /// The textarea holds `value`: apply the difference to the replica.
    fn body_input(&mut self, value: &str) {
        let (Some(live), Some(ed)) = (self.live.as_mut(), self.app.editor.as_mut()) else {
            return;
        };
        let shown = ed.body().to_string();
        let Some(mut e) = ed.input(value) else {
            return;
        };
        // A merge the textarea has not shown yet (the user typed meanwhile): the edit is in the
        // textarea's coordinates, so move it over what the merge changed.
        let merged = live.body();
        if let Some(r) = edit::diff(&shown, &merged) {
            e = edit::rebase(&e, &r);
        }
        match edit::apply(live, &e) {
            Ok(()) => self.push_at = Some(Instant::now() + DEBOUNCE),
            Err(err) => self.app.status = format!("edit failed: {err}"),
        }
        // Show what is really in the replica when it differs from the textarea.
        ed.remote(&live.body(), None);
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
            } else if !self.app.titling {
                self.app.remote_title("Untitled");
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

    /// Handle an item from the change stream: merge into the open card, refresh views. A gap
    /// or reconnect re-pulls the open card even if no event names it.
    pub async fn on_change(&mut self, change: &Change) {
        if let Some(live) = self.live.as_mut() {
            // Pin the caret to its logical spot before merging, then resolve it after.
            let cursor = self
                .app
                .editor
                .as_ref()
                .and_then(|ed| live.cursor(ed.cursor));
            match live.apply(change).await {
                Ok(true) => {
                    let (body, title) = (live.body(), live.title());
                    let pos = cursor.and_then(|c| live.cursor_pos(&c));
                    if let Some(ed) = self.app.editor.as_mut() {
                        ed.remote(&body, pos);
                    }
                    self.app.remote_title(&title);
                }
                Ok(false) => {}
                Err(e) => self.app.status = format!("sync failed: {e}"),
            }
        }
        self.refresh_list().await;
        self.refresh_backlinks().await;
    }
}
