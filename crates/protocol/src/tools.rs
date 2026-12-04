//! MCP tool input types (v0.1.0). Field names and bounds mirror the plan's JSON Schema.

use serde::{Deserialize, Serialize};

use crate::{PaneId, SandboxPolicy, SessionId, TabId, ValidationError, WaitConfig, check_range};

pub const MAX_SNAPSHOT_LINES: u32 = 2000;
pub const MAX_COMMAND_LEN: usize = 16 * 1024;
pub const MAX_KEYS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CreateSessionInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Host directory mounted read-write into the sandbox.
    pub workspace: String,
    #[serde(default = "d_cols")]
    #[cfg_attr(feature = "schema", schemars(range(min = 40, max = 300)))]
    pub initial_cols: u16,
    #[serde(default = "d_rows")]
    #[cfg_attr(feature = "schema", schemars(range(min = 12, max = 120)))]
    pub initial_rows: u16,
    #[serde(default)]
    pub sandbox_policy: SandboxPolicy,
}

const fn d_cols() -> u16 {
    120
}
const fn d_rows() -> u16 {
    40
}

impl CreateSessionInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.workspace.is_empty() {
            return Err(ValidationError::new("workspace", "must not be empty"));
        }
        if self.name.as_ref().is_some_and(|n| n.len() > 128) {
            return Err(ValidationError::new("name", "at most 128 bytes"));
        }
        check_range("initial_cols", self.initial_cols, 40, 300)?;
        check_range("initial_rows", self.initial_rows, 12, 120)?;
        self.sandbox_policy.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionRef {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PaneRef {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<TabId>,
    pub pane_id: PaneId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SnapshotInput {
    #[serde(flatten)]
    pub target: PaneRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 2000)))]
    pub lines: Option<u32>,
    #[serde(default)]
    pub include_ansi: bool,
}

impl SnapshotInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(l) = self.lines {
            check_range("lines", l, 1, MAX_SNAPSHOT_LINES)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Webp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ScreenshotInput {
    #[serde(flatten)]
    pub target: PaneRef,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub format: ImageFormat,
    #[serde(default = "d_true")]
    pub include_text_preview: bool,
}

const fn d_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SendInputInput {
    #[serde(flatten)]
    pub target: PaneRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitConfig>,
}

impl SendInputInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.text.is_none() && self.keys.is_empty() {
            return Err(ValidationError::new(
                "text",
                "either text or keys is required",
            ));
        }
        if self
            .text
            .as_ref()
            .is_some_and(|t| t.len() > crate::bridge::MAX_WRITE_BYTES)
        {
            return Err(ValidationError::new("text", "too long"));
        }
        if self.keys.len() > MAX_KEYS {
            return Err(ValidationError::new(
                "keys",
                format!("at most {MAX_KEYS} keys"),
            ));
        }
        self.wait.as_ref().map_or(Ok(()), WaitConfig::validate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunCommandInput {
    #[serde(flatten)]
    pub target: PaneRef,
    pub command: String,
    #[serde(default)]
    pub capture_exit_code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitConfig>,
}

impl RunCommandInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.command.is_empty() || self.command.len() > MAX_COMMAND_LEN {
            return Err(ValidationError::new(
                "command",
                format!("length must be in [1, {MAX_COMMAND_LEN}]"),
            ));
        }
        self.wait.as_ref().map_or(Ok(()), WaitConfig::validate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ActionOp {
    NewPane,
    ClosePane,
    NewTab,
    CloseTab,
    RenamePane,
    RenameTab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Right,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActionInput {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<TabId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    pub op: ActionOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ActionInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self.op {
            ActionOp::ClosePane | ActionOp::RenamePane if self.pane_id.is_none() => {
                Err(ValidationError::new("pane_id", "required for this op"))
            }
            ActionOp::CloseTab | ActionOp::RenameTab if self.tab_id.is_none() => {
                Err(ValidationError::new("tab_id", "required for this op"))
            }
            ActionOp::RenamePane | ActionOp::RenameTab if self.name.is_none() => {
                Err(ValidationError::new("name", "required for rename ops"))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WaitForInput {
    #[serde(flatten)]
    pub target: PaneRef,
    pub wait: WaitConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_session_defaults() {
        let i: CreateSessionInput = serde_json::from_str(r#"{"workspace":"/tmp/w"}"#).unwrap();
        assert_eq!((i.initial_cols, i.initial_rows), (120, 40));
        assert!(!i.sandbox_policy.network_enabled);
        i.validate().unwrap();
    }

    #[test]
    fn pane_ref_flattened() {
        let i: SnapshotInput = serde_json::from_str(
            r#"{"session_id":"0193a1b2c3d47e8f9a0b1c2d3e4f5a6b","pane_id":1,"lines":10}"#,
        )
        .unwrap();
        assert_eq!(i.target.pane_id, PaneId(1));
        i.validate().unwrap();
    }
}
