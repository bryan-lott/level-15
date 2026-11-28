//! `LiveCard`: a local Loro replica of one card, synced through the API.
use crate::{Change, Client, Error};
use l15_core::{BodyCursor, Card};
use loro::VersionVector;

pub struct LiveCard {
    client: Client,
    id: String,
    card: Card,
    /// What the server is known to have; `push` exports only ops after this.
    synced: VersionVector,
}

impl LiveCard {
    /// Fetch the snapshot of card `id` and start a replica with a fresh Loro peer id.
    pub async fn open(client: Client, id: &str) -> Result<Self, Error> {
        let mut lc = LiveCard {
            client,
            id: id.to_string(),
            // A fresh peer id per replica, derived the same way as the server's.
            card: Card::new(l15_core::peer_id(uuid::Uuid::new_v4().as_u64_pair().0)),
            synced: VersionVector::default(),
        };
        lc.pull().await?;
        Ok(lc)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn title(&self) -> String {
        self.card.title()
    }

    pub fn body(&self) -> String {
        self.card.body()
    }

    /// Replace the title (local until `push`).
    pub fn set_title(&mut self, s: &str) -> Result<(), Error> {
        self.card
            .set_title(s)
            .map_err(|e| Error::Decode(format!("{e:#}")))
    }

    /// Insert into the body at `pos` (Unicode chars). Errors if `pos` is past the end.
    pub fn insert(&mut self, pos: usize, s: &str) -> Result<(), Error> {
        self.card
            .insert(pos, s)
            .map_err(|e| Error::Decode(format!("{e:#}")))
    }

    /// Delete `len` chars of the body at `pos`. Errors if the range is out of bounds.
    pub fn delete(&mut self, pos: usize, len: usize) -> Result<(), Error> {
        self.card
            .delete(pos, len)
            .map_err(|e| Error::Decode(format!("{e:#}")))
    }

    /// A stable body position for char index `pos`; resolve it with [`LiveCard::cursor_pos`]
    /// after a pull to find where that spot moved.
    pub fn cursor(&self, pos: usize) -> Option<BodyCursor> {
        self.card.body_cursor(pos)
    }

    /// The current char index of a [`LiveCard::cursor`].
    pub fn cursor_pos(&self, c: &BodyCursor) -> Option<usize> {
        self.card.cursor_pos(c)
    }

    /// Post the ops made since the last push. Returns false (and sends nothing) if none.
    pub async fn push(&mut self) -> Result<bool, Error> {
        let now = self.card.version();
        let update = self
            .card
            .export_since(&self.synced)
            .map_err(|e| Error::Decode(format!("{e:#}")))?;
        if now == self.synced {
            return Ok(false);
        }
        self.client.post_update(&self.id, &update).await?;
        self.synced.merge(&now);
        Ok(true)
    }

    /// Fetch the server's snapshot and merge it in; unpushed local edits are kept.
    pub async fn pull(&mut self) -> Result<(), Error> {
        let snap = self.client.snapshot(&self.id).await?;
        let remote = Card::from_updates(0, std::slice::from_ref(&snap))
            .map_err(|e| Error::Decode(format!("{e:#}")))?;
        self.card
            .import(&snap)
            .map_err(|e| Error::Decode(format!("{e:#}")))?;
        // The server has at least everything in its snapshot; local unpushed ops stay unsynced.
        self.synced.merge(&remote.version());
        Ok(())
    }

    /// Feed an id from `Client::changes()`: pulls and returns true if it is this card.
    pub async fn on_change(&mut self, changed: &str) -> Result<bool, Error> {
        if changed != self.id {
            return Ok(false);
        }
        self.pull().await?;
        Ok(true)
    }

    /// Feed a [`Change`] from `Client::changes()`. A change to this card pulls; a gap or
    /// reconnect (`needs_resync`) pulls unconditionally, since this card may have changed
    /// unseen. Returns true if a pull happened.
    pub async fn apply(&mut self, change: &Change) -> Result<bool, Error> {
        match change {
            Change::CardChanged(id) => self.on_change(id).await,
            Change::Resync | Change::Reconnected => {
                self.pull().await?;
                Ok(true)
            }
        }
    }
}
