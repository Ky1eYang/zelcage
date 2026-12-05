//! Strongly typed identifiers. Never pass raw `String` / `u32` ids between modules.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Length of a session id: a UUID (v7 recommended) in "simple" lowercase hex form.
pub const SESSION_ID_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("session id must be {SESSION_ID_LEN} lowercase hex chars")]
    InvalidSessionId,
}

/// Target session ID (32-char lowercase hex). See the `zelcage-guide` prompt for full details.
// The restricted alphabet guarantees it is safe to use as a path component,
// a systemd unit name fragment and a Zellij session name without escaping.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    /// Validates and wraps a session id. O(1) (fixed length).
    pub fn parse(s: &str) -> Result<Self, IdError> {
        let ok = s.len() == SESSION_ID_LEN
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError::InvalidSessionId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SessionId {
    type Err = IdError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for SessionId {
    type Error = IdError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s)
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

macro_rules! numeric_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(pub u32);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl From<u32> for $name {
            fn from(v: u32) -> Self {
                Self(v)
            }
        }
    };
}

numeric_id!(
    /// Stable numeric Zellij tab ID (see `zelcage-guide` prompt).
    TabId
);
numeric_id!(
    /// Numeric Zellij terminal pane ID (see `zelcage-guide` prompt).
    PaneId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_validation() {
        assert!(SessionId::parse("0193a1b2c3d47e8f9a0b1c2d3e4f5a6b").is_ok());
        assert!(SessionId::parse("0193A1B2C3D47E8F9A0B1C2D3E4F5A6B").is_err());
        assert!(SessionId::parse("../etc").is_err());
        assert!(SessionId::parse("").is_err());
    }

    #[test]
    fn session_id_serde_roundtrip() {
        let id = SessionId::parse("0193a1b2c3d47e8f9a0b1c2d3e4f5a6b").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"0193a1b2c3d47e8f9a0b1c2d3e4f5a6b\"");
        let back: SessionId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<SessionId>("\"bad\"").is_err());
    }
}
