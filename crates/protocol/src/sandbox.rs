use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::{SessionId, ValidationError, check_range};

/// Maximum number of host loopback ports allowlisted per session.
pub const MAX_LOOPBACK_PORTS: usize = 64;
/// Maximum number of deny CIDR entries allowed per session.
pub const MAX_DENY_CIDRS: usize = 64;

/// Built-in non-public IPv4 and IPv6 ranges denied by default in `restricted_egress` mode.
pub const DEFAULT_DENY_CIDRS: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "::/96",
    "64:ff9b::/96",
    "64:ff9b:1::/48",
    "100::/64",
    "2001::/32",
    "2002::/16",
    "fc00::/7",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

/// Normalizes IPv4-mapped IPv6 addresses (e.g. `::ffff:192.168.1.1`) into `IpAddr::V4`.
pub const fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// Pure, allocation-free parsed IPv4 or IPv6 CIDR prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpCidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl IpCidr {
    /// Parses a strict `ip/prefix` CIDR string (e.g. `"192.168.0.0/16"` or `"fc00::/7"`).
    pub fn parse(raw: &str) -> Result<Self, ValidationError> {
        let trimmed = raw.trim();
        let (addr_str, prefix_str) = trimmed.split_once('/').ok_or_else(|| {
            ValidationError::new("deny_cidrs", format!("invalid CIDR `{raw}` (missing `/`)"))
        })?;
        let ip: IpAddr = addr_str.parse().map_err(|_| {
            ValidationError::new("deny_cidrs", format!("invalid IP in CIDR `{raw}`"))
        })?;
        let prefix: u32 = prefix_str.parse().map_err(|_| {
            ValidationError::new("deny_cidrs", format!("invalid prefix length in `{raw}`"))
        })?;
        match ip {
            IpAddr::V4(v4) => {
                if prefix > 32 {
                    return Err(ValidationError::new(
                        "deny_cidrs",
                        format!("IPv4 prefix `{prefix}` exceeds 32 in `{raw}`"),
                    ));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - prefix)
                };
                Ok(Self::V4 {
                    network: u32::from(v4) & mask,
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                if prefix > 128 {
                    return Err(ValidationError::new(
                        "deny_cidrs",
                        format!("IPv6 prefix `{prefix}` exceeds 128 in `{raw}`"),
                    ));
                }
                if let Some(v4) = v6.to_ipv4_mapped() {
                    if prefix < 96 {
                        return Err(ValidationError::new(
                            "deny_cidrs",
                            format!("IPv4-mapped IPv6 CIDR prefix must be >= 96 in `{raw}`"),
                        ));
                    }
                    let v4_prefix = prefix - 96;
                    let mask = if v4_prefix == 0 {
                        0
                    } else {
                        u32::MAX << (32 - v4_prefix)
                    };
                    return Ok(Self::V4 {
                        network: u32::from(v4) & mask,
                        mask,
                    });
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - prefix)
                };
                Ok(Self::V6 {
                    network: u128::from(v6) & mask,
                    mask,
                })
            }
        }
    }

    /// Returns `true` when `ip` (after normalizing IPv4-mapped IPv6) falls within this CIDR.
    pub const fn contains(&self, ip: IpAddr) -> bool {
        match (*self, normalize_ip(ip)) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (v4.to_bits() & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (v6.to_bits() & mask) == network,
            _ => false,
        }
    }
}

