//! Anchor client: one persistent `zellij attach` per session running inside a
//! gateway-owned PTY.
//!
//! Why: in zellij ≥ 0.46 plugin instances are bound to connected clients. A
//! session with zero clients drops its background plugins, and every
//! `zellij pipe --plugin …` would spawn a fresh (floating!) instance. Keeping
//! exactly one anchor client attached makes the bridge plugin resident and
//! also pins the session viewport to `initial_cols x initial_rows`.
//! The same PTY stream is what the Web terminal fans out to viewers.
//!
//! Resources per session are constant: 1 PTY, 1 reader thread, 1 writer
//! thread, a fixed-capacity broadcast ring and a fixed-capacity input queue.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use protocol::SessionId;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, warn};

use crate::paths::SessionPaths;
use crate::recorder::CastRecorder;
use crate::{Result, SandboxError};

/// Output ring capacity (chunks). Slow subscribers observe `Lagged` and must
/// resynchronise with a full redraw instead of back-pressuring the PTY.
pub const OUTPUT_CAPACITY: usize = 256;
/// Input queue capacity (chunks).
pub const INPUT_CAPACITY: usize = 64;
const READ_BUF: usize = 16 * 1024;

pub type Chunk = Arc<[u8]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

pub struct AnchorClient {
    session_id: SessionId,
    // CONCURRENCY: std Mutex guards only O(1) `resize` ioctls; never held across await.
    master: Mutex<Box<dyn MasterPty + Send>>,
    size: Mutex<TermSize>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    input: mpsc::Sender<Chunk>,
    output: broadcast::Sender<Chunk>,
    exited: watch::Receiver<bool>,
    recorder: Option<Arc<CastRecorder>>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for AnchorClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnchorClient")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

fn pty_err(e: impl std::fmt::Display) -> SandboxError {
    SandboxError::StartFailed(format!("pty: {e}"))
}

impl AnchorClient {
    /// Spawns `zellij attach <session>` in a new PTY. Blocking syscalls (openpty,
    /// fork/exec) are cheap and bounded, but callers on the async runtime should
    /// still invoke this via `spawn_blocking`.
    pub fn spawn(
        zellij_bin: &std::path::Path,
        paths: &SessionPaths,
        session_id: &SessionId,
        size: TermSize,
        recorder: Option<Arc<CastRecorder>>,
    ) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(pty_err)?;

        let mut cmd = CommandBuilder::new(zellij_bin);
        cmd.args(["--session", session_id.as_str(), "attach"]);
        cmd.env_clear();
        for (k, v) in [
            ("HOME", paths.home_dir.as_os_str()),
            ("ZELLIJ_SOCKET_DIR", paths.socket_dir.as_os_str()),
        ] {
            cmd.env(k, v);
        }
        cmd.env("XDG_CACHE_HOME", paths.home_dir.join(".cache"));
        cmd.env("XDG_CONFIG_HOME", paths.home_dir.join(".config"));
        cmd.env("XDG_DATA_HOME", paths.home_dir.join(".local/share"));
        cmd.env("TERM", "xterm-256color");
        cmd.env("LANG", "C.UTF-8");
        cmd.cwd(&paths.home_dir);

        let mut child = pair.slave.spawn_command(cmd).map_err(pty_err)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(pty_err)?;
        let mut writer = pair.master.take_writer().map_err(pty_err)?;

        let (out_tx, _) = broadcast::channel::<Chunk>(OUTPUT_CAPACITY);
        let (in_tx, mut in_rx) = mpsc::channel::<Chunk>(INPUT_CAPACITY);
        let (exit_tx, exit_rx) = watch::channel(false);

