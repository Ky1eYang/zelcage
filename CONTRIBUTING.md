# Contributing to zelcage

Thank you for your interest in contributing to **zelcage**!

Before opening a pull request, please read [AGENTS.md](AGENTS.md) — it documents the repository's mandatory engineering standards (O(1) incremental resource bounds, async/concurrency rules, Rust Edition 2024 lints, React 19 / TypeScript strict rules, and product hard constraints).

---

## Development Setup

1. **Verify host Linux sandbox prerequisites** (optional for pure unit tests, required for Linux E2E tests):
   ```bash
   bash scripts/preflight.sh
   ```
2. **Install Rust toolchain & WASM target** (pinned in [rust-toolchain.toml](rust-toolchain.toml)):
   ```bash
   rustup target add wasm32-wasip1
   ```
3. **Install frontend dependencies**:
   ```bash
   cd web && pnpm install
   ```

---

## Local Verification Commands

All checks must pass with **zero warnings** before submitting a PR:

```bash
# Rust formatting
cargo fmt --all --check

# Fast Rust clippy & unit tests (skips build.rs WASM/init/web bundling)
ZELCAGE_SKIP_BUNDLE=1 cargo clippy --workspace --all-targets -- -D warnings
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace

# WASM bridge plugin clippy
cargo clippy -p zelcage-zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings

# Frontend checks
cd web && pnpm lint && pnpm typecheck && pnpm build

# Full single-binary release build (verifies build.rs bundling)
cargo build --release -p zelcage-gateway
```

If your Linux host supports `bwrap`, `systemd --user`, Landlock, and `zellij >= 0.46`, you can also run the ignored sandbox & MCP E2E tests:

```bash
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace -- --ignored --test-threads=1
```

---

## Pull Request Guidelines

- Keep PRs focused and small.
- For any new data structure, buffer, or SQL query, note its time and space complexity in the PR description (see [AGENTS.md §2](AGENTS.md)).
- Do not introduce `unsafe`, `unwrap()`, `expect()`, or unbounded channels/buffers in production code.
- If adding a new dependency, add it to `[workspace.dependencies]` in `Cargo.toml` and verify its license is compatible with `MIT OR Apache-2.0` (updating [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) if additional disclosure is required).
- By submitting a contribution, you agree that it is dual-licensed under **MIT OR Apache-2.0**.
