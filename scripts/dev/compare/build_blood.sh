#!/usr/bin/env bash
set -euo pipefail

mode=${1:-release}
case "$mode" in
  release | dev | check | mcp | keep) ;;
  *)
    echo "usage: build_blood.sh release|dev|check|mcp|keep" >&2
    exit 2
    ;;
esac
bash scripts/dev/compare/build_bridge.sh
work=$PWD
real=$HOME
tools=${DATAVIZ_LINUX_TOOLS:-$HOME/.local/opt}
native=$tools/duckdb-2.0.0:$tools/dataviz-hyper-bridge:$tools/openssl-link
export PATH="$real/.local/bin:$real/.blood/bin:$PATH"
clang=$(command -v clang)
if [ "$mode" = keep ]; then
  mkdir -p "$work/tools" "$work/blood-bin"
  printf '#!/bin/sh\nexec "%s" "$@" -Wno-unused-command-line-argument "-Wl,-rpath,%s"\n' "$clang" "$native" >"$work/tools/clang"
  chmod +x "$work/tools/clang"
  export PATH="$work/tools:$PATH" LIBRARY_PATH=$native
  cd apps/dataviz_blood
  blood pkg fetch </dev/null
  blood build --release dv.dataviz_server.main -o "$work/blood-bin/server-release.new" </dev/null
  mv "$work/blood-bin/server-release.new" "$work/blood-bin/server-release"
  exit 0
fi
home=$(mktemp -d "$work/blood-home.XXXXXX")
finish() {
  blood daemon stop >/dev/null 2>&1 || true
  rm -rf "$home"
}
trap finish EXIT
mkdir -p "$home/.cache/blood" "$home/tools" "$home/out" "$home/work/apps"
cp -a "$real"/.cache/blood/{pkgs,toolchain,plan.key} "$home/.cache/blood/"
cp -al "$real/.blood" "$home/.blood"
ln -s "$real/.local" "$home/.local"
tar -cf - --exclude=.blood apps/dataviz_blood | tar -xf - -C "$home/work"
ln -s "$work/rust" "$home/work/rust"
printf '#!/bin/sh\nexec "%s" "$@" -Wno-unused-command-line-argument "-Wl,-rpath,%s"\n' "$clang" "$native" >"$home/tools/clang"
chmod +x "$home/tools/clang"
before=$(du -sm "$home" | cut -f1)
export HOME=$home PATH="$home/tools:$PATH" LIBRARY_PATH=$native
unset XDG_CACHE_HOME LD_LIBRARY_PATH
cd "$home/work/apps/dataviz_blood"

timed() {
  local label=$1 start
  shift
  start=$(date +%s%N)
  if ! "$@" >"$home/log" 2>&1 </dev/null; then
    echo "$label failed" >&2
    tail -20 "$home/log" >&2
    exit 1
  fi
  echo "$label: $((($(date +%s%N) - start) / 1000000)) ms"
}

build() {
  local label=$1 name
  shift
  if [ "$mode" = check ]; then
    timed "$label" blood check
    return
  fi
  for name in "$@"; do
    timed "$label, $name" blood build "--$mode" "dv.dataviz_$name.main" -o "$home/out/$name"
  done
}

keep() {
  mkdir -p "$work/blood-bin"
  cp --remove-destination "$home/out/$1" "$work/blood-bin/$1-$mode"
}

if [ "$mode" = mcp ]; then
  mode=release
  build "release, cold" mcp
  keep mcp
  exit 0
fi
build "$mode, cold" server tools mcp
if [ "$mode" != check ]; then
  ls -l "$home/out"
  keep server
  keep mcp
fi
number=0
edited() {
  local package=$1
  shift
  number=$((number + 1))
  printf '\npub fn dv_probe_%s() -> i64 { %s }\n' "$number" "$number" >>"packages/$package.blood"
  build "$mode after edit $number, in $package" "$@"
}
for package in dataviz_server/local_tables service_core/identity; do
  for _ in 1 2 3; do edited "$package" server; done
done
if [ "$mode" != check ]; then edited service_core/identity tools mcp server; fi
echo "build files: $(($(du -sm "$home" | cut -f1) - before)) MB"