/// Network isolation level applied to a sandboxed Zellij session:
/// - `disabled`: Complete offline isolation (`bwrap --unshare-net`, loopback-only, sanitized `/etc/hosts` & empty `/etc/resolv.conf`, no internet/LAN/host access).
/// - `restricted_egress`: Network namespace isolation (`bwrap --unshare-net`, sanitized `/etc/hosts` & empty `/etc/resolv.conf`, host NICs/ARP/routes hidden); outbound traffic goes through preconfigured proxy env vars (`HTTP_PROXY`/`HTTPS_PROXY` for HTTP CONNECT and `ALL_PROXY=socks5h://...` for SOCKS5 remote DNS), blocking RFC 1918 LAN, host interface IPs, cloud IMDS, and DNS rebinding while permitting public internet and allowlisted host loopback ports (`host.zelcage.internal`). Apps that ignore proxy env vars (e.g. `telnet`, `ssh`, `ping`, raw TCP clients) cannot connect directly and must tunnel through `$HTTP_PROXY` or `$ALL_PROXY` (e.g. `socat TCP-LISTEN:2323,bind=127.0.0.1,reuseaddr PROXY:127.0.0.1:<host>:<port>,proxyport=${HTTP_PROXY##*:}` then connect to `127.0.0.1 2323`, or `ssh -o ProxyCommand=...`).
/// - `host`: Directly shares the host network namespace (full internet, LAN, DNS, and raw TCP/UDP/ICMP; disallowed for MCP callers when gateway runtime policy is `restricted_egress` or `disabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum NetworkMode {
    /// Complete offline isolation (`bwrap --unshare-net`, no outbound egress).
    Disabled,
    /// Namespace isolation (`bwrap --unshare-net`) with a Gateway-managed HTTP CONNECT / SOCKS5 egress proxy over Unix socket blocking LAN/host/IMDS CIDRs and DNS rebinding while allowing public internet and allowlisted loopback ports.
    RestrictedEgress,
    /// Direct host network namespace sharing.
    Host,
}

/// Fine-grained egress allow/deny policy enforced in `restricted_egress` mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EgressPolicy {
    /// Allow outbound connections to non-denied public internet hosts (default `true`).
    #[serde(default = "d_allow_public")]
    pub allow_public_internet: bool,
    /// Host loopback ports (`1..=65535`, max 64) reachable inside the sandbox via proxy to `127.0.0.1` / `localhost` / `host.zelcage.internal` (default empty).
    #[serde(default)]
    pub allow_loopback_ports: Vec<u16>,
    /// Blocked IPv4/IPv6 CIDR ranges (max 64 valid CIDRs). Built-in private, LAN, loopback, CGNAT, and cloud metadata CIDRs are always enforced in `restricted_egress` mode in addition to any custom entries here.
    #[serde(default = "default_deny_cidrs")]
    pub deny_cidrs: Vec<String>,
}

const fn d_allow_public() -> bool {
    true
}

fn default_deny_cidrs() -> Vec<String> {
    DEFAULT_DENY_CIDRS.iter().map(|s| (*s).to_owned()).collect()
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            allow_public_internet: d_allow_public(),
            allow_loopback_ports: Vec::new(),
            deny_cidrs: default_deny_cidrs(),
        }
    }
}

impl EgressPolicy {
    /// Validates loopback port bounds and CIDR syntax at API boundaries.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.allow_loopback_ports.len() > MAX_LOOPBACK_PORTS {
            return Err(ValidationError::new(
                "allow_loopback_ports",
                format!("at most {MAX_LOOPBACK_PORTS} loopback ports allowed"),
            ));
        }
        if self.allow_loopback_ports.contains(&0) {
            return Err(ValidationError::new(
                "allow_loopback_ports",
                "port 0 is not allowed",
            ));
        }
        if self.deny_cidrs.len() > MAX_DENY_CIDRS {
            return Err(ValidationError::new(
                "deny_cidrs",
                format!("at most {MAX_DENY_CIDRS} CIDR entries allowed"),
            ));
        }
        for cidr in &self.deny_cidrs {
            IpCidr::parse(cidr)?;
        }
        Ok(())
    }
}

/// Per-session Linux cgroup v2 and namespace isolation limits applied to the sandboxed Zellij server and all child processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SandboxPolicy {
    /// Hard cgroup v2 `MemoryMax` limit in MiB (128..=1048576, default 2048). Processes exceeding this ceiling may be OOM-killed by the Linux kernel.
    #[serde(default = "d_memory")]
    #[cfg_attr(feature = "schema", schemars(range(min = 128, max = 1_048_576)))]
    pub memory_max_mb: u32,
    /// cgroup v2 `CPUQuota` in percent of one CPU core (10..=102400, default 200 = two cores).
    #[serde(default = "d_cpu")]
    #[cfg_attr(feature = "schema", schemars(range(min = 10, max = 102_400)))]
    pub cpu_quota_percent: u32,
    /// cgroup v2 `TasksMax` cap on concurrent processes and threads inside the sandbox (16..=65536, default 256).
    #[serde(default = "d_tasks")]
    #[cfg_attr(feature = "schema", schemars(range(min = 16, max = 65_536)))]
    pub tasks_max: u32,
    /// Legacy network isolation toggle (default `true`). Ignored when `network_mode` is explicitly set; when `network_mode` is omitted, `false` selects `disabled` and `true` inherits the gateway default network mode (`host` unless overridden by gateway CLI).
    #[serde(default = "d_network")]
    pub network_enabled: bool,
    /// Explicit network isolation mode (`disabled`, `restricted_egress`, or `host`). When omitted, inherits the active gateway runtime network policy (or `disabled` if `network_enabled: false`). MCP callers cannot select a mode looser than the gateway's active runtime policy; see `NetworkMode` for each mode's constraints and `restricted_egress` proxy-bridging guidance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<NetworkMode>,
    /// Egress allow/deny rules applied when `network_mode` resolves to `restricted_egress`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_policy: Option<EgressPolicy>,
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
            network_mode: None,
            egress_policy: None,
        }
    }
}

