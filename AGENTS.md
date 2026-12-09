# AGENTS.md — zelcage (Zellij Sandbox & MCP/Web Orchestration Platform)

This file defines the **mandatory engineering standards** for all AI agents and human contributors working in this repository. Read it before making changes; if another document conflicts with this file, `AGENTS.md` takes precedence (product milestones and history live in `docs/ROADMAP.md`).

---

## 1. Repository Overview

| Path | Package Name | Role |
| --- | --- | --- |
| `crates/protocol` | `zelcage-protocol` (`lib: protocol`) | Shared DTOs, newtype IDs, and JSON Schemas (`serde` + `schemars`), **no IO, no async** |
| `crates/sandbox-runner` | `zelcage-sandbox-runner` (`lib: sandbox_runner`) | cgroup v2 (`systemd-run --user --scope`) + `bwrap` + Landlock, restricted egress proxy, PTY encoding transcoder, headless Zellij lifecycle |
| `crates/zellij-bridge-plugin` | `zelcage-zellij-bridge-plugin` (`bin: zellij-bridge-plugin`) | Headless `wasm32-wasip1` background plugin providing topology and focus-free targeted writes over `zellij pipe` |
| `crates/term-render` | `zelcage-term-render` (`lib: term_render`) | ANSI grid parsing → PNG/WebP + plain-text preview (pure CPU, synchronous API) |
| `crates/gateway` | `zelcage` (`lib: gateway`, `bins: zelcage, zelcage-sandbox-init`) | `axum` + `tokio`, `rmcp` Streamable HTTP (`/mcp`), auth, SQLite registry, PTY bridge, Wait engine, unified `build.rs` bundler |
| `web/` | `zelcage-web` | React 19 + TypeScript + `@xterm/xterm` + Tailwind CSS v4 |

Control plane (Gateway, outside sandbox) and execution plane (Zellij Server, inside sandbox) are **strictly separated**: `1 Session = 1 isolated Zellij Server = 1 Socket directory = 1 systemd scope`.

### Common Commands

```bash
cargo fmt --all
# Fast Rust-only checks (skip build.rs WASM/init/web bundling)
ZELCAGE_SKIP_BUNDLE=1 cargo clippy --workspace --all-targets -- -D warnings
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace
# WASM plugin (host build compiles pure logic only; zellij-tile links only on wasm)
cargo clippy -p zelcage-zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings
# Unified bundled release build (bundles WASM and web/dist into OUT_DIR, compiles zelcage + zelcage-sandbox-init)
cargo build --release -p zelcage
# Linux sandbox & MCP E2E tests (requires bwrap / systemd --user / zellij / Landlock)
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace -- --ignored --test-threads=1
# Frontend
cd web && pnpm install && pnpm lint && pnpm typecheck && pnpm build
```

All checks above must pass with **zero warnings** before committing.

---

## 2. Complexity Red Lines (Highest Priority)

### 2.1 Incremental Resource Cost: O(1)

Any operation occurring continuously over time/events (a PTY output frame, plugin event, MCP call, WS message, or polling tick) must have **O(1)** incremental memory, CPU, file descriptors, task count, and lock hold time (independent of session count N, history length, or total output volume).

- **All buffers must be bounded**: PTY output, scrollback history, logs, and event queues must use fixed-capacity ring buffers (`VecDeque` + cap / bounded `tokio::sync::broadcast` / `mpsc::channel(cap)`). **Forbidden**: `unbounded_channel`, unbounded `Vec::push`, unbounded `String` growth.
- **Incremental processing, never full recomputation**: Wait engine `idle` detection uses last-change timestamp + generation counter (never full-screen diffing per frame); `regex` matching operates only on **new lines + a bounded overlap window**, never re-scanning full scrollback.
- **Constant per-session overhead**: Each session spawns a constant number of resident tasks (e.g., 1 PTY reader, 1 cgroup sampler). Never spawn uncollected per-request or per-subscriber tasks.
- **Slow consumers degrade/drop**: Slow WS clients or MCP waiters drop/resync (`broadcast::RecvError::Lagged` triggers a fresh full snapshot) rather than backpressuring producers unboundedly.
- **ID allocation**: Use monotonic counters or UUID v7; never scan existing collections for free IDs.

### 2.2 Lookup & Scan Complexity: O(log N) or Better

Lookup paths must use indexes targeting **O(1)** (hash) or **O(log N)** (ordered structures):

