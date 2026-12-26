import base64
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from programs import HYPERD, ROOT, SERVERS, demos, require, show_load

MIGRATIONS = ROOT / "rust/service-store/migrations"
DEMOS = [
    "Sample Superstore Dashboard.twbx",
    "Tableau LOD Expressions.twbx",
    "Tableau Calculations.twbx",
    "RetailOperations.twb",
]
WORKER_LIMIT = 900
MAINTENANCE = ("PURGE", "JOBS", "API_USAGE", "GC")


def sql(database: str, text: str) -> str:
    command = ["psql", "-qAt", "-v", "ON_ERROR_STOP=1", database]
    return subprocess.run(
        command, input=text, capture_output=True, text=True, check=True
    ).stdout.strip()


def quoted(text: str) -> str:
    return "'" + text.replace("'", "''") + "'"


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_for(port: int, process: subprocess.Popen) -> None:
    for _ in range(2000):
        if process.poll() is not None:
            raise SystemExit(f"a program stopped while starting, exit {process.returncode}")
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return
        except OSError:
            time.sleep(0.01)
    raise SystemExit("a program did not start listening")


@contextmanager
def database(name: str, server: Path) -> Generator[tuple[str, str]]:
    script = ROOT / "scripts/dev/blood_postgres.sh"
    root = subprocess.run(
        ["bash", script], capture_output=True, text=True, check=True
    ).stdout.strip()
    created = f"compare_{name}_{os.getpid()}"
    password = secrets.token_hex(18)
    sql(f"{root}/postgres", f"CREATE DATABASE {created}")
    try:
        admin = f"{root}/{created}?sslmode=disable"
        subprocess.run(
            [server, "migrate"],
            env=dict(
                os.environ, DATAVIZ_ADMIN_DATABASE_URL=admin, DATAVIZ_MIGRATIONS=str(MIGRATIONS)
            ),
            stdout=subprocess.DEVNULL,
            check=True,
        )
        sql(
            admin,
            f"""
            CREATE ROLE {created} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB
              PASSWORD '{password}';
            GRANT USAGE ON SCHEMA public TO {created};
            GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {created};
            GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {created};
            INSERT INTO tenants(id, name) VALUES ('t1', 'T1');
            INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
              VALUES ('t1', 'ana', 'organization', 't1', 'owner');
            INSERT INTO api_quotas(tenant_id, requests_per_minute, requests_per_day)
              VALUES ('t1', 0, 0);
            """,
        )
        address = root.rsplit("@", 1)[1]
        yield admin, f"postgresql://{created}:{password}@{address}/{created}?sslmode=disable"
    finally:
        sql(f"{root}/postgres", f"DROP DATABASE {created} WITH (FORCE)")
        sql(f"{root}/postgres", f"DROP ROLE IF EXISTS {created}")


@contextmanager
def object_store() -> Generator[str]:
    port = free_port()
    process = subprocess.Popen(
        [sys.executable, Path(__file__).with_name("s3_stand_in.py"), str(port)]
    )
    try:
        wait_for(port, process)
        yield f"http://127.0.0.1:{port}"
    finally:
        process.terminate()
        process.wait()


def add_job(admin: str, number: int, source: Path) -> str:
    project, key = f"p{number}", f"t1/uploads/p{number}/source{source.suffix}"
    kind = "POWER_BI_IMPORT" if source.suffix.lower() == ".pbix" else "TABLEAU_IMPORT"
    payload = quoted(json.dumps({"source_key": key, "source_name": source.name}))
    sql(
        admin,
        f"""
        INSERT INTO projects(tenant_id, id, name) VALUES ('t1', '{project}', '{project}');
        INSERT INTO versions(tenant_id, project_id, id, version_number, checksum)
          VALUES ('t1', '{project}', '{project}-v1', 1, repeat('0', 64));
        INSERT INTO jobs(tenant_id, id, project_id, version_id, job_type, input, status,
          idempotency_key, created_at)
          VALUES ('t1', 'job{number}', '{project}', '{project}-v1', '{kind}', {payload},
            'PENDING', 'k{number}', now() + interval '{number} seconds');
        """,
    )
    return key


def settings(url: str, store: str, scratch: str) -> dict[str, str]:
    return dict(
        os.environ,
        DATAVIZ_DATABASE_URL=url,
        DATAVIZ_MIGRATIONS=str(MIGRATIONS),
        DATAVIZ_HYPERD_PATH=str(HYPERD),
        DATAVIZ_S3_ENDPOINT_URL=store,
        DATAVIZ_S3_ALLOW_HTTP="true",
        DATAVIZ_S3_BUCKET="compare",
        DATAVIZ_S3_ACCESS_KEY_ID="k",
        DATAVIZ_S3_SECRET_ACCESS_KEY="s",
        DATAVIZ_DUCKDB_WORK_DIR=f"{scratch}/duck",
        DATAVIZ_SNAPSHOT_STAGING_DIRECTORY=f"{scratch}/staging",
        TMPDIR=scratch,
        RUST_LOG="info",
        NO_COLOR="1",
    )


