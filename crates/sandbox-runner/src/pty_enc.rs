//! Bidirectional PTY encoding shim (`zelcage-sandbox-init pty-enc` / `zc-enc` / `zc-shell`).
//!
//! Runs inside the sandboxed pane between Zellij's pane PTY and the user command/shell:
//! - Preserves raw mode (`rustix::termios::make_raw`) and restores on exit (`RAII`).
//! - Forwards `SIGWINCH` terminal size changes synchronously to the inner PTY master.
//! - Uses [`OutputTranscoder`] (`Target -> UTF-8`) and [`InputTranscoder`] (`UTF-8 -> Target`)
//!   with constant-size stack/thread buffers (no unbounded allocations).

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::transcoder::{InputTranscoder, OutputTranscoder, TerminalEncoding};

const OUT_BUF_CAP: usize = 8192;
const IN_BUF_CAP: usize = 4096;
const EXIT_DRAIN_WAIT: Duration = Duration::from_millis(120);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(200);

struct RawTermiosGuard {
    saved: Option<Termios>,
}

impl RawTermiosGuard {
    fn enter() -> Self {
        let stdin = rustix::stdio::stdin();
        let Ok(orig) = tcgetattr(stdin) else {
            return Self { saved: None };
        };
        let mut raw = orig.clone();
        raw.make_raw();
        if tcsetattr(stdin, OptionalActions::Now, &raw).is_err() {
            return Self { saved: None };
        }
        Self { saved: Some(orig) }
    }
}

impl Drop for RawTermiosGuard {
    fn drop(&mut self) {
        if let Some(orig) = self.saved.take() {
            let _ = tcsetattr(rustix::stdio::stdin(), OptionalActions::Now, &orig);
        }
    }
}

fn outer_pty_size() -> PtySize {
    if let Ok(ws) = tcgetwinsize(rustix::stdio::stdin())
        && ws.ws_col > 0
        && ws.ws_row > 0
    {
        return PtySize {
            rows: ws.ws_row,
            cols: ws.ws_col,
            pixel_width: ws.ws_xpixel,
            pixel_height: ws.ws_ypixel,
        };
    }
    PtySize {
        rows: 40,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Runs `program` with `args` inside a transcoded PTY shim starting at `initial_encoding`.
pub fn run_pty_enc(
    initial_encoding: TerminalEncoding,
    program: &Path,
    args: &[OsString],
) -> ExitCode {
    match run_pty_enc_inner(initial_encoding, program, args) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("zelcage pty-enc: {msg}");
            ExitCode::from(1)
        }
    }
}

fn run_pty_enc_inner(
    initial_encoding: TerminalEncoding,
    program: &Path,
    args: &[OsString],
) -> Result<ExitCode, String> {
    let initial_size = outer_pty_size();
    let _raw_guard = RawTermiosGuard::enter();

    let pair = native_pty_system()
        .openpty(initial_size)
        .map_err(|e| format!("openpty failed: {e}"))?;

    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }
    cmd.env("ZELCAGE_ENCODING", initial_encoding.canonical_name());

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("spawn `{}`: {e}", program.display()))?;
    // Drop slave immediately in parent so master reader observes EOF once child exits.
    drop(pair.slave);

    let master_reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("clone pty reader: {e}"))?;
    let master_writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("take pty writer: {e}"))?;

    let shared_enc = Arc::new(Mutex::new(initial_encoding));
    let (eof_tx, eof_rx) = oneshot::channel::<()>();
    let out_handle = spawn_pty_pumps(
        initial_encoding,
        shared_enc,
        master_reader,
        master_writer,
        eof_tx,
    )?;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;

    let exit_code = rt.block_on(wait_for_child_and_winch(
        pair.master,
        child.as_mut(),
        eof_rx,
        out_handle,
    ));

    Ok(exit_code)
}

