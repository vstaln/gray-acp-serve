//! `gray-acp` — gray exposed as an ACP (Agent Client Protocol) agent.
//!
//! ACP clients (Zed, t3code, another gray's acp-bridge) spawn this binary
//! and drive it with newline-delimited JSON-RPC over stdio:
//! `initialize` → `session/new` → `session/prompt` (+ `session/update`
//! streaming) → `session/cancel`. Each session is one chat held by
//! `gray serve`, whose rows are projected to ACP updates.
//!
//! The same loop answers the gray sidecar handshake (`plugin/manifest`,
//! `plugin/shutdown`) so `gray plugin check` can exercise the binary.

pub mod changes;
pub mod commands;
pub mod link;
pub mod manifest;
pub mod mcp;
pub mod models;
pub mod names;
pub mod prompt;
pub mod rows;
pub mod scratch;
pub mod server;
pub mod setup;
pub mod tools;
pub mod wire;
