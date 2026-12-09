//! Shared protocol types for zelcage.
//!
//! This crate is intentionally free of IO and async so it can be compiled for
//! both the host (gateway) and `wasm32-wasip1` (bridge plugin).

pub mod bridge;
pub mod encoding;
pub mod ids;
pub mod recording;
pub mod sandbox;
pub mod snapshot;
pub mod tools;
pub mod topology;
pub mod wait;

pub use encoding::{DEFAULT_ENCODING, SUPPORTED_ENCODINGS, normalize_encoding_label};
pub use ids::{IdError, PaneId, SessionId, TabId};
pub use recording::{GifExportRequest, RecordingStatus, RecordingSummary};
pub use sandbox::{
    DEFAULT_DENY_CIDRS, EgressPolicy, IpCidr, MAX_DENY_CIDRS, MAX_LOOPBACK_PORTS,
    NetworkDefaultsView, NetworkMode, SandboxPolicy, SessionNetworkView,
    UpdateNetworkDefaultsInput, UpdateSessionNetworkInput, normalize_ip,
};
pub use snapshot::{Cursor, SnapshotData};
pub use topology::{Geometry, PaneInfo, TabInfo, Topology};
pub use wait::{WaitConfig, WaitMode, WaitStatus};

/// Error returned by `validate()` methods at API boundaries.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid field `{field}`: {reason}")]
pub struct ValidationError {
    pub field: &'static str,
    pub reason: String,
}

impl ValidationError {
    pub fn new(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }
}

/// Clamp-checks `value` into `[min, max]`, returning a [`ValidationError`] otherwise.
pub(crate) fn check_range<T>(
    field: &'static str,
    value: T,
    min: T,
    max: T,
) -> Result<(), ValidationError>
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    if value < min || value > max {
        return Err(ValidationError::new(
            field,
            format!("{value} is outside [{min}, {max}]"),
        ));
    }
    Ok(())
}
