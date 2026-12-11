//! Host and in-sandbox path layout.

use std::path::{Path, PathBuf};

use protocol::SessionId;

/// Internal per-session metadata directory inside the sandbox (Zellij config,
/// permissions, and shell hooks) so `$HOME` stays bound cleanly to `spec.workspace`.
pub const SANDBOX_META: &str = "/run/zelcage-meta";
/// Shared read-write output directory mount point inside the sandbox (`$ZELCAGE_SHARED`).
pub const SANDBOX_SHARED: &str = "/shared";
/// Read-only tool mount point inside the sandbox.
pub const SANDBOX_OPT: &str = "/opt/zelcage";
pub const SANDBOX_ZELLIJ: &str = "/opt/zelcage/bin/zellij";
pub const SANDBOX_INIT: &str = "/opt/zelcage/bin/zelcage-sandbox-init";
pub const SANDBOX_ZC_ENC: &str = "/opt/zelcage/bin/zc-enc";
pub const SANDBOX_ZC_SHELL: &str = "/opt/zelcage/bin/zc-shell";
pub const SANDBOX_PLUGIN: &str = "/opt/zelcage/plugins/zellij-bridge-plugin.wasm";
/// Plugin URL as seen by the in-sandbox zellij server.
pub const SANDBOX_PLUGIN_URL: &str = "file:/opt/zelcage/plugins/zellij-bridge-plugin.wasm";
/// Alias declared in the generated `config.kdl`.
pub const PLUGIN_ALIAS: &str = "zelcage-bridge";

const CONFIG_REL: &str = ".config/zellij/config.kdl";
const LAYOUT_REL: &str = ".config/zellij/layouts/zelcage.kdl";
const PERMISSIONS_REL: &str = ".cache/zellij/permissions.kdl";

/// Per-session host directories. All lookups are O(1) path joins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPaths {
    /// `ZELLIJ_SOCKET_DIR`; bind-mounted at the *same* path inside the sandbox so
    /// the gateway's zellij CLI and the sandboxed server agree on socket paths.
    pub socket_dir: PathBuf,
    /// Host directory bind-mounted as [`SANDBOX_META`].
    pub home_dir: PathBuf,
    /// Host directory holding sanitized `/etc` files (not directly exposed as a writable dir).
    pub net_dir: PathBuf,
}

impl SessionPaths {
    /// `<state_root>/sockets/<id>`, `<state_root>/homes/<id>`, and `<state_root>/net/<id>`.
    pub fn new(state_root: &Path, id: &SessionId) -> Self {
        Self {
            socket_dir: state_root.join("sockets").join(id.as_str()),
            home_dir: state_root.join("homes").join(id.as_str()),
            net_dir: state_root.join("net").join(id.as_str()),
        }
    }

    pub fn host_config_file(&self) -> PathBuf {
        self.home_dir.join(CONFIG_REL)
    }
    pub fn host_layout_file(&self) -> PathBuf {
        self.home_dir.join(LAYOUT_REL)
    }
    pub fn host_permissions_file(&self) -> PathBuf {
        self.home_dir.join(PERMISSIONS_REL)
    }
    pub fn host_bashrc(&self) -> PathBuf {
        self.home_dir.join(".bashrc")
    }
    pub fn host_bash_profile(&self) -> PathBuf {
        self.home_dir.join(".bash_profile")
    }
    pub fn host_zshrc(&self) -> PathBuf {
        self.home_dir.join(".zshrc")
    }
    pub fn cmd_socket(&self) -> PathBuf {
        self.socket_dir.join("cmd.sock")
    }
    pub fn egress_socket(&self) -> PathBuf {
        self.socket_dir.join("egress.sock")
    }
    pub fn host_etc_hosts(&self) -> PathBuf {
        self.net_dir.join("hosts")
    }
    pub fn host_etc_resolv_conf(&self) -> PathBuf {
        self.net_dir.join("resolv.conf")
    }

    pub fn sandbox_config_file() -> PathBuf {
        Path::new(SANDBOX_META).join(CONFIG_REL)
    }
    pub fn sandbox_layout_file() -> PathBuf {
        Path::new(SANDBOX_META).join(LAYOUT_REL)
    }
    pub fn sandbox_xdg_config() -> PathBuf {
        Path::new(SANDBOX_META).join(".config")
    }
    pub fn sandbox_xdg_cache() -> PathBuf {
        Path::new(SANDBOX_META).join(".cache")
    }
    pub fn sandbox_bashrc() -> PathBuf {
        Path::new(SANDBOX_META).join(".bashrc")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let id = SessionId::parse("0193a1b2c3d47e8f9a0b1c2d3e4f5a6b").unwrap();
        let p = SessionPaths::new(Path::new("/run/user/1000/zellij-gw"), &id);
        assert_eq!(
            p.socket_dir,
            Path::new("/run/user/1000/zellij-gw/sockets/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b")
        );
        assert_eq!(
            p.host_etc_hosts(),
            Path::new("/run/user/1000/zellij-gw/net/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b/hosts")
        );
        assert_eq!(
            p.host_etc_resolv_conf(),
            Path::new("/run/user/1000/zellij-gw/net/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b/resolv.conf")
        );
        assert!(
            p.host_permissions_file()
                .ends_with(".cache/zellij/permissions.kdl")
        );
    }
}
