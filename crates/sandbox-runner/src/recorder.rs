//! Native outer-PTY asciicast v2 (NDJSON `.cast`) recorder.
//!
//! Designed for `AGENTS.md` §2.1 & §3 compliance:
//! - Constant resources per session: 1 bounded `sync_channel` + 1 dedicated writer thread.
//! - Producers (`AnchorClient` reader thread, resize, MCP markers) use non-blocking
//!   `try_send` so slow disks can never back-pressure the PTY or async runtime.
//! - Hard per-file byte limit (`max_bytes`) prevents runaway sandbox output from
//!   exhausting host storage; exceeding the cap marks the recording `truncated`
//!   without interrupting the Zellij session.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use protocol::SessionId;
use tracing::{debug, warn};

use crate::anchor::Chunk;
use crate::{Result, SandboxError};

/// Bounded event queue between PTY producers and the disk writer thread.
const EVENT_QUEUE_CAP: usize = 256;
/// Flush buffered `.cast` bytes at least once every `FLUSH_INTERVAL`.
const FLUSH_INTERVAL: Duration = Duration::from_millis(500);
/// Flush early once this many bytes have accumulated in `BufWriter`.
const FLUSH_BYTES_THRESHOLD: usize = 8 * 1024;
/// Default per-recording file size cap (100 MiB).
pub const DEFAULT_MAX_RECORDING_BYTES: u64 = 100 * 1024 * 1024;
/// Max bytes for a single chapter marker label (O(1) per event, well below 1 MiB line cap).
const MAX_MARKER_LEN: usize = 4096;

