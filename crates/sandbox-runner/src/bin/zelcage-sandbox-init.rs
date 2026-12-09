//! Thin entrypoint for `zelcage-sandbox-init` (see `sandbox_runner::init_bin`).

fn main() -> std::process::ExitCode {
    sandbox_runner::init_bin::main()
}
