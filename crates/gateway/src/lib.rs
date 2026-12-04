//! zelcage gateway (control plane).
//!
//! Phase 3 will add: session actors around `sandbox_runner::SandboxHandle`,
//! SQLite persistence (`sqlx`), MCP over Streamable HTTP at `/mcp` (`rmcp`),
//! the PTY WebSocket bridge fed by `AnchorClient::subscribe()`, and `OAuth2`.

pub mod auth;
pub mod registry;
pub mod routes;
pub mod wait;
