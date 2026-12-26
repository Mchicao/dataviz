#!/usr/bin/env bash
set -euo pipefail

bin=${DATAVIZ_POSTGRES_BIN:-/usr/lib/postgresql/16/bin}
data="$HOME/blood-work/pgdata"
run="$HOME/blood-work/pgrun"
port=55433
mkdir -p "$run"
exec 9>"$run/lock"
flock 9

if [ ! -f "$data/PG_VERSION" ]; then
  umask 077
  head -c 24 /dev/urandom | base64 | tr -d '/+=\n' >"$run/pw"
  "$bin/initdb" -D "$data" -U dataviz -A scram-sha-256 --pwfile="$run/pw" -E UTF8 --locale=C.UTF-8 >/dev/null
  cat >>"$data/postgresql.conf" <<CONF
port=$port
listen_addresses='127.0.0.1'
unix_socket_directories='$run'
fsync=off
shared_buffers=64MB
max_connections=300
CONF
fi
if [ ! -f "$run/ca.pem" ]; then
  (
    umask 077
    cd "$run"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 -subj "/CN=DataVIZ test CA" \
      -addext "keyUsage=critical,keyCertSign" -keyout ca.key -out ca.new 2>/dev/null
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "/CN=localhost" -keyout "$data/server.key" -out server.csr 2>/dev/null
    printf 'subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n' >server.ext
    openssl x509 -req -in server.csr -CA ca.new -CAkey ca.key -CAcreateserial -days 3650 -extfile server.ext -out "$data/server.crt" 2>/dev/null
    echo "ssl=on" >>"$data/postgresql.conf"
    mv ca.new ca.pem
  )
  if "$bin/pg_ctl" -D "$data" status >/dev/null; then "$bin/pg_ctl" -D "$data" reload >/dev/null; fi
fi
if [ -f "$data/postmaster.pid" ]; then
  running=$(readlink "/proc/$(head -1 "$data/postmaster.pid")/exe" || true)
  if [[ $running == *"(deleted)" ]]; then "$bin/pg_ctl" -D "$data" -m fast -w stop >/dev/null; fi
fi
if ! "$bin/pg_ctl" -D "$data" status >/dev/null; then
  setsid bash -c '
    for fd in /proc/$$/fd/*; do
      fd=${fd##*/}
      if [ "$fd" -gt 2 ]; then exec {fd}>&-; fi
    done
    exec "$@"' sh "$bin/pg_ctl" -D "$data" -l "$run/log" -w start >/dev/null </dev/null
fi
echo "postgresql://dataviz:$(cat "$run/pw")@127.0.0.1:$port"
