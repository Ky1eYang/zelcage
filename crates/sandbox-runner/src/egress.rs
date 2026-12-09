//! Host-side restricted egress proxy over Unix domain socket.
//!
//! Used when a session runs under `bwrap --unshare-net` with
//! [`protocol::NetworkMode::RestrictedEgress`]. Speaks both HTTP proxy
//! (`CONNECT` + absolute-form HTTP/1.x) and SOCKS5 (`RFC 1928`) on a single
//! per-session socket, enforcing CIDR blocks, loopback port allowlists, and
//! atomic DNS resolution pinning (anti-DNS-rebinding).

use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use protocol::{DEFAULT_DENY_CIDRS, EgressPolicy, IpCidr, normalize_ip};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, warn};

use crate::Result;

const MAX_CONCURRENT_CONNS: usize = 64;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_DNS_ADDRS: usize = 16;
const MAX_CONNECT_ADDRS: usize = 4;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const RELAY_BUF_SIZE: usize = 8192;

/// Alias hostname mapped explicitly to the host's loopback address (`127.0.0.1` / `::1`).
pub const HOST_LOOPBACK_ALIAS: &str = "host.zelcage.internal";

/// Compiled, immutable egress policy checked on every proxy connection.
#[derive(Debug, Clone)]
pub struct CompiledEgressPolicy {
    allow_public_internet: bool,
    allow_loopback_ports: HashSet<u16>,
    deny_cidrs: Vec<IpCidr>,
}

/// Reason an outbound target was rejected by policy or malformed input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EgressConnectError {
    #[error("invalid target: {0}")]
    BadTarget(String),
    #[error("denied by policy: {0}")]
    Denied(EgressDenyReason),
    #[error("DNS resolution failed: {0}")]
    DnsFailed(String),
    #[error("upstream connect failed: {0}")]
    ConnectFailed(String),
}

/// Specific security policy rule that blocked the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EgressDenyReason {
    #[error("loopback port is not allowlisted")]
    LoopbackPortDenied,
    #[error("IP falls within denied CIDR range")]
    CidrDenied,
    #[error("public internet egress is disabled")]
    PublicInternetDisabled,
}

/// Parses Linux `/proc/net/fib_trie` for non-loopback, non-unspecified host local IPv4 addresses.
#[must_use]
pub fn parse_proc_net_fib_trie(content: &str) -> Vec<Ipv4Addr> {
    let mut addrs = BTreeSet::new();
    let mut last_leaf: Option<Ipv4Addr> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("|-- ") {
            last_leaf = rest.trim().parse::<Ipv4Addr>().ok();
        } else if trimmed.starts_with("+-- ") || trimmed == "Main:" || trimmed == "Local:" {
            last_leaf = None;
        } else if trimmed == "/32 host LOCAL"
            && let Some(ip) = last_leaf.take()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            addrs.insert(ip);
        }
    }
    addrs.into_iter().collect()
}

/// Parses Linux `/proc/net/if_inet6` for non-loopback, non-unspecified host interface IPv6 addresses.
#[must_use]
pub fn parse_proc_net_if_inet6(content: &str) -> Vec<Ipv6Addr> {
    let mut addrs = BTreeSet::new();
    for line in content.lines() {
        let Some(hex) = line.split_whitespace().next() else {
            continue;
        };
        if hex.len() != 32 {
            continue;
        }
        let Ok(raw) = u128::from_str_radix(hex, 16) else {
            continue;
        };
        let ip = Ipv6Addr::from(raw);
        if !ip.is_loopback() && !ip.is_unspecified() {
            addrs.insert(ip);
        }
    }
    addrs.into_iter().collect()
}

/// Discovers host non-loopback interface IPs from `/proc` without spawning subprocesses.
#[must_use]
pub fn discover_host_non_loopback_ips() -> Vec<IpAddr> {
    let mut out = BTreeSet::new();
    match std::fs::read_to_string("/proc/net/fib_trie") {
        Ok(content) => {
            for v4 in parse_proc_net_fib_trie(&content) {
                out.insert(IpAddr::V4(v4));
            }
        }
        Err(e) => debug!("failed to read /proc/net/fib_trie: {e}"),
    }
    match std::fs::read_to_string("/proc/net/if_inet6") {
        Ok(content) => {
            for v6 in parse_proc_net_if_inet6(&content) {
                out.insert(IpAddr::V6(v6));
            }
        }
        Err(e) => debug!("failed to read /proc/net/if_inet6: {e}"),
    }
    out.into_iter().collect()
}

/// Formats discovered host non-loopback IPs as host `/32` and `/128` CIDRs.
#[must_use]
pub fn discover_host_protected_cidrs() -> Vec<String> {
    discover_host_non_loopback_ips()
        .into_iter()
        .map(host_ip_to_cidr)
        .collect()
}

fn host_ip_to_cidr(ip: IpAddr) -> String {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => format!("{v4}/32"),
        IpAddr::V6(v6) => format!("{v6}/128"),
    }
}

impl CompiledEgressPolicy {
    /// Compiles a validated [`EgressPolicy`], always including [`DEFAULT_DENY_CIDRS`]
    /// and auto-discovered host non-loopback interface IPs.
    pub fn compile(policy: &EgressPolicy) -> Result<Self> {
        Self::compile_with_host_ips(policy, &discover_host_non_loopback_ips())
    }

