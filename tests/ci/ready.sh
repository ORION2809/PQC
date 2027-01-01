#!/bin/bash
# ready.sh COMMIT: whether all four checks passed for exactly this commit. Says what is missing.
set -u
missing=0
# Not the runs of somebody else's pull request, which can change what a check does.
for one in checks server bugs android; do
  passed=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/$one.yml/runs?head_sha=$1&status=success&per_page=100" --jq '[.workflow_runs[]|select(.event != "pull_request" and .head_repository.full_name == env.GITHUB_REPOSITORY)]|length')
  if [ "${passed:-0}" -gt 0 ]; then echo "$one: passed"; else echo "$one: hasn't passed for $1"; missing=1; fi
done
exit $missing
