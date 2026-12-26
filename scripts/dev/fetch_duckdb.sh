#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
case "$(uname -s)" in
  Linux)
    platform=linux-amd64
    digest=993ad89e7dfca66cd6da994c2cad090c2fc160ddf9f550498a098ab4bb13cfb1
    ;;
  MINGW* | MSYS*)
    platform=windows-amd64
    digest=2b83169128239de5f45fe21de80f99bf436e53aa4bb24020dd951a1ba8d4b95f
    ;;
  *)
    echo "no pinned DuckDB library for $(uname -s)" >&2
    exit 1
    ;;
esac

mkdir -p .cache/tools/duckdb-2.0.0
cd .cache/tools/duckdb-2.0.0
archive="$platform.tar.gz"
if ! echo "$digest  $archive" | sha256sum -c --status - 2>/dev/null; then
  curl -fsSL --max-time 300 --retry 2 -o "$archive" \
    "https://github.com/duckdb/duckdb/releases/download/v2.0.0/duckdb-shared-libs-$platform.tar.gz"
  echo "$digest  $archive" | sha256sum -c --quiet -
fi
tar -xzf "$archive"
echo "DuckDB 2.0.0 for $platform is ready in $PWD"
