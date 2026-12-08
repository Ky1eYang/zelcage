//! Streaming asciicast preprocessing (max-canvas detection + shrink clear-screen
//! injection) and bounded `agg` GIF export pool.
//!
//! Complexity & Concurrency (`AGENTS.md` §2 & §3):
//! - `.cast` scanning/preprocessing streams line-by-line in O(1) memory with a
//!   per-line cap (`MAX_CAST_LINE_BYTES`).
//! - Concurrent `agg` invocations are FIFO-bounded by a `Semaphore` (`MAX_CONCURRENT_EXPORTS`),
//!   guarded by `tokio::time::timeout`, and spawned with `kill_on_drop(true)`.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use protocol::GifExportRequest;
use sandbox_runner::RunnerConfig;
use tokio::process::Command;
use tokio::sync::Semaphore;

const MAX_CONCURRENT_EXPORTS: usize = 2;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CAST_LINE_BYTES: usize = 1024 * 1024;
const MAX_GIF_OUTPUT_BYTES: u64 = 50 * 1024 * 1024;
const DEFAULT_IDLE_TIME_LIMIT: f64 = 2.0;

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("GIF export unavailable: `agg` binary not installed on gateway host")]
    Unavailable,
    #[error("invalid export request: {0}")]
    BadRequest(String),
    #[error("recording file not found")]
    NotFound,
    #[error("GIF export timed out")]
    Timeout,
    #[error("GIF output exceeded maximum allowed size")]
    OutputTooLarge,
    #[error("agg export failed: {0}")]
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ExportedGif {
    pub bytes: Vec<u8>,
    pub max_cols: u16,
    pub max_rows: u16,
}

#[derive(Debug)]
pub struct PreparedCast {
    pub input_path: PathBuf,
    temp_file: Option<PathBuf>,
    pub max_cols: u16,
    pub max_rows: u16,
    pub shrink_clears_injected: usize,
}

