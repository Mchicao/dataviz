#!/usr/bin/env bash
set -euo pipefail

if [ $# -lt 2 ] || { [ "$2" = verify ] && [ -z "${3:-}" ]; }; then
  echo "usage: scripts/dev/blood.sh LANE sync|check|test|lint|replay|live|lock|exec [ARGUMENT...]" >&2
  echo "       scripts/dev/blood.sh LANE verify PACKAGE [PACKAGE...]" >&2
  exit 2
fi
case "$1" in
  *[!a-z0-9_-]*)
    echo "a lane name uses only a-z, 0-9, _ and -" >&2
    exit 2
    ;;
esac

export MSYS_NO_PATHCONV=1 WSL_UTF8=1
cd "$(dirname "$0")/../.."
distro=${DATAVIZ_WSL_DISTRO:-Ubuntu}
owned=".cache/blood/owned/${1%%-*}"
committed="$owned.committed"
head_tree=".cache/blood/committed/$1"

selected_files() {
  find apps/dataviz_blood -maxdepth 1 -type f -print0
  {
    git ls-files 'apps/dataviz_blood/packages/*/package.blood' | cut -d/ -f4
    if [ -f "$owned" ]; then cat "$owned"; fi
  } | tr -d '\r' | sort -u | grep -vxFf <(if [ -f "$committed" ]; then tr -d '\r' <"$committed"; fi) | while IFS= read -r package; do
    if [ -d "apps/dataviz_blood/packages/$package" ]; then
      printf 'apps/dataviz_blood/packages/%s\0' "$package"
    fi
  done | xargs -0 -r sh -c 'find "$@" -name .blood -prune -o -type f -print0' sh
}

mkdir -p "$head_tree"
committed_paths=()
if [ -f "$committed" ]; then
  while IFS= read -r package; do committed_paths+=("apps/dataviz_blood/packages/$package"); done < <(tr -d '\r' <"$committed")
fi
committed_files() {
  if [ ${#committed_paths[@]} -gt 0 ]; then git ls-tree -r -z --name-only HEAD "${committed_paths[@]}"; fi
}
if [ ${#committed_paths[@]} -gt 0 ]; then git -c core.autocrlf=false archive HEAD "${committed_paths[@]}" | tar -xf - -C "$head_tree"; fi

{
  git ls-files -z -- 'rust/*/tests/*.jsonl' 'rust/*/migrations/*' 'rust/*/tests/fixtures/*' 'rust/*/tests/golden/*'
  selected_files
  printf 'scripts/dev/blood_remote.sh\0scripts/dev/blood_postgres.sh\0'
} | tar -cf - --null -T - -C "$head_tree" --null -T <(committed_files) |
  wsl.exe -d "$distro" --cd "~" -e sh -c "$(cat scripts/dev/blood_sync.sh)" sh "$1"

wsl.exe -d "$distro" --cd "~" -e bash "blood-work/$1/scripts/dev/blood_remote.sh" "$@" 2> >(grep -v "^wsl: " >&2)
