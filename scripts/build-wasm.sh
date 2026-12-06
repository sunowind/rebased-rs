#!/usr/bin/env bash
# Build crates/rebased-merge-wasm into web/src/wasm/pkg via wasm-pack (--target web).
#
#   bash scripts/build-wasm.sh          release build (default, used by Vite/Tauri build)
#   bash scripts/build-wasm.sh --dev    faster dev build (used by Vite/Tauri dev)

set -euo pipefail

cd "$(dirname "$0")/.."
repo_root="$(pwd)"

profile="--release"
if [[ "${1:-}" == "--dev" ]]; then
  profile="--dev"
elif [[ "${1:-}" == "--release" || $# -eq 0 ]]; then
  profile="--release"
else
  echo "usage: $0 [--dev|--release]" >&2
  exit 2
fi

if ! command -v wasm-pack >/dev/null 2>&1; then
  echo "error: wasm-pack not found on PATH. Install via: brew install wasm-pack (or cargo install wasm-pack)" >&2
  exit 1
fi

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -q '^wasm32-unknown-unknown$'; then
    echo "error: rust target wasm32-unknown-unknown is not installed. Run: rustup target add wasm32-unknown-unknown" >&2
    exit 1
  fi
fi

out_dir="$repo_root/web/src/wasm/pkg"
echo "==> building rebased-merge-wasm ($profile) -> web/src/wasm/pkg"
wasm-pack build "$repo_root/crates/rebased-merge-wasm" \
  "$profile" \
  --target web \
  --out-dir "$out_dir" \
  --no-pack

echo "==> OK: WASM bundle ready in web/src/wasm/pkg"
