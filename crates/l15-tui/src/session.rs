//! Glue between `App` state and the API: performs `Cmd`s, debounces pushes, merges remote edits.
use crate::state::{App, Cmd, Editor, Focus, Op};
use l15_client::{Change, Client, LiveCard};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(300);
const LIST_LIMIT: usize = 50;

pub struct Session {
    client: Client,
    pub app: App,
    live: Option<LiveCard>,
    /// When the pending local edits should be pushed.
    push_at: Option<Instant>,
}

impl Session {
    pub fn new(client: Client) -> Self {
        Session {
            client,
            app: App::default(),
            live: None,
            push_at: None,
        }
    }

    /// When `flush` is next due, if there are unpushed edits.
    pub fn push_deadline(&self) -> Option<Instant> {
        self.push_at
    }

    /// Re-run the current search and refresh the list.
    pub async fn refresh_list(&mut self) {
        match self.client.search(&self.app.list.query, LIST_LIMIT).await {
            Ok(hits) => self.app.list.set_hits(hits),
            Err(e) => self.app.status = format!("search failed: {e}"),
        }
    }

    async fn refresh_backlinks(&mut self) {
        let Some(id) = self.live.as_ref().map(|l| l.id().to_string()) else {
            return;
        };
        let mut out = Vec::new();
        match self.client.backlinks(&id).await {
            Ok(ids) => {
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

    async fn open(&mut self, id: &str) {
        self.flush().await;
        match LiveCard::open(self.client.clone(), id).await {
            Ok(live) => {
                self.app.open(Editor::new(id, &live.title(), &live.body()));
                self.live = Some(live);
                self.refresh_backlinks().await;
            }
            Err(e) => self.app.status = format!("open failed: {e}"),
        }
    }

    /// Perform one command. Returns false when the app should quit.
    pub async fn run(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Quit => {
                self.flush().await;
                return false;
            }
            Cmd::Search(_) => self.refresh_list().await,
            Cmd::Open(id) => self.open(&id).await,
            Cmd::New => match self.client.create("Untitled", "").await {
                Ok(id) => {
                    self.open(&id).await;
                    self.app.begin_title(true);
                    self.refresh_list().await;
                }
                Err(e) => self.app.status = format!("create failed: {e}"),
            },
            Cmd::Edit(op) => {
                if let Some(live) = self.live.as_mut() {
                    match op {
                        Op::Insert { pos, text } => live.insert(pos, &text),
                        Op::Delete { pos, len } => live.delete(pos, len),
                    }
                    self.push_at = Some(Instant::now() + DEBOUNCE);
                }
            }
            Cmd::SetTitle(t) => {
                if let Some(live) = self.live.as_mut() {
                    live.set_title(&t);
                    self.push_at = Some(Instant::now() + DEBOUNCE);
                }
            }
            Cmd::Flush => self.flush().await,
        }
        true
    }

    /// Push pending local edits now.
    pub async fn flush(&mut self) {
        self.push_at = None;
        if let Some(live) = self.live.as_mut()
            && let Err(e) = live.push().await
        {
            self.app.status = format!("push failed: {e}");
            // Retry later rather than lose the edit.
            self.push_at = Some(Instant::now() + DEBOUNCE * 5);
        }
    }

    /// Handle an item from the change stream: merge into the open card, refresh views. A gap
    /// or reconnect re-pulls the open card even if no event names it.
    pub async fn on_change(&mut self, change: &Change) {
        if let Some(live) = self.live.as_mut() {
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
                }
                Ok(false) => {}
                Err(e) => self.app.status = format!("sync failed: {e}"),
            }
        }
        self.refresh_list().await;
        self.refresh_backlinks().await;
    }
}
