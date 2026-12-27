//! Rust-only, no C# counterpart: the assistant (MCP) server as a library. It gives an assistant access to the photo
//! folders the user listed in `mcp-settings.json`, and nothing while that access is off.
//!
//! It speaks the MCP revisions 2025-11-25 and 2025-06-18 over stdio. Every other method, `server/discover` included,
//! is "method not found" (-32601), so a client that also speaks 2026-07-28 falls back to `initialize`.

pub mod access;
#[cfg(windows)]
pub mod compose;
pub mod guard;
pub mod limits;
mod prompts;
pub mod protocol;
pub mod server;
pub mod tools;
mod values;

pub use protocol::serve;
pub use server::{CallObserver, Server, Services};