    /// Compiles a validated [`EgressPolicy`] with explicit host interface IPs merged as immutable `/32` / `/128` guardrails.
    pub fn compile_with_host_ips(policy: &EgressPolicy, host_ips: &[IpAddr]) -> Result<Self> {
        policy
            .validate()
            .map_err(|e| crate::SandboxError::Config(e.to_string()))?;
        let mut deny_cidrs =
            Vec::with_capacity(DEFAULT_DENY_CIDRS.len() + host_ips.len() + policy.deny_cidrs.len());
        for raw in DEFAULT_DENY_CIDRS {
            if let Ok(cidr) = IpCidr::parse(raw) {
                deny_cidrs.push(cidr);
            }
        }
        for &ip in host_ips {
            let cidr_str = host_ip_to_cidr(ip);
            if let Ok(cidr) = IpCidr::parse(&cidr_str)
                && !deny_cidrs.contains(&cidr)
            {
                deny_cidrs.push(cidr);
            }
        }
        for raw in &policy.deny_cidrs {
            if let Ok(cidr) = IpCidr::parse(raw)
                && !deny_cidrs.contains(&cidr)
            {
                deny_cidrs.push(cidr);
            }
        }
        let allow_loopback_ports = policy
            .allow_loopback_ports
            .iter()
            .copied()
            .filter(|p| *p != 0)
            .collect();
        Ok(Self {
            allow_public_internet: policy.allow_public_internet,
            allow_loopback_ports,
            deny_cidrs,
        })
    }

    /// Evaluates an IP address + port against loopback allowlist, CIDR deny list, and public internet toggle.
    pub fn check_ip(
        &self,
        ip: IpAddr,
        port: u16,
        allow_loopback: bool,
    ) -> std::result::Result<(), EgressDenyReason> {
        if port == 0 {
            return Err(EgressDenyReason::LoopbackPortDenied);
        }
        let norm = normalize_ip(ip);
        if is_loopback_addr(norm) {
            return if allow_loopback && self.allow_loopback_ports.contains(&port) {
                Ok(())
            } else {
                Err(EgressDenyReason::LoopbackPortDenied)
            };
        }
        if self.deny_cidrs.iter().any(|cidr| cidr.contains(norm)) {
            return Err(EgressDenyReason::CidrDenied);
        }
        if !self.allow_public_internet {
            return Err(EgressDenyReason::PublicInternetDisabled);
        }
        Ok(())
    }

    pub fn is_loopback_port_allowed(&self, port: u16) -> bool {
        port != 0 && self.allow_loopback_ports.contains(&port)
    }
}

const fn is_loopback_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.to_bits() == Ipv4Addr::LOCALHOST.to_bits(),
        IpAddr::V6(v6) => v6.to_bits() == Ipv6Addr::LOCALHOST.to_bits(),
    }
}

/// Abstract DNS resolver to enable deterministic anti-rebinding tests without network dependency.
pub trait DnsResolver: Send + Sync + 'static {
    fn resolve(
        &self,
        host: &str,
        port: u16,
    ) -> impl Future<Output = std::io::Result<Vec<SocketAddr>>> + Send;
}

/// Default host DNS resolver backed by `tokio::net::lookup_host`.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioDnsResolver;

impl DnsResolver for TokioDnsResolver {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        let iter = tokio::net::lookup_host((host, port)).await?;
        Ok(iter.take(MAX_DNS_ADDRS).collect())
    }
}

/// Lifecycle handle for a per-session host egress proxy listener.
#[derive(Debug)]
pub struct EgressProxyHandle {
    cancel: CancellationToken,
    tracker: TaskTracker,
    socket_path: PathBuf,
    policy_tx: watch::Sender<Arc<CompiledEgressPolicy>>,
    host_ips: Arc<Vec<IpAddr>>,
}

impl EgressProxyHandle {
    /// Starts the restricted egress proxy on `socket_path` using host DNS resolution.
    pub fn start(socket_path: PathBuf, policy: &EgressPolicy) -> Result<Self> {
        Self::start_with_resolver(socket_path, policy, Arc::new(TokioDnsResolver))
    }

    /// Starts the restricted egress proxy with a custom [`DnsResolver`].
    pub fn start_with_resolver<R: DnsResolver>(
        socket_path: PathBuf,
        policy: &EgressPolicy,
        resolver: Arc<R>,
    ) -> Result<Self> {
        let host_ips = Arc::new(discover_host_non_loopback_ips());
        let compiled = Arc::new(CompiledEgressPolicy::compile_with_host_ips(
            policy, &host_ips,
        )?);
        let (policy_tx, policy_rx) = watch::channel(compiled);
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;

        let cancel = CancellationToken::new();
        let tracker = TaskTracker::new();
        let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));

        let accept_cancel = cancel.clone();
        let accept_tracker = tracker.clone();
        tracker.spawn(async move {
            accept_loop(
                listener,
                policy_rx,
                resolver,
                permits,
                accept_cancel,
                accept_tracker,
            )
            .await;
        });
        tracker.close();

        Ok(Self {
            cancel,
            tracker,
            socket_path,
            policy_tx,
            host_ips,
        })
    }

    /// Hot-updates the egress policy for subsequent new proxy connections without
    /// interrupting already-established tunnels. Preserves built-in and host IP guardrails.
    pub fn update_policy(&self, policy: &EgressPolicy) -> Result<()> {
        let compiled = Arc::new(CompiledEgressPolicy::compile_with_host_ips(
            policy,
            &self.host_ips,
        )?);
        self.policy_tx.send_replace(compiled);
        Ok(())
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    /// Cancels all active relay tasks (bounded wait) and removes the Unix socket.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, self.tracker.wait()).await;
        let _ = tokio::fs::remove_file(&self.socket_path).await;
    }
}

