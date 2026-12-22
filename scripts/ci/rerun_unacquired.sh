#!/bin/sh
# Rerun a finished CI run whose only failures are jobs GitHub never gave a machine to: no step ran, and the
# annotation says so. A run in which anything else failed or was cancelled is left as it is, so a real failure is
# never retried. At most two reruns: attempts 2 and 3.
#   GH_REPO=<owner/repo> RUN_ID=<id> RUN_ATTEMPT=<n> sh scripts/ci/rerun_unacquired.sh
# Called by .github/workflows/rerun-unacquired.yml; needs gh and jq.
# The same file as in lexcraft-core, where its tests are (scripts/ci/tests/test_rerun_unacquired.sh): change it there first.
set -eu
message='The job was not acquired by Runner of type hosted'

if [ "$RUN_ATTEMPT" -ge 3 ]; then echo "Attempt $RUN_ATTEMPT: no further rerun."; exit 0; fi

jobs="$(gh api --paginate "repos/$GH_REPO/actions/runs/$RUN_ID/attempts/$RUN_ATTEMPT/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion != "success" and .conclusion != "skipped" and .conclusion != "neutral") | "\(.id) \(.steps | length)"')"
if [ -z "$jobs" ]; then echo "No failed job."; exit 0; fi

while read -r id steps; do
  if [ "$steps" -ne 0 ]; then echo "Job $id ran $steps steps: its failure stands."; exit 0; fi
  notes="$(gh api "repos/$GH_REPO/check-runs/$id/annotations" --jq '.[].message')"
  case "$notes" in
    *"$message"*) ;;
    *) echo "Job $id did not run, for another reason: left as it is."; exit 0 ;;
  esac
done <<EOF
$jobs
EOF

run="$(gh api "repos/$GH_REPO/actions/runs/$RUN_ID")"
field() { printf '%s' "$run" | jq -r "$1"; }
# The rerun acts on the last attempt, which must be the one read above.
if [ "$(field .run_attempt)" != "$RUN_ATTEMPT" ]; then echo "A later attempt exists: nothing to rerun."; exit 0; fi
# A newer run of the same branch makes this one stale.
newest="$(gh api -X GET "repos/$GH_REPO/actions/workflows/$(field .workflow_id)/runs" \
  -f branch="$(field .head_branch)" -f event="$(field .event)" -F per_page=1 --jq '.workflow_runs[0].id')"
if [ "$newest" != "$RUN_ID" ]; then echo "Run $newest is newer: nothing to rerun."; exit 0; fi

gh api -X POST "repos/$GH_REPO/actions/runs/$RUN_ID/rerun-failed-jobs" >/dev/null
echo "Run $RUN_ID: the jobs that never got a machine start again (attempt $((RUN_ATTEMPT + 1)))."
