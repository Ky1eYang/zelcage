use serde::{Deserialize, Serialize};

use crate::{PaneId, TabId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Geometry {
    pub x: u32,
    pub y: u32,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PaneInfo {
    pub pane_id: PaneId,
    pub title: String,
    pub geometry: Geometry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub is_focused: bool,
    pub is_floating: bool,
    pub exited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TabInfo {
    pub tab_id: TabId,
    pub position: u32,
    pub name: String,
    pub active: bool,
    pub panes: Vec<PaneInfo>,
}

/// Full session topology. Only terminal panes are listed (plugin panes are internal).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Topology {
    /// Monotonic counter bumped by the plugin on each applied update; lets the
    /// gateway detect staleness in O(1) without diffing.
    pub generation: u64,
    pub tabs: Vec<TabInfo>,
}
