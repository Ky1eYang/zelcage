#!/usr/bin/env bash
# Stages prebuilt architecture-independent assets (WASM plugin + Web UI) into
# `crates/gateway/assets/` so `cargo package` / `cargo publish -p zelcage` creates
# a self-contained crates.io tarball (< 3 MiB) without needing pnpm or wasm32-wasip1
# on end-user machines running `cargo install zelcage`.
#
# Run `scripts/stage-crate-assets.sh --clean` after publishing to remove staged files.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ASSETS_DIR="$ROOT/crates/gateway/assets"

if [[ "${1:-}" == "--clean" ]]; then
  rm -rf "$ASSETS_DIR"
  echo "Cleaned $ASSETS_DIR"
  exit 0
fi

mkdir -p "$ASSETS_DIR"

echo "==> Building zellij-bridge-plugin (wasm32-wasip1, release-wasm)"
cargo build \
  --manifest-path "$ROOT/Cargo.toml" \
  -p zelcage-zellij-bridge-plugin \
  --target wasm32-wasip1 \
  --profile release-wasm

cp "$ROOT/target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm" \
   "$ASSETS_DIR/zellij-bridge-plugin.wasm"

echo "==> Building web frontend into $ASSETS_DIR/web"
if [[ ! -d "$ROOT/web/node_modules" ]]; then
  pnpm --dir "$ROOT/web" install --frozen-lockfile
fi
pnpm --dir "$ROOT/web" exec vite build --outDir "$ASSETS_DIR/web" --emptyOutDir

echo "==> Staged crate assets:"
du -sh "$ASSETS_DIR" "$ASSETS_DIR/zellij-bridge-plugin.wasm" "$ASSETS_DIR/web"
