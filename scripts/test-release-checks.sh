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
