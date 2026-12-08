//! Engine crate: the shared service core for the Rust server template.
//!
//! Business logic lives here as typed [`Command`]s, the Rust twin of
//! MCP-Template's `@service` functions. The crate has NO transport dependency
//! (no CLI, axum, HTTP or MCP types), so the same registry runs over the CLI,
//! the HTTP API and MCP.

pub mod auth;
pub mod commands;
pub mod context;
pub mod db;
pub mod error;
pub mod idempotency;
pub mod llm;

pub use commands::{
    Command, CommandError, CommandRegistry, CommandSchema, ErasedCommand, Expose, Risk, Surface,
};
pub use context::{new_run_id, AppContext, Ctx, Identity};
pub use db::Db;
pub use error::ErrorCode;

/// Lowercase hex of `bytes` (key material, digests).
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}
