#!/usr/bin/env bash
# Print a release candidate only when the checked version is newer than latest.
set -euo pipefail
tag="v$(jq -er .version package.json)"
python3 scripts/check-version.py "$tag"
latest=$(gh api "repos/$GITHUB_REPOSITORY/releases/latest" --jq .tag_name)
if [[ "$tag" == "$latest" || "$(printf '%s\n' "$latest" "$tag" | sort -V | tail -1)" != "$tag" ]]; then
  exit 0
fi
grep -Fxq "## $tag" CHANGELOG.md
printf '%s\n' "$tag"
