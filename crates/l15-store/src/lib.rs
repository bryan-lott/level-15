//! Storage seam for level-15. See `store.rs` for the model and docs/decisions/0001.
pub mod contract;
pub mod mem;
pub mod store;
pub mod surreal;
pub mod work;

pub use store::{Blob, Related, Store, related_words};
