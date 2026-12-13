#!/usr/bin/env bash
set -euo pipefail
mkdir -p target
python3 scripts/notices.py > target/THIRD-PARTY.txt
# Tauri must sign the full app before wrapping it in the DMG.
# Keep an explicitly configured Developer ID identity if one is provided.
export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
# Keep local source and registry paths out of Rust panic messages.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~"
exec pnpm exec tauri build --target aarch64-apple-darwin --bundles dmg \
  --config '{"bundle":{"resources":{"../LICENSE":"LICENSE","../NOTICE":"NOTICE","../target/THIRD-PARTY.txt":"THIRD-PARTY.txt"}}}' "$@"
