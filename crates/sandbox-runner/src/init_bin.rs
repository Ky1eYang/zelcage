//! `zelcage-sandbox-init`: PID-namespace-local supervisor executed by bwrap.
//!
//! 1. Becomes a child subreaper so the daemonized zellij server re-parents to us.
//! 2. Applies an irreversible Landlock ruleset.
//! 3. Optionally binds a loopback proxy bridge forwarding `127.0.0.1:<port>` to the
//!    host-managed `egress.sock` inside a `--unshare-net` network namespace.
//! 4. Runs `zellij attach --create-background <session>`.
//! 5. Prints the READY line and then blocks in `wait()` until every descendant
//!    has exited (event-driven, no polling), so bwrap keeps the namespace alive
//!    exactly as long as the zellij server lives.
//!
//! This is a dedicated single-purpose process: blocking calls are fine here.

use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::Duration;

use crate::landlock_rules;
use crate::pty_enc::run_pty_enc;
use crate::runner::READY_LINE;
use crate::transcoder::TerminalEncoding;
use clap::Parser;
use rustix::io::Errno;
use rustix::process::{WaitOptions, getpid, set_child_subreaper, wait};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener as TokioTcpListener, UnixStream as TokioUnixStream};
use tokio::sync::Semaphore;

const MAX_EMIT_CMD_BYTES: usize = 4096;
const EGRESS_BRIDGE_MAX_CONNS: usize = 64;
const EGRESS_UNIX_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const EGRESS_IDLE_TIMEOUT: Duration = Duration::from_secs(305);
const EGRESS_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_BUF_SIZE: usize = 8192;

#[derive(Debug, Parser)]
#[command(about = "zelcage in-sandbox init (internal)")]
struct Args {
    #[arg(long)]
    session: String,
    #[arg(long)]
    zellij: PathBuf,
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    layout: PathBuf,
    /// Read/execute-only Landlock paths.
    #[arg(long)]
    ro: Vec<PathBuf>,
    /// Read-write Landlock paths.
    #[arg(long)]
    rw: Vec<PathBuf>,
    /// Optional host egress Unix socket bridged to `127.0.0.1:<ephemeral>` for `--unshare-net` sessions.
    #[arg(long)]
    egress_socket: Option<PathBuf>,
    /// Disable Landlock (debugging only).
    #[arg(long)]
    no_landlock: bool,
}

pub fn main() -> ExitCode {
    let mut raw_args = std::env::args_os();
    let bin = raw_args.next();
    let argv0_name = bin
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let is_login = argv0_name.starts_with('-');
    let tool_name = argv0_name.trim_start_matches('-');

    if tool_name == "zc-shell" {
        return run_zc_shell(is_login, raw_args.collect());
    }
    if tool_name == "zc-enc" {
        return run_zc_enc(raw_args.collect());
    }

    if let Some(first) = raw_args.next() {
        if first == "emit-cmd" {
            emit_cmd(raw_args);
            return ExitCode::SUCCESS;
        }
        if first == "pty-enc" {
            let args: Vec<OsString> = raw_args.collect();
            return run_pty_enc_subcmd(&args);
        }
        let mut rebuilt = Vec::new();
        if let Some(b) = bin {
            rebuilt.push(b);
        }
        rebuilt.push(first);
        rebuilt.extend(raw_args);
        let args = Args::parse_from(rebuilt);
        return protocol::SessionId::parse(&args.session).map_or_else(
            |e| {
                eprintln!("zelcage-init: {e}");
                ExitCode::from(2)
            },
            |_| run(&args),
        );
    }

    let args = Args::parse();
    protocol::SessionId::parse(&args.session).map_or_else(
        |e| {
            eprintln!("zelcage-init: {e}");
            ExitCode::from(2)
        },
        |_| run(&args),
    )
}

fn resolve_real_shell() -> PathBuf {
    std::env::var_os("ZELCAGE_REAL_SHELL")
        .or_else(|| std::env::var_os("SHELL"))
        .map_or_else(|| PathBuf::from("/bin/bash"), PathBuf::from)
}

