#!/usr/bin/env bash
# Exercise the real polling script offline, including its jq selection.
set -euo pipefail
export GITHUB_REPOSITORY=example/project GITHUB_SHA=abc
gh() { printf '%s\n' "$response"; }
sleep() { exit 42; }

expect() {
  local expected=$1 response status=0
  response=$(jq -cn --argjson overrides "$2" '{
    workflow_runs: [$overrides[] | {
      id: 1, head_branch: "main", head_sha: "abc", event: "push",
      head_repository: {full_name: "example/project"},
      status: "completed", conclusion: "success"
    } + .]
  }')
  (source scripts/wait-for-release-checks.sh) >/dev/null || status=$?
  if [[ "$status" != "$expected" ]]; then
    echo "Expected exit $expected, got $status for $2" >&2
    exit 1
  fi
}

expect 0 '[{}]'
expect 0 '[{"event":"workflow_dispatch"}]'
expect 42 '[]'
expect 42 '[{"event":"pull_request"},{"head_branch":"other"},{"head_sha":"def"},{"head_repository":{"full_name":"fork/project"}}]'
expect 42 '[{"id":2,"status":"in_progress","conclusion":null},{}]'
expect 1 '[{"conclusion":"cancelled"}]'
expect 1 '[{},{"id":2,"conclusion":"failure"}]'
expect 0 '[{"conclusion":"failure"},{"id":2}]'

# Exercise publishing without a network, credentials, or a real tag.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export RUNNER_TEMP="$tmp"
version=$(jq -er .version package.json)
tag="v$version"
sha=$(git rev-parse HEAD)
export tag sha
root=$PWD
cd "$tmp"
for path in scripts package.json web src-tauri Cargo.lock Cargo.toml CHANGELOG.md crates; do
  ln -s "$root/$path" "$path"
done
dmg="Rebased_${version}_aarch64.dmg"
printf 'example' > "$dmg"
sha256sum "$dmg" > "$dmg.sha256"
git() { echo "$sha"; }
gh() {
  case "$*" in
    "api "*/releases/latest*) echo "${latest:-v0.0.0}" ;;
    "api "*/git/matching-refs/*) echo '[]' ;;
    "api --method POST "*) echo tag >> actions ;;
    "api "*/commits/*) echo "${target:-$sha}" ;;
    "release view "*isDraft*) return 1 ;;
    "release create "*) echo draft >> actions ;;
    "release view "*assets)
      for file in *.dmg *.sha256; do
        digest=$(sha256sum "$file" | cut -d' ' -f1)
        jq -n --arg name "$file" --arg digest "sha256:${bad:-$digest}" \
          '{name:$name,digest:$digest,state:"uploaded"}'
      done | jq -s '{assets:.}' ;;
    "release edit "*) echo publish >> actions ;;
    *) echo "Unexpected gh arguments: $*" >&2; return 1 ;;
  esac
}
export -f git gh
publish() { bash scripts/publish-release.sh "$tag" "$sha"; }
latest="$tag" publish
test ! -f actions
publish
test "$(cat actions)" = $'tag\ndraft\npublish'
: > actions
if target=wrong publish; then exit 1; fi
test "$(cat actions)" = tag
: > actions
if bad=wrong publish; then exit 1; fi
test "$(cat actions)" = $'tag\ndraft'
