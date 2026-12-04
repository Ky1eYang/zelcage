//! Wait engine primitives (Phase 2).
//!
//! Both trackers do O(1) work per output event (amortised over the bytes of
//! that event) and never rescan history:
//! - [`IdleTracker`]: generation counter + last-change instant.
//! - [`IncrementalMatcher`]: regex over *new* complete lines plus a bounded
//!   overlap window of the previous `k` lines (for multi-line patterns).

use std::collections::VecDeque;
use std::time::Duration;

use regex::Regex;
use tokio::time::Instant;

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
            self.overlap.push_back(line);
            if self.overlap.len() > self.overlap_lines + 1 {
                self.overlap.pop_front();
            }
            if !matched {
                let window = self
                    .overlap
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\n");
                matched = self.re.is_match(&window);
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