fn run_zc_shell(is_login: bool, args: Vec<OsString>) -> ExitCode {
    let shell = resolve_real_shell();
    let raw_enc = std::env::var("ZELCAGE_ENCODING").unwrap_or_else(|_| "utf-8".to_owned());
    let enc = TerminalEncoding::parse(&raw_enc).unwrap_or_else(|_| {
        eprintln!("zc-shell: invalid ZELCAGE_ENCODING `{raw_enc}`, falling back to utf-8");
        TerminalEncoding::Utf8
    });
    let is_bash = shell
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "bash");
    let only_login_or_empty = args.iter().all(|a| a == "-l" || a == "--login");
    let mut final_args = Vec::with_capacity(args.len() + 3);
    if is_bash && only_login_or_empty {
        if let Some(rcfile) = std::env::var_os("ZELCAGE_BASHRC") {
            // Note: GNU Bash ignores `--rcfile` when `-l`/`--login` is present, so omit `-l`.
            final_args.push(OsString::from("--rcfile"));
            final_args.push(rcfile);
            final_args.push(OsString::from("-i"));
            return run_pty_enc(enc, &shell, &final_args);
        }
        if is_login && !args.iter().any(|a| a == "-l" || a == "--login") {
            final_args.push(OsString::from("-l"));
        }
    } else if is_login && !args.iter().any(|a| a == "-l" || a == "--login") {
        final_args.push(OsString::from("-l"));
    }
    final_args.extend(args);
    run_pty_enc(enc, &shell, &final_args)
}

fn run_zc_enc(args: Vec<OsString>) -> ExitCode {
    let mut iter = args.into_iter();
    let Some(enc_arg) = iter.next() else {
        eprintln!("usage: zc-enc <encoding> [command [args...]]");
        return ExitCode::from(2);
    };
    let enc_str = enc_arg.to_string_lossy();
    let enc = match TerminalEncoding::parse(&enc_str) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("zc-enc: {e}");
            return ExitCode::from(2);
        }
    };
    let rest: Vec<OsString> = iter.collect();
    if let Some((prog, cmd_args)) = rest.split_first() {
        run_pty_enc(enc, Path::new(prog), cmd_args)
    } else {
        let shell = resolve_real_shell();
        run_pty_enc(enc, &shell, &[])
    }
}

fn run_pty_enc_subcmd(args: &[OsString]) -> ExitCode {
    let mut enc_label = String::from("utf-8");
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--" {
            idx += 1;
            break;
        }
        if args[idx] == "--encoding" {
            idx += 1;
            let Some(val) = args.get(idx) else {
                eprintln!("usage: zelcage-sandbox-init pty-enc [--encoding <enc>] [--] [cmd...]");
                return ExitCode::from(2);
            };
            enc_label = val.to_string_lossy().into_owned();
            idx += 1;
            continue;
        }
        break;
    }
    let enc = match TerminalEncoding::parse(&enc_label) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("zelcage-sandbox-init pty-enc: {e}");
            return ExitCode::from(2);
        }
    };
    let cmd_slice = &args[idx..];
    if let Some((prog, cmd_args)) = cmd_slice.split_first() {
        run_pty_enc(enc, Path::new(prog), cmd_args)
    } else {
        let shell = resolve_real_shell();
        run_pty_enc(enc, &shell, &[])
    }
}

fn emit_cmd(mut args: impl Iterator<Item = std::ffi::OsString>) {
    let Some(sock_path) = args.next() else {
        return;
    };
    let mut cmd = String::new();
    for part in args {
        let s = part.to_string_lossy();
        if !cmd.is_empty() {
            cmd.push(' ');
        }
        cmd.push_str(&s);
        if cmd.len() >= MAX_EMIT_CMD_BYTES {
            break;
        }
    }
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut end = trimmed.len().min(MAX_EMIT_CMD_BYTES);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    if let Ok(sock) = UnixDatagram::unbound()
        && sock.set_nonblocking(true).is_ok()
    {
        let _ = sock.send_to(&trimmed.as_bytes()[..end], PathBuf::from(sock_path));
    }
}

fn start_egress_bridge(egress_socket: PathBuf) -> Result<u16, String> {
    let std_listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let port = std_listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?
        .port();
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;

    std::thread::Builder::new()
        .name("egress-bridge".into())
        .spawn(move || run_egress_bridge(std_listener, &egress_socket))
        .map_err(|e| format!("spawn egress-bridge thread: {e}"))?;
    Ok(port)
}

