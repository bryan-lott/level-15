//! The storage seam the level-15 API would sit on. Every datastore adapter implements `Store`.
//!
//! Model: each card's body is a Loro CRDT. Every edit is an opaque binary *blob* (a Loro update),
//! appended and never updated in place, so concurrent writers never conflict at the store level.
//! `compact` writes one snapshot blob and drops the blobs it covers. Because importing a Loro
//! update twice is harmless, compact does not need a transaction: a reader that sees both the
//! snapshot and a covered blob still merges to the same text.
//!
//! Search and backlinks run over a derived plain-text *index entry* per card, which the API
//! rewrites after merging.

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    /// Store-specific id; `compact` receives these back.
    pub id: String,
    pub author: String,
    pub bytes: Vec<u8>,
}

/// One card that shares words with a query text, as returned by [`Store::related`].
#[derive(Clone, Debug, PartialEq)]
pub struct Related {
    pub id: String,
    /// Relevance; only the ordering is meaningful, and only within one store.
    pub score: f64,
}

/// Most words a related query keeps.
pub const MAX_RELATED_WORDS: usize = 32;

const STOPWORDS: &[&str] = &[
    "the", "and", "that", "with", "this", "have", "from", "for", "are", "was", "were", "been",
    "but", "not", "you", "your", "can", "will", "would", "could", "should", "has", "had", "its",
    "their", "they", "them", "then", "than", "there", "these", "those", "what", "when", "which",
    "who", "how", "why", "all", "any", "one", "out", "about", "into", "also", "just", "more",
    "some", "such", "only", "very", "our", "his", "her", "she", "him", "did", "does", "get",
];

/// The words of `text` worth searching for related cards: lowercased, at least 3 characters,
/// not a stopword, each once, and at most [`MAX_RELATED_WORDS`] of them, the longest first
/// (longer words are rarer); equally long words sort alphabetically. Every store uses this,
/// so they agree on what an empty query is.
pub fn related_words(text: &str) -> Vec<String> {
    let mut ws: Vec<String> = crate::mem::words(text)
        .into_iter()
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .collect();
    ws.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    ws.dedup();
    ws.truncate(MAX_RELATED_WORDS);
    ws
}

#[async_trait]
pub trait Store: Send + Sync {
    fn name(&self) -> &'static str;
    /// Drop all data (test helper).
    async fn reset(&self) -> Result<()>;
    /// Append one CRDT update for `card`; returns the blob id.
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String>;
    /// Every live blob of `card`, any order.
    async fn load(&self, card: &str) -> Result<Vec<Blob>>;
    /// Store `snapshot` as a blob of `card`, then remove the blobs in `covered`.
    async fn compact(
        &self,
        card: &str,
        author: &str,
        snapshot: &[u8],
        covered: &[String],
    ) -> Result<()>;
    /// Upsert the card's derived search/backlink entry.
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()>;
    /// Card ids matching a free-text query (all words must match), best first when ranked.
    /// An empty/whitespace-only query lists every indexed card, ordered by id (this is how
    /// clients list all cards); `limit` caps the result either way.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>>;
    /// Cards sharing any word with `text` (an OR search, see [`related_words`]), best first
    /// (rarer shared words and more of them score higher; ties by id), never `exclude`, at
    /// most `limit`. A text with no usable words relates to nothing. Stores that cannot rank
    /// keep this default, which fails loudly rather than returning no cards.
    async fn related(&self, _text: &str, _exclude: &str, _limit: usize) -> Result<Vec<Related>> {
        anyhow::bail!(
            "related search is not supported by the {} store",
            self.name()
        )
    }
    /// Cards whose index entry links to `card`.
    async fn backlinks(&self, card: &str) -> Result<Vec<String>>;
    /// Ids of cards that have at least one blob, ascending, strictly greater than `after`, at
    /// most `limit` of them. Page by passing the last id back as `after`. Used to backfill
    /// derived indexes after the change feed may have dropped events.
    async fn list_cards(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>>;
    /// Ids of cards that received a blob, as they happen (from any client of the same store).
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>>;
}
