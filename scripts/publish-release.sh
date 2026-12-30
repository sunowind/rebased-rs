#!/usr/bin/env bash
set -euo pipefail
tag="${1:?expected release tag}"
sha="${2:?expected checked commit}"
repo="repos/${GITHUB_REPOSITORY:?}"
test "$(git rev-parse HEAD)" = "$sha"
candidate=$(bash scripts/release-version.sh)
if [[ -z "$candidate" ]]; then
  echo "Version already released. Skipping publication."
  exit 0
fi
test "$candidate" = "$tag"
dmg="Rebased_${tag#v}_aarch64.dmg"
test -s "$dmg"
test "$(sha256sum "$dmg")" = "$(cat "$dmg.sha256")"
notes="$RUNNER_TEMP/rebased-release-notes.md"
awk -v heading="## $tag" '
  $0 == heading { found = 1; next }
  found && /^## / { exit }
  found { print }
' CHANGELOG.md > "$notes"
grep -q '[^[:space:]]' "$notes"

# Never move an existing tag or replace public assets.
ref=$(gh api "$repo/git/matching-refs/tags/$tag" |
  jq -r --arg ref "refs/tags/$tag" '.[] | select(.ref == $ref) | .ref')
if [[ -z "$ref" ]]; then
  gh api --method POST "$repo/git/refs" -f "ref=refs/tags/$tag" -f "sha=$sha" --silent
fi
test "$(gh api "$repo/commits/refs/tags/$tag" --jq .sha)" = "$sha"
if draft=$(gh release view "$tag" --json isDraft --jq .isDraft); then
  test "$draft" = true
  gh release upload "$tag" "$dmg" "$dmg.sha256" --clobber
else
  gh release create "$tag" "$dmg" "$dmg.sha256" --draft --verify-tag \
    --title "Rebased-rs $tag" --notes-file "$notes"
fi

# Validate both uploaded files before making the release visible to Homebrew.
assets=$(gh release view "$tag" --json assets)
for file in "$dmg" "$dmg.sha256"; do
  digest=$(sha256sum "$file" | cut -d' ' -f1)
  jq -e --arg name "$file" --arg digest "sha256:$digest" \
    '.assets[] | select(.name == $name and .state == "uploaded" and .digest == $digest)' \
    <<< "$assets" >/dev/null
done
gh release edit "$tag" --draft=false --latest
