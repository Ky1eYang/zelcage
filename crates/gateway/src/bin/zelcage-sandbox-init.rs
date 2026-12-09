//! Thin entrypoint for `zelcage-sandbox-init` shipped alongside `zelcage`
//! so `cargo install zelcage` installs both binaries together on any Linux arch.

fn main() -> std::process::ExitCode {
    sandbox_runner::init_bin::main()
}
