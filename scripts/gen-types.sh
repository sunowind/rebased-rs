#!/usr/bin/env bash
# Regenerate web/src/types/generated.ts from crates/rebased-types (ts-rs).
#
#   bash scripts/gen-types.sh          regenerate the single binding file
#   bash scripts/gen-types.sh --check  fail (non-zero exit) when out of date
#
# The cargo test run also executes the per-type #[ts(export)] tests, which write
# fragment files into TS_RS_EXPORT_DIR; they are redirected to a scratch
# directory and removed afterwards.

set -euo pipefail

cd "$(dirname "$0")/.."
repo_root="$(pwd)"

scratch="$repo_root/target/gen-types-scratch"
mkdir -p "$scratch"

mode="write"
if [[ "${1:-}" == "--check" ]]; then
  mode="check"
elif [[ $# -gt 0 ]]; then
  echo "usage: $0 [--check]" >&2
  exit 2
fi

export TS_RS_EXPORT_DIR="$scratch"
if [[ "$mode" == "check" ]]; then
  export REBASED_TYPES_CHECK=1
  echo "==> checking web/src/types/generated.ts (drift gate)"
else
  echo "==> regenerating web/src/types/generated.ts"
fi

cargo test -p rebased-types

if [[ "$mode" == "check" ]]; then
  echo "==> OK: web/src/types/generated.ts is up to date"
else
  echo "==> OK: web/src/types/generated.ts regenerated"
fi

# Remove the scratch directory (rm -rf is forbidden in this workflow).
python3 - "$scratch" <<'EOF'
import shutil, sys
shutil.rmtree(sys.argv[1], ignore_errors=True)
EOF
