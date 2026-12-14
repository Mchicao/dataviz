#!/usr/bin/env bash
set -euo pipefail

workspace="$1"
out="$2"
mkdir -p "$out"
cd "$workspace"
cargo fetch --locked

built=$(mktemp)
trap 'rm -f "$built"' EXIT

for manifest in */Cargo.toml; do
  package=$(tr -d "\r" < "$manifest" | sed -n 's/^name = "\(.*\)"$/\1/p' | head -n 1)
  features=()
  if [[ "$package" == "hyper-boundary" ]]; then
    features=(--features embedded)
  fi
  echo "building workers: $package" >&2
  cargo build --release --locked --offline --message-format=json-render-diagnostics \
    -p "$package" --bins "${features[@]}" \
    | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' >>"$built"
done

for executable in $(sort -u "$built"); do
  cp -p "$executable" "$out/"
done

for binary in dataviz-advanced-analytics dataviz-mcp dataviz-relationship-runtime \
  dataviz-tabular-ingest embedded; do
  test -x "$out/$binary" || { echo "missing service worker: $binary" >&2; exit 1; }
done
