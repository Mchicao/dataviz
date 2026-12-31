from __future__ import annotations

import hashlib
import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import time
from contextlib import closing, contextmanager
from pathlib import Path
from unittest.mock import Mock

import psycopg2
import pytest
from psycopg2.extensions import make_dsn

from scripts.deploy import pg_backup_restore_drill as drill

ROOT = Path(__file__).resolve().parents[2]
MIGRATION_FILES = sorted((ROOT / "rust/service-store/migrations").glob("0*.sql"))
MIGRATIONS = [int(path.name[:4]) for path in MIGRATION_FILES]
MIGRATED_TABLES = {
    table
    for path in MIGRATION_FILES
    for table in re.findall(
        r"^CREATE TABLE (?:IF NOT EXISTS )?(?:public\.)?(\w+)",
        path.read_text(encoding="utf-8"),
        re.MULTILINE,
    )
} | {"connector_credentials_legacy_0016"}
POSTGRES_MAJORS = (17, 16)
INITDB_VERSION = re.compile(rb"\(PostgreSQL\) (?:16|17)\.")


@pytest.mark.parametrize(
    "name", ["postgres", "template0", "template1", "", "dbname=prod", "source"]
)
def test_unsafe_target_never_starts_dump(monkeypatch, tmp_path, name):
    connect = Mock(side_effect=AssertionError("unsafe database connection"))
    monkeypatch.setattr(drill.psycopg2, "connect", connect)
    result = drill.run_drill(
        "host=localhost dbname=source user=admin",
        f"host=localhost dbname='{name}' user=admin",
        tmp_path / "backup",
    )
    assert not result["passed"] and not result["isolation_verified"]
    connect.assert_not_called()


@pytest.mark.parametrize("rejected", [0, 1])
def test_transport_checked_before_connecting_without_forwarding_credentials(
    monkeypatch, tmp_path, rejected
):
    monkeypatch.setenv("DRILL_SOURCE_DSN", "sensitive")
    monkeypatch.setattr(drill, "_dataviz_tools_binary", lambda: Path("dataviz-tools"))
    monkeypatch.setattr(
        socket, "getaddrinfo", lambda *_a, **_kw: [(0, 0, 0, "", ("203.0.113.4", 5432))]
    )
    checked = []

    def check(command, *, input, env, **kwargs):
        assert command == ["dataviz-tools", "check-postgres"]
        assert "DRILL_SOURCE_DSN" not in env and "PGPASSWORD" not in env
        checked.append(drill.parse_dsn(input))
        return subprocess.CompletedProcess(
            command, int(len(checked) > rejected), stderr="add sslmode=verify-full\n"
        )

    monkeypatch.setattr(subprocess, "run", check)
    monkeypatch.setattr(
        drill.psycopg2, "connect", Mock(side_effect=AssertionError("unsafe connection"))
    )
    report = drill.run_drill(
        "host=db.example user=hidden password=sensitive dbname=source sslmode=verify-full",
        "host=db user=hidden password=sensitive dbname=restore",
        tmp_path / "backup",
    )
    assert (
        checked
        == [
            {"host": "db.example", "hostaddr": "203.0.113.4", "sslmode": "verify-full"},
            {"host": "db", "hostaddr": "203.0.113.4"},
        ][: rejected + 1]
    )
    assert report["failed_stage"] == "configuration" and report["hint"] == "add sslmode=verify-full"
    assert "hidden" not in json.dumps(report) and "sensitive" not in json.dumps(report)


