use serde::{Deserialize, Serialize};

use crate::{ValidationError, check_range};

/// Resource and isolation policy of a single session sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SandboxPolicy {
    /// cgroup `MemoryMax` in MiB.
    #[serde(default = "d_memory")]
    #[cfg_attr(feature = "schema", schemars(range(min = 128)))]
    pub memory_max_mb: u32,
    /// cgroup `CPUQuota` in percent of one CPU (200 = two cores).
    #[serde(default = "d_cpu")]
    #[cfg_attr(feature = "schema", schemars(range(min = 10)))]
    pub cpu_quota_percent: u32,
    /// cgroup `TasksMax`.
    #[serde(default = "d_tasks")]
    #[cfg_attr(feature = "schema", schemars(range(min = 16)))]
    pub tasks_max: u32,
    /// When `false` (default) the sandbox gets its own empty network namespace.
    #[serde(default)]
    pub network_enabled: bool,
}

const fn d_memory() -> u32 {
    2048
}
const fn d_cpu() -> u32 {
    200
}
const fn d_tasks() -> u32 {
    256
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            memory_max_mb: d_memory(),
            cpu_quota_percent: d_cpu(),
            tasks_max: d_tasks(),
            network_enabled: false,
        }
    }
}

impl SandboxPolicy {
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_range("memory_max_mb", self.memory_max_mb, 128, 1 << 20)?;
        check_range("cpu_quota_percent", self.cpu_quota_percent, 10, 100 * 1024)?;
        check_range("tasks_max", self.tasks_max, 16, 1 << 16)?;
        Ok(())
    }
}
