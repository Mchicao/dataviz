#!/usr/bin/env bash
set -euo pipefail

tools=${DATAVIZ_LINUX_TOOLS:-$HOME/.local/opt}
export RUSTUP_HOME=$tools/rust/rustup CARGO_HOME=$tools/rust/cargo PROTOC=$tools/protoc/bin/protoc
export PATH="$CARGO_HOME/bin:$PATH" CARGO_TARGET_DIR="$PWD/rust-target"
built=$CARGO_TARGET_DIR/release/libdataviz_hyper_bridge.so
installed=$tools/dataviz-hyper-bridge/libdataviz_hyper_bridge.so
cd rust
cargo build --release --locked --offline -p dataviz-hyper-bridge
if cmp -s "$built" "$installed"; then
  echo "the installed Hyper bridge is current"
  exit 0
fi
mkdir -p "$(dirname "$installed")"
cp "$built" "$installed.new"
mv "$installed.new" "$installed"
echo "installed $installed"