@pytest.mark.parametrize("sslmode", ["", " sslmode=verify-full"])
def test_address_without_a_host_reports_the_shared_refusal(monkeypatch, tmp_path, sslmode):
    refusal = "PostgreSQL DSN must name one host for each hostaddr"
    monkeypatch.setattr(drill, "_dataviz_tools_binary", lambda: Path("dataviz-tools"))
    checked = []

    def check(command, *, input, **_kw):
        checked.append(drill.parse_dsn(input))
        return subprocess.CompletedProcess(command, 1, stderr=f"{refusal}\n")

    monkeypatch.setattr(subprocess, "run", check)
    monkeypatch.setattr(
        drill.psycopg2, "connect", Mock(side_effect=AssertionError("unsafe connection"))
    )
    report = drill.run_drill(
        f"hostaddr=10.1.2.3 user=hidden password=sensitive dbname=source{sslmode}",
        "host=db user=hidden password=sensitive dbname=restore",
        tmp_path / "backup",
    )
    assert report["failed_stage"] == "configuration" and report.get("hint") == refusal
    assert [params["hostaddr"] for params in checked] == ["10.1.2.3"]
    assert not {"user", "password", "dbname"} & checked[0].keys()


def test_encryption_is_never_negotiated_through_gss(monkeypatch):
    monkeypatch.setattr(drill, "_dataviz_tools_binary", lambda: Path("dataviz-tools"))
    monkeypatch.setattr(
        subprocess, "run", lambda command, **_kw: subprocess.CompletedProcess(command, 0, stderr="")
    )
    dsn = "host=/run/postgresql user=admin dbname=source"
    environment = drill._environment(drill._parameters(dsn))
    assert environment["PGGSSENCMODE"] == "disable"
    with pytest.raises(ValueError, match="explicit PostgreSQL endpoint"):
        drill._parameters(f"{dsn} gssencmode=prefer")


@pytest.mark.parametrize("state", [("wrong", True), ("restore", False), None])
def test_refuses_unverified_or_occupied_target(state):
    cursor = Mock()
    cursor.fetchone.return_value = state
    with pytest.raises(ValueError):
        drill.check_target(cursor, "restore")


def test_isolation_refuses_a_table_without_forced_row_security():
    cursor = Mock()
    cursor.fetchall.return_value = [
        ("projects", "tenant_id"),
        ("schema_migrations", None),
        ("upload_links", None),
    ]
    with pytest.raises(ValueError, match=r"\['upload_links'\]"):
        drill._isolation(cursor)


def test_isolation_refuses_rows_hidden_from_their_own_tenant():
    cursor = Mock()
    cursor.fetchall.return_value = [("projects", "tenant_id"), ("schema_migrations", None)]
    cursor.fetchone.side_effect = [("alpha",), ("beta",), (2,), (1,), (False, False), (1, 0)]
    with pytest.raises(ValueError, match="differ from its stored rows"):
        drill._isolation(cursor)


def test_cli_error_report_does_not_disclose_credentials(monkeypatch, capsys, tmp_path: Path):
    monkeypatch.setenv(
        "DRILL_SOURCE_DSN", "postgresql://privateuser:privatepassword@localhost/source"
    )
    monkeypatch.setenv(
        "DRILL_TARGET_DSN", "host=localhost dbname=restore user=hidden password=sensitive"
    )
    monkeypatch.setattr(
        drill.psycopg2,
        "connect",
        Mock(side_effect=psycopg2.Error("privateuser privatepassword hidden sensitive")),
    )
    assert drill.main(["--dump", str(tmp_path / "unused")]) == 1
    captured = capsys.readouterr()
    for secret in ("privateuser", "privatepassword", "hidden", "sensitive"):
        assert secret not in captured.out + captured.err
    report = json.loads(captured.out)
    assert report["passed"] is report["isolation_verified"] is False
    assert report["dump_sha256"] is None and report["dump_bytes"] == 0
    assert report["duration_ms"] >= 0 and report["table_counts"] == {}


