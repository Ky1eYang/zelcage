//! Wait engine primitives and driver (Phase 2).
//!
//! Both trackers do O(1) work per output event (amortised over the bytes of
//! that event) and never rescan history:
//! - [`IdleTracker`]: generation counter + last-change instant.
//! - [`IncrementalMatcher`]: regex over *new* complete lines plus a bounded
//!   overlap window of the previous `k` lines (for multi-line patterns).

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use protocol::{WaitConfig, WaitMode, WaitStatus};
use regex::{Regex, RegexBuilder};
use sandbox_runner::zellij_ctl::{PaneRenderEvent, PaneSubscription};
use tokio::time::Instant;

/// Max compiled regex state-machine size (bytes) — keeps compilation O(1).
const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// Overlap lines retained by [`IncrementalMatcher`] for multi-line matches.
const DEFAULT_OVERLAP_LINES: usize = 4;

/// Detects "no screen change for `idle`" without comparing screens.
#[derive(Debug, Clone)]
pub struct IdleTracker {
    generation: u64,
    last_change: Instant,
}

impl IdleTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            generation: 0,
            last_change: now,
        }
    }

    /// Records an output event. O(1).
    pub fn touch(&mut self, now: Instant) {
        self.generation = self.generation.wrapping_add(1);
        self.last_change = now;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Instant at which the pane becomes idle if nothing else happens.
    pub fn idle_deadline(&self, idle: Duration) -> Instant {
        self.last_change + idle
    }

    pub fn is_idle(&self, now: Instant, idle: Duration) -> bool {
        now >= self.idle_deadline(idle)
    }
}

/// Max bytes buffered for an unterminated trailing line.
const MAX_PARTIAL: usize = 8 * 1024;

/// Incremental regex matcher over a line stream.
#[derive(Debug)]
pub struct IncrementalMatcher {
    re: Regex,
    overlap: VecDeque<String>,
    overlap_lines: usize,
    partial: String,
}

impl IncrementalMatcher {
    /// `overlap_lines` = how many previous lines are re-examined with new ones.
    pub fn new(re: Regex, overlap_lines: usize) -> Self {
        Self {
            re,
            overlap: VecDeque::with_capacity(overlap_lines + 1),
            overlap_lines,
            partial: String::new(),
        }
    }

    /// Feeds newly arrived (ANSI-stripped) text. Returns `true` on match.
    /// Cost: O(|chunk| + overlap window), independent of total history.
    pub fn feed(&mut self, chunk: &str) -> bool {
        self.partial.push_str(chunk);
        let mut matched = false;
        while let Some(pos) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=pos).collect();
            let line = line.trim_end_matches(['\n', '\r']).to_owned();
            if self.push_line(line) {
                matched = true;
            }
        }
        if self.partial.len() > MAX_PARTIAL {
            // COMPLEXITY: keep only the tail of a runaway line (bounded memory).
            let cut = self.partial.len() - MAX_PARTIAL;
            let cut = (cut..self.partial.len())
                .find(|&i| self.partial.is_char_boundary(i))
                .unwrap_or(self.partial.len());
            self.partial.drain(..cut);
        }
        // Prompts usually have no trailing newline: also test the partial line.
        matched || (!self.partial.is_empty() && self.re.is_match(&self.partial))
    }

    /// Feeds discrete viewport lines (already split per row) with a bounded
    /// overlap window. Cost: O(|lines| + overlap window).
    pub fn feed_lines(&mut self, lines: &[String]) -> bool {
        let mut matched = false;
        for line in lines {
            if self.push_line(line.clone()) {
                matched = true;
            }
        }
        matched
    }

    fn push_line(&mut self, line: String) -> bool {
        let single = self.re.is_match(&line);
        self.overlap.push_back(line);
        if self.overlap.len() > self.overlap_lines + 1 {
            self.overlap.pop_front();
        }
        if single {
            return true;
        }
        let window = self
            .overlap
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        self.re.is_match(&window)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WaitError {
    #[error("invalid wait configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid regex: {0}")]
    InvalidRegex(String),
    #[error("pane stream error: {0}")]
    Stream(String),
}

/// One update emitted by a [`PaneStream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneFrame {
    pub lines: Vec<String>,
    pub is_initial: bool,
    pub closed: bool,
}

/// Abstract stream of pane render updates (implemented by `zellij subscribe`
/// in production and by an `mpsc` mock in unit tests).
pub trait PaneStream: Send {
    fn next_frame(&mut self) -> impl Future<Output = Result<Option<PaneFrame>, WaitError>> + Send;
}

/// Production [`PaneStream`] backed by `zellij subscribe --format json`.
#[derive(Debug)]
pub struct ZellijPaneStream {
    sub: PaneSubscription,
}