impl Drop for PreparedCast {
    fn drop(&mut self) {
        if let Some(tmp) = &self.temp_file {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// Bounded pool for `agg` GIF rendering.
#[derive(Debug, Clone)]
pub struct GifExportPool {
    agg_bin: Option<PathBuf>,
    default_font_family: Option<String>,
    font_dir: Option<PathBuf>,
    permits: Arc<Semaphore>,
}

impl GifExportPool {
    pub fn from_runner_config(cfg: &RunnerConfig) -> Self {
        Self {
            agg_bin: cfg.agg_bin.clone(),
            default_font_family: cfg.agg_font_family.clone(),
            font_dir: cfg.agg_font_dir.clone(),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_EXPORTS)),
        }
    }

    pub fn is_available(&self) -> bool {
        self.agg_bin.is_some()
    }

    /// Streams `.cast` to compute `MAX_COLS x MAX_ROWS` (and optionally injects
    /// `\x1b[2J` on shrink resize events), then runs `agg` with explicit fixed canvas.
    pub async fn export_gif(
        &self,
        cast_path: PathBuf,
        req: GifExportRequest,
    ) -> Result<ExportedGif, ExportError> {
        req.validate()
            .map_err(|e| ExportError::BadRequest(e.to_string()))?;
        let Some(agg_bin) = self.agg_bin.clone() else {
            return Err(ExportError::Unavailable);
        };
        if !tokio::fs::try_exists(&cast_path).await.unwrap_or(false) {
            return Err(ExportError::NotFound);
        }

        let _permit =
            tokio::time::timeout(EXPORT_TIMEOUT, Arc::clone(&self.permits).acquire_owned())
                .await
                .map_err(|_| ExportError::Timeout)?
                .map_err(|_| ExportError::Failed("export pool closed".into()))?;

        let clear_on_shrink = req.clear_on_shrink;
        let prepared = tokio::task::spawn_blocking(move || {
            analyze_and_prepare_cast(&cast_path, clear_on_shrink)
        })
        .await
        .map_err(|e| ExportError::Failed(format!("preprocess join: {e}")))??;

        let out_gif =
            std::env::temp_dir().join(format!("zelcage-gif-{}.gif", uuid::Uuid::now_v7().simple()));
        let _out_guard = TempFileGuard(out_gif.clone());

        let mut cmd = Command::new(&agg_bin);
        cmd.arg("--cols")
            .arg(prepared.max_cols.to_string())
            .arg("--rows")
            .arg(prepared.max_rows.to_string())
            .arg("--idle-time-limit")
            .arg(format!(
                "{:.2}",
                req.idle_time_limit.unwrap_or(DEFAULT_IDLE_TIME_LIMIT)
            ));

        let font_family = req
            .font_family
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.default_font_family.as_deref());
        if let Some(ff) = font_family {
            cmd.arg("--font-family").arg(ff);
        }
        if let Some(dir) = &self.font_dir {
            cmd.arg("--font-dir").arg(dir);
        }
        if let Some(size) = req.font_size {
            cmd.arg("--font-size").arg(size.to_string());
        }
        if let Some(speed) = req.speed {
            cmd.arg("--speed").arg(format!("{speed:.2}"));
        }

        cmd.arg(&prepared.input_path)
            .arg(&out_gif)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::time::timeout(EXPORT_TIMEOUT, cmd.output())
            .await
            .map_err(|_| ExportError::Timeout)?
            .map_err(|e| ExportError::Failed(format!("spawn agg: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg: String = stderr.trim().chars().take(400).collect();
            return Err(ExportError::Failed(format!(
                "exit {}: {}",
                output.status,
                if msg.is_empty() {
                    "unknown error"
                } else {
                    &msg
                }
            )));
        }

        let meta = tokio::fs::metadata(&out_gif)
            .await
            .map_err(|e| ExportError::Failed(format!("stat gif: {e}")))?;
        if meta.len() > MAX_GIF_OUTPUT_BYTES {
            return Err(ExportError::OutputTooLarge);
        }
        let bytes = tokio::fs::read(&out_gif)
            .await
            .map_err(|e| ExportError::Failed(format!("read gif: {e}")))?;

        Ok(ExportedGif {
            bytes,
            max_cols: prepared.max_cols,
            max_rows: prepared.max_rows,
        })
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Streams a `.cast` file in O(1) memory to find global `MAX_COLS x MAX_ROWS`.
/// When `clear_on_shrink` is `true`, writes a preprocessed copy injecting
/// `[ts, "o", "\u001b[2J"]` immediately after every `"r"` event where width or
/// height decreases, preventing stale edge characters from prior larger frames.
pub fn analyze_and_prepare_cast(
    src: &Path,
    clear_on_shrink: bool,
) -> Result<PreparedCast, ExportError> {
    let file = File::open(src).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ExportError::NotFound
        } else {
            ExportError::Failed(format!("open cast: {e}"))
        }
    })?;
    let mut reader = BufReader::with_capacity(32 * 1024, file);
    let mut line_buf = String::new();

    let header_len = read_bounded_line(&mut reader, &mut line_buf)?;
    if header_len == 0 {
        return Err(ExportError::Failed("empty cast file".into()));
    }
    let (init_cols, init_rows) = parse_header_dimensions(&line_buf)?;
    let mut prev_cols = init_cols;
    let mut prev_rows = init_rows;
    let mut max_cols = init_cols;
    let mut max_rows = init_rows;

    let mut temp_path: Option<PathBuf> = None;
    let mut temp_writer: Option<BufWriter<File>> = None;
    if clear_on_shrink {
        let p = std::env::temp_dir().join(format!(
            "zelcage-prep-{}.cast",
            uuid::Uuid::now_v7().simple()
        ));
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&p)
            .map_err(|e| ExportError::Failed(format!("create temp cast: {e}")))?;
        let mut w = BufWriter::with_capacity(32 * 1024, f);
        w.write_all(line_buf.as_bytes())
            .map_err(|e| ExportError::Failed(format!("write temp header: {e}")))?;
        temp_path = Some(p);
        temp_writer = Some(w);
    }

    let mut shrink_clears_injected = 0usize;

    loop {
        let n = read_bounded_line(&mut reader, &mut line_buf)?;
        if n == 0 {
            break;
        }
        if let Some(w) = temp_writer.as_mut() {
            w.write_all(line_buf.as_bytes())
                .map_err(|e| ExportError::Failed(format!("write temp event: {e}")))?;
        }
        if let Some((ts_raw, cols, rows)) = parse_resize_event(&line_buf) {
            max_cols = max_cols.max(cols);
            max_rows = max_rows.max(rows);
            let shrunk = cols < prev_cols || rows < prev_rows;
            prev_cols = cols;
            prev_rows = rows;
            if shrunk && let Some(w) = temp_writer.as_mut() {
                // Preserve exact event timestamp so the clear happens on the same tick.
                let clear_line = format!("[{ts_raw},\"o\",\"\\u001b[2J\"]\n");
                w.write_all(clear_line.as_bytes())
                    .map_err(|e| ExportError::Failed(format!("write shrink clear: {e}")))?;
                shrink_clears_injected += 1;
            }
        }
    }

    if let Some(mut w) = temp_writer {
        w.flush()
            .map_err(|e| ExportError::Failed(format!("flush temp cast: {e}")))?;
    }