@contextmanager
def _cluster_directory(tmp_path, monkeypatch):
    root = Path("/usr/lib/postgresql")
    if os.name == "nt":
        root = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "PostgreSQL"
    for major in POSTGRES_MAJORS:
        bin_dir = str(root / str(major) / "bin")
        if shutil.which("initdb", path=bin_dir):
            monkeypatch.setenv("PATH", bin_dir + os.pathsep + os.environ["PATH"])
            break
    if shutil.which("initdb") and INITDB_VERSION.search(
        subprocess.check_output(["initdb", "--version"])
    ):
        if os.name != "nt" and os.geteuid() == 0:
            pytest.skip("initdb requires a non-root user")
        yield (), tmp_path.as_posix()
        return
    if os.name != "nt" or not shutil.which("wsl.exe"):
        pytest.skip("PostgreSQL 16 or 17 binaries unavailable")
    for major in POSTGRES_MAJORS:
        prefix = (
            "wsl.exe",
            "-d",
            "Ubuntu",
            "--cd",
            "/tmp",
            "--",
            "env",
            f"PATH=/usr/lib/postgresql/{major}/bin:/usr/bin:/bin",
        )
        version = subprocess.run([*prefix, "initdb", "--version"], capture_output=True)
        if not version.returncode and INITDB_VERSION.search(version.stdout):
            break
    else:
        pytest.skip("PostgreSQL 16 or 17 unavailable locally or in WSL Ubuntu")
    temporary = (
        "import pathlib,tempfile\n"
        "root=pathlib.Path('/tmp/dataviz-wave7')\n"
        "root.mkdir(mode=0o700,exist_ok=True)\n"
        "with tempfile.TemporaryDirectory(dir=root) as directory:\n"
        "    print(directory,flush=True)\n"
        "    input()\n"
    )
    with subprocess.Popen(
        [*prefix, "python3", "-c", temporary],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ) as holder:
        directory = holder.stdout.readline().strip()
        try:
            assert directory.startswith("/tmp/dataviz-wave7/tmp")
            yield prefix, directory
        finally:
            holder.communicate("\n", timeout=30)
            assert holder.returncode == 0


@pytest.fixture
def cluster(tmp_path, monkeypatch):
    for name in tuple(os.environ):
        if name.startswith("PG"):
            monkeypatch.delenv(name)
    with _cluster_directory(tmp_path, monkeypatch) as (prefix, directory):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        data = directory + "/data"
        password = secrets.token_hex(24)
        user = "admin_" + secrets.token_hex(8)
        options = dict(host="127.0.0.1", port=port, user=user, password=password, connect_timeout=3)
        pwfile = "/dev/stdin"
        if os.name == "nt" and not prefix:
            pwfile = directory + "/init-secret"
            Path(pwfile).write_text(password, encoding="ascii")
        try:
            relay = (
                (
                    "python3",
                    "-c",
                    "import subprocess,sys;sys.exit(subprocess.run(sys.argv[1:],input=sys.stdin.buffer.read()).returncode)",
                )
                if prefix
                else ()
            )
            init = subprocess.run(
                [
                    *prefix,
                    *relay,
                    "initdb",
                    "-D",
                    data,
                    "-U",
                    user,
                    "--no-locale",
                    "-E",
                    "UTF8",
                    "--auth-host=scram-sha-256",
                    "--auth-local=trust",
                    "--pwfile=" + pwfile,
                ],
                input=(password + "\n").encode(),
                capture_output=True,
            )
            if init.returncode:
                pytest.fail(
                    init.stderr.decode(errors="replace").replace(password, "REDACTED")[-500:]
                )
        finally:
            if pwfile != "/dev/stdin":
                Path(pwfile).unlink()
        ctl = [*prefix, "pg_ctl", "-D", data, "-w"]
        started = False
        try:
            subprocess.run(
                [
                    *ctl,
                    "-l",
                    directory + "/postgres.log",
                    "-o",
                    f"-p {port} -h 127.0.0.1 -c unix_socket_directories='' -c log_statement=none",
                    "start",
                ],
                capture_output=True,
                check=True,
            )
            started = True
            for attempt in range(20):
                try:
                    admin = psycopg2.connect(**options, dbname="postgres")
                    break
                except psycopg2.OperationalError:
                    if attempt == 19:
                        raise
                    time.sleep(0.15)
            with closing(admin), admin.cursor() as cursor:
                admin.autocommit = True
                cursor.execute("SELECT current_setting('data_directory'), current_user")
                if cursor.fetchone() != (data, user) or admin.server_version // 10000 not in POSTGRES_MAJORS:
                    pytest.fail("Refusing to initialize an unverified cluster")
                cursor.execute("CREATE DATABASE drill_source TEMPLATE template0")
                cursor.execute("CREATE DATABASE drill_restore TEMPLATE template0")
            with monkeypatch.context() as runtime:
                if prefix:
                    runtime.setenv(
                        "WSLENV",
                        "PGHOST:PGHOSTADDR:PGPORT:PGDATABASE:PGUSER:PGPASSWORD:PGCONNECT_TIMEOUT",
                    )
                yield options, prefix
        finally:
            if started or subprocess.run([*ctl, "status"], capture_output=True).returncode == 0:
                subprocess.run([*ctl, "stop", "-m", "fast"], capture_output=True, check=True)


