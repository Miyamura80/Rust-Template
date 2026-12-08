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
pub mod types;

pub use commands::{
    Command, CommandError, CommandRegistry, CommandSchema, ErasedCommand, Expose, Risk,
};
pub use context::{AppContext, Ctx, Identity};
pub use db::Db;
pub use types::ErrorCode;