impl Drop for EgressProxyHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

async fn accept_loop<R: DnsResolver>(
    listener: UnixListener,
    policy_rx: watch::Receiver<Arc<CompiledEgressPolicy>>,
    resolver: Arc<R>,
    permits: Arc<Semaphore>,
    cancel: CancellationToken,
    tracker: TaskTracker,
) {
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _addr)) => {
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        debug!("egress proxy concurrency cap ({MAX_CONCURRENT_CONNS}) reached; dropping connection");
                        drop(stream);
                        continue;
                    };
                    let p = policy_rx.borrow().clone();
                    let r = Arc::clone(&resolver);
                    let c = cancel.clone();
                    tracker.spawn(async move {
                        let _permit = permit;
                        handle_conn(stream, p, r, c).await;
                    });
                }
                Err(e) => {
                    warn!("egress proxy accept failed: {e}");
                    break;
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetHost {
    Ip(IpAddr),
    LoopbackAlias,
    Domain(String),
}

fn parse_target_host(raw: &str) -> std::result::Result<TargetHost, String> {
    let stripped = raw.trim();
    if stripped.is_empty() || stripped.len() > 255 {
        return Err("host must be 1..=255 bytes".into());
    }
    if stripped
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'/' | b'@' | b'%'))
    {
        return Err("host contains disallowed characters".into());
    }
    let unbracketed =
        if let Some(inner) = stripped.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let v6: Ipv6Addr = inner
                .parse()
                .map_err(|_| format!("invalid bracketed IPv6 literal `{stripped}`"))?;
            return Ok(TargetHost::Ip(IpAddr::V6(v6)));
        } else if stripped.contains('[') || stripped.contains(']') {
            return Err("malformed bracketed host".into());
        } else {
            stripped
        };

    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(TargetHost::Ip(ip));
    }

    let normalized = unbracketed.trim_end_matches('.');
    if normalized.is_empty() {
        return Err("empty domain host".into());
    }
    if normalized.eq_ignore_ascii_case("localhost")
        || normalized.eq_ignore_ascii_case(HOST_LOOPBACK_ALIAS)
    {
        return Ok(TargetHost::LoopbackAlias);
    }
    Ok(TargetHost::Domain(normalized.to_owned()))
}

fn parse_host_port(
    raw: &str,
    default_port: Option<u16>,
) -> std::result::Result<(TargetHost, u16), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty authority".into());
    }
    let (host_part, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((v6, after)) = rest.split_once(']') else {
            return Err("unclosed `[` in IPv6 authority".into());
        };
        let port = if after.is_empty() {
            default_port.ok_or_else(|| "missing port".to_owned())?
        } else {
            let port_str = after
                .strip_prefix(':')
                .ok_or_else(|| "invalid port separator after `]`".to_owned())?;
            parse_nonzero_port(port_str)?
        };
        let ip: Ipv6Addr = v6
            .parse()
            .map_err(|_| format!("invalid IPv6 literal `{v6}`"))?;
        return Ok((TargetHost::Ip(IpAddr::V6(ip)), port));
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if h.contains(':') {
            // Bare IPv6 without brackets: only valid when default_port is provided.
            let ip: Ipv6Addr = trimmed
                .parse()
                .map_err(|_| "bare IPv6 without port/brackets".to_owned())?;
            let port = default_port.ok_or_else(|| "CONNECT requires explicit port".to_owned())?;
            return Ok((TargetHost::Ip(IpAddr::V6(ip)), port));
        }
        (h, parse_nonzero_port(p)?)
    } else {
        (
            trimmed,
            default_port.ok_or_else(|| "CONNECT requires explicit port".to_owned())?,
        )
    };
    let host = parse_target_host(host_part)?;
    Ok((host, port))
}

fn parse_nonzero_port(raw: &str) -> std::result::Result<u16, String> {
    let p: u16 = raw.parse().map_err(|_| format!("invalid port `{raw}`"))?;
    if p == 0 {
        return Err("port 0 is disallowed".into());
    }
    Ok(p)
}

async fn resolve_and_connect<R: DnsResolver>(
    target: TargetHost,
    port: u16,
    policy: &CompiledEgressPolicy,
    resolver: &R,
) -> std::result::Result<TcpStream, EgressConnectError> {
    if port == 0 {
        return Err(EgressConnectError::BadTarget("port 0 disallowed".into()));
    }
    match target {
        TargetHost::Ip(ip) => {
            policy
                .check_ip(ip, port, true)
                .map_err(EgressConnectError::Denied)?;
            let addr = SocketAddr::new(ip, port);
            connect_any(&[addr]).await
        }
        TargetHost::LoopbackAlias => {
            if !policy.is_loopback_port_allowed(port) {
                return Err(EgressConnectError::Denied(
                    EgressDenyReason::LoopbackPortDenied,
                ));
            }
            connect_any(&[
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
            ])
            .await
        }
        TargetHost::Domain(host) => {
            let addrs = tokio::time::timeout(DNS_TIMEOUT, resolver.resolve(&host, port))
                .await
                .map_err(|_| EgressConnectError::DnsFailed("DNS lookup timed out".into()))?
                .map_err(|e| EgressConnectError::DnsFailed(e.to_string()))?;
            if addrs.is_empty() {
                return Err(EgressConnectError::DnsFailed(
                    "no addresses returned".into(),
                ));
            }
            // Validate EVERY returned address with `allow_loopback = false` before connecting
            // to any pinned SocketAddr (blocks DNS rebinding to LAN/IMDS/loopback).
            for addr in &addrs {
                policy
                    .check_ip(addr.ip(), port, false)
                    .map_err(EgressConnectError::Denied)?;
            }
            let capped = &addrs[..addrs.len().min(MAX_CONNECT_ADDRS)];
            connect_any(capped).await
        }
    }
}

