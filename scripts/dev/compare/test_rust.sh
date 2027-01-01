#!/usr/bin/env bash
set -euo pipefail

work=$PWD
tools=${DATAVIZ_LINUX_TOOLS:-$HOME/.local/opt}
export RUSTUP_HOME=$tools/rust/rustup CARGO_HOME=$tools/rust/cargo PROTOC=$tools/protoc/bin/protoc DUCKDB_LIB_DIR=$tools/duckdb-2.0.0
export PATH="$CARGO_HOME/bin:$PATH" CARGO_TARGET_DIR="$work/rust-target"
server=$(bash scripts/dev/blood_postgres.sh)
password=$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
database=rust_live

admin() { psql -v ON_ERROR_STOP=1 -qAt "$server/${1:-postgres}?options=-cclient_min_messages%3Dwarning"; }
drop="DROP DATABASE IF EXISTS $database WITH (FORCE);
DROP ROLE IF EXISTS rust_live_admin;
DROP ROLE IF EXISTS rust_live_runtime;"
trap 'admin <<<"$drop"' EXIT
admin <<SQL
$drop
CREATE ROLE rust_live_admin LOGIN PASSWORD '$password';
CREATE ROLE rust_live_runtime LOGIN NOSUPERUSER NOBYPASSRLS PASSWORD '$password';
CREATE DATABASE $database OWNER rust_live_admin;
SQL
dsn() { echo "${server%%://*}://$1:$password@${server#*@}/$database?sslmode=disable"; }

cd rust
live() { cargo test --locked --offline "$@" 2>&1 | grep -vE "^ +(Compiling|Finished|Running)|^(running|$)"; }
export DATAVIZ_TEST_ADMIN_DATABASE_URL="$server/$database?sslmode=disable"
DATAVIZ_TEST_DATABASE_URL=$(dsn rust_live_admin) live -p dataviz-service-store --test live_postgres -- --ignored
DATAVIZ_TEST_DATABASE_URL=$(dsn rust_live_admin) live -p dataviz-service-store --lib -- --ignored
DATAVIZ_TEST_ADMIN_DATABASE_URL=$(dsn rust_live_admin) live -p dataviz-server --bin dataviz-server -- --ignored provision
admin "$database" <<SQL
GRANT USAGE ON SCHEMA public TO rust_live_runtime;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO rust_live_runtime;
REVOKE INSERT, UPDATE, DELETE ON public.schema_migrations FROM rust_live_runtime;
REVOKE UPDATE, DELETE ON public.write_receipts FROM rust_live_runtime;
GRANT UPDATE(state,attempt,updated_at) ON public.write_receipts TO rust_live_runtime;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO rust_live_runtime;
GRANT EXECUTE ON FUNCTION public.active_tenant_ids() TO rust_live_runtime;
SQL
DATAVIZ_TEST_DATABASE_URL=$(dsn rust_live_runtime)
export DATAVIZ_TEST_DATABASE_URL
for crate in catalog insight migration sources; do
  live -p "dataviz-service-$crate" --test live_postgres -- --ignored
done
live -p dataviz-server --test integration -- --ignored runtime_postgres managed_sources_postgres knowledge_publication
