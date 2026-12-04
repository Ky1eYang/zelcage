//! cgroup v2 statistics and teardown. Every operation reads/writes a constant
//! number of small files: O(1).

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::Result;

pub const CGROUP_FS_ROOT: &str = "/sys/fs/cgroup";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CgroupStats {
    pub memory_current: u64,
    /// `None` when unlimited (`max`).
    pub memory_max: Option<u64>,
    /// Cumulative CPU time in microseconds (`cpu.stat` `usage_usec`).
    pub cpu_usage_usec: u64,
    pub pids_current: u64,
}

/// Maps systemd's `ControlGroup` property (e.g. `/user.slice/.../x.scope`) to a
/// filesystem path, rejecting anything that could escape the cgroup root.
pub fn fs_path(control_group: &str) -> Option<PathBuf> {
    let cg = control_group.trim();
    if !cg.starts_with('/') || cg.split('/').any(|c| c == "..") {
        return None;
    }
    Some(Path::new(CGROUP_FS_ROOT).join(cg.trim_start_matches('/')))
}

async fn read_u64(path: PathBuf) -> Result<Option<u64>> {
    let s = tokio::fs::read_to_string(path).await?;
    let s = s.trim();
    Ok(if s == "max" { None } else { s.parse().ok() })
}

pub fn parse_cpu_usage(cpu_stat: &str) -> u64 {
    cpu_stat
        .lines()
        .find_map(|l| l.strip_prefix("usage_usec "))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

pub async fn read_stats(cg: &Path) -> Result<CgroupStats> {
    let (mem, max, cpu, pids) = tokio::join!(
        read_u64(cg.join("memory.current")),
        read_u64(cg.join("memory.max")),
        tokio::fs::read_to_string(cg.join("cpu.stat")),
        read_u64(cg.join("pids.current")),
    );
    Ok(CgroupStats {
        memory_current: mem?.unwrap_or(0),
        memory_max: max.unwrap_or(None),
        cpu_usage_usec: cpu.map_or(0, |s| parse_cpu_usage(&s)),
        pids_current: pids.unwrap_or(None).unwrap_or(0),
    })
}

/// SIGKILLs every process in the cgroup atomically (kernel ≥ 5.14).
pub async fn kill(cg: &Path) -> Result<()> {
    tokio::fs::write(cg.join("cgroup.kill"), b"1").await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_escape() {
        assert!(fs_path("/../etc").is_none());
        assert!(fs_path("relative").is_none());
        assert_eq!(
            fs_path("/user.slice/a.scope\n").unwrap(),
            Path::new("/sys/fs/cgroup/user.slice/a.scope")
        );
    }

    #[test]
    fn cpu_stat() {
        assert_eq!(parse_cpu_usage("usage_usec 1234\nuser_usec 1\n"), 1234);
        assert_eq!(parse_cpu_usage(""), 0);
    }
}
