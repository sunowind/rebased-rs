#!/usr/bin/env bash
set -euo pipefail
bundle=dmg
if [[ "${1:-}" == --app ]]; then
  bundle=app
  shift
fi
if [[ -L target || -L target/THIRD-PARTY.txt || ( -e target/THIRD-PARTY.txt && ! -f target/THIRD-PARTY.txt ) ]]; then
  echo 'Refusing unsafe target/THIRD-PARTY.txt path' >&2
  exit 1
fi
mkdir -p target
# Tauri watches this resource. Keep its timestamp when the notices are unchanged.
notices=$(mktemp target/notices.XXXXXXXX)
trap 'rm -f -- "$notices"' EXIT
python3 scripts/notices.py > "$notices"
if cmp -s "$notices" target/THIRD-PARTY.txt; then
  rm -f -- "$notices"
else
  chmod 644 "$notices"
  mv "$notices" target/THIRD-PARTY.txt
fi
trap - EXIT
# Tauri must sign the full app before wrapping it in the DMG.
# Keep an explicitly configured Developer ID identity if one is provided.
export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
# Keep local source and registry paths out of Rust panic messages.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~"
exec pnpm exec tauri build --target aarch64-apple-darwin --bundles "$bundle" \
  --config '{"bundle":{"resources":{"../LICENSE":"LICENSE","../NOTICE":"NOTICE","../target/THIRD-PARTY.txt":"THIRD-PARTY.txt"}}}' "$@" -- --no-default-features
