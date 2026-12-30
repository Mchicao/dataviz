from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import socket
import subprocess
import sys
from contextlib import closing
from pathlib import Path
from time import perf_counter
from typing import Any

import psycopg2
from psycopg2 import sql
from psycopg2.extensions import make_dsn, parse_dsn

_REPO_ROOT = Path(__file__).resolve().parents[2]


def _dataviz_tools_binary() -> Path:
    suffix = ".exe" if os.name == "nt" else ""
    override = os.environ.get("DATAVIZ_TOOLS_BINARY")
    if override:
        candidate = Path(override)
        if candidate.is_file() and not candidate.is_symlink():
            return candidate
        raise FileNotFoundError(f"DATAVIZ_TOOLS_BINARY not found: {candidate}")
    built = [
        candidate
        for profile in ("release", "debug")
        if (candidate := _REPO_ROOT / "rust/target" / profile / f"dataviz-tools{suffix}").is_file()
        and not candidate.is_symlink()
    ]
    if built:
        return max(built, key=lambda path: path.stat().st_mtime)
    raise FileNotFoundError(
        "dataviz-tools binary not found under rust/target/{release,debug}"
    )


def _migration_manifest() -> dict[int, tuple[str, frozenset[str]]]:
    proc = subprocess.run(
        [str(_dataviz_tools_binary()), "migration-manifest"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
        timeout=30,
    )
    raw = json.loads(proc.stdout)
    if not isinstance(raw, dict):
        raise ValueError("Invalid migration manifest payload")
    manifest: dict[int, tuple[str, frozenset[str]]] = {}
    for version_key, entry in raw.items():
        if not isinstance(entry, dict) or not isinstance(entry.get("sha256"), str):
            raise ValueError("Invalid migration manifest entry")
        legacy_raw = entry.get("legacy_sha256", ())
        if not isinstance(legacy_raw, list) or any(not isinstance(item, str) for item in legacy_raw):
            raise ValueError("Invalid migration manifest legacy digests")
        manifest[int(version_key)] = (entry["sha256"], frozenset(legacy_raw))
    return manifest


def _migration_digest_matches(
    digest: str | None, expected: str, legacy: frozenset[str]
) -> bool:
    return digest == expected or (digest is not None and digest in legacy)


HISTORY = "schema_migrations"
PG_ENV = {
    "host": "PGHOST",
    "hostaddr": "PGHOSTADDR",
    "user": "PGUSER",
    "port": "PGPORT",
    "dbname": "PGDATABASE",
    "password": "PGPASSWORD",
    "connect_timeout": "PGCONNECT_TIMEOUT",
    "sslmode": "PGSSLMODE",
    "sslrootcert": "PGSSLROOTCERT",
    "sslcert": "PGSSLCERT",
    "sslkey": "PGSSLKEY",
    "gssencmode": "PGGSSENCMODE",
}


class PostgresTransportError(ValueError):
    pass


def _check_transport(params: dict[str, str]) -> None:
    endpoint = {k: params[k] for k in ("host", "hostaddr", "sslmode") if k in params}
    check = subprocess.run(
        [str(_dataviz_tools_binary()), "check-postgres"],
        input=make_dsn(**endpoint),
        env=_environment({}),
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=30,
        check=False,
    )
    if check.returncode:
        raise PostgresTransportError(check.stderr.strip())


def _parameters(dsn: str) -> dict[str, str]:
    params = parse_dsn(dsn)
    if "hostaddr" in params and "host" not in params:
        _check_transport(params)
    name = params.get("dbname", "")
    if (
        params.keys() - PG_ENV.keys()
        or "hostaddr" in params
        or "gssencmode" in params
        or not params.get("user")
        or not params.get("host")
        or "," in params["host"]
        or not re.fullmatch(r"[A-Za-z0-9_-]{1,63}", name)
        or name.lower() in {"postgres", "template0", "template1"}
    ):
        raise ValueError("Expected one explicit PostgreSQL endpoint and a dedicated database")
    params.setdefault("port", "5432")
    if not params["port"].isdigit() or not 1 <= int(params["port"]) <= 65535:
        raise ValueError("Invalid port")
    params.setdefault("connect_timeout", "10")
    if not params["host"].startswith("/"):
        addresses = socket.getaddrinfo(params["host"], int(params["port"]), type=socket.SOCK_STREAM)
        params["hostaddr"] = addresses[0][4][0]
    _check_transport(params)
    params["gssencmode"] = "disable"
    return params


def _environment(params: dict[str, str]) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PG", "DRILL_"))}
    env.update({PG_ENV[k]: v for k, v in params.items()})
    return env


def check_target(cursor, expected: str) -> None:
    cursor.execute("""
        SELECT current_database(),
            NOT EXISTS (SELECT FROM pg_catalog.pg_namespace
                        WHERE nspname NOT IN ('public','pg_catalog','information_schema','pg_toast'))
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend WHERE objid >= 16384)
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_class WHERE oid >= 16384)
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_largeobject_metadata)
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_stat_activity
                            WHERE datname=current_database() AND pid<>pg_backend_pid())
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_database
                            WHERE datname=current_database() AND datistemplate)
    """)
    if cursor.fetchone() != (expected, True):
        raise ValueError("Restore requires an empty, idle, non-template database")


def _tables(cursor) -> dict[str, str | None]:
    cursor.execute("""
        SELECT c.relname::text, a.attname::text
        FROM pg_catalog.pg_class c
        LEFT JOIN pg_catalog.pg_attribute a
          ON a.attrelid=c.oid AND NOT a.attisdropped
         AND a.attname=CASE c.relname WHEN 'tenants' THEN 'id' ELSE 'tenant_id' END
         AND c.relrowsecurity AND c.relforcerowsecurity
         AND EXISTS (SELECT FROM pg_catalog.pg_policy p WHERE p.polrelid=c.oid)
        WHERE c.relnamespace='public'::regnamespace AND c.relkind IN ('r','p')
        ORDER BY c.relname
    """)
    return dict(cursor.fetchall())


def _inventory(connection) -> dict[str, Any]:
    with connection.cursor() as cursor:
        cursor.execute("SET LOCAL TIME ZONE 'UTC'")
        cursor.execute("SET LOCAL DateStyle = 'ISO, YMD'")
        cursor.execute("SET LOCAL row_security = off")
        cursor.execute("SELECT version,sha256 FROM public.schema_migrations ORDER BY version")
        versions = dict(cursor.fetchall())
        expected = _migration_manifest()
        if (
            not expected
            or max(expected) < 26
            or versions.keys() != expected.keys()
            or not all(
                _migration_digest_matches(versions[v], h, legacy)
                for v, (h, legacy) in expected.items()
            )
        ):
            raise ValueError("Unexpected migration history")
        tables = _tables(cursor)
    counts = {}
    digests = {}
    for table in tables:
        digest = hashlib.sha256()
        count = 0
        with connection.cursor(name="drill_rows") as rows:
            rows.itersize = 128
            rows.execute(
                sql.SQL("""
                SELECT sha256(convert_to(to_jsonb(t)::text,'UTF8')) AS digest
                FROM public.{} t ORDER BY digest
            """).format(sql.Identifier(table))
            )
            for (value,) in rows:
                digest.update(value)
                count += 1
        counts[table] = count
        digests[table] = digest.hexdigest()
    return {"migrations": list(versions), "counts": counts, "digests": digests}


def _isolation(cursor) -> dict[str, int]:
    keys = _tables(cursor)
    keys.pop(HISTORY, None)
    exposed = [table for table, key in keys.items() if key is None]
    if not keys or exposed:
        raise ValueError(f"Tables without forced tenant isolation: {exposed}")
    cursor.execute("""
        SELECT t.id FROM public.tenants t
        WHERE EXISTS (SELECT FROM public.projects WHERE tenant_id=t.id)
          AND EXISTS (SELECT FROM public.enterprise_document_chunks WHERE tenant_id=t.id)
          AND EXISTS (SELECT FROM public.role_assignments WHERE tenant_id=t.id)
        ORDER BY t.id LIMIT 1
    """)
    populated = cursor.fetchone()
    if not populated:
        raise ValueError("Missing populated tenant")
    cursor.execute("SELECT id FROM public.tenants WHERE id<>%s ORDER BY id LIMIT 1", populated)
    other = cursor.fetchone()
    if not other:
        raise ValueError("A second tenant is required")
    tenants = (populated[0], other[0])
    stored = {}
    for table, key in keys.items():
        for tenant in tenants:
            cursor.execute(
                sql.SQL("SELECT count(*) FROM public.{table} WHERE {key}=%s").format(
                    key=sql.Identifier(key), table=sql.Identifier(table)
                ),
                (tenant,),
            )
            stored[table, tenant] = cursor.fetchone()[0]
    cursor.execute("SET LOCAL row_security = on")
    cursor.execute("SET LOCAL ROLE pg_read_all_data")
    cursor.execute("SELECT rolsuper,rolbypassrls FROM pg_roles WHERE rolname=current_user")
    if cursor.fetchone() != (False, False):
        raise ValueError("Probe role must enforce RLS")
    leaks = {}
    for table, key in keys.items():
        leaks[table] = 0
        for tenant in tenants:
            cursor.execute("SELECT set_config('app.tenant_id',%s,true)", (tenant,))
            cursor.execute(
                sql.SQL("""
                SELECT count(*) FILTER (WHERE {key}=%s),count(*) FILTER (WHERE {key}<>%s)
                FROM public.{table}
            """).format(key=sql.Identifier(key), table=sql.Identifier(table)),
                (tenant, tenant),
            )
            own, foreign = cursor.fetchone()
            if own != stored[table, tenant]:
                raise ValueError("Rows visible to a tenant differ from its stored rows")
            leaks[table] += foreign
    return leaks


def run_drill(
    source_dsn: str, target_dsn: str, dump: Path, *, tool_prefix: tuple[str, ...] = ()
) -> dict[str, Any]:
    started = perf_counter()
    report: dict[str, Any] = {
        "passed": False,
        "dump_sha256": None,
        "dump_bytes": 0,
        "table_counts": {},
        "isolation_verified": False,
    }
    stage = "configuration"
    try:
        if any(os.getenv(key) for key in ("PGSERVICE", "PGOPTIONS", "PGHOSTADDR")):
            raise ValueError("Conflicting PostgreSQL environment overrides")
        source, target = _parameters(source_dsn), _parameters(target_dsn)
        if (
            source.get("hostaddr", source["host"]) == target.get("hostaddr", target["host"])
            and source["port"] == target["port"]
            and source["dbname"] == target["dbname"]
        ):
            raise ValueError("Restore target must differ from the source")
        stage = "target_preflight"
        with closing(psycopg2.connect(**target)) as restored, restored.cursor() as cursor:
            restored.autocommit = True
            check_target(cursor, target["dbname"])
            stage = "source_inventory"
            with closing(psycopg2.connect(**source)) as original, original.cursor() as snapshot:
                original.set_session(isolation_level="REPEATABLE READ", readonly=True)
                snapshot.execute("SELECT pg_export_snapshot()")
                snapshot_id = snapshot.fetchone()[0]
                before = _inventory(original)
                report["table_counts"]["source"] = before["counts"]
                stage = "pg_dump"
                common = ("--no-owner", "--no-privileges", "--no-password")
                with open(
                    dump, "x+b", opener=lambda path, flags: os.open(path, flags, 0o600)
                ) as archive:
                    subprocess.run(
                        [
                            *tool_prefix,
                            "pg_dump",
                            "--format=custom",
                            *common,
                            "--snapshot",
                            snapshot_id,
                        ],
                        env=_environment(source),
                        stdout=archive,
                        stderr=subprocess.PIPE,
                        check=True,
                    )
                    original.rollback()
                    report["dump_bytes"] = archive.seek(0, os.SEEK_END)
                    archive.seek(0)
                    report["dump_sha256"] = hashlib.file_digest(archive, "sha256").hexdigest()
                    archive.seek(0)
                    if not report["dump_bytes"]:
                        raise ValueError("Empty dump")
                    stage = "target_recheck"
                    check_target(cursor, target["dbname"])
                    stage = "pg_restore"
                    subprocess.run(
                        [
                            *tool_prefix,
                            "pg_restore",
                            "--exit-on-error",
                            "--single-transaction",
                            *common,
                            "--dbname",
                            target["dbname"],
                        ],
                        env=_environment(target),
                        stdin=archive,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.PIPE,
                        check=True,
                    )
            stage = "restore_inventory"
            restored.autocommit = False
            restored.set_session(isolation_level="REPEATABLE READ", readonly=True)
            after = _inventory(restored)
            report["table_counts"]["restored"] = after["counts"]
            report["table_digests"] = {"source": before["digests"], "restored": after["digests"]}
            report["migrations"] = after["migrations"]
            report["integrity_verified"] = before == after
            stage = "isolation"
            report["leaked_rows"] = _isolation(cursor)
            report["isolation_verified"] = not any(report["leaked_rows"].values())
            report["passed"] = report["integrity_verified"] and report["isolation_verified"]
    except (psycopg2.Error, OSError, ValueError, subprocess.SubprocessError) as exc:
        report["failed_stage"] = stage
        report["error"] = type(exc).__name__
        if isinstance(exc, PostgresTransportError):
            report["hint"] = str(exc)
        if isinstance(exc, psycopg2.Error):
            report["sqlstate"] = exc.pgcode
    report["duration_ms"] = (perf_counter() - started) * 1000
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Dump a trusted DRILL_SOURCE_DSN and restore into an empty DRILL_TARGET_DSN. "
        "Both require explicit host, database and user, and sslmode=verify-full for external hosts. "
        "Use an administrative role for inventory and SET ROLE pg_read_all_data for the isolation probe."
    )
    parser.add_argument("--dump", type=Path, required=True, help="New custom-format archive path")
    args = parser.parse_args(argv)
    report = run_drill(
        os.getenv("DRILL_SOURCE_DSN", ""), os.getenv("DRILL_TARGET_DSN", ""), args.dump
    )
    sys.stdout.write(json.dumps(report) + "\n")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
