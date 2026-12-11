//! Native outer-PTY asciicast v2 (NDJSON `.cast`) recorder with bounded
//! sliding-window retention (4-segment rolling ring + `vt100` keyframe restore).
//!
//! Designed for `AGENTS.md` §2.1 & §3 compliance:
//! - Constant resources per session: 1 bounded `sync_channel`, 1 dedicated writer thread,
//!   and 1 fixed-size `vt100::Parser` (0 scrollback) for keyframe snapshots.
//! - Producers (`AnchorClient` reader thread, resize, MCP markers) use non-blocking
//!   `try_send` so slow disks can never back-pressure the PTY or async runtime.
//! - Hard per-recording byte budget (`max_bytes`) is partitioned into `RING_SEGMENTS` (4)
//!   rolling segments: exceeding the budget unlinks the oldest segment in O(1) while
//!   emitting a compact VT screen-restore keyframe at each new segment boundary so
//!   replay always preserves the latest window with intact colors/layout and timestamps
//!   rebased cleanly from `0.000`.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::num::NonZeroU16;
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
/// Number of rolling segments partitioning `max_bytes`.
const RING_SEGMENTS: usize = 4;
/// Minimum per-segment byte cap so small test budgets still exercise rollover cleanly.
const MIN_SEGMENT_BYTES: u64 = 512;
/// Max bytes for a single chapter marker label (O(1) per event, well below 1 MiB line cap).
const MAX_MARKER_LEN: usize = 4096;
/// Max bytes accepted per line during segment stitching.
const MAX_STITCH_LINE_BYTES: usize = 2 * 1024 * 1024;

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
    /// `true` once the rolling window has dropped at least one oldest segment.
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
    Finish(Option<mpsc::SyncSender<()>>),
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
        let max_bytes = cfg
            .max_bytes
            .max(header_len.saturating_add(MIN_SEGMENT_BYTES));
        let path_clone = cfg.path.clone();
        let initial_cols = cfg.initial_cols;
        let initial_rows = cfg.initial_rows;

        let thread = std::thread::Builder::new()
            .name(format!("cast-rec-{id_prefix}"))
            .spawn(move || {
                let mut ring = RollingCastWriter::new(
                    path_clone,
                    header,
                    writer,
                    initial_cols,
                    initial_rows,
                    max_bytes,
                );
                run_writer_loop(&sid, &mut ring, &rx, &thread_counters);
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
        if data.is_empty() || self.counters.failed.load(Ordering::Relaxed) {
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
        if self.counters.failed.load(Ordering::Relaxed) {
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
        if self.counters.failed.load(Ordering::Relaxed) {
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

    /// Best-effort bounded flush (and segment stitch if rolling) for live replay readers.
    /// Call from `spawn_blocking`.
    pub fn flush_blocking(&self, timeout: Duration) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.try_send(CastEvent::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    /// Signals the writer thread to flush, finalize/stitch segments, clean up temp dir, and exit.
    /// Non-blocking.
    pub fn finish(&self) {
        let _ = self.tx.try_send(CastEvent::Finish(None));
    }

    /// Signals finish and waits up to `timeout` for finalization. Call from `spawn_blocking`.
    pub fn finish_blocking(&self, timeout: Duration) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(CastEvent::Finish(Some(ack_tx))).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Drop for CastRecorder {
    fn drop(&mut self) {
        // Non-blocking: notify writer thread to flush, stitch, clean up segments, and exit.
        self.finish();
    }
}

struct SegmentMeta {
    path: PathBuf,
    bytes: u64,
    payload_bytes: u64,
    first_elapsed_ms: Option<u64>,
    has_header: bool,
    is_primary_path: bool,
}

struct RollingCastWriter {
    primary_path: PathBuf,
    segs_dir: PathBuf,
    header_line: String,
    header_len: u64,
    seg_cap: u64,
    next_seq: u64,
    segments: VecDeque<SegmentMeta>,
    writer: BufWriter<File>,
    vt: vt100::Parser,
    cur_cols: u16,
    cur_rows: u16,
    initial_cols: u16,
    initial_rows: u16,
    unpushed_bytes: usize,
    dirty_stitch: bool,
}

impl RollingCastWriter {
    fn new(
        primary_path: PathBuf,
        header_line: String,
        writer: BufWriter<File>,
        initial_cols: u16,
        initial_rows: u16,
        max_bytes: u64,
    ) -> Self {
        let header_len = u64::try_from(header_line.len()).unwrap_or(0);
        let seg_cap = (max_bytes / RING_SEGMENTS as u64).max(MIN_SEGMENT_BYTES);
        let segs_dir = segments_dir_for(&primary_path);
        let mut segments = VecDeque::with_capacity(RING_SEGMENTS + 1);
        segments.push_back(SegmentMeta {
            path: primary_path.clone(),
            bytes: header_len,
            payload_bytes: 0,
            first_elapsed_ms: None,
            has_header: true,
            is_primary_path: true,
        });
        let cols_nz = NonZeroU16::new(initial_cols).unwrap_or(NonZeroU16::MIN);
        let rows_nz = NonZeroU16::new(initial_rows).unwrap_or(NonZeroU16::MIN);
        Self {
            primary_path,
            segs_dir,
            header_line,
            header_len,
            seg_cap,
            next_seq: 1,
            segments,
            writer,
            vt: vt100::Parser::new(rows_nz, cols_nz, 0),
            cur_cols: cols_nz.get(),
            cur_rows: rows_nz.get(),
            initial_cols: cols_nz.get(),
            initial_rows: rows_nz.get(),
            unpushed_bytes: 0,
            dirty_stitch: false,
        }
    }

    fn feed_vt_output(&mut self, bytes: &[u8]) {
        self.vt.process(bytes);
    }

    fn feed_vt_resize(&mut self, cols: u16, rows: u16) {
        let c = NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN);
        let r = NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN);
        self.cur_cols = c.get();
        self.cur_rows = r.get();
        self.vt.set_size(r, c);
    }

    fn write_event(
        &mut self,
        session_id: &SessionId,
        elapsed_ms: u64,
        line: &str,
        counters: &Arc<SharedCounters>,
    ) {
        let len = u64::try_from(line.len()).unwrap_or(u64::MAX);
        let (cur_seg_bytes, cur_payload_bytes) = self
            .segments
            .back()
            .map_or((0, 0), |s| (s.bytes, s.payload_bytes));
        // Require at least one non-keyframe payload event in the current segment before
        // rolling over so a large keyframe never triggers rollover-on-every-event thrashing.
        if cur_payload_bytes > 0
            && cur_seg_bytes.saturating_add(len) > self.seg_cap
            && !self.roll_segment(session_id, elapsed_ms, counters)
        {
            return;
        }
        self.write_raw_line(session_id, elapsed_ms, line, counters, true);
    }

    fn write_raw_line(
        &mut self,
        session_id: &SessionId,
        elapsed_ms: u64,
        line: &str,
        counters: &Arc<SharedCounters>,
        is_payload: bool,
    ) {
        let len = u64::try_from(line.len()).unwrap_or(u64::MAX);
        if let Err(e) = self.writer.write_all(line.as_bytes()) {
            warn!(%session_id, "cast recorder write failed: {e}");
            counters.failed.store(true, Ordering::Relaxed);
            return;
        }
        if let Some(seg) = self.segments.back_mut() {
            seg.bytes = seg.bytes.saturating_add(len);
            if is_payload {
                seg.payload_bytes = seg.payload_bytes.saturating_add(len);
            }
            if seg.first_elapsed_ms.is_none() {
                seg.first_elapsed_ms = Some(elapsed_ms);
            }
        }
        self.unpushed_bytes = self.unpushed_bytes.saturating_add(line.len());
        if self.segments.len() > 1 || self.dirty_stitch {
            self.dirty_stitch = true;
        }
        self.sync_counters(elapsed_ms, counters);
    }

    fn roll_segment(
        &mut self,
        session_id: &SessionId,
        elapsed_ms: u64,
        counters: &Arc<SharedCounters>,
    ) -> bool {
        if let Err(e) = self.writer.flush() {
            warn!(%session_id, "cast recorder flush before rollover failed: {e}");
            counters.failed.store(true, Ordering::Relaxed);
            return false;
        }
        self.unpushed_bytes = 0;

        if let Err(e) = std::fs::create_dir_all(&self.segs_dir) {
            warn!(%session_id, "create cast segments dir failed: {e}");
            counters.failed.store(true, Ordering::Relaxed);
            return false;
        }

        // Detach segment 0 from `primary_path` into `segs_dir` on first rollover using O(1)
        // hard_link (with copy fallback) so repeated `materialize()` calls never re-read stitched output.
        if let Some(first) = self.segments.front_mut()
            && first.is_primary_path
        {
            let seg0_path = self.segs_dir.join("seg-000000.ndjson");
            let _ = std::fs::remove_file(&seg0_path);
            if std::fs::hard_link(&first.path, &seg0_path).is_err()
                && let Err(e) = std::fs::copy(&first.path, &seg0_path)
            {
                warn!(%session_id, "detach initial cast segment failed: {e}");
                counters.failed.store(true, Ordering::Relaxed);
                return false;
            }
            first.path = seg0_path;
            first.is_primary_path = false;
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let seg_path = self.segs_dir.join(format!("seg-{seq:06}.ndjson"));
        let file = match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&seg_path)
        {
            Ok(f) => f,
            Err(e) => {
                warn!(%session_id, "open new cast segment failed: {e}");
                counters.failed.store(true, Ordering::Relaxed);
                return false;
            }
        };

        self.writer = BufWriter::with_capacity(16 * 1024, file);
        self.segments.push_back(SegmentMeta {
            path: seg_path,
            bytes: 0,
            payload_bytes: 0,
            first_elapsed_ms: Some(elapsed_ms),
            has_header: false,
            is_primary_path: false,
        });
        self.dirty_stitch = true;

        // Evict oldest segment(s) in O(1) when ring exceeds RING_SEGMENTS.
        while self.segments.len() > RING_SEGMENTS {
            if let Some(oldest) = self.segments.pop_front() {
                if !oldest.is_primary_path {
                    let _ = std::fs::remove_file(&oldest.path);
                }
                counters.truncated.store(true, Ordering::Relaxed);
            }
        }

        // Emit compact VT keyframe at the start of the new segment (representing screen
        // state BEFORE the triggering event) so replay retains accurate colors and layout.
        let mut kf_line = String::with_capacity(2048);
        if self.cur_cols != self.initial_cols || self.cur_rows != self.initial_rows {
            let dim = format!("{}x{}", self.cur_cols, self.cur_rows);
            format_event_line(elapsed_ms, "r", &dim, &mut kf_line);
            self.write_raw_line(session_id, elapsed_ms, &kf_line, counters, false);
        }
        let state_str = self.vt.screen().state_formatted();
        if !state_str.is_empty() {
            let mut snapshot = String::with_capacity(state_str.len() + 16);
            snapshot.push_str("\x1b[2J\x1b[H");
            snapshot.push_str(&state_str);
            format_event_line(elapsed_ms, "o", &snapshot, &mut kf_line);
            self.write_raw_line(session_id, elapsed_ms, &kf_line, counters, false);
        }
        true
    }

    fn sync_counters(&self, last_elapsed_ms: u64, counters: &Arc<SharedCounters>) {
        let total: u64 = self
            .segments
            .iter()
            .map(|s| s.bytes)
            .fold(0u64, u64::saturating_add);
        let approx = if self.segments.front().is_some_and(|s| s.has_header) {
            total
        } else {
            total.saturating_add(self.header_len)
        };
        counters.bytes_written.store(approx, Ordering::Relaxed);

        let base_ms = self.window_base_ms();
        let window_dur = last_elapsed_ms.saturating_sub(base_ms);
        counters.duration_ms.store(window_dur, Ordering::Relaxed);
    }

    fn window_base_ms(&self) -> u64 {
        // Keep base_ms == 0 until segment 0 (which carries the initial header) is evicted.
        if self.segments.front().is_some_and(|s| s.has_header) {
            0
        } else {
            self.segments
                .front()
                .and_then(|s| s.first_elapsed_ms)
                .unwrap_or(0)
        }
    }

    fn flush_buffer(&mut self, session_id: &SessionId, counters: &Arc<SharedCounters>) {
        if let Err(e) = self.writer.flush() {
            warn!(%session_id, "cast recorder flush failed: {e}");
            counters.failed.store(true, Ordering::Relaxed);
        }
        self.unpushed_bytes = 0;
    }

    /// Atomically materializes all surviving segments into `self.primary_path`
    /// with timestamps rebased to start at `0.000`. Returns `true` on success.
    /// Note: peak transient disk usage during stitch is up to ~2-3x `max_bytes` until rename completes.
    fn materialize(&mut self, session_id: &SessionId, counters: &Arc<SharedCounters>) -> bool {
        self.flush_buffer(session_id, counters);
        if !self.dirty_stitch {
            return true;
        }
        let tmp_path = self.primary_path.with_extension("cast.tmp");
        let out_file = match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)
        {
            Ok(f) => f,
            Err(e) => {
                warn!(%session_id, "open stitch temp cast failed: {e}");
                counters.failed.store(true, Ordering::Relaxed);
                return false;
            }
        };

        let mut out = BufWriter::with_capacity(32 * 1024, out_file);
        if out.write_all(self.header_line.as_bytes()).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            counters.failed.store(true, Ordering::Relaxed);
            return false;
        }
        let mut written: u64 = self.header_len;
        let base_ms = self.window_base_ms();
        let mut raw_line = String::with_capacity(4096);
        let mut rebased_line = String::with_capacity(4096);

        for seg in &self.segments {
            let Ok(f) = File::open(&seg.path) else {
                continue;
            };
            let mut reader = BufReader::with_capacity(32 * 1024, f);
            let mut is_first = true;
            loop {
                raw_line.clear();
                match reader.read_line(&mut raw_line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if is_first && seg.has_header {
                            is_first = false;
                            continue;
                        }
                        is_first = false;
                        if raw_line.len() > MAX_STITCH_LINE_BYTES || !raw_line.ends_with('\n') {
                            continue;
                        }
                        let to_write = if base_ms == 0 {
                            raw_line.as_str()
                        } else if rebase_event_line(&raw_line, base_ms, &mut rebased_line) {
                            rebased_line.as_str()
                        } else {
                            continue;
                        };
                        if out.write_all(to_write.as_bytes()).is_err() {
                            let _ = std::fs::remove_file(&tmp_path);
                            counters.failed.store(true, Ordering::Relaxed);
                            return false;
                        }
                        written =
                            written.saturating_add(u64::try_from(to_write.len()).unwrap_or(0));
                    }
                }
            }
        }

        if out.flush().is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            counters.failed.store(true, Ordering::Relaxed);
            return false;
        }
        drop(out);

        if let Err(e) = std::fs::rename(&tmp_path, &self.primary_path) {
            warn!(%session_id, "atomic rename stitched cast failed: {e}");
            let _ = std::fs::remove_file(&tmp_path);
            counters.failed.store(true, Ordering::Relaxed);
            return false;
        }
        counters.bytes_written.store(written, Ordering::Relaxed);
        self.dirty_stitch = false;
        true
    }

    fn cleanup_segments_dir(&self) {
        if self.segs_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.segs_dir);
        }
    }
}