impl SandboxPolicy {
    /// Resolves the effective [`NetworkMode`], honoring `network_mode` before legacy `network_enabled`.
    pub fn effective_network_mode(&self) -> NetworkMode {
        self.network_mode.unwrap_or(if self.network_enabled {
            NetworkMode::Host
        } else {
            NetworkMode::Disabled
        })
    }

    /// Returns the effective [`EgressPolicy`], falling back to strict defaults.
    pub fn effective_egress_policy(&self) -> EgressPolicy {
        self.egress_policy.clone().unwrap_or_default()
    }

    /// Validates numeric cgroup limits and optional [`EgressPolicy`].
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_range("memory_max_mb", self.memory_max_mb, 128, 1 << 20)?;
        check_range("cpu_quota_percent", self.cpu_quota_percent, 10, 100 * 1024)?;
        check_range("tasks_max", self.tasks_max, 16, 1 << 16)?;
        if let Some(egress) = &self.egress_policy {
            egress.validate()?;
        }
        Ok(())
    }
}

/// Runtime (in-memory) gateway default network policy returned by `GET/PUT /api/settings/network`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkDefaultsView {
    /// Active runtime default [`NetworkMode`] applied when creating new sessions without an explicit override.
    pub default_network_mode: NetworkMode,
    /// Editable default `restricted_egress` settings (`allow_public_internet`, `allow_loopback_ports`, custom extra `deny_cidrs`).
    pub egress_policy: EgressPolicy,
    /// Immutable built-in private/LAN/loopback/metadata CIDR guardrails always blocked in `restricted_egress` mode.
    pub builtin_deny_cidrs: Vec<String>,
    /// Auto-discovered non-loopback host interface IPs (`/32` and `/128`) always blocked in `restricted_egress` mode.
    pub host_protected_ips: Vec<String>,
    /// Gateway HTTP listen port protected against sandbox loopback access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_gateway_port: Option<u16>,
}

/// Request payload for `PUT /api/settings/network` (in-memory runtime update; resets on restart).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateNetworkDefaultsInput {
    pub default_network_mode: NetworkMode,
    #[serde(default)]
    pub egress_policy: EgressPolicy,
}

impl UpdateNetworkDefaultsInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.egress_policy.validate()
    }
}

/// Per-session effective network configuration returned by `GET/PATCH /api/sessions/{id}/network`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionNetworkView {
    pub session_id: SessionId,
    pub network_mode: NetworkMode,
    /// `true` only when the session runs in `restricted_egress` mode and is not closing.
    pub mutable: bool,
    /// Current editable `egress_policy` for `restricted_egress` sessions (`None` for `host`/`disabled`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_policy: Option<EgressPolicy>,
    /// Immutable built-in CIDR guardrails always enforced in `restricted_egress` mode.
    pub builtin_deny_cidrs: Vec<String>,
    /// Auto-discovered non-loopback host interface IPs always blocked in `restricted_egress` mode.
    pub host_protected_ips: Vec<String>,
    /// Gateway HTTP listen port protected against sandbox loopback access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_gateway_port: Option<u16>,
}

/// Request payload for `PATCH /api/sessions/{id}/network` (applies to subsequent new proxy connections).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateSessionNetworkInput {
    pub egress_policy: EgressPolicy,
}

