#!/usr/bin/env bash
set -euo pipefail

mode=${1:-measure}
case "$mode" in
  measure | keep) ;;
  *)
    echo "usage: build_rust.sh [measure|keep]" >&2
    exit 2
    ;;
esac
work=$PWD
tools=${DATAVIZ_LINUX_TOOLS:-$HOME/.local/opt}
export RUSTUP_HOME=$tools/rust/rustup CARGO_HOME=$tools/rust/cargo PROTOC=$tools/protoc/bin/protoc DUCKDB_LIB_DIR=$tools/duckdb-2.0.0
export PATH="$CARGO_HOME/bin:$PATH" CARGO_TARGET_DIR="$work/rust-target"
umask 0022
cd rust
if [ "$mode" = keep ]; then
  cargo build --release --features bundled-duckdb --locked --offline -p dataviz-server -p dataviz-tools -p dataviz-mcp
  exit 0
fi
server=dataviz-server/src/local_tables.rs
core=service-core/src/lib.rs
cp "$server" "$work/server.keep"
cp "$core" "$work/core.keep"
restore() {
  cp "$work/server.keep" "$work/rust/$server"
  cp "$work/core.keep" "$work/rust/$core"
}
trap restore EXIT

build() {
  local label=$1 start
  shift
  start=$(date +%s%N)
  if ! cargo "$@" --locked --offline -p dataviz-server -p dataviz-tools -p dataviz-mcp >"$work/rust.log" 2>&1; then
    echo "$label failed" >&2
    tail -20 "$work/rust.log" >&2
    exit 1
  fi
  echo "$label: $((($(date +%s%N) - start) / 1000000)) ms"
}

number=0
edits() {
  local label=$1
  shift
  for _ in 1 2; do
    number=$((number + 1))
    printf '#[allow(dead_code)]\npub(crate) const DV_PROBE_%s: u32 = %s;\n' "$number" "$number" |
      cat - "$work/server.keep" >"$server"
    build "$label after a server edit" "$@"
  done
  for _ in 1 2; do
    number=$((number + 1))
    printf 'pub fn dv_probe_%s() -> u32 { %s }\n' "$number" "$number" | cat "$work/core.keep" - >"$core"
    build "$label after a shared-core edit" "$@"
  done
  restore
}

cargo clean --locked --offline 2>/dev/null
build "release, cold" build --release --features bundled-duckdb --timings
python3 "$work/scripts/dev/compare/duckdb_share.py" "$CARGO_TARGET_DIR"
du -sm "$CARGO_TARGET_DIR/release"
ls -l "$CARGO_TARGET_DIR"/release/dataviz-{server,tools,mcp}
edits release build --release --features bundled-duckdb
build "dev, cold" build
edits dev build
build "check, cold" check
edits check check
build "release, without the probes" build --release --features bundled-duckdb