fn segments_dir_for(cast_path: &Path) -> PathBuf {
    let mut os = cast_path.as_os_str().to_os_string();
    os.push(".segs");
    PathBuf::from(os)
}

/// Rebases `[secs.mmm,...` by subtracting `base_ms` in O(1) without JSON parsing.
fn rebase_event_line(line: &str, base_ms: u64, out: &mut String) -> bool {
    use std::fmt::Write as _;
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some(comma) = rest.find(',') else {
        return false;
    };
    let ts_str = rest[..comma].trim();
    let elapsed_ms = if let Some((secs_s, frac_s)) = ts_str.split_once('.') {
        let Ok(secs) = secs_s.parse::<u64>() else {
            return false;
        };
        let millis = parse_millis_fraction(frac_s);
        secs.saturating_mul(1000).saturating_add(millis)
    } else {
        let Ok(secs) = ts_str.parse::<u64>() else {
            return false;
        };
        secs.saturating_mul(1000)
    };
    let rebased = elapsed_ms.saturating_sub(base_ms);
    out.clear();
    let _ = write!(
        out,
        "[{}.{:03}{}",
        rebased / 1000,
        rebased % 1000,
        &rest[comma..]
    );
    true
}

fn parse_millis_fraction(frac: &str) -> u64 {
    let bytes = frac.as_bytes();
    let mut val = 0u64;
    for i in 0..3 {
        let digit = bytes
            .get(i)
            .copied()
            .filter(u8::is_ascii_digit)
            .map_or(0, |b| u64::from(b - b'0'));
        val = val * 10 + digit;
    }
    val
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
                            let rem = prev_pending - consumed;
                            self.pending[..rem].copy_from_slice(&combined[consumed..prev_pending]);
                            self.pending_len = rem;
                            self.decode_into_tail(slice, out);
                            return;
                        }
                        let consumed_from_slice = consumed - prev_pending;
                        slice = &slice[consumed_from_slice.min(slice.len())..];
                    } else {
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
                        slice = &slice[valid + err_len..];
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

fn run_writer_loop(
    session_id: &SessionId,
    ring: &mut RollingCastWriter,
    rx: &mpsc::Receiver<CastEvent>,
    counters: &Arc<SharedCounters>,
) {
    let mut decoder = Utf8StreamDecoder::default();
    let mut text_buf = String::with_capacity(4096);
    let mut line_buf = String::with_capacity(4096);
    let mut last_flush = Instant::now();
    let mut last_elapsed_ms: u64 = 0;

    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(CastEvent::Output { elapsed_ms, data }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                let ts = last_elapsed_ms;
                if counters.failed.load(Ordering::Relaxed) {
                    continue;
                }
                decoder.decode_into(&data, &mut text_buf);
                if !text_buf.is_empty() {
                    format_event_line(ts, "o", &text_buf, &mut line_buf);
                    // Write BEFORE feeding VT so a segment rollover keyframe captures pre-event state
                    // and never duplicates the triggering output chunk.
                    ring.write_event(session_id, ts, &line_buf, counters);
                }
                ring.feed_vt_output(&data);
            }
            Ok(CastEvent::Resize {
                elapsed_ms,
                cols,
                rows,
            }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                let ts = last_elapsed_ms;
                if counters.failed.load(Ordering::Relaxed) {
                    continue;
                }
                let payload = format!("{cols}x{rows}");
                format_event_line(ts, "r", &payload, &mut line_buf);
                ring.write_event(session_id, ts, &line_buf, counters);
                ring.feed_vt_resize(cols, rows);
            }
            Ok(CastEvent::Marker { elapsed_ms, label }) => {
                last_elapsed_ms = last_elapsed_ms.max(elapsed_ms);
                let ts = last_elapsed_ms;
                if counters.failed.load(Ordering::Relaxed) {
                    continue;
                }
                format_event_line(ts, "m", &label, &mut line_buf);
                ring.write_event(session_id, ts, &line_buf, counters);
            }
            Ok(CastEvent::Flush(ack)) => {
                let _ = ring.materialize(session_id, counters);
                last_flush = Instant::now();
                let _ = ack.send(());
            }
            Ok(CastEvent::Finish(ack)) => {
                finalize_ring(
                    session_id,
                    ring,
                    &mut decoder,
                    &mut text_buf,
                    &mut line_buf,
                    last_elapsed_ms,
                    counters,
                );
                if let Some(tx) = ack {
                    let _ = tx.send(());
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                finalize_ring(
                    session_id,
                    ring,
                    &mut decoder,
                    &mut text_buf,
                    &mut line_buf,
                    last_elapsed_ms,
                    counters,
                );
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if ring.unpushed_bytes >= FLUSH_BYTES_THRESHOLD
            || (ring.unpushed_bytes > 0 && last_flush.elapsed() >= FLUSH_INTERVAL)
        {
            ring.flush_buffer(session_id, counters);
            last_flush = Instant::now();
        }
    }
}

fn finalize_ring(
    session_id: &SessionId,
    ring: &mut RollingCastWriter,
    decoder: &mut Utf8StreamDecoder,
    text_buf: &mut String,
    line_buf: &mut String,
    last_elapsed_ms: u64,
    counters: &Arc<SharedCounters>,
) {
    if !counters.failed.load(Ordering::Relaxed) {
        decoder.finish_into(text_buf);
        if !text_buf.is_empty() {
            format_event_line(last_elapsed_ms, "o", text_buf, line_buf);
            ring.write_event(session_id, last_elapsed_ms, line_buf, counters);
        }
    }
    if ring.materialize(session_id, counters) {
        ring.cleanup_segments_dir();
    }
    debug!(
        %session_id,
        bytes = counters.bytes_written.load(Ordering::Relaxed),
        rolled = counters.truncated.load(Ordering::Relaxed),
        "cast recorder closed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_decoder_reassembles_split_multibyte_chars() {
        let mut dec = Utf8StreamDecoder::default();
        let mut out = String::new();
        let bytes = "你好".as_bytes();
        dec.decode_into(&bytes[..2], &mut out);
        assert_eq!(out, "");
        dec.decode_into(&bytes[2..4], &mut out);
        assert_eq!(out, "你");
        dec.decode_into(&bytes[4..], &mut out);
        assert_eq!(out, "好");
    }

    #[test]
    fn records_valid_asciicast_v2_and_rolls_window_keeping_latest() {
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

        rec.record_output(Arc::from(b"EARLY_PREFIX_DROPPED\r\n".as_slice()));
        rec.record_resize(140, 45);
        rec.record_marker("run_command (pane 1)");
        rec.flush_blocking(Duration::from_secs(1));

        let stats = rec.stats();
        assert_eq!(stats.max_cols, 140);
        assert_eq!(stats.max_rows, 45);
        assert!(!stats.truncated);
        assert!(!stats.failed);

        // Push well beyond 2048 bytes so oldest segments are dropped and latest is retained.
        for i in 0..45 {
            let line = format!("chunk-{i:02}-{} \r\n", "x".repeat(90));
            rec.record_output(Arc::from(line.into_bytes()));
        }
        rec.record_output(Arc::from(b"LATEST_TAIL_MARKER\r\n".as_slice()));
        rec.finish_blocking(Duration::from_secs(2));

        let final_stats = rec.stats();
        assert!(
            final_stats.truncated,
            "rolling window should mark truncated=true"
        );
        assert!(!final_stats.failed);
        assert!(
            !segments_dir_for(&cast_path).exists(),
            "segments dir must be cleaned up on finish"
        );

        let content = std::fs::read_to_string(&cast_path).unwrap();
        let mut lines = content.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(header["version"], 2);
        assert_eq!(header["width"], 100);
        assert_eq!(header["height"], 30);

        let events: Vec<serde_json::Value> =
            lines.map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_ne!(events.len(), 0);
        // First event timestamp must be rebased to 0.0.
        assert_eq!(events[0][0].as_f64(), Some(0.0));
        // Latest tail output MUST be preserved even after exceeding max_bytes!
        assert!(
            events.iter().any(|e| e[1] == "o"
                && e[2]
                    .as_str()
                    .is_some_and(|s| s.contains("LATEST_TAIL_MARKER"))),
            "latest output must be retained in rolling window"
        );
        // Earliest dropped prefix should no longer be the opening raw event.
        assert!(
            !events
                .iter()
                .any(|e| e[1] == "o" && e[2].as_str() == Some("EARLY_PREFIX_DROPPED\r\n")),
            "earliest segment must have been evicted"
        );
        // Timestamps must be monotonic non-decreasing.
        let mut prev_t = 0.0;
        for ev in &events {
            let t = ev[0].as_f64().unwrap();
            assert!(t >= prev_t, "timestamps must be monotonic: {t} < {prev_t}");
            prev_t = t;
        }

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