    let input_path = temp_path.clone().unwrap_or_else(|| src.to_path_buf());
    Ok(PreparedCast {
        input_path,
        temp_file: temp_path,
        max_cols: max_cols.max(1),
        max_rows: max_rows.max(1),
        shrink_clears_injected,
    })
}

fn read_bounded_line(reader: &mut BufReader<File>, out: &mut String) -> Result<usize, ExportError> {
    out.clear();
    let mut total = 0usize;
    loop {
        let buf = reader
            .fill_buf()
            .map_err(|e| ExportError::Failed(format!("read cast: {e}")))?;
        if buf.is_empty() {
            return Ok(total);
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (buf.len(), false),
        };
        if total + take > MAX_CAST_LINE_BYTES {
            return Err(ExportError::Failed(
                "cast line exceeds 1 MiB safety limit".into(),
            ));
        }
        let piece = std::str::from_utf8(&buf[..take])
            .map_err(|e| ExportError::Failed(format!("invalid UTF-8 in cast: {e}")))?;
        out.push_str(piece);
        reader.consume(take);
        total += take;
        if done {
            return Ok(total);
        }
    }
}

fn parse_header_dimensions(line: &str) -> Result<(u16, u16), ExportError> {
    let v: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|e| ExportError::Failed(format!("invalid cast header JSON: {e}")))?;
    // asciicast v2: {"width": 120, "height": 40, ...}
    if let (Some(w), Some(h)) = (
        v.get("width").and_then(serde_json::Value::as_u64),
        v.get("height").and_then(serde_json::Value::as_u64),
    ) {
        return Ok((
            u16::try_from(w).unwrap_or(120).clamp(1, 1000),
            u16::try_from(h).unwrap_or(40).clamp(1, 1000),
        ));
    }
    // asciicast v3: {"term": {"cols": 120, "rows": 40}, ...}
    if let Some(term) = v.get("term")
        && let (Some(c), Some(r)) = (
            term.get("cols").and_then(serde_json::Value::as_u64),
            term.get("rows").and_then(serde_json::Value::as_u64),
        )
    {
        return Ok((
            u16::try_from(c).unwrap_or(120).clamp(1, 1000),
            u16::try_from(r).unwrap_or(40).clamp(1, 1000),
        ));
    }
    Ok((120, 40))
}

/// Parses `[ts, "r", "COLSxROWS"]`, returning `(raw_ts_token, cols, rows)`.
fn parse_resize_event(line: &str) -> Option<(String, u16, u16)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || !trimmed.contains("\"r\"") {
        return None;
    }
    let arr: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let items = arr.as_array()?;
    if items.len() < 3 || items[1].as_str() != Some("r") {
        return None;
    }
    let dims = items[2].as_str()?;
    let (c_str, r_str) = dims.split_once('x')?;
    let cols = c_str.parse::<u16>().ok()?.clamp(1, 1000);
    let rows = r_str.parse::<u16>().ok()?.clamp(1, 1000);
    let ts_raw = items[0].to_string();
    Some((ts_raw, cols, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_max_canvas_and_injects_clear_only_on_shrink() {
        let dir = std::env::temp_dir().join(format!("zc-prep-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sample.cast");
        let cast = concat!(
            "{\"version\":2,\"width\":100,\"height\":30,\"timestamp\":1700000000}\n",
            "[0.100,\"o\",\"hello\"]\n",
            "[0.500,\"r\",\"160x48\"]\n",
            "[1.000,\"o\",\"big\"]\n",
            "[1.500,\"r\",\"90x25\"]\n",
            "[2.000,\"o\",\"small\"]\n",
        );
        std::fs::write(&src, cast).unwrap();

        let plain = analyze_and_prepare_cast(&src, false).unwrap();
        assert_eq!(plain.max_cols, 160);
        assert_eq!(plain.max_rows, 48);
        assert_eq!(plain.shrink_clears_injected, 0);
        assert_eq!(plain.input_path, src);

        let cleared = analyze_and_prepare_cast(&src, true).unwrap();
        assert_eq!(cleared.max_cols, 160);
        assert_eq!(cleared.max_rows, 48);
        assert_eq!(cleared.shrink_clears_injected, 1);
        let content = std::fs::read_to_string(&cleared.input_path).unwrap();
        assert!(content.contains("[1.5,\"o\",\"\\u001b[2J\"]"));
        assert!(!content.contains("[0.5,\"o\",\"\\u001b[2J\"]"));

        drop(cleared);
        let _ = std::fs::remove_dir_all(dir);
    }
}