def _server_binary():
    suffix = ".exe" if os.name == "nt" else ""
    built = [
        candidate
        for profile in ("release", "debug")
        if (candidate := ROOT / "rust/target" / profile / f"dataviz-server{suffix}").is_file()
    ]
    if not built:
        pytest.skip("dataviz-server binary unavailable")
    return max(built, key=lambda path: path.stat().st_mtime)


def _tenant(cursor, tenant):
    cursor.execute("SELECT set_config('app.tenant_id',%s,true)", (tenant,))


def _seed(source, options):
    with closing(psycopg2.connect(source)) as connection, connection.cursor() as cursor:
        connection.autocommit = True
        for migration in MIGRATION_FILES:
            if int(migration.name[:4]) > 16:
                break
            cursor.execute(migration.read_text(encoding="utf-8"))
        cursor.execute(
            """INSERT INTO connector_credentials(tenant_id,source_id,key_id,ciphertext,created_by)
               VALUES ('alpha','legacy','fixture',%s,'fixture')""",
            (bytes(32),),
        )
    url = (
        f"postgresql://{options['user']}:{options['password']}"
        f"@{options['host']}:{options['port']}/drill_source"
    )
    subprocess.run(
        [str(_server_binary()), "migrate"],
        env={**os.environ, "DATAVIZ_ADMIN_DATABASE_URL": url},
        capture_output=True,
        check=True,
        timeout=60,
    )
    with closing(psycopg2.connect(source)) as connection:
        for tenant, term in (("alpha", "quartz"), ("beta", "amber")):
            body = f"{term} evidence"
            digest = hashlib.sha256(body.encode()).hexdigest()
            with connection, connection.cursor() as cursor:
                _tenant(cursor, tenant)
                cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Workspace')", (tenant,))
                cursor.execute(
                    "INSERT INTO projects(tenant_id,id,name) VALUES (%s,'sales','Sales')", (tenant,)
                )
                cursor.execute(
                    """INSERT INTO versions(tenant_id,project_id,id,version_number,checksum)
                       VALUES (%s,'sales','first',1,%s)""",
                    (tenant, "a" * 64),
                )
                cursor.execute(
                    """INSERT INTO role_assignments(tenant_id,principal_id,scope,resource_id,role)
                       VALUES (%s,'reader','organization',%s,'viewer')""",
                    (tenant, tenant),
                )
                cursor.execute(
                    """INSERT INTO permission_assignments
                       (tenant_id,principal_id,scope,resource_id,permission)
                       VALUES (%s,'reader','project','sales','read')""",
                    (tenant,),
                )
                cursor.execute(
                    """INSERT INTO enterprise_source_bindings
                       (tenant_id,project_id,source_id,generation,binding_kind,active,
                        allowed_principals)
                       VALUES (%s,'sales','wiki',4,'managed',true,'{reader}')""",
                    (tenant,),
                )
                cursor.execute(
                    """INSERT INTO enterprise_documents
                       (tenant_id,project_id,source_id,document_id,payload,readers,search_text)
                       VALUES (%s,'sales','wiki','note',%s,'{reader}',%s)""",
                    (tenant, json.dumps({"id": "note", "title": "Runbook", "text": body}), body),
                )
                cursor.execute(
                    """INSERT INTO enterprise_document_chunks
                       (tenant_id,project_id,source_id,document_id,ordinal,chunk_id,start_char,
                        end_char,heading,body,document_checksum,content_checksum,token_count,
                        search_vector)
                       VALUES (%s,'sales','wiki','note',0,%s,0,%s,'Runbook',%s,%s,%s,2,
                               to_tsvector('simple',%s))""",
                    (tenant, digest, len(body), body, digest, digest, body),
                )