fn run_egress_bridge(std_listener: std::net::TcpListener, egress_socket: &Path) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    else {
        eprintln!("zelcage-init: failed to build egress-bridge runtime");
        return;
    };
    rt.block_on(async move {
        let Ok(listener) = TokioTcpListener::from_std(std_listener) else {
            eprintln!("zelcage-init: failed to adopt loopback listener");
            return;
        };
        let permits = Arc::new(Semaphore::new(EGRESS_BRIDGE_MAX_CONNS));
        let sock = egress_socket.to_path_buf();
        loop {
            match listener.accept().await {
                Ok((tcp, _addr)) => {
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        drop(tcp);
                        continue;
                    };
                    let _ = tcp.set_nodelay(true);
                    let target = sock.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Ok(Ok(unix)) = tokio::time::timeout(
                            EGRESS_UNIX_CONNECT_TIMEOUT,
                            TokioUnixStream::connect(&target),
                        )
                        .await
                        {
                            relay_bridge(tcp, unix).await;
                        }
                    });
                }
                Err(e) => {
                    eprintln!("zelcage-init: egress-bridge accept error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    });
}

async fn relay_bridge(tcp: tokio::net::TcpStream, unix: TokioUnixStream) {
    let (tcp_r, tcp_w) = tcp.into_split();
    let (unix_r, unix_w) = unix.into_split();
    let mut c2u = std::pin::pin!(copy_bridge_half(tcp_r, unix_w));
    let mut u2c = std::pin::pin!(copy_bridge_half(unix_r, tcp_w));
    tokio::select! {
        () = &mut u2c => {
            // Host proxy closed (403/431/idle); give client brief drain grace so stuck client FDs cannot pin permits.
            let _ = tokio::time::timeout(EGRESS_DRAIN_TIMEOUT, &mut c2u).await;
        }
        () = &mut c2u => {
            let _ = tokio::time::timeout(EGRESS_IDLE_TIMEOUT, &mut u2c).await;
        }
    }
}

async fn copy_bridge_half<R, W>(mut reader: R, mut writer: W)
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; RELAY_BUF_SIZE].into_boxed_slice();
    loop {
        match tokio::time::timeout(EGRESS_IDLE_TIMEOUT, reader.read(&mut buf)).await {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => {
                if tokio::time::timeout(EGRESS_IDLE_TIMEOUT, writer.write_all(&buf[..n]))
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

fn run(args: &Args) -> ExitCode {
    if let Err(e) = set_child_subreaper(Some(getpid())) {
        eprintln!("zelcage-init: PR_SET_CHILD_SUBREAPER failed: {e}");
        return ExitCode::from(3);
    }

    if !args.no_landlock {
        match landlock_rules::restrict(&args.ro, &args.rw) {
            Ok(status) => eprintln!("zelcage-init: landlock {:?}", status.ruleset),
            Err(e) => {
                eprintln!("zelcage-init: landlock failed: {e}");
                return ExitCode::from(4);
            }
        }
    }

    // Bind egress bridge AFTER Landlock so its single OS thread inherits Landlock restrictions,
    // and BEFORE spawning zellij so `127.0.0.1:<port>` is already listening when shells start.
    let egress_port = match &args.egress_socket {
        Some(sock) => match start_egress_bridge(sock.clone()) {
            Ok(port) => Some(port),
            Err(e) => {
                eprintln!("zelcage-init: egress bridge failed: {e}");
                return ExitCode::from(7);
            }
        },
        None => None,
    };

    let mut zellij_cmd = Command::new(&args.zellij);
    zellij_cmd
        .arg("--config")
        .arg(&args.config)
        .arg("--layout")
        .arg(&args.layout)
        .args(["attach", "--create-background", &args.session]);
    if let Some(port) = egress_port {
        let http_proxy = format!("http://127.0.0.1:{port}");
        let all_proxy = format!("socks5h://127.0.0.1:{port}");
        for key in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
            zellij_cmd.env(key, &http_proxy);
        }
        for key in ["ALL_PROXY", "all_proxy"] {
            zellij_cmd.env(key, &all_proxy);
        }
        zellij_cmd.env("ZELCAGE_EGRESS_PROXY", &http_proxy);
    }

    let status = zellij_cmd.status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            eprintln!("zelcage-init: zellij exited with {s}");
            return ExitCode::from(5);
        }
        Err(e) => {
            eprintln!("zelcage-init: cannot run zellij: {e}");
            return ExitCode::from(5);
        }
    }

    {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{READY_LINE}");
        let _ = out.flush();
    }

    // Reap every descendant (zellij server, shells, …) until none remain.
    loop {
        match wait(WaitOptions::empty()) {
            Ok(Some(_)) | Err(Errno::INTR) => {}
            Ok(None) | Err(Errno::CHILD) => break,
            Err(e) => {
                eprintln!("zelcage-init: wait failed: {e}");
                return ExitCode::from(6);
            }
        }
    }
    eprintln!("zelcage-init: all processes exited");
    ExitCode::SUCCESS
}
