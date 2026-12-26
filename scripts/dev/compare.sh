#!/usr/bin/env bash
set -euo pipefail

action=${1:-}
[ $# -eq 0 ] || shift
cd "$(dirname "$0")/../.."
case "$action" in
  size) exec python scripts/dev/compare/source_size.py ;;
  test-rust) command=(bash scripts/dev/compare/test_rust.sh) ;;
  build-bridge) command=(bash scripts/dev/compare/build_bridge.sh) ;;
  build-rust) command=(bash scripts/dev/compare/build_rust.sh) ;;
  build-blood) command=(bash scripts/dev/compare/build_blood.sh) ;;
  fetch-demos) command=(python3 -I scripts/dev/compare/run.py fetch_demos) ;;
  make-demos) command=() ;;
  migrate) command=(python3 -I scripts/dev/compare/run.py migrate) ;;
  serve) command=(python3 -I scripts/dev/compare/run.py serve) ;;
  worker) command=(python3 -I scripts/dev/compare/run.py service) ;;
  http | mcp) command=(python3 -I scripts/dev/compare/run.py traffic "$action") ;;
  *)
    echo "usage: scripts/dev/compare.sh size | test-rust | build-bridge | build-rust [measure|keep] | build-blood release|dev|check|mcp|keep | fetch-demos | make-demos | migrate [--all] [--check] [--failed] [--part N/TOTAL] [--rounds N] [FILE...] | worker [FILE...] | serve [rust|blood] [FILE...] | http | mcp" >&2
    exit 2
    ;;
esac

case "$action" in
  build-rust) needed=8 ;;
  build-blood | test-rust) needed=6 ;;
  build-bridge | migrate | worker | serve) needed=4 ;;
  http | mcp) needed=2 ;;
  *) needed= ;;
esac
if [ -n "$needed" ]; then
  python scripts/dev/memory.py 4
  command=(sh -c 'python3 -I scripts/dev/memory.py "$0" && exec "$@"' "$needed" "${command[@]}")
fi

export MSYS_NO_PATHCONV=1 WSL_UTF8=1
export WSLENV="DATAVIZ_MIN_FREE_GIB${WSLENV:+:$WSLENV}"
distro=${DATAVIZ_WSL_DISTRO:-Ubuntu}
if [ "$action" = make-demos ]; then
  made=.cache/generated-demos
  uv run --no-sync python scripts/demos/type_coverage.py "$made"
  tar -cf - -C "$made" . |
    wsl.exe -d "$distro" --cd "~/blood-work/compare" -e sh -c 'mkdir -p "$1" && rm -f "$1"/synthetic-*.twbx && tar -xf - -C "$1"' sh "$made"
  exit
fi
if [ "$action" != fetch-demos ] && [ "$action" != serve ]; then command=(sh -c 'exec flock "$HOME/blood-work/measure.lock" "$@"' sh "${command[@]}"); fi
git ls-files -co --exclude-standard -z apps/dataviz_blood rust scripts/dev Demos |
  while IFS= read -r -d '' file; do
    if [ -f "$file" ]; then printf '%s\0' "$file"; fi
  done |
  tar -cf - --null -T - |
  wsl.exe -d "$distro" --cd "~" -e sh -c "$(cat scripts/dev/blood_sync.sh)" sh compare
wsl.exe -d "$distro" --cd "~/blood-work/compare" -e "${command[@]}" "$@" </dev/null 2> >(grep -v "^wsl: " >&2)