#[derive(Debug, Clone)]
pub struct CastRecorderConfig {
    pub session_id: SessionId,
    pub path: PathBuf,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub idle_time_limit: Option<f64>,
    pub max_bytes: u64,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastStats {
    pub bytes_written: u64,
    pub max_cols: u16,
    pub max_rows: u16,
    pub duration_ms: u64,
    pub truncated: bool,
    pub failed: bool,
}

enum CastEvent {
    Output {
        elapsed_ms: u64,
        data: Chunk,
    },
    Resize {
        elapsed_ms: u64,
        cols: u16,
        rows: u16,
    },
    Marker {
        elapsed_ms: u64,
        label: String,
    },
    Flush(mpsc::SyncSender<()>),
    Finish,
}

#[derive(Debug)]
struct SharedCounters {
    bytes_written: AtomicU64,
    max_cols: AtomicU16,
    max_rows: AtomicU16,
    duration_ms: AtomicU64,
    truncated: AtomicBool,
    failed: AtomicBool,
    dropped_events: AtomicU64,
}

pub struct CastRecorder {
    path: PathBuf,
    started_at: Instant,
    tx: mpsc::SyncSender<CastEvent>,
    counters: Arc<SharedCounters>,
    _thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for CastRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CastRecorder")
            .field("path", &self.path)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl CastRecorder {
    /// Creates the `.cast` file, writes the asciicast v2 header, and starts
    /// the dedicated writer thread. Blocking file creation is cheap, but async
    /// callers should invoke this inside `spawn_blocking`.
    pub fn start(cfg: CastRecorderConfig) -> Result<Self> {
        if let Some(parent) = cfg.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&cfg.path)?;

        let started_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let header = build_header_line(&cfg, started_unix)?;
        let header_len = u64::try_from(header.len()).unwrap_or(u64::MAX);

        let mut writer = BufWriter::with_capacity(16 * 1024, file);
        writer.write_all(header.as_bytes())?;
        writer.flush()?;

        let counters = Arc::new(SharedCounters {
            bytes_written: AtomicU64::new(header_len),
            max_cols: AtomicU16::new(cfg.initial_cols),
            max_rows: AtomicU16::new(cfg.initial_rows),
            duration_ms: AtomicU64::new(0),
            truncated: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            dropped_events: AtomicU64::new(0),
        });

        let (tx, rx) = mpsc::sync_channel::<CastEvent>(EVENT_QUEUE_CAP);
        let thread_counters = Arc::clone(&counters);
        let id_prefix = &cfg.session_id.as_str()[..8];
        let sid = cfg.session_id.clone();
        let max_bytes = cfg.max_bytes.max(header_len);

        let thread = std::thread::Builder::new()
            .name(format!("cast-rec-{id_prefix}"))
            .spawn(move || {
                run_writer_loop(&sid, writer, &rx, &thread_counters, max_bytes);
            })
            .map_err(|e| SandboxError::StartFailed(format!("cast recorder thread: {e}")))?;

        Ok(Self {
            path: cfg.path,
            started_at: Instant::now(),
            tx,
            counters,
            _thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lock-free snapshot of recording metrics. O(1).
    pub fn stats(&self) -> CastStats {
        CastStats {
            bytes_written: self.counters.bytes_written.load(Ordering::Relaxed),
            max_cols: self.counters.max_cols.load(Ordering::Relaxed),
            max_rows: self.counters.max_rows.load(Ordering::Relaxed),
            duration_ms: self.counters.duration_ms.load(Ordering::Relaxed),
            truncated: self.counters.truncated.load(Ordering::Relaxed),
            failed: self.counters.failed.load(Ordering::Relaxed),
        }
    }

    /// Queues a raw PTY output chunk without blocking. O(1).
    pub fn record_output(&self, data: Chunk) {
        if data.is_empty()
            || self.counters.truncated.load(Ordering::Relaxed)
            || self.counters.failed.load(Ordering::Relaxed)
        {
            return;
        }
        let elapsed_ms = self.elapsed_ms();
        if self
            .tx
            .try_send(CastEvent::Output { elapsed_ms, data })
            .is_err()
        {
            self.counters.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queues a real terminal resize event (`"r"`) and updates peak dimensions. O(1).
    pub fn record_resize(&self, cols: u16, rows: u16) {
        self.counters.max_cols.fetch_max(cols, Ordering::Relaxed);
        self.counters.max_rows.fetch_max(rows, Ordering::Relaxed);
        if self.counters.truncated.load(Ordering::Relaxed)
            || self.counters.failed.load(Ordering::Relaxed)
        {
            return;
        }
        let elapsed_ms = self.elapsed_ms();
        if self
            .tx
            .try_send(CastEvent::Resize {
                elapsed_ms,
                cols,
                rows,
            })
            .is_err()
        {
            self.counters.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queues a sanitized chapter marker (`"m"`). O(1).
    pub fn record_marker(&self, raw_label: &str) {
        if self.counters.truncated.load(Ordering::Relaxed)
            || self.counters.failed.load(Ordering::Relaxed)
        {
            return;
        }
        let label = sanitize_marker(raw_label);
        if label.is_empty() {
            return;
        }
        let elapsed_ms = self.elapsed_ms();
        if self
            .tx
            .try_send(CastEvent::Marker { elapsed_ms, label })
            .is_err()
        {
            self.counters.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Best-effort bounded flush for live replay readers. Call from `spawn_blocking`.
    pub fn flush_blocking(&self, timeout: Duration) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.try_send(CastEvent::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    /// Signals the writer thread to flush remaining UTF-8 bytes and exit. Non-blocking.
    pub fn finish(&self) {
        let _ = self.tx.try_send(CastEvent::Finish);
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Drop for CastRecorder {
    fn drop(&mut self) {
        // Non-blocking: notify writer thread to flush and exit on its own.
        self.finish();
    }
}

fn build_header_line(cfg: &CastRecorderConfig, timestamp: u64) -> Result<String> {
    let mut header = serde_json::Map::new();
    header.insert("version".into(), serde_json::Value::from(2u8));
    header.insert("width".into(), serde_json::Value::from(cfg.initial_cols));
    header.insert("height".into(), serde_json::Value::from(cfg.initial_rows));
    header.insert("timestamp".into(), serde_json::Value::from(timestamp));
    if let Some(idle) = cfg.idle_time_limit
        && idle.is_finite()
        && idle > 0.0
    {
        header.insert("idle_time_limit".into(), serde_json::Value::from(idle));
    }
    if let Some(title) = &cfg.title
        && !title.trim().is_empty()
    {
        header.insert("title".into(), serde_json::Value::from(title.trim()));
    }
    let mut env = serde_json::Map::new();
    env.insert("TERM".into(), serde_json::Value::from("xterm-256color"));
    env.insert("SHELL".into(), serde_json::Value::from("/bin/bash"));
    header.insert("env".into(), serde_json::Value::Object(env));

    let mut line = serde_json::to_string(&serde_json::Value::Object(header))
        .map_err(|e| SandboxError::Config(format!("encode cast header: {e}")))?;
    line.push('\n');
    Ok(line)
}

fn sanitize_marker(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_MARKER_LEN));
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if out.len() + mapped.len_utf8() > MAX_MARKER_LEN {
            break;
        }
        out.push(mapped);
    }
    out.trim().to_owned()
}

/// Incremental UTF-8 decoder that preserves incomplete multi-byte sequences
/// (1..=3 bytes) across arbitrary PTY read boundaries.
#[derive(Default)]
struct Utf8StreamDecoder {
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf8StreamDecoder {
    fn decode_into(&mut self, chunk: &[u8], out: &mut String) {
        out.clear();
        if chunk.is_empty() {
            return;
        }
        // Combine up to 3 stashed bytes with the start of `chunk` so a split
        // multi-byte UTF-8 sequence decodes cleanly without copying the whole chunk.
        let mut slice = chunk;
        if self.pending_len > 0 {
            let mut combined = [0u8; 7];
            combined[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
            let take = slice.len().min(4);
            combined[self.pending_len..self.pending_len + take].copy_from_slice(&slice[..take]);
            let total = self.pending_len + take;
            let prev_pending = self.pending_len;
            self.pending_len = 0;

            match std::str::from_utf8(&combined[..total]) {
                Ok(s) => {
                    out.push_str(s);
                    slice = &slice[take..];
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0
                        && let Ok(s) = std::str::from_utf8(&combined[..valid])
                    {
                        out.push_str(s);
                    }
                    if let Some(err_len) = e.error_len() {
                        out.push('\u{FFFD}');
                        let consumed = valid + err_len;
                        if consumed <= prev_pending {
                            // Remaining bytes are still from `pending` + all of `slice`.
                            let rem = prev_pending - consumed;
                            self.pending[..rem].copy_from_slice(&combined[consumed..prev_pending]);
                            self.pending_len = rem;
                            // Re-run with remaining pending bytes.
                            self.decode_into_tail(slice, out);
                            return;
                        }
                        let consumed_from_slice = consumed - prev_pending;
                        slice = &slice[consumed_from_slice.min(slice.len())..];
                    } else {
                        // Still incomplete; stash remainder (<= 3 bytes).
                        let rem = total - valid;
                        self.pending[..rem].copy_from_slice(&combined[valid..total]);
                        self.pending_len = rem;
                        return;
                    }
                }
            }
        }
        self.decode_into_tail(slice, out);
    }

    fn decode_into_tail(&mut self, mut slice: &[u8], out: &mut String) {
        while !slice.is_empty() {
            match std::str::from_utf8(slice) {
                Ok(s) => {
                    out.push_str(s);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0
                        && let Ok(s) = std::str::from_utf8(&slice[..valid])
                    {
                        out.push_str(s);
                    }
                    if let Some(err_len) = e.error_len() {
                        out.push('\u{FFFD}');
                        slice = &slice[(valid + err_len).min(slice.len())..];
                    } else {
                        let rem = slice.len() - valid;
                        self.pending[..rem].copy_from_slice(&slice[valid..]);
                        self.pending_len = rem;
                        break;
                    }
                }
            }
        }
    }

    fn finish_into(&mut self, out: &mut String) {
        out.clear();
        if self.pending_len > 0 {
            out.push('\u{FFFD}');
            self.pending_len = 0;
        }
    }
}

fn format_event_line(elapsed_ms: u64, kind: &str, payload: &str, buf: &mut String) {
    use std::fmt::Write as _;
    buf.clear();
    let secs = elapsed_ms / 1000;
    let millis = elapsed_ms % 1000;
    let _ = write!(buf, "[{secs}.{millis:03},\"{kind}\",");
    if let Ok(encoded) = serde_json::to_string(payload) {
        buf.push_str(&encoded);
    } else {
        buf.push_str("\"\"");
    }
    buf.push_str("]\n");
}

#[allow(clippy::too_many_lines)]
fn run_writer_loop(
    session_id: &SessionId,
    mut writer: BufWriter<File>,
    rx: &mpsc::Receiver<CastEvent>,
    counters: &Arc<SharedCounters>,
    max_bytes: u64,
) {
    let mut decoder = Utf8StreamDecoder::default();
    let mut text_buf = String::with_capacity(4096);
    let mut line_buf = String::with_capacity(4096);
    let mut unpushed_bytes: usize = 0;
    let mut last_flush = Instant::now();
    let mut last_elapsed_ms: u64 = 0;

    let write_line =
        |writer: &mut BufWriter<File>, line: &str, elapsed_ms: u64, unpushed: &mut usize| -> bool {
            let len = u64::try_from(line.len()).unwrap_or(u64::MAX);
            let cur = counters.bytes_written.load(Ordering::Relaxed);
            if cur.saturating_add(len) > max_bytes {
                counters.truncated.store(true, Ordering::Relaxed);
                let _ = writer.flush();
                *unpushed = 0;
                return false;
            }
            if let Err(e) = writer.write_all(line.as_bytes()) {
                warn!(%session_id, "cast recorder write failed: {e}");
                counters.failed.store(true, Ordering::Relaxed);
                return false;
            }
            counters.bytes_written.fetch_add(len, Ordering::Relaxed);
            counters
                .duration_ms
                .fetch_max(elapsed_ms, Ordering::Relaxed);
            *unpushed = unpushed.saturating_add(line.len());
            true
        };

    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(CastEvent::Output { elapsed_ms, data }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                if counters.truncated.load(Ordering::Relaxed)
                    || counters.failed.load(Ordering::Relaxed)
                {
                    continue;
                }
                decoder.decode_into(&data, &mut text_buf);
                if text_buf.is_empty() {
                    continue;
                }
                format_event_line(elapsed_ms, "o", &text_buf, &mut line_buf);
                write_line(&mut writer, &line_buf, elapsed_ms, &mut unpushed_bytes);
            }
            Ok(CastEvent::Resize {
                elapsed_ms,
                cols,
                rows,
            }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                if counters.truncated.load(Ordering::Relaxed)
                    || counters.failed.load(Ordering::Relaxed)
                {
                    continue;
                }
                let payload = format!("{cols}x{rows}");
                format_event_line(elapsed_ms, "r", &payload, &mut line_buf);
                write_line(&mut writer, &line_buf, elapsed_ms, &mut unpushed_bytes);
            }
            Ok(CastEvent::Marker { elapsed_ms, label }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                if counters.truncated.load(Ordering::Relaxed)
                    || counters.failed.load(Ordering::Relaxed)
                {
                    continue;
                }
                format_event_line(elapsed_ms, "m", &label, &mut line_buf);
                write_line(&mut writer, &line_buf, elapsed_ms, &mut unpushed_bytes);
            }
            Ok(CastEvent::Flush(ack)) => {
                let _ = writer.flush();
                unpushed_bytes = 0;
                last_flush = Instant::now();
                let _ = ack.send(());
            }
            Ok(CastEvent::Finish) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if !counters.truncated.load(Ordering::Relaxed)
                    && !counters.failed.load(Ordering::Relaxed)
                {
                    decoder.finish_into(&mut text_buf);
                    if !text_buf.is_empty() {
                        format_event_line(last_elapsed_ms, "o", &text_buf, &mut line_buf);
                        write_line(&mut writer, &line_buf, last_elapsed_ms, &mut unpushed_bytes);
                    }
                }
                let _ = writer.flush();
                debug!(%session_id, bytes = counters.bytes_written.load(Ordering::Relaxed), "cast recorder closed");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if unpushed_bytes >= FLUSH_BYTES_THRESHOLD
            || (unpushed_bytes > 0 && last_flush.elapsed() >= FLUSH_INTERVAL)
        {
            if let Err(e) = writer.flush() {
                warn!(%session_id, "cast recorder flush failed: {e}");
                counters.failed.store(true, Ordering::Relaxed);
            }
            unpushed_bytes = 0;
            last_flush = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_decoder_reassembles_split_multibyte_chars() {
        let mut dec = Utf8StreamDecoder::default();
        let mut out = String::new();
        // "你好" = [0xE4, 0xBD, 0xA0, 0xE5, 0xA5, 0xBD]
        let bytes = "你好".as_bytes();
        dec.decode_into(&bytes[..2], &mut out);
        assert_eq!(out, "");
        dec.decode_into(&bytes[2..4], &mut out);
        assert_eq!(out, "你");
        dec.decode_into(&bytes[4..], &mut out);
        assert_eq!(out, "好");
    }

    #[test]
    fn records_valid_asciicast_v2_and_tracks_peaks_and_cap() {
        let dir = std::env::temp_dir().join(format!("zc-cast-{}", uuid::Uuid::now_v7().simple()));
        let cast_path = dir.join("test.cast");
        let sid = SessionId::parse("0193a1b2c3d47e8f9a0b1c2d3e4f5a6b").unwrap();

        let rec = CastRecorder::start(CastRecorderConfig {
            session_id: sid,
            path: cast_path.clone(),
            initial_cols: 100,
            initial_rows: 30,
            idle_time_limit: Some(2.0),
            max_bytes: 2048,
            title: Some("demo".into()),
        })
        .unwrap();

        rec.record_output(Arc::from(b"hello ".as_slice()));
        rec.record_resize(140, 45);
        rec.record_marker("run_command (pane 1)");
        rec.record_resize(80, 24);
        rec.flush_blocking(Duration::from_secs(1));

        let stats = rec.stats();
        assert_eq!(stats.max_cols, 140);
        assert_eq!(stats.max_rows, 45);
        assert!(!stats.truncated);
        assert!(!stats.failed);

        // Exceed cap to verify truncation without panic.
        for _ in 0..40 {
            rec.record_output(Arc::from(vec![b'x'; 128]));
        }
        rec.flush_blocking(Duration::from_secs(1));
        assert!(rec.stats().truncated);

        drop(rec);

        let content = std::fs::read_to_string(&cast_path).unwrap();
        let mut lines = content.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(header["version"], 2);
        assert_eq!(header["width"], 100);
        assert_eq!(header["height"], 30);

        let events: Vec<serde_json::Value> =
            lines.map(|l| serde_json::from_str(l).unwrap()).collect();
        assert!(events.iter().any(|e| e[1] == "o" && e[2] == "hello "));
        assert!(events.iter().any(|e| e[1] == "r" && e[2] == "140x45"));
        assert!(
            events
                .iter()
                .any(|e| e[1] == "m" && e[2] == "run_command (pane 1)")
        );
        assert!(events.iter().any(|e| e[1] == "r" && e[2] == "80x24"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn truncates_long_utf8_markers_cleanly() {
        let raw = format!("[shell] {}", "你".repeat(2000));
        let sanitized = sanitize_marker(&raw);
        assert!(sanitized.len() <= MAX_MARKER_LEN);
        assert!(std::str::from_utf8(sanitized.as_bytes()).is_ok());
        assert!(sanitized.starts_with("[shell] "));
    }
}
