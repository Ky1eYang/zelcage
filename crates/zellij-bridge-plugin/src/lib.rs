//! Pure, host-testable core of the bridge plugin.
//!
//! The wasm entry point (`main.rs`) feeds zellij events into [`TopologyCache`]
//! and pipe messages into [`handle_request`]; all side effects go through the
//! [`Host`] trait so the logic can be unit tested natively.

pub mod cache;
pub mod handler;

pub use cache::{PaneEntry, TabEntry, TopologyCache};
pub use handler::{Host, ScrollbackRequest, handle_request};