async fn connect_any(addrs: &[SocketAddr]) -> std::result::Result<TcpStream, EgressConnectError> {
    let attempt = async {
        let mut last_err: Option<String> = None;
        for addr in addrs {
            match TcpStream::connect(addr).await {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        Err(EgressConnectError::ConnectFailed(
            last_err.unwrap_or_else(|| "no addresses available".into()),
        ))
    };
    tokio::time::timeout(CONNECT_TIMEOUT, attempt)
        .await
        .map_err(|_| EgressConnectError::ConnectFailed("connect timed out".into()))?
}

async fn handle_conn<R: DnsResolver>(
    mut stream: UnixStream,
    policy: Arc<CompiledEgressPolicy>,
    resolver: Arc<R>,
    cancel: CancellationToken,
) {
    let mut first = [0u8; 1];
    let n = match tokio::select! {
        () = cancel.cancelled() => return,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read(&mut first)) => match res {
            Ok(Ok(n)) => n,
            _ => return,
        }
    } {
        0 => return,
        n => n,
    };
    debug_assert_eq!(n, 1);

    match first[0] {
        0x05 => handle_socks5(stream, &policy, resolver.as_ref(), cancel).await,
        b'A'..=b'Z' => handle_http(stream, first[0], &policy, resolver.as_ref(), cancel).await,
        _ => {}
    }
}

async fn handle_socks5<R: DnsResolver>(
    mut client: UnixStream,
    policy: &CompiledEgressPolicy,
    resolver: &R,
    cancel: CancellationToken,
) {
    let negotiation = async {
        let nmethods = usize::from(client.read_u8().await?);
        if nmethods == 0 {
            return Ok(None);
        }
        let mut methods = vec![0u8; nmethods];
        client.read_exact(&mut methods).await?;
        if !methods.contains(&0x00) {
            client.write_all(&[0x05, 0xFF]).await?;
            return Ok(None);
        }
        client.write_all(&[0x05, 0x00]).await?;

        let mut hdr = [0u8; 4];
        client.read_exact(&mut hdr).await?;
        if hdr[0] != 0x05 {
            return Ok(None);
        }
        if hdr[1] != 0x01 {
            send_socks5_reply(&mut client, 0x07).await?;
            return Ok(None);
        }
        let target = match hdr[3] {
            0x01 => {
                let mut octets = [0u8; 4];
                client.read_exact(&mut octets).await?;
                TargetHost::Ip(IpAddr::V4(Ipv4Addr::from(octets)))
            }
            0x03 => {
                let len = usize::from(client.read_u8().await?);
                let mut host_bytes = vec![0u8; len];
                client.read_exact(&mut host_bytes).await?;
                let Ok(host_str) = std::str::from_utf8(&host_bytes) else {
                    send_socks5_reply(&mut client, 0x01).await?;
                    return Ok(None);
                };
                if let Ok(t) = parse_target_host(host_str) {
                    t
                } else {
                    send_socks5_reply(&mut client, 0x01).await?;
                    return Ok(None);
                }
            }
            0x04 => {
                let mut octets = [0u8; 16];
                client.read_exact(&mut octets).await?;
                TargetHost::Ip(IpAddr::V6(Ipv6Addr::from(octets)))
            }
            _ => {
                send_socks5_reply(&mut client, 0x08).await?;
                return Ok(None);
            }
        };
        let port = client.read_u16().await?;
        std::io::Result::Ok(Some((target, port)))
    };

    let neg_res = tokio::select! {
        () = cancel.cancelled() => return,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, negotiation) => res,
    };
    let Ok(Ok(Some((target, port)))) = neg_res else {
        return;
    };

    let conn_res = tokio::select! {
        () = cancel.cancelled() => return,
        r = resolve_and_connect(target, port, policy, resolver) => r,
    };
    match conn_res {
        Ok(upstream) => {
            if send_socks5_reply(&mut client, 0x00).await.is_err() {
                return;
            }
            relay_bidirectional(client, upstream, IDLE_TIMEOUT, cancel).await;
        }
        Err(err) => {
            let code = match err {
                EgressConnectError::Denied(_) => 0x02,
                EgressConnectError::BadTarget(_) => 0x01,
                EgressConnectError::DnsFailed(_) | EgressConnectError::ConnectFailed(_) => 0x04,
            };
            let _ = send_socks5_reply(&mut client, code).await;
        }
    }
}