fn spawn_pty_pumps(
    initial_encoding: TerminalEncoding,
    shared_enc: Arc<Mutex<TerminalEncoding>>,
    mut master_reader: Box<dyn std::io::Read + Send>,
    mut master_writer: Box<dyn std::io::Write + Send>,
    eof_tx: oneshot::Sender<()>,
) -> Result<std::thread::JoinHandle<()>, String> {
    let out_enc = Arc::clone(&shared_enc);
    let out_handle = std::thread::Builder::new()
        .name("pty-enc-out".into())
        .spawn(move || {
            let mut transcoder = OutputTranscoder::new(initial_encoding);
            let mut buf = [0u8; OUT_BUF_CAP];
            let mut out = Vec::with_capacity(OUT_BUF_CAP);
            loop {
                match master_reader.read(&mut buf) {
                    Ok(0) => {
                        out.clear();
                        transcoder.finish(&mut out);
                        if !out.is_empty() {
                            let mut stdout = std::io::stdout().lock();
                            let _ = stdout.write_all(&out);
                            let _ = stdout.flush();
                        }
                        break;
                    }
                    Err(_) => break,
                    Ok(n) => {
                        out.clear();
                        if let Ok(guard) = out_enc.lock()
                            && *guard != transcoder.encoding()
                        {
                            transcoder.set_encoding(*guard, &mut out);
                        }
                        if let Some(new_enc) = transcoder.process(&buf[..n], &mut out)
                            && let Ok(mut guard) = out_enc.lock()
                        {
                            *guard = new_enc;
                        }
                        if !out.is_empty() {
                            let mut stdout = std::io::stdout().lock();
                            if stdout.write_all(&out).is_err() || stdout.flush().is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            let _ = eof_tx.send(());
        })
        .map_err(|e| format!("spawn output thread: {e}"))?;

    // Detached stdin pump: stdin.read blocks indefinitely until next keystroke even after child exits.
    std::thread::Builder::new()
        .name("pty-enc-in".into())
        .spawn(move || {
            let mut transcoder = InputTranscoder::new(initial_encoding);
            let mut buf = [0u8; IN_BUF_CAP];
            let mut out = Vec::with_capacity(IN_BUF_CAP);
            let mut stdin = std::io::stdin().lock();
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(guard) = shared_enc.lock()
                            && *guard != transcoder.encoding()
                        {
                            transcoder.set_encoding(*guard);
                        }
                        out.clear();
                        if let Some(new_enc) = transcoder.process(&buf[..n], &mut out)
                            && let Ok(mut guard) = shared_enc.lock()
                        {
                            *guard = new_enc;
                        }
                        if !out.is_empty()
                            && (master_writer.write_all(&out).is_err()
                                || master_writer.flush().is_err())
                        {
                            break;
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("spawn input thread: {e}"))?;

    Ok(out_handle)
}

async fn wait_for_child_and_winch(
    master: Box<dyn portable_pty::MasterPty + Send>,
    child: &mut dyn portable_pty::Child,
    mut eof_rx: oneshot::Receiver<()>,
    out_handle: std::thread::JoinHandle<()>,
) -> ExitCode {
    let mut winch = signal(SignalKind::window_change()).ok();
    let mut tick = tokio::time::interval(CHILD_POLL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = &mut eof_rx => {
                let _ = out_handle.join();
                break;
            }
            () = next_winch(winch.as_mut()) => {
                let _ = master.resize(outer_pty_size());
            }
            _ = tick.tick() => {
                if let Ok(Some(status)) = child.try_wait() {
                    let _ = tokio::time::timeout(EXIT_DRAIN_WAIT, &mut eof_rx).await;
                    let code = u8::try_from(status.exit_code()).unwrap_or(1);
                    return ExitCode::from(code);
                }
            }
        }
    }

    match child.wait() {
        Ok(status) => {
            let code = u8::try_from(status.exit_code()).unwrap_or(1);
            ExitCode::from(code)
        }
        Err(_) => ExitCode::from(1),
    }
}

async fn next_winch(sig: Option<&mut tokio::signal::unix::Signal>) {
    match sig {
        Some(s) => {
            let _ = s.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}
