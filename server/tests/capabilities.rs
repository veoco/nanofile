//! Integration tests for the unified API-key capability model.
//!
//! `common` is shared with the other test binaries; each module below is a
//! focused matrix so a failure names the capability or repository route.

#[path = "common/mod.rs"]
mod common;

mod capability_denial_test;
mod capability_success_test;
mod scope_escape_test;