async fn send_socks5_reply(stream: &mut UnixStream, rep: u8) -> std::io::Result<()> {
    stream
        .write_all(&[0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    stream.flush().await
}

async fn handle_http<R: DnsResolver>(
    mut client: UnixStream,
    first_byte: u8,
    policy: &CompiledEgressPolicy,
    resolver: &R,
    cancel: CancellationToken,
) {
    let mut buf = Vec::with_capacity(1024);
    buf.push(first_byte);
    let Ok(header_end) = read_http_header_block(&mut client, &mut buf, &cancel).await else {
        let _ = send_http_error(&mut client, 431, "Request Header Fields Too Large").await;
        return;
    };
    let Some(header_end) = header_end else {
        return;
    };
    let trailing = &buf[header_end..];
    let Ok(header_text) = std::str::from_utf8(&buf[..header_end - 4]) else {
        let _ = send_http_error(&mut client, 400, "Bad Request").await;
        return;
    };
    let (req_line, rest_headers) = header_text.split_once("\r\n").unwrap_or((header_text, ""));
    let Some((method, target, version)) = parse_http_request_line(req_line) else {
        let _ = send_http_error(&mut client, 400, "Bad Request").await;
        return;
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let Ok((host, port)) = parse_host_port(target, None) else {
            let _ = send_http_error(&mut client, 400, "Bad Request").await;
            return;
        };
        if validate_and_rewrite_headers(rest_headers, None).is_err() {
            let _ = send_http_error(&mut client, 400, "Bad Request").await;
            return;
        }
        let conn_res = tokio::select! {
            () = cancel.cancelled() => return,
            r = resolve_and_connect(host, port, policy, resolver) => r,
        };
        match conn_res {
            Ok(mut upstream) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                if !trailing.is_empty() && upstream.write_all(trailing).await.is_err() {
                    return;
                }
                relay_bidirectional(client, upstream, IDLE_TIMEOUT, cancel).await;
            }
            Err(err) => {
                let (code, msg) = map_http_error(&err);
                let _ = send_http_error(&mut client, code, msg).await;
            }
        }
        return;
    }

    let Ok((host, port, origin_path)) = parse_http_absolute_target(target) else {
        let _ = send_http_error(&mut client, 400, "Bad Request").await;
        return;
    };
    let mut outbound = format!("{method} {origin_path} {version}\r\n");
    if validate_and_rewrite_headers(rest_headers, Some(&mut outbound)).is_err() {
        let _ = send_http_error(&mut client, 400, "Bad Request").await;
        return;
    }
    outbound.push_str("Connection: close\r\n\r\n");

    let conn_res = tokio::select! {
        () = cancel.cancelled() => return,
        r = resolve_and_connect(host, port, policy, resolver) => r,
    };
    match conn_res {
        Ok(mut upstream) => {
            if upstream.write_all(outbound.as_bytes()).await.is_err() {
                return;
            }
            if !trailing.is_empty() && upstream.write_all(trailing).await.is_err() {
                return;
            }
            relay_bidirectional(client, upstream, IDLE_TIMEOUT, cancel).await;
        }
        Err(err) => {
            let (code, msg) = map_http_error(&err);
            let _ = send_http_error(&mut client, code, msg).await;
        }
    }
}

fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn parse_http_request_line(line: &str) -> Option<(&str, &str, &str)> {
    if line.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let mut parts = line.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if !is_http_token(method) || target.is_empty() {
        return None;
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return None;
    }
    Some((method, target, version))
}

fn validate_and_rewrite_headers(
    rest_headers: &str,
    outbound: Option<&mut String>,
) -> std::result::Result<(), ()> {
    if rest_headers.is_empty() {
        return Ok(());
    }
    let mut parsed: Vec<(&str, &str)> = Vec::new();
    let mut conn_headers: HashSet<String> = HashSet::new();
    let mut host_count = 0usize;

    for line in rest_headers.split("\r\n") {
        if line.is_empty()
            || line.starts_with([' ', '\t'])
            || line.bytes().any(|b| b != b'\t' && (b < 0x20 || b == 0x7f))
        {
            return Err(());
        }
        let (name, val) = line.split_once(':').ok_or(())?;
        if !is_http_token(name) {
            return Err(());
        }
        if name.eq_ignore_ascii_case("host") {
            host_count += 1;
            if host_count > 1 {
                return Err(());
            }
        }
        if name.eq_ignore_ascii_case("connection") {
            for tok in val.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                conn_headers.insert(tok.to_ascii_lowercase());
            }
        }
        parsed.push((name, val));
    }

    if let Some(out) = outbound {
        for (name, val) in parsed {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "connection"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "keep-alive"
                    | "te"
                    | "trailer"
                    | "upgrade"
            ) || conn_headers.contains(&lower)
            {
                continue;
            }
            out.push_str(name);
            out.push(':');
            out.push_str(val);
            out.push_str("\r\n");
        }
    }
    Ok(())
}

async fn read_http_header_block(
    client: &mut UnixStream,
    buf: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> std::result::Result<Option<usize>, ()> {
    let read_fut = async {
        let mut tmp = [0u8; 1024];
        loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(Some(pos + 4));
            }
            if buf.len() >= MAX_HEADER_BYTES {
                return Err(());
            }
            let Ok(n) = client.read(&mut tmp).await else {
                return Ok(None);
            };
            if n == 0 {
                return Ok(None);
            }
            let avail = MAX_HEADER_BYTES - buf.len();
            let take = n.min(avail);
            buf.extend_from_slice(&tmp[..take]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(Some(pos + 4));
            }
            if n > avail {
                return Err(());
            }
        }
    };
    tokio::select! {
        () = cancel.cancelled() => Ok(None),
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_fut) => res.unwrap_or(Ok(None)),
    }
}

