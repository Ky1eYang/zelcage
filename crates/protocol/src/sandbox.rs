use serde::{Deserialize, Serialize};

use crate::{ValidationError, check_range};

/// Per-session Linux cgroup v2 and namespace isolation limits applied to the sandboxed Zellij server and all child processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SandboxPolicy {
    /// Hard cgroup v2 `MemoryMax` limit in MiB (128..=1048576, default 2048). Processes exceeding this ceiling may be OOM-killed by the Linux kernel.
    #[serde(default = "d_memory")]
    #[cfg_attr(feature = "schema", schemars(range(min = 128)))]
    pub memory_max_mb: u32,
    /// cgroup v2 `CPUQuota` in percent of one CPU core (10..=102400, default 200 = two cores).
    #[serde(default = "d_cpu")]
    #[cfg_attr(feature = "schema", schemars(range(min = 10)))]
    pub cpu_quota_percent: u32,
    /// cgroup v2 `TasksMax` cap on concurrent processes and threads inside the sandbox (16..=65536, default 256).
    #[serde(default = "d_tasks")]
    #[cfg_attr(feature = "schema", schemars(range(min = 16)))]
    pub tasks_max: u32,
    /// Network isolation toggle (default `true`). When `false`, the sandbox runs in an isolated empty network namespace (`--unshare-net`) with no outbound connectivity; keep `true` (default) for network access or set `false` manually for offline isolation.
    #[serde(default = "d_network")]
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
const fn d_network() -> bool {
    true
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            memory_max_mb: d_memory(),
            cpu_quota_percent: d_cpu(),
            tasks_max: d_tasks(),
            network_enabled: d_network(),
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
