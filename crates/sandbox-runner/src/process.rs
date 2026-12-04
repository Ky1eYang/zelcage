//! Bounded, cancel-safe external command execution.

use std::ffi::OsStr;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::{Result, SandboxError};

/// Max stderr bytes retained for error messages.
const STDERR_CAP: u64 = 4 * 1024;

#[derive(Debug)]
pub struct Output {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Reads at most `cap` bytes, then drains (and discards) the rest so the child
/// never blocks on a full pipe. Memory: O(cap).
async fn read_capped<R: AsyncRead + Unpin>(mut r: R, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    (&mut r).take(cap).read_to_end(&mut buf).await?;
    tokio::io::copy(&mut r, &mut tokio::io::sink()).await?;
    Ok(buf)
}

/// Runs `cmd` with a hard timeout and bounded output capture.
///
/// CONCURRENCY: `kill_on_drop(true)` makes this cancel-safe: dropping the
/// future (timeout, client disconnect) kills the child.
pub async fn run_bounded(
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    stdout_cap: u64,
) -> Result<Output> {
    let desc = describe(&cmd);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdin_pipe = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SandboxError::StartFailed("stdout not captured".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SandboxError::StartFailed("stderr not captured".into()))?;

    let work = async move {
        let feed = async move {
            if let (Some(mut pipe), Some(data)) = (stdin_pipe, stdin) {
                use tokio::io::AsyncWriteExt;
                pipe.write_all(&data).await?;
                pipe.shutdown().await?;
            }
            std::io::Result::Ok(())
        };
        let (stdin_res, out_buf, err_buf, status) = tokio::join!(
            feed,
            read_capped(stdout, stdout_cap),
            read_capped(stderr, STDERR_CAP),
            child.wait()
        );
        stdin_res?;
        std::io::Result::Ok(Output {
            status: status?,
            stdout: out_buf?,
            stderr: String::from_utf8_lossy(&err_buf?).into_owned(),
        })
    };
    let out = tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| SandboxError::Timeout(timeout))??;
    if !out.status.success() {
        return Err(SandboxError::CommandFailed {
            cmd: desc,
            status: out.status.to_string(),
            stderr: out.stderr.trim().to_owned(),
        });
    }
    Ok(out)
}

fn describe(cmd: &Command) -> String {
    let std = cmd.as_std();
    let prog = std.get_program();
    let first = std.get_args().next().unwrap_or_else(|| OsStr::new(""));
    format!("{} {}", prog.to_string_lossy(), first.to_string_lossy())
}