fn parse_http_absolute_target(raw: &str) -> std::result::Result<(TargetHost, u16, String), String> {
    let Some(prefix) = raw.get(..7) else {
        return Err("expected http:// absolute-form URI".to_owned());
    };
    if !prefix.eq_ignore_ascii_case("http://") {
        return Err("expected http:// absolute-form URI".to_owned());
    }
    let rest = &raw[7..];
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err("userinfo in proxy URL is rejected".into());
    }
    let (host, port) = parse_host_port(authority, Some(80))?;
    let without_frag = tail.split('#').next().unwrap_or("");
    let origin = if without_frag.is_empty() {
        "/".to_owned()
    } else if without_frag.starts_with('/') {
        without_frag.to_owned()
    } else {
        format!("/{without_frag}")
    };
    Ok((host, port, origin))
}

const fn map_http_error(err: &EgressConnectError) -> (u16, &'static str) {
    match err {
        EgressConnectError::BadTarget(_) => (400, "Bad Request"),
        EgressConnectError::Denied(_) => (403, "Forbidden"),
        EgressConnectError::DnsFailed(_) | EgressConnectError::ConnectFailed(_) => {
            (502, "Bad Gateway")
        }
    }
}

async fn send_http_error(stream: &mut UnixStream, code: u16, reason: &str) -> std::io::Result<()> {
    let resp =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn relay_bidirectional(
    client: UnixStream,
    upstream: TcpStream,
    idle_timeout: Duration,
    cancel: CancellationToken,
) {
    let (cr, cw) = client.into_split();
    let (ur, uw) = upstream.into_split();
    let c2u = copy_half(cr, uw, idle_timeout, cancel.clone());
    let u2c = copy_half(ur, cw, idle_timeout, cancel);
    let _ = tokio::join!(c2u, u2c);
}

async fn copy_half<R, W>(
    mut reader: R,
    mut writer: W,
    idle_timeout: Duration,
    cancel: CancellationToken,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; RELAY_BUF_SIZE].into_boxed_slice();
    loop {
        let read_res = tokio::select! {
            () = cancel.cancelled() => break,
            res = tokio::time::timeout(idle_timeout, reader.read(&mut buf)) => res,
        };
        match read_res {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => {
                if tokio::time::timeout(idle_timeout, writer.write_all(&buf[..n]))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    struct MockDns {
        records: HashMap<String, Vec<SocketAddr>>,
        calls: AtomicUsize,
    }

    impl MockDns {
        fn new(records: Vec<(&str, Vec<SocketAddr>)>) -> Self {
            Self {
                records: records
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl DnsResolver for MockDns {
        fn resolve(
            &self,
            host: &str,
            port: u16,
        ) -> impl Future<Output = std::io::Result<Vec<SocketAddr>>> + Send {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let res = self
                .records
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "nxdomain"))
                .map(|addrs| {
                    addrs
                        .into_iter()
                        .map(|a| SocketAddr::new(a.ip(), port))
                        .collect()
                });
            std::future::ready(res)
        }
    }

    #[test]
    fn compiled_policy_blocks_lan_imds_rebinding_and_allows_public_or_listed_loopback() {
        let policy = CompiledEgressPolicy::compile(&EgressPolicy {
            allow_public_internet: true,
            allow_loopback_ports: vec![8080],
            deny_cidrs: vec!["203.0.113.0/24".into()],
        })
        .unwrap();

        // Loopback literal allowed ONLY when allow_loopback=true and port matches.
        assert!(
            policy
                .check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080, true)
                .is_ok()
        );
        assert_eq!(
            policy.check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), 9090, true),
            Err(EgressDenyReason::LoopbackPortDenied)
        );
        // Non-127.0.0.1 loopback addresses (e.g. 127.0.0.2) stay denied via 127.0.0.0/8.
        assert_eq!(
            policy.check_ip("127.0.0.2".parse().unwrap(), 8080, true),
            Err(EgressDenyReason::CidrDenied)
        );
        // External domain resolving to loopback MUST fail even on allowlisted port.
        assert_eq!(
            policy.check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080, false),
            Err(EgressDenyReason::LoopbackPortDenied)
        );
        // Built-in private/metadata/NAT64/IPv4-mapped ranges remain blocked even if deny_cidrs omits them.
        assert_eq!(
            policy.check_ip("192.168.1.50".parse().unwrap(), 80, true),
            Err(EgressDenyReason::CidrDenied)
        );
        assert_eq!(
            policy.check_ip("169.254.169.254".parse().unwrap(), 80, true),
            Err(EgressDenyReason::CidrDenied)
        );
        assert_eq!(
            policy.check_ip("::ffff:10.0.0.1".parse().unwrap(), 443, true),
            Err(EgressDenyReason::CidrDenied)
        );
        assert_eq!(
            policy.check_ip("203.0.113.5".parse().unwrap(), 443, true),
            Err(EgressDenyReason::CidrDenied)
        );
        assert!(
            policy
                .check_ip("1.1.1.1".parse().unwrap(), 443, false)
                .is_ok()
        );

        // Strict policy with public internet disabled rejects 1.1.1.1.
        let loopback_only = CompiledEgressPolicy::compile(&EgressPolicy {
            allow_public_internet: false,
            allow_loopback_ports: vec![8080],
            deny_cidrs: Vec::new(),
        })
        .unwrap();
        assert_eq!(
            loopback_only.check_ip("1.1.1.1".parse().unwrap(), 443, false),
            Err(EgressDenyReason::PublicInternetDisabled)
        );
        assert_eq!(
            loopback_only.check_ip("192.168.1.1".parse().unwrap(), 80, true),
            Err(EgressDenyReason::CidrDenied)
        );
    }

    #[tokio::test]
    async fn proxy_supports_connect_http_socks5_and_blocks_rebinding_and_lan() {
        let dir = std::env::temp_dir().join(format!("zc-egress-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("egress.sock");

        // Echo / HTTP test server on loopback.
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let allowed_port = echo_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = echo_listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    if let Ok(n) = s.read(&mut buf).await {
                        if buf[..n].starts_with(b"GET ") {
                            let _ = s
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                                .await;
                        } else {
                            let _ = s.write_all(&buf[..n]).await;
                        }
                    }
                });
            }
        });

        let blocked_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let blocked_port = blocked_listener.local_addr().unwrap().port();

        let mock_dns = Arc::new(MockDns::new(vec![
            (
                "rebind.example",
                vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    allowed_port,
                )],
            ),
            (
                "mixed.example",
                vec![
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 443),
                ],
            ),
        ]));

        let proxy = EgressProxyHandle::start_with_resolver(
            sock_path.clone(),
            &EgressPolicy {
                allow_public_internet: true,
                allow_loopback_ports: vec![allowed_port],
                ..EgressPolicy::default()
            },
            Arc::clone(&mock_dns),
        )
        .unwrap();

        assert_connect_and_http(&sock_path, allowed_port).await;

        // 3. Blocked loopback port & LAN & metadata & DNS rebinding return 403 Forbidden.
        for target in [
            format!("127.0.0.1:{blocked_port}"),
            "192.168.1.1:80".into(),
            "169.254.169.254:80".into(),
            format!("rebind.example:{allowed_port}"),
            "mixed.example:443".into(),
        ] {
            let mut s = UnixStream::connect(&sock_path).await.unwrap();
            s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 403"), "{target} -> {resp}");
        }

        // 4. SOCKS5 CONNECT to localhost:<allowed_port> succeeds; blocked IP returns 0x02.
        let mut s = UnixStream::connect(&sock_path).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut auth = [0u8; 2];
        s.read_exact(&mut auth).await.unwrap();
        assert_eq!(auth, [0x05, 0x00]);
        let mut req = vec![0x05, 0x01, 0x00, 0x03, 9];
        req.extend_from_slice(b"localhost");
        req.extend_from_slice(&allowed_port.to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut socks_reply = [0u8; 10];
        s.read_exact(&mut socks_reply).await.unwrap();
        assert_eq!(socks_reply[1], 0x00);

        let mut blocked = UnixStream::connect(&sock_path).await.unwrap();
        blocked.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        blocked.read_exact(&mut auth).await.unwrap();
        let mut breq = vec![0x05, 0x01, 0x00, 0x01, 169, 254, 169, 254];
        breq.extend_from_slice(&80u16.to_be_bytes());
        blocked.write_all(&breq).await.unwrap();
        blocked.read_exact(&mut socks_reply).await.unwrap();
        assert_eq!(socks_reply[1], 0x02);

        // 5. Oversized HTTP headers return 431.
        let mut big = UnixStream::connect(&sock_path).await.unwrap();
        let _ = big.write_all(b"CONNECT 1.1.1.1:443 HTTP/1.1\r\n").await;
        let _ = big.write_all(&vec![b'X'; MAX_HEADER_BYTES + 128]).await;
        let mut big_reader = BufReader::new(big);
        let mut big_status = String::new();
        big_reader.read_line(&mut big_status).await.unwrap();
        assert!(big_status.starts_with("HTTP/1.1 431"), "got {big_status}");

        assert_http_hardening(&sock_path).await;

        // DNS was invoked once per domain attempt (single-resolution pinning).
        assert_eq!(mock_dns.calls.load(Ordering::Relaxed), 2);

        drop(blocked_listener);
        proxy.shutdown().await;
        assert!(!sock_path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn assert_http_hardening(sock_path: &std::path::Path) {
        for bad_req in [
            "GET http://1.1.1.1/ HTTP/1.1\r\nHost: 1.1.1.1\r\nX-Pad: a\nConnection: keep-alive\r\n\r\n",
            "GET http://1.1.1.1/ HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            "CONNECT 1.1.1.1:443 HTTP/1.foo\r\n\r\n",
            "CONNECT [fe80::1%eth0]:80 HTTP/1.1\r\n\r\n",
        ] {
            let mut s = UnixStream::connect(sock_path).await.unwrap();
            s.write_all(bad_req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 400"), "{bad_req:?} -> {resp}");
        }

        let (target, port, origin) =
            parse_http_absolute_target("Http://host.zelcage.internal:8080?x=/y#frag").unwrap();
        assert_eq!(target, TargetHost::LoopbackAlias);
        assert_eq!(port, 8080);
        assert_eq!(origin, "/?x=/y");
        let mut rewritten = String::new();
        validate_and_rewrite_headers(
            "Host: example.com\r\nConnection: x-secret-hop\r\nX-Secret-Hop: 1\r\nX-Keep: ok",
            Some(&mut rewritten),
        )
        .unwrap();
        assert!(!rewritten.contains("X-Secret-Hop"));
        assert!(rewritten.contains("X-Keep: ok\r\n"));
    }

    #[tokio::test]
    async fn real_dns_blocks_alternate_loopback_notations_and_mapped_cidr() {
        let policy = CompiledEgressPolicy::compile(&EgressPolicy {
            allow_public_internet: true,
            allow_loopback_ports: vec![8080],
            deny_cidrs: vec!["::ffff:203.0.113.0/120".into()],
        })
        .unwrap();
        assert_eq!(
            policy.check_ip("203.0.113.42".parse().unwrap(), 443, false),
            Err(EgressDenyReason::CidrDenied)
        );
        // Trailing-dot loopback IP string or alternative IPv4 notations handled via TokioDnsResolver
        // must still be denied because resolve_and_connect checks every resolved IP with allow_loopback=false.
        for host_str in ["127.0.0.1.", "2130706433", "0x7f000001", "0177.0.0.1"] {
            if let Ok(target) = parse_target_host(host_str) {
                let err = resolve_and_connect(target, 8080, &policy, &TokioDnsResolver)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, EgressConnectError::Denied(_)),
                    "{host_str} unexpectedly returned {err:?}"
                );
            }
        }
    }

    async fn assert_connect_and_http(sock_path: &std::path::Path, allowed_port: u16) {
        // 1. HTTP CONNECT to allowlisted loopback port succeeds + relays payload.
        let mut s = UnixStream::connect(sock_path).await.unwrap();
        s.write_all(
            format!("CONNECT 127.0.0.1:{allowed_port} HTTP/1.1\r\nHost: 127.0.0.1:{allowed_port}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let mut reader = BufReader::new(s);
        let mut status = String::new();
        reader.read_line(&mut status).await.unwrap();
        assert!(status.starts_with("HTTP/1.1 200"), "got {status}");
        let mut blank = String::new();
        reader.read_line(&mut blank).await.unwrap();
        let mut s = reader.into_inner();
        s.write_all(b"PING").await.unwrap();
        let mut pong = [0u8; 4];
        s.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"PING");
        drop(s);

        // 2. HTTP absolute-form GET to host.zelcage.internal works.
        let mut s = UnixStream::connect(sock_path).await.unwrap();
        s.write_all(
            format!(
                "GET http://host.zelcage.internal:{allowed_port}/hello HTTP/1.1\r\nHost: host.zelcage.internal:{allowed_port}\r\nProxy-Connection: keep-alive\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(
            resp.contains("200 OK") && resp.ends_with("OK"),
            "got {resp}"
        );
    }

    #[test]
    fn parses_proc_host_ips_and_enforces_guardrail() {
        let fib = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     +-- 127.0.0.0/8 2 0 2
           |-- 127.0.0.1
              /32 host LOCAL
     +-- 192.168.1.0/24 2 1 2
           |-- 192.168.1.55
              /32 host LOCAL
        |-- 192.168.1.255
           /32 link BROADCAST
     +-- 198.51.100.0/24 2 0 2
           |-- 198.51.100.10
              /32 host LOCAL
";
        assert_eq!(
            parse_proc_net_fib_trie(fib),
            vec![
                Ipv4Addr::new(192, 168, 1, 55),
                Ipv4Addr::new(198, 51, 100, 10),
            ]
        );

        let inet6 = "\
00000000000000000000000000000001 01 80 10 80       lo
20010db8000000000000000000000002 02 40 00 80     eth0
";
        assert_eq!(
            parse_proc_net_if_inet6(inet6),
            vec!["2001:db8::2".parse::<Ipv6Addr>().unwrap()]
        );

        let compiled = CompiledEgressPolicy::compile_with_host_ips(
            &EgressPolicy::default(),
            &[
                "198.51.100.10".parse().unwrap(),
                "2001:db8::2".parse().unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(
            compiled.check_ip("198.51.100.10".parse().unwrap(), 443, false),
            Err(EgressDenyReason::CidrDenied)
        );
        assert_eq!(
            compiled.check_ip("2001:db8::2".parse().unwrap(), 443, false),
            Err(EgressDenyReason::CidrDenied)
        );
        assert!(
            compiled
                .check_ip("198.51.100.11".parse().unwrap(), 443, false)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn proxy_hot_updates_policy_for_new_connections() {
        let dir = std::env::temp_dir().join(format!("zc-hot-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("egress.sock");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    if s.read(&mut buf).await.is_ok() {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                            .await;
                    }
                });
            }
        });

        let proxy = EgressProxyHandle::start(
            sock_path.clone(),
            &EgressPolicy {
                allow_public_internet: true,
                allow_loopback_ports: vec![],
                deny_cidrs: vec![],
            },
        )
        .unwrap();

        let connect_req = format!(
            "CONNECT host.zelcage.internal:{port} HTTP/1.1\r\nHost: host.zelcage.internal:{port}\r\n\r\n"
        );

        // Initially blocked.
        let mut s = UnixStream::connect(&sock_path).await.unwrap();
        s.write_all(connect_req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");

        // Hot-update to allow loopback port -> new connection succeeds.
        proxy
            .update_policy(&EgressPolicy {
                allow_public_internet: true,
                allow_loopback_ports: vec![port],
                deny_cidrs: vec![],
            })
            .unwrap();
        let mut s = UnixStream::connect(&sock_path).await.unwrap();
        s.write_all(connect_req.as_bytes()).await.unwrap();
        let mut reader = BufReader::new(s);
        let mut status = String::new();
        reader.read_line(&mut status).await.unwrap();
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");

        // Hot-update to remove loopback port -> new connection blocked again.
        proxy.update_policy(&EgressPolicy::default()).unwrap();
        let mut s = UnixStream::connect(&sock_path).await.unwrap();
        s.write_all(connect_req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");

        proxy.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
