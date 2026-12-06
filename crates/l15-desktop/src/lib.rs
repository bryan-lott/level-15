//! Dioxus desktop client for level-15. The window lives in the binary; everything with logic
//! is here, without any GUI dependency, so it is unit- and integration-tested.
pub mod config;
pub mod edit;
pub mod field;
pub mod md;
pub mod session;
pub mod state;