- **Session registry**: In-memory `HashMap<SessionId, Arc<SessionHandle>>` (or sharded map). Never linearly scan a `Vec`.
- **Topology cache (plugin)**: `BTreeMap<TabId, BTreeMap<PaneId, PaneInfo>>` + `HashMap<PaneId, TabId>` reverse index so `pane_id` lookup is O(1) / O(log N).
- **SQLite**: Every `WHERE` / `ORDER BY` column must be indexed (primary key or `CREATE INDEX`). List APIs must use **keyset pagination** (`WHERE id > ? LIMIT ?`); large `OFFSET` and unbounded queries are forbidden.
- **Expirations / timeouts**: Use `tokio::time` timers, `DelayQueue`, or `BinaryHeap`; never periodically scan entire tables for expired items.
- **Full-enumeration endpoints** (e.g., listing sessions, `get_topology`): Output is inherently O(N), so enforce pagination or hard caps, and **never hold a global lock** during enumeration (clone `Arc` snapshots, release lock, then format).
- Document time/space complexity for new data structures or queries in PR descriptions.

---

## 3. Async & Concurrency Standards (Deadlock / Starvation / Leaks)

### 3.1 Locking

- **Never hold synchronous locks across `.await`** (`std::sync::Mutex` / `parking_lot`). `clippy::await_holding_lock` and `clippy::await_holding_refcell_ref` are set to `deny`.
- Prefer **message passing (actor model)** over shared mutable state: one actor task owns mutable session state; callers communicate over bounded `mpsc` + `oneshot`.
- When acquiring multiple locks, follow the **strict global lock order**: `Registry` → `Session` → `Pane` (document in code comments; reverse order is forbidden).
- Critical sections perform only O(1) in-memory work: **never** perform IO, spawn processes, invoke `zellij pipe`, query SQLite, or send on potentially blocking channels while holding a lock.
- Use `tokio::sync::Mutex` only when a lock genuinely must be held across `.await`, and document why.

### 3.2 Blocking & Starvation

- **No blocking calls in async contexts**: synchronous file IO, `std::process::Command::output()`, blocking `portable-pty` reads/writes, CPU-heavy rendering (`term-render`), or `std::thread::sleep`. Offload to `tokio::task::spawn_blocking` or dedicated threads gated by a `Semaphore` (default render concurrency ≤ CPU cores).
- Use `tokio::process::Command` with `.kill_on_drop(true)`.
- Long loops (e.g., parsing large ANSI chunks) must yield periodically via `tokio::task::yield_now()` or run on blocking threads.
- **Fairness**: Gate shared cross-session resources (render pool, SQLite pool, `zellij pipe` calls) with FIFO `tokio::sync::Semaphore`; cap per-session concurrency so one session cannot starve others.

### 3.3 Timeouts, Cancellation & Backpressure

- **Every external interaction must have a timeout**: `zellij pipe`, child processes, SQLite, outbound HTTP, and Wait engine (`timeout_ms` default `10000`, hard cap `120000`) via `tokio::time::timeout`.
- Code must be **cancel-safe**: use only cancel-safe futures in `tokio::select!`; client disconnects / MCP cancellations must drop and clean up waiters and temporary resources.
- Manage background tasks with `tokio_util::task::TaskTracker` + `CancellationToken` for graceful shutdown; fire-and-forget `tokio::spawn` without an owner is forbidden.
- Observe and log `JoinHandle` panics (never swallow silently).
- Channels are always bounded; senders use `try_send` (drop/coalesce) or timed `send`. Never block sending upstream from inside an actor (circular wait → deadlock).

### 3.4 Process & Resource Lifecycle

- Session teardown must be **idempotent** in order: mark `Closing` → stop scope / write `cgroup.kill` → wait for exit (with timeout) → remove Socket & net dirs → update registry. Acceptance: zero orphan processes, zero leftover sockets, zero leaked fds.
- Use RAII (`Drop`) as a safety net, but never block or `.await` inside `Drop`; send async cleanup requests to a cleanup actor if needed.

---

## 4. Rust Standards (Edition 2024 / Latest Stable)

- `edition = "2024"`, `rust-version` pinned in `[workspace.package]`; centralize dependency versions in `[workspace.dependencies]` and reference via `xxx.workspace = true`.
- Workspace lints: `unsafe_code = "forbid"` (individual crates needing it must justify with `// SAFETY:`), `clippy::all` & `clippy::pedantic` warn, `clippy::unwrap_used` & `expect_used` deny in non-test code, `await_holding_lock` deny.
- Error handling: `thiserror` typed error enums in library crates; `anyhow` allowed at binary/boundary layers. Map external HTTP/MCP errors to structured responses **without leaking sensitive host paths**.
- Use native `async fn` in traits / `impl Trait` returns (avoid `async-trait` unless `dyn` dispatch is required), `let-else`, and `if let` chains.
- Logging: `tracing` + `tracing-subscriber` with `#[tracing::instrument(skip_all, fields(session_id))]`; never log tokens or secret user input.
- Newtype IDs (`SessionId`, `TabId`, `PaneId`); never pass raw `String`/`u32` across module boundaries.
- Validate all inputs at boundaries (schemars constraints + explicit `validate()`); internal code trusts validated types.
- Security: always pass arguments via `Command::arg` arrays (**never** interpolate user input into `sh -c`); canonicalize paths and verify containment under allowed root directories.
- Tests: colocate unit tests in `#[cfg(test)]`; mark integration tests requiring `bwrap`/`systemd`/`zellij` with `#[ignore]`.

