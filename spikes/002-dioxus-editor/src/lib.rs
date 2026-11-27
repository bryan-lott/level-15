//! Shared, UI-independent logic for the Dioxus editor spike (all Rust, all unit-tested).
//!
//! - [`edit`]: turn "textarea value changed" into `Card::insert`/`Card::delete` calls, and keep a
//!   cursor stable across remote edits.
//! - [`md`]: Markdown -> HTML for the live preview (mermaid fences kept for client-side drawing).
//! - [`api`]: plain-reqwest client for the level-15 API.
pub mod api;
pub mod edit;
pub mod md;