impl UpdateSessionNetworkInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.egress_policy.validate()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    #[test]
    fn ip_cidr_parse_and_contains() {
        let lan = IpCidr::parse("192.168.0.0/16").unwrap();
        assert!(lan.contains(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))));
        assert!(!lan.contains(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
        // IPv4-mapped IPv6 must normalize to IPv4 before checking.
        assert!(lan.contains(IpAddr::V6(
            "::ffff:192.168.1.99".parse::<Ipv6Addr>().unwrap()
        )));

        let all_v4 = IpCidr::parse("0.0.0.0/0").unwrap();
        assert!(all_v4.contains(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!all_v4.contains(IpAddr::V6(Ipv6Addr::LOCALHOST)));

        let host_v4 = IpCidr::parse("169.254.169.254/32").unwrap();
        assert!(host_v4.contains(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))));
        assert!(!host_v4.contains(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 253))));

        let loopback_v6 = IpCidr::parse("::1/128").unwrap();
        assert!(loopback_v6.contains(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!loopback_v6.contains(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));

        let nat64 = IpCidr::parse("64:ff9b::/96").unwrap();
        assert!(nat64.contains(IpAddr::V6("64:ff9b::192.168.1.1".parse().unwrap())));

        // IPv4-mapped IPv6 CIDR parses to IPv4 so custom deny rules match normalized V4/V6 IPs.
        let mapped_cidr = IpCidr::parse("::ffff:203.0.113.0/120").unwrap();
        assert!(mapped_cidr.contains("203.0.113.42".parse().unwrap()));
        assert!(mapped_cidr.contains("::ffff:203.0.113.42".parse().unwrap()));
        assert!(IpCidr::parse("::ffff:10.0.0.0/64").is_err());

        // IPv6 transition & special-purpose defaults cover compatible/6to4/Teredo/local NAT64.
        for blocked_ip in [
            "::169.254.169.254",
            "::127.0.0.1",
            "64:ff9b:1::10.0.0.1",
            "2002:a9fe:a9fe::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "fec0::1",
            "192.88.99.1",
            "198.18.0.1",
        ] {
            let parsed: IpAddr = blocked_ip.parse().unwrap();
            assert!(
                DEFAULT_DENY_CIDRS
                    .iter()
                    .any(|c| IpCidr::parse(c).unwrap().contains(parsed)),
                "expected {blocked_ip} to match DEFAULT_DENY_CIDRS"
            );
        }

        assert!(IpCidr::parse("10.0.0.0/33").is_err());
        assert!(IpCidr::parse("fc00::/129").is_err());
        assert!(IpCidr::parse("10.0.0.1").is_err());
    }

    #[test]
    fn sandbox_policy_backward_compat_and_egress_validation() {
        let def = SandboxPolicy::default();
        assert_eq!(def.effective_network_mode(), NetworkMode::Host);
        assert!(def.validate().is_ok());

        let legacy_off = SandboxPolicy {
            network_enabled: false,
            ..SandboxPolicy::default()
        };
        assert_eq!(legacy_off.effective_network_mode(), NetworkMode::Disabled);

        let override_mode = SandboxPolicy {
            network_enabled: false,
            network_mode: Some(NetworkMode::RestrictedEgress),
            ..SandboxPolicy::default()
        };
        assert_eq!(
            override_mode.effective_network_mode(),
            NetworkMode::RestrictedEgress
        );

        let bad_port = EgressPolicy {
            allow_loopback_ports: vec![0],
            ..EgressPolicy::default()
        };
        assert!(bad_port.validate().is_err());

        let bad_cidr = EgressPolicy {
            deny_cidrs: vec!["not-a-cidr".into()],
            ..EgressPolicy::default()
        };
        assert!(bad_cidr.validate().is_err());
    }

    #[test]
    fn network_settings_dtos_validate_and_roundtrip() {
        let upd = UpdateNetworkDefaultsInput {
            default_network_mode: NetworkMode::RestrictedEgress,
            egress_policy: EgressPolicy {
                allow_public_internet: true,
                allow_loopback_ports: vec![3000],
                deny_cidrs: vec!["203.0.113.0/24".into()],
            },
        };
        assert!(upd.validate().is_ok());
        let json = serde_json::to_string(&upd).unwrap();
        let back: UpdateNetworkDefaultsInput = serde_json::from_str(&json).unwrap();
        assert_eq!(back, upd);

        let bad = UpdateSessionNetworkInput {
            egress_policy: EgressPolicy {
                allow_loopback_ports: vec![0],
                ..EgressPolicy::default()
            },
        };
        assert!(bad.validate().is_err());
    }
}
