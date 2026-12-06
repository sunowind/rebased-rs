#!/usr/bin/env bash
# Install the `rebased` terminal launcher into ~/.local/bin/rebased (or $1).

set -euo pipefail

cd "$(dirname "$0")/.."
repo_root="$(pwd)"
target_dir="${1:-$HOME/.local/bin}"
target="$target_dir/rebased"
source_bin="$repo_root/scripts/rebased"

mkdir -p "$target_dir"
chmod +x "$source_bin"
ln -sfn "$source_bin" "$target"

echo "Installed: $target -> $source_bin"
if [[ ":$PATH:" != *":$target_dir:"* ]]; then
  echo "Note: add $target_dir to your PATH, e.g. export PATH=\"$target_dir:\$PATH\""
fi