def _check_search(options):
    reader_password = secrets.token_hex(24)
    with (
        closing(psycopg2.connect(**options, dbname="drill_restore")) as admin,
        admin.cursor() as cursor,
    ):
        cursor.execute(
            "CREATE ROLE drill_reader LOGIN NOSUPERUSER NOBYPASSRLS PASSWORD %s", (reader_password,)
        )
        cursor.execute("GRANT SELECT ON ALL TABLES IN SCHEMA public TO drill_reader")
        admin.commit()
    dsn = make_dsn(
        **{
            **options,
            "dbname": "drill_restore",
            "user": "drill_reader",
            "password": reader_password,
        }
    )
    search = """SELECT c.body FROM enterprise_documents d JOIN enterprise_document_chunks c
                USING (tenant_id,project_id,source_id,document_id)
                WHERE 'reader'=ANY(d.readers)
                  AND c.search_vector @@ plainto_tsquery('simple',%s)"""
    with closing(psycopg2.connect(dsn)) as connection:
        for tenant, own, other in (("alpha", "quartz", "amber"), ("beta", "amber", "quartz")):
            with connection, connection.cursor() as cursor:
                _tenant(cursor, tenant)
                cursor.execute(search, (own,))
                assert cursor.fetchall() == [(f"{own} evidence",)]
                cursor.execute(search, (other,))
                assert cursor.fetchall() == []
        with connection, connection.cursor() as cursor:
            cursor.execute(search, ("evidence",))
            assert cursor.fetchall() == []


@pytest.mark.integration
def test_live_backup_restore_and_knowledge_search(cluster, tmp_path):
    options, prefix = cluster
    source = make_dsn(**options, dbname="drill_source")
    target = make_dsn(**options, dbname="drill_restore")
    _seed(source, options)
    dump = tmp_path / "data.dump"
    report = drill.run_drill(source, target, dump, tool_prefix=prefix)
    assert report["passed"], json.dumps(report)
    assert report["dump_sha256"] == hashlib.sha256(dump.read_bytes()).hexdigest()
    assert report["dump_bytes"] == dump.stat().st_size > 0
    assert report["migrations"] == MIGRATIONS
    counts = report["table_counts"]["restored"]
    assert report["table_counts"]["source"] == counts
    assert counts.keys() == MIGRATED_TABLES
    assert report["leaked_rows"].keys() == MIGRATED_TABLES - {"schema_migrations"}
    assert {table: count for table, count in counts.items() if count} == {
        "schema_migrations": len(MIGRATIONS),
        "connector_credentials_legacy_0016": 1,
        "tenants": 2,
        "role_assignments": 2,
        "permission_assignments": 2,
        "projects": 2,
        "versions": 2,
        "enterprise_documents": 2,
        "enterprise_document_chunks": 2,
        "enterprise_source_bindings": 2,
    }
    assert report["table_digests"]["source"] == report["table_digests"]["restored"]
    assert report["isolation_verified"] and sum(report["leaked_rows"].values()) == 0
    assert options["password"] not in json.dumps(report)
    retry = drill.run_drill(source, target, tmp_path / "second.dump", tool_prefix=prefix)
    assert not retry["passed"] and retry["failed_stage"] == "target_preflight"
    assert not (tmp_path / "second.dump").exists()
    _check_search(options)
