#!/usr/bin/env bash
set -euo pipefail
mkdir -p target
python3 scripts/notices.py > target/THIRD-PARTY.txt
# Keep local source and registry paths out of Rust panic messages.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~"
exec pnpm exec tauri build --target aarch64-apple-darwin --bundles dmg \
  --config '{"bundle":{"resources":{"../LICENSE":"LICENSE","../NOTICE":"NOTICE","../target/THIRD-PARTY.txt":"THIRD-PARTY.txt"}}}' "$@"
