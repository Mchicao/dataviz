#!/usr/bin/env bash
set -euo pipefail

lane=$1
action=$2
shift 2
work="$HOME/blood-work/$lane"
tree="$work/apps/dataviz_blood"
export PATH="$HOME/.local/bin:$HOME/.blood/bin:$PATH"
cd "$tree"

native=
for folder in "${DATAVIZ_DUCKDB_LIB:-$HOME/.local/opt/duckdb-2.0.0}" "${DATAVIZ_HYPER_BRIDGE_LIB:-$HOME/.local/opt/dataviz-hyper-bridge}" "$HOME/.local/opt/openssl-link"; do
  if [ -d "$folder" ]; then native="$native${native:+:}$folder"; fi
done
if [ -n "$native" ]; then
  export LIBRARY_PATH="$native${LIBRARY_PATH:+:$LIBRARY_PATH}"
  mkdir -p "$work/tools"
  printf '#!/bin/sh\nexec "%s" "$@" -Wno-unused-command-line-argument "-Wl,-rpath,%s"\n' "$(command -v clang)" "$native" >"$work/tools/clang"
  chmod +x "$work/tools/clang"
  export PATH="$work/tools:$PATH"
fi

for root in $(grep -oE 'via: \["[^"]+"' workspace.blood | cut -d'"' -f2 | sort -u); do
  if ! grep -qsE "Dep \{ name: \"$root\"" packages/*/package.blood; then
    sed -i "/via: \[\"$root\"/d" workspace.blood
  fi
done

for name in $(grep -hoE 'name: "[^"]+", source: \.Blood' packages/*/package.blood | cut -d'"' -f2 | sort -u); do
  if ! grep -qs "name: \"$name\"" package.lock; then
    blood pkg lock </dev/null
    break
  fi
done

run_blood() {
  blood "$@" </dev/null
}

run_replay() {
  local package=$1 status=0 found=0 output corpus
  mkdir -p "$work/bin"
  if ! output=$(blood build "dv.$package.main" -o "$work/bin/$package" 2>&1 </dev/null); then
    printf '%s: build failed\n%s\n' "$package" "$output"
    return 1
  fi
  for corpus in "$work/rust/${package//_/-}"/tests/*.jsonl; do
    [ -e "$corpus" ] || continue
    found=1
    printf '%s %s: ' "$package" "$(basename "$corpus")"
    (ulimit -s unlimited; timeout 120 "$work/bin/$package" --replay "$corpus" 2>&1) || status=1
  done
  if [ "$found" = 0 ]; then
    echo "$package: no recorded corpus"
    return 1
  fi
  return "$status"
}

run_live() (
  package=$1
  mkdir -p "$work/bin"
  blood build "dv.$package.main" -o "$work/bin/$package" </dev/null || exit 1
  server=$(bash "$work/scripts/dev/blood_postgres.sh") || exit 1
  database="${lane//-/_}_${package}_$$"
  psql -qAt "$server/postgres" -c "CREATE DATABASE $database" </dev/null || exit 1
  trap 'psql -qAt "$server/postgres" -c "DROP DATABASE $database WITH (FORCE)" </dev/null' EXIT
  export DATAVIZ_TEST_DATABASE_URL="$server/$database?sslmode=disable"
  export DATAVIZ_TEST_DATABASE_CA="$HOME/blood-work/pgrun/ca.pem"
  export DATAVIZ_MIGRATIONS="$work/rust/service-store/migrations"
  timeout 300 "$work/bin/$package" </dev/null
)

case "$action" in
  sync) ;;
  lock) cat package.lock ;;
  check | test | lint) run_blood "$action" "$@" ;;
  verify)
    if [ -z "${1:-}" ]; then
      echo "verify requires at least one package" >&2
      exit 2
    fi
    for package in "$@"; do
      for step in check test lint; do
        run_blood "$step" "$package"
      done
    done
    ;;
  live)
    status=0
    for package in "$@"; do run_live "$package" || status=1; done
    exit "$status"
    ;;
  exec) "$@" </dev/null ;;
  replay)
    status=0
    if [ $# -eq 0 ]; then
      for main in $(grep -l "dv\.replay\." packages/*/main.blood); do set -- "$@" "$(basename "$(dirname "$main")")"; done
    fi
    logs=$(mktemp -d "$work/replay.XXXXXX")
    trap 'rm -r "$logs"' EXIT
    limit=$(awk '/^MemAvailable/ { n = int($2 / 3000000); print (n < 1 ? 1 : (n > 4 ? 4 : n)) }' /proc/meminfo)
    for package in "$@"; do
      while [ "$(jobs -rp | wc -l)" -ge "$limit" ]; do sleep 0.1; done
      (run_replay "$package" >"$logs/$package" 2>&1 && touch "$logs/$package.passed") &
    done
    wait || true
    for package in "$@"; do
      cat "$logs/$package"
      [ -e "$logs/$package.passed" ] || status=1
    done
    exit "$status"
    ;;
  *)
    echo "unknown action $action" >&2
    exit 2
    ;;
esac