impl ZellijPaneStream {
    pub fn new(sub: PaneSubscription) -> Self {
        Self { sub }
    }
}

impl PaneStream for ZellijPaneStream {
    async fn next_frame(&mut self) -> Result<Option<PaneFrame>, WaitError> {
        loop {
            match self.sub.next_update().await {
                Ok(None) => return Ok(None),
                Ok(Some(PaneRenderEvent::PaneUpdate {
                    is_initial,
                    viewport,
                    ..
                })) => {
                    return Ok(Some(PaneFrame {
                        lines: viewport,
                        is_initial,
                        closed: false,
                    }));
                }
                Ok(Some(PaneRenderEvent::PaneClosed {})) => {
                    return Ok(Some(PaneFrame {
                        lines: Vec::new(),
                        is_initial: false,
                        closed: true,
                    }));
                }
                Ok(Some(PaneRenderEvent::Other)) => {}
                Err(e) => return Err(WaitError::Stream(e.to_string())),
            }
        }
    }
}

/// Outcome returned by [`run_wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitOutcome {
    pub status: WaitStatus,
    pub elapsed_ms: u64,
}

/// Runs the unified wait engine against `stream` under `cfg.timeout_ms`.
///
/// - When `check_initial` is `true` (e.g. `wait_for`), `WaitMode::Regex` tests
///   the initial frame (`is_initial == true`) as well as subsequent updates.
/// - When `check_initial` is `false` (e.g. `send_input` / `run_command`), the
///   initial frame establishes the baseline viewport and is not matched as new
///   output.
pub async fn run_wait<S: PaneStream>(
    cfg: &WaitConfig,
    mut stream: Option<S>,
    check_initial: bool,
    started_at: Instant,
) -> Result<WaitOutcome, WaitError> {
    cfg.validate()
        .map_err(|e| WaitError::InvalidConfig(e.to_string()))?;

    let hard_timeout = Duration::from_millis(u64::from(cfg.timeout_ms));
    let hard_deadline = started_at + hard_timeout;

    match cfg.mode {
        WaitMode::None => Ok(WaitOutcome {
            status: WaitStatus::None,
            elapsed_ms: elapsed_ms(started_at),
        }),
        WaitMode::FixedMs => {
            let fixed = Duration::from_millis(u64::from(cfg.fixed_ms.unwrap_or(0)));
            let target = started_at + fixed;
            if target <= hard_deadline {
                tokio::time::sleep_until(target).await;
                Ok(WaitOutcome {
                    status: WaitStatus::Completed,
                    elapsed_ms: elapsed_ms(started_at),
                })
            } else {
                tokio::time::sleep_until(hard_deadline).await;
                Ok(WaitOutcome {
                    status: WaitStatus::Timeout,
                    elapsed_ms: elapsed_ms(started_at),
                })
            }
        }
        WaitMode::Idle => {
            let idle = Duration::from_millis(u64::from(cfg.idle_ms));
            let Some(stream) = stream.as_mut() else {
                return Err(WaitError::Stream(
                    "pane stream required for idle mode".into(),
                ));
            };
            run_idle(stream, idle, hard_deadline, started_at).await
        }
        WaitMode::Regex => {
            let pattern = cfg
                .regex
                .as_deref()
                .ok_or_else(|| WaitError::InvalidConfig("regex missing".into()))?;
            let re = RegexBuilder::new(pattern)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| WaitError::InvalidRegex(e.to_string()))?;
            let Some(stream) = stream.as_mut() else {
                return Err(WaitError::Stream(
                    "pane stream required for regex mode".into(),
                ));
            };
            run_regex(stream, re, check_initial, hard_deadline, started_at).await
        }
    }
}

async fn run_idle<S: PaneStream>(
    stream: &mut S,
    idle: Duration,
    hard_deadline: Instant,
    started_at: Instant,
) -> Result<WaitOutcome, WaitError> {
    let mut tracker = IdleTracker::new(Instant::now());
    let hard_sleep = tokio::time::sleep_until(hard_deadline);
    tokio::pin!(hard_sleep);

    let idle_sleep = tokio::time::sleep_until(tracker.idle_deadline(idle));
    tokio::pin!(idle_sleep);

    loop {
        tokio::select! {
            biased;
            () = &mut hard_sleep => {
                return Ok(WaitOutcome {
                    status: WaitStatus::Timeout,
                    elapsed_ms: elapsed_ms(started_at),
                });
            }
            () = &mut idle_sleep => {
                return Ok(WaitOutcome {
                    status: WaitStatus::Idle,
                    elapsed_ms: elapsed_ms(started_at),
                });
            }
            frame = stream.next_frame() => {
                match frame? {
                    Some(f) if f.closed => {
                        return Ok(WaitOutcome {
                            status: WaitStatus::Idle,
                            elapsed_ms: elapsed_ms(started_at),
                        });
                    }
                    Some(f) if !f.is_initial => {
                        tracker.touch(Instant::now());
                        idle_sleep.as_mut().reset(tracker.idle_deadline(idle));
                    }
                    Some(_) => {}
                    None => {
                        return Ok(WaitOutcome {
                            status: WaitStatus::Idle,
                            elapsed_ms: elapsed_ms(started_at),
                        });
                    }
                }
            }
        }
    }
}