def stop(process: subprocess.Popen) -> float:
    if process.poll() is not None:
        return 0
    process.send_signal(signal.SIGTERM)
    _, status, usage = os.wait4(process.pid, 0)
    process.returncode = os.waitstatus_to_exitcode(status)
    return usage.ru_maxrss / 1024


def pending(admin: str) -> bool:
    query = "SELECT count(*) FROM jobs WHERE status IN ('PENDING','QUEUED','RUNNING')"
    return sql(admin, query) != "0"


def work(
    server: Path, admin: str, url: str, store: str, scratch: str, sources: list[Path]
) -> tuple[float, float, int]:
    for number, source in enumerate(sources, 1):
        key = add_job(admin, number, source)
        request = urllib.request.Request(
            f"{store}/compare/{key}", data=source.read_bytes(), method="PUT"
        )
        urllib.request.urlopen(request).close()
    environment = settings(url, store, scratch)
    environment |= {"DATAVIZ_WORKER_TENANTS": "t1", "DATAVIZ_WORKER_IDLE_SECONDS": "1"}
    environment |= {f"DATAVIZ_MAINTENANCE_{task}_SECONDS": "2592000" for task in MAINTENANCE}
    log = Path(scratch, "worker.log")
    with log.open("wb") as output:
        start = time.perf_counter()
        process = subprocess.Popen(
            [server, "worker"], env=environment, stdout=output, stderr=output
        )
        try:
            while pending(admin):
                if process.poll() is not None or time.perf_counter() - start > WORKER_LIMIT:
                    break
                time.sleep(0.1)
            elapsed = time.perf_counter() - start
        finally:
            peak = stop(process)
    return elapsed, peak, log.read_text(errors="replace").count("visual_query_failed")


def completed(admin: str) -> int:
    return int(sql(admin, "SELECT count(*) FROM jobs WHERE status = 'COMPLETED'"))


def run_worker(name: str, server: Path, sources: list[Path]) -> bool:
    with (
        tempfile.TemporaryDirectory(prefix="dv-compare-") as scratch,
        object_store() as store,
        database(name, server) as (admin, url),
    ):
        elapsed, peak, failed = work(server, admin, url, store, scratch, sources)
        rows = sql(
            admin,
            """SELECT input->>'source_name' || ': ' || status || ', attempt ' || attempt || ', '
              || coalesce(round(extract(epoch FROM completed_at - started_at)::numeric, 1)::text,
                'no') || ' s'
              FROM jobs ORDER BY created_at""",
        )
        finished = completed(admin)
    print(f"{name} worker: {elapsed:.1f} s, peak {peak:.0f} MB, {failed} failed visuals")
    print(rows, flush=True)
    return failed == 0 and finished == len(sources)


@dataclass
class Api:
    port: int
    token: str
    process: subprocess.Popen


@contextmanager
def api(name: str, server: Path, source: Path) -> Generator[Api]:
    keys, token = identity()
    port = free_port()
    with (
        tempfile.TemporaryDirectory(prefix="dv-compare-") as scratch,
        object_store() as store,
        database(name, server) as (admin, url),
    ):
        work(server, admin, url, store, scratch, [source])
        if completed(admin) != 1:
            raise SystemExit(f"{name}: the worker did not import {source.name}")
        environment = settings(url, store, scratch)
        environment |= {
            "DATAVIZ_JWKS_JSON": keys,
            "DATAVIZ_OIDC_AUDIENCES": "aud",
            "DATAVIZ_CORS_ORIGINS": "https://app.test",
            "DATAVIZ_ALLOWED_HOSTS": "testserver,127.0.0.1",
        }
        with Path(scratch, "http.log").open("wb") as output:
            process = subprocess.Popen(
                [server, "serve", "--port", str(port)],
                env=environment,
                stdout=output,
                stderr=output,
            )
            try:
                wait_for(port, process)
                yield Api(port, token, process)
            finally:
                stop(process)


def encoded(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def identity(hours: int = 1) -> tuple[str, str]:
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec, utils

    key = ec.generate_private_key(ec.SECP256R1())
    point = key.public_key().public_numbers()
    x, y = (encoded(value.to_bytes(32, "big")) for value in (point.x, point.y))
    keys = {"one": {"keys": [{"kty": "EC", "crv": "P-256", "x": x, "y": y, "kid": "k"}]}}
    claims = {
        "iss": "one",
        "aud": "aud",
        "sub": "ana",
        "tenant_id": "t1",
        "scope": "dataviz:read dataviz:write jobs:run",
        "exp": int(time.time()) + 3600 * hours,
    }
    header = {"alg": "ES256", "kid": "k"}
    message = ".".join(encoded(json.dumps(part).encode()) for part in (header, claims))
    r, s = utils.decode_dss_signature(key.sign(message.encode(), ec.ECDSA(hashes.SHA256())))
    return json.dumps(keys), f"{message}.{encoded(r.to_bytes(32, 'big') + s.to_bytes(32, 'big'))}"


def main() -> int:
    os.umask(0o077)
    sources = [Path(name) for name in sys.argv[1:]] or demos(DEMOS)
    require([*SERVERS.values(), HYPERD, *sources])
    show_load()
    passed = [run_worker(name, server, sources) for name, server in SERVERS.items()]
    return 0 if all(passed) else 1


if __name__ == "__main__":
    sys.exit(main())