---

## 5. React / Frontend Standards (React 19 + TypeScript Strict)

- Build: Vite + `pnpm`; `tsconfig` enables `strict`, `noUncheckedIndexedAccess`, and `exactOptionalPropertyTypes`.
- Function components + Hooks only; follow React 19 idioms (`ref` as a regular prop, no `forwardRef`); remain React Compiler compatible (no render-time side effects or prop/state mutation).
- Server state via TanStack Query; avoid hand-rolled `useEffect + fetch` races. Any required `useEffect` must clean up and honor `AbortController`.
- `xterm.js`: create one `Terminal` per terminal view, `dispose()` all addons and WebSockets on unmount; throttle `ResizeObserver`; reconnect with bounded jittered exponential backoff and request full redraw on reconnect.
- Obey §2 incrementally: pipe WS output directly to `terminal.write(chunk)` (never accumulate terminal output in React state); paginate/virtualize Dashboard lists; keep metric polling ≥ 1s.
- Styling: Tailwind CSS v4; lint with `oxlint --deny-warnings`; format with Prettier; typecheck with TypeScript 7 (`tsc -b`).
- Code-split heavy dependencies (`xterm.js`) via route `lazy()`; component files export only components (Fast Refresh).
- Pass WS auth via subprotocol (`Sec-WebSocket-Protocol`) or initial frame—never in loggable URL query strings.

---

## 6. Product Hard Constraints

- MCP exposes **no `attach` tool**; every tool addresses targets statelessly via `session_id` (+ `tab_id` / `pane_id`).
- `snapshot` and `screenshot` are **strictly read-only** with **no `resize` parameter**; they never alter viewport dimensions or steal focus.
- Plugin writes must use `PaneId`-targeted APIs (`write_chars_to_pane_id` / `write_to_pane_id`); **moving human focus is forbidden**.
- **Anchor client**: In Zellij ≥ 0.46, plugin instances bind to connected clients. Each session must maintain exactly one Gateway-owned PTY `zellij attach` client (`sandbox_runner::AnchorClient`) that keeps the background plugin alive, defines the viewport size, and feeds the Web terminal & recorder. Never attach transiently per request.
- Pre-grant plugin permissions via `~/.cache/zellij/permissions.kdl` (keyed by bare plugin path, not `file:` URL) so interactive permission prompts never appear.
- `run_command` defaults to `capture_exit_code: false`.
- Every wait mode is bounded by `timeout_ms` and returns `SnapshotData` + `elapsed_ms` in the same response.
- Host sensitive directories (`~/.ssh`, `~/.aws`, etc.) are never visible inside sandboxes. Default network mode is `host`, with `restricted_egress` (proxy + CIDR/host-IP guardrails + isolated `/etc`) and `disabled` (`--unshare-net`) available per gateway or per session.
- `build.rs` in `crates/gateway` must strictly write only inside `OUT_DIR` (never mutating `web/dist/` or outer `target/`).

---

## 7. Agent Workflow & Version Governance

1. Before editing, read relevant crate `lib.rs` docs and this file; verify Zellij plugin API signatures directly against the `zellij-tile` version locked in `Cargo.lock`.
2. Commit in small steps with `fmt`, `clippy -D warnings`, and `test` passing at each step.
3. Add new dependencies to `[workspace.dependencies]`, favoring actively maintained crates without gratuitous `unsafe`.
4. If a requirement cannot satisfy §2 or §3, document the reason and upper bound inline with `// COMPLEXITY:` or `// CONCURRENCY:` and highlight it in the PR.

### 7.1 Versioning Policy (PATCH vs. MINOR)

- **Incremental updates (`PATCH + 1`)**: Each completed feature increment, bug fix, or UX improvement bumps **PATCH + 1** (e.g., `0.2.1` → `0.2.2`) across all authoritative locations: `Cargo.toml` (`[workspace.package].version`), `web/package.json` (`version`), `README.md`, `docs/README_zh.md`, and `crates/gateway/skills/*/SKILL.md`.
- **Major phase transitions (`MINOR + 1`)**: Never bump MINOR without completing a full milestone rollover (**review + de-entropy**: archive/clean temporary plans, summarize PATCH changes into `docs/ROADMAP.md` and `CHANGELOG.md`) and receiving explicit maintainer approval (`0.2.x` → `0.3.0`).
