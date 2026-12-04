//! `zelcage-sandbox-init`: PID-namespace-local supervisor executed by bwrap.
//!
//! 1. Becomes a child subreaper so the daemonized zellij server re-parents to us.
//! 2. Applies an irreversible Landlock ruleset.
//! 3. Runs `zellij attach --create-background <session>`.
//! 4. Prints the READY line and then blocks in `wait()` until every descendant
//!    has exited (event-driven, no polling), so bwrap keeps the namespace alive
//!    exactly as long as the zellij server lives.
//!
//! This is a dedicated single-purpose process: blocking calls are fine here.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::Parser;
use rustix::io::Errno;
use rustix::process::{WaitOptions, getpid, set_child_subreaper, wait};
use sandbox_runner::landlock_rules;
use sandbox_runner::runner::READY_LINE;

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
    /// Disable Landlock (debugging only).
    #[arg(long)]
    no_landlock: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    protocol::SessionId::parse(&args.session).map_or_else(
        |e| {
            eprintln!("zelcage-init: {e}");
            ExitCode::from(2)
        },
        |_| run(&args),
    )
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

    let status = Command::new(&args.zellij)
        .arg("--config")
        .arg(&args.config)
        .arg("--layout")
        .arg(&args.layout)
        .args(["attach", "--create-background", &args.session])
        .status();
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
