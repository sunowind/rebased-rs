#!/usr/bin/env bash
set -euo pipefail

# A tag may arrive before the main push has even registered a workflow run.
# Allow manual Checks on main as well, e.g. when paths-ignore suppressed a push.
endpoint="repos/${GITHUB_REPOSITORY:?}/actions/workflows/checks.yml/runs"
sha="${GITHUB_SHA:?}"
# Allow the 60-minute macOS job to finish, plus startup time.
max_attempts=130
for ((attempt = 1; attempt <= max_attempts; attempt++)); do
  runs=$(gh api --method GET "$endpoint" -f branch=main -f "head_sha=$sha" -F per_page=100)
  latest=$(jq -r --arg sha "$sha" --arg repo "$GITHUB_REPOSITORY" '
    [.workflow_runs[] |
      select(.head_sha == $sha and .head_branch == "main" and
             .head_repository.full_name == $repo and
             (.event == "push" or .event == "workflow_dispatch"))] |
      max_by(.id) | select(.status == "completed") |
      [.id, (.conclusion // "unknown")] | @tsv
  ' <<< "$runs")
  if [[ -n "$latest" ]]; then
    read -r run_id conclusion <<< "$latest"
    if [[ "$conclusion" == success ]]; then
      printf 'Checks passed for %s (run %s).\n' "$sha" "$run_id"
      exit 0
    fi
    echo "::error::Checks run $run_id for $sha ended with $conclusion. Rerun Checks successfully, then retry Release."
    exit 1
  fi
  if (( attempt == 1 || attempt % 10 == 0 )); then
    printf 'Waiting for a successful Checks run on main for %s (%s/%s).\n' "$sha" "$attempt" "$max_attempts"
  fi
  if (( attempt < max_attempts )); then sleep 30; fi
done

echo "::error::No successful Checks run on main for $sha. Pass Checks on the exact tagged commit before retrying Release."
exit 1