        let id = session_id.clone();
        let out = out_tx.clone();
        let rec_for_reader = recorder.clone();
        let reader_thread = std::thread::Builder::new()
            .name(format!("anchor-r-{}", &id.as_str()[..8]))
            .spawn(move || {
                let mut buf = vec![0u8; READ_BUF];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        // O(chunk) copy; no receivers → value dropped immediately.
                        Ok(n) => {
                            let chunk: Chunk = Arc::from(&buf[..n]);
                            if let Some(rec) = &rec_for_reader {
                                rec.record_output(Arc::clone(&chunk));
                            }
                            let _ = out.send(chunk);
                        }
                    }
                }
                let status = child.wait();
                debug!(session_id = %id, ?status, "anchor client exited");
                if let Some(rec) = &rec_for_reader {
                    rec.finish();
                }
                let _ = exit_tx.send(true);
            })
            .map_err(pty_err)?;

        let id = session_id.clone();
        let writer_thread = std::thread::Builder::new()
            .name(format!("anchor-w-{}", &id.as_str()[..8]))
            .spawn(move || {
                while let Some(chunk) = in_rx.blocking_recv() {
                    if let Err(e) = writer.write_all(&chunk).and_then(|()| writer.flush()) {
                        warn!(session_id = %id, "anchor write failed: {e}");
                        break;
                    }
                }
            })
            .map_err(pty_err)?;

        Ok(Self {
            session_id: session_id.clone(),
            master: Mutex::new(pair.master),
            size: Mutex::new(size),
            killer: Mutex::new(killer),
            input: in_tx,
            output: out_tx,
            exited: exit_rx,
            recorder,
            threads: vec![reader_thread, writer_thread],
        })
    }

    /// Last applied PTY dimensions. O(1).
    pub fn current_size(&self) -> TermSize {
        self.size.lock().map_or(
            TermSize {
                cols: 120,
                rows: 40,
            },
            |g| *g,
        )
    }

    /// New subscriber to the PTY output ring.
    pub fn subscribe(&self) -> broadcast::Receiver<Chunk> {
        self.output.subscribe()
    }

    /// Queues keyboard input from a human viewer. Never blocks: a full queue
    /// drops the chunk (the caller may report back-pressure).
    pub fn try_input(&self, data: &[u8]) -> bool {
        self.input.try_send(Arc::from(data)).is_ok()
    }

    /// Resizes the PTY (and thus the session viewport) and records an asciicast
    /// `"r"` event when dimensions actually change. O(1) ioctl.
    pub fn resize(&self, size: TermSize) -> Result<()> {
        self.resize_inner(size, true)
    }

    /// Resizes the PTY without emitting a recording `"r"` event (used for
    /// ephemeral 1-col repaint nudges so `.cast` stays jitter-free). O(1) ioctl.
    pub fn resize_ephemeral(&self, size: TermSize) -> Result<()> {
        self.resize_inner(size, false)
    }

    fn resize_inner(&self, size: TermSize, record: bool) -> Result<()> {
        let master = self
            .master
            .lock()
            .map_err(|_| SandboxError::Config("pty lock poisoned".into()))?;
        master
            .resize(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(pty_err)?;
        drop(master);
        let changed = self.size.lock().is_ok_and(|mut guard| {
            let diff = *guard != size;
            *guard = size;
            diff
        });
        if record
            && changed
            && let Some(rec) = &self.recorder
        {
            rec.record_resize(size.cols, size.rows);
        }
        Ok(())
    }

    /// Returns the attached asciicast v2 recorder, if recording is enabled.
    pub fn recorder(&self) -> Option<&Arc<CastRecorder>> {
        self.recorder.as_ref()
    }

    /// Appends a sanitized chapter marker (`"m"`) to the recording, if active.
    pub fn record_marker(&self, label: &str) {
        if let Some(rec) = &self.recorder {
            rec.record_marker(label);
        }
    }

    pub fn exited(&self) -> watch::Receiver<bool> {
        self.exited.clone()
    }

    /// Non-blocking termination (SIGKILL / SIGHUP via the PTY child killer).
    pub fn kill(&self) {
        if let Ok(mut k) = self.killer.lock() {
            let _ = k.kill();
        }
    }

    /// Sends `SIGWINCH` to the PTY foreground process group so `zellij attach`
    /// repaints the full viewport without altering dimensions. O(1).
    pub fn trigger_redraw(&self) {
        let pgid = self
            .master
            .lock()
            .ok()
            .and_then(|m| m.process_group_leader());
        if let Some(raw) = pgid
            && let Some(pid) = rustix::process::Pid::from_raw(raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::WINCH);
        }
    }
}

impl Drop for AnchorClient {
    fn drop(&mut self) {
        self.kill();
        // Threads exit on EOF / channel close; detach them (joining could block).
        self.threads.clear();
    }
}
