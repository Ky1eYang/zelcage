## Summary

<!-- Describe what this PR changes and why. -->

## Complexity & Concurrency Notes

<!-- Required by AGENTS.md §2 & §3 for new data structures, buffers, locks, or SQL queries. -->
- Incremental memory/CPU/fd cost: O(1) / N/A
- Lookup/query complexity: O(1) / O(log N) / N/A
- Lock / blocking IO impact: None / describe

## Checklist

- [ ] `cargo fmt --all --check` passes
- [ ] `ZELCAGE_SKIP_BUNDLE=1 cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace` passes
- [ ] `cargo clippy -p zelcage-zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings` passes
- [ ] `cd web && pnpm lint && pnpm typecheck && pnpm build` passes (if `web/` touched)
- [ ] `cargo build --release -p zelcage-gateway` passes (if packaging or assets touched)
- [ ] Documentation / `THIRD_PARTY_NOTICES.md` updated if needed
