#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use gateway::wait::{PaneFrame, PaneStream, WaitError, run_wait};
use protocol::{WaitConfig, WaitMode, WaitStatus};
use tokio::sync::mpsc;
use tokio::time::Instant;

struct MockStream {
    rx: mpsc::Receiver<PaneFrame>,
}

impl PaneStream for MockStream {
    async fn next_frame(&mut self) -> Result<Option<PaneFrame>, WaitError> {
        Ok(self.rx.recv().await)
    }
}

#[tokio::test]
async fn mode_none_returns_immediately() {
    let cfg = WaitConfig {
        mode: WaitMode::None,
        ..WaitConfig::default()
    };
    let out = run_wait::<MockStream>(&cfg, None, false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::None);
    assert!(out.elapsed_ms < 100);
}

#[tokio::test]
async fn mode_fixed_ms_sleeps_then_completes() {
    let cfg = WaitConfig {
        mode: WaitMode::FixedMs,
        fixed_ms: Some(120),
        timeout_ms: 2000,
        ..WaitConfig::default()
    };
    let out = run_wait::<MockStream>(&cfg, None, false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Completed);
    assert!(out.elapsed_ms >= 100 && out.elapsed_ms < 1000);
}

#[tokio::test]
async fn mode_fixed_ms_clamped_by_timeout_ms() {
    let cfg = WaitConfig {
        mode: WaitMode::FixedMs,
        fixed_ms: Some(5000),
        timeout_ms: 500,
        ..WaitConfig::default()
    };
    let out = run_wait::<MockStream>(&cfg, None, false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Timeout);
    assert!(out.elapsed_ms >= 450 && out.elapsed_ms < 1200);
}

#[tokio::test]
async fn mode_idle_resets_on_output_then_resolves() {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let _ = tx
            .send(PaneFrame {
                lines: vec!["$".into()],
                is_initial: true,
                closed: false,
            })
            .await;
        for i in 0..3 {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = tx
                .send(PaneFrame {
                    lines: vec![format!("step {i}")],
                    is_initial: false,
                    closed: false,
                })
                .await;
        }
        // Keep sender alive so channel closure doesn't short-circuit idle.
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let cfg = WaitConfig {
        mode: WaitMode::Idle,
        idle_ms: 200,
        timeout_ms: 3000,
        ..WaitConfig::default()
    };
    let out = run_wait(&cfg, Some(MockStream { rx }), false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Idle);
    // ~3*80 + 200 = ~440ms
    assert!(
        out.elapsed_ms >= 380 && out.elapsed_ms < 1500,
        "elapsed={}",
        out.elapsed_ms
    );
}

#[tokio::test]
async fn mode_regex_skips_initial_when_requested_and_matches_new_output() {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        // Initial viewport already contains "READY" from an old command.
        let _ = tx
            .send(PaneFrame {
                lines: vec!["old READY".into(), "$ ".into()],
                is_initial: true,
                closed: false,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = tx
            .send(PaneFrame {
                lines: vec!["old READY".into(), "$ cmd".into(), "working...".into()],
                is_initial: false,
                closed: false,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = tx
            .send(PaneFrame {
                lines: vec![
                    "old READY".into(),
                    "$ cmd".into(),
                    "working...".into(),
                    "NEW_DONE: 42".into(),
                ],
                is_initial: false,
                closed: false,
            })
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let cfg = WaitConfig {
        mode: WaitMode::Regex,
        regex: Some(r"READY|NEW_DONE: \d+".into()),
        timeout_ms: 3000,
        ..WaitConfig::default()
    };
    // With check_initial = false, "old READY" must NOT cause premature match.
    let out = run_wait(&cfg, Some(MockStream { rx }), false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Matched);
    assert!(
        out.elapsed_ms >= 100,
        "must wait for new output, elapsed={}",
        out.elapsed_ms
    );
}

#[tokio::test]
async fn mode_regex_check_initial_matches_existing_prompt() {
    let (tx, rx) = mpsc::channel(8);
    let _ = tx
        .send(PaneFrame {
            lines: vec!["Continue? [y/n]".into()],
            is_initial: true,
            closed: false,
        })
        .await;

    let cfg = WaitConfig {
        mode: WaitMode::Regex,
        regex: Some(r"Continue\? \[y/n\]".into()),
        timeout_ms: 2000,
        ..WaitConfig::default()
    };
    let out = run_wait(&cfg, Some(MockStream { rx }), true, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Matched);
    assert!(out.elapsed_ms < 200);
}

#[tokio::test]
async fn never_ending_stream_respects_hard_timeout() {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut i = 0u64;
        loop {
            i += 1;
            if tx
                .send(PaneFrame {
                    lines: vec![format!("tick {i}")],
                    is_initial: false,
                    closed: false,
                })
                .await
                .is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });

    let cfg = WaitConfig {
        mode: WaitMode::Idle,
        idle_ms: 300,
        timeout_ms: 550,
        ..WaitConfig::default()
    };
    let out = run_wait(&cfg, Some(MockStream { rx }), false, Instant::now())
        .await
        .unwrap();
    assert_eq!(out.status, WaitStatus::Timeout);
    assert!(out.elapsed_ms >= 500 && out.elapsed_ms < 1200);
}
