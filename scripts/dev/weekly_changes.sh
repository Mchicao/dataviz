set -euo pipefail

workflow=$1
shift
latest() {
  gh api "repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs?branch=main&event=$1&status=success&per_page=1" \
    --jq '.workflow_runs[] | [.created_at, .head_sha] | @tsv'
}

changed=true
if scheduled=$(latest schedule) && manual=$(latest workflow_dispatch); then
  last=$(printf '%s\n%s\n' "$scheduled" "$manual" | sort | tail -n 1 | cut -f 2)
  if [[ $last =~ ^[0-9a-f]{40}$ ]] &&
    git fetch --no-tags --depth=1 --filter=blob:none origin "$last" &&
    git diff --quiet --no-renames "$last" HEAD -- "$@" ".github/workflows/$workflow" scripts/dev/weekly_changes.sh; then
    changed=false
  fi
fi
echo "changed=$changed" >> "$GITHUB_OUTPUT"
