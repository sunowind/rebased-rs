#!/usr/bin/env bash
# Regenerate web/src/types/bindings.ts from the tauri-specta contract
# (src-tauri `specta_builder()` + crates/rebased-types DTOs).
#
#   bash scripts/gen-types.sh          regenerate the binding file
#   bash scripts/gen-types.sh --check  fail (non-zero exit) when out of date
#
# The `export_bindings` test in src-tauri runs `specta_builder().export(...)`:
# default mode writes web/src/types/bindings.ts (idempotent), while
# REBASED_TYPES_CHECK=1 switches it into a drift-check (no writes).

set -euo pipefail

cd "$(dirname "$0")/.."

mode="write"
if [[ "${1:-}" == "--check" ]]; then
  mode="check"
elif [[ $# -gt 0 ]]; then
  echo "usage: $0 [--check]" >&2
  exit 2
fi

if [[ "$mode" == "check" ]]; then
  export REBASED_TYPES_CHECK=1
  echo "==> checking web/src/types/bindings.ts (drift gate)"
else
  echo "==> regenerating web/src/types/bindings.ts"
fi

cargo test -p rebased-rs export_bindings

if [[ "$mode" == "check" ]]; then
  echo "==> OK: web/src/types/bindings.ts is up to date"
else
  echo "==> OK: web/src/types/bindings.ts regenerated"
fi