async fn run_regex<S: PaneStream>(
    stream: &mut S,
    re: Regex,
    check_initial: bool,
    hard_deadline: Instant,
    started_at: Instant,
) -> Result<WaitOutcome, WaitError> {
    let mut matcher = IncrementalMatcher::new(re, DEFAULT_OVERLAP_LINES);
    let mut prev_rows: Vec<String> = Vec::new();
    let hard_sleep = tokio::time::sleep_until(hard_deadline);
    tokio::pin!(hard_sleep);

    loop {
        tokio::select! {
            biased;
            () = &mut hard_sleep => {
                return Ok(WaitOutcome {
                    status: WaitStatus::Timeout,
                    elapsed_ms: elapsed_ms(started_at),
                });
            }
            frame = stream.next_frame() => {
                match frame? {
                    Some(f) if f.closed => {
                        return Ok(WaitOutcome {
                            status: WaitStatus::Timeout,
                            elapsed_ms: elapsed_ms(started_at),
                        });
                    }
                    Some(f) => {
                        let curr = normalize_rows(&f.lines);
                        if f.is_initial && !check_initial {
                            prev_rows = curr;
                            continue;
                        }
                        let found = feed_viewport_delta(&mut matcher, &prev_rows, &curr);
                        prev_rows = curr;
                        if found {
                            return Ok(WaitOutcome {
                                status: WaitStatus::Matched,
                                elapsed_ms: elapsed_ms(started_at),
                            });
                        }
                    }
                    None => {
                        return Ok(WaitOutcome {
                            status: WaitStatus::Timeout,
                            elapsed_ms: elapsed_ms(started_at),
                        });
                    }
                }
            }
        }
    }
}

fn normalize_rows(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = lines.iter().map(|s| s.trim_end().to_owned()).collect();
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// Feeds only the newly added, scrolled-in, or modified rows relative to
/// `prev_rows` into `matcher`. Because `prev_rows` and `curr_rows` are bounded
/// by the viewport height (`<= 120` rows), this never scans scrollback.
fn feed_viewport_delta(matcher: &mut IncrementalMatcher, prev: &[String], curr: &[String]) -> bool {
    if curr.is_empty() {
        return false;
    }
    if prev.is_empty() {
        return matcher.feed_lines(curr);
    }

    // 1. Common prefix (unchanged top rows).
    let prefix = prev
        .iter()
        .zip(curr.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if prefix > 0 {
        return matcher.feed_lines(&curr[prefix..]);
    }

    // 2. Scroll detection: largest suffix of `prev` matching prefix of `curr`.
    let max_overlap = prev.len().min(curr.len());
    for overlap in (1..=max_overlap).rev() {
        if prev[prev.len() - overlap..] == curr[..overlap] {
            return matcher.feed_lines(&curr[overlap..]);
        }
    }

    // 3. No common prefix or scroll overlap: feed `curr` (bounded by rows).
    matcher.feed_lines(curr)
}

fn elapsed_ms(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_deadline_moves_with_output() {
        let t0 = Instant::now();
        let mut t = IdleTracker::new(t0);
        let idle = Duration::from_millis(500);
        assert!(!t.is_idle(t0 + Duration::from_millis(100), idle));
        t.touch(t0 + Duration::from_millis(400));
        assert!(!t.is_idle(t0 + Duration::from_millis(600), idle));
        assert!(t.is_idle(t0 + Duration::from_millis(900), idle));
        assert_eq!(t.generation(), 1);
    }

    #[test]
    fn matches_across_chunks_and_partial_prompt() {
        let mut m = IncrementalMatcher::new(Regex::new(r"done\nexit=0").unwrap(), 2);
        assert!(!m.feed("work...\ndo"));
        assert!(!m.feed("ne\n"));
        assert!(m.feed("exit=0\n"));

        let mut p = IncrementalMatcher::new(Regex::new(r"\$ $").unwrap(), 0);
        assert!(p.feed("output\nuser@host $ "));
    }

    #[test]
    fn overlap_window_is_bounded() {
        let mut m = IncrementalMatcher::new(Regex::new("never").unwrap(), 3);
        for i in 0..10_000 {
            m.feed(&format!("line {i}\n"));
        }
        assert!(m.overlap.len() <= 4);
    }
}
