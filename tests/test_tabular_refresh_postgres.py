
from __future__ import annotations

import os
import uuid
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import psycopg2
import pytest
from psycopg2 import sql

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.tabular.refresh import (
    InsertRunOutcome,
    TabularRefreshPoller,
    TabularRefreshRepository,
    TabularRefreshRunStatus,
    TabularRefreshScheduler,
    build_tabular_refresh_service,
    import_idempotency_key,
)

ADMIN_DSN = os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL")
DISPOSABLE_DSN = os.environ.get("DATAVIZ_TABULAR_REFRESH_DISPOSABLE_DATABASE_URL")
pytestmark = pytest.mark.skipif(
    not (DISPOSABLE_DSN or ADMIN_DSN), reason="no isolated PostgreSQL test target enabled")


@dataclass(frozen=True)
class SqlProfile:
    source_id: str
    profile_id: str = "sales"


class SqlDirectory:

    def __init__(self, source_id: str, *, drift_after_save: bool = False) -> None:
        self.source_id = source_id
        self.drift_after_save = drift_after_save

    def resolve(self, tenant_id: str, project_id: str, principal_id: str,
                profile_id: str) -> SqlProfile:
        identity = "pgsrc_" + "b" * 64 if self.drift_after_save else self.source_id
        return SqlProfile(source_id=identity, profile_id=profile_id)


class RecordingImporter:
    def __init__(self) -> None:
        self.calls: list[dict[str, object]] = []

    def __call__(self, tenant_id: str, project_id: str, *, directory: object,
                 profile_id: str, mode: str, principal_id: str, base_version: int,
                 base_checksum: str, idempotency_key: str, authorize: object,
                 cancel: object = lambda: False) -> dict[str, object]:
        self.calls.append({"idempotency_key": idempotency_key, "base_version": base_version,
                           "mode": mode})
        authorize()
        if cancel():
            raise RuntimeError("unexpected cancellation in synthetic import")
        return {"version": SimpleNamespace(id="version"), "replayed": False,
                "source_rows": 5, "target_rows": 5}


@pytest.fixture(scope="module")
def pg_target_dsn() -> str:
    target_dsn = DISPOSABLE_DSN or ADMIN_DSN
    assert target_dsn
    try:
        conn = psycopg2.connect(target_dsn, connect_timeout=1)
    except psycopg2.OperationalError as exc:
        pytest.skip(f"PostgreSQL test target unreachable: {exc}")
    conn.close()
    return target_dsn


@pytest.fixture
def database(pg_target_dsn: str):
    disposable = bool(DISPOSABLE_DSN)
    target_dsn = pg_target_dsn
    admin_connection = psycopg2.connect(target_dsn)
    with admin_connection.cursor() as cursor:
        cursor.execute("SELECT current_database(),current_setting('port'),current_setting('data_directory')")
        database_name, port, directory = cursor.fetchone()
    if disposable:
        assert database_name == "dataviz_refresh_test"
        assert directory.replace("\\", "/").startswith("/var/lib/postgresql/data"), \
            "disposable target must use container-local storage"
    else:
        assert database_name == "dataviz_oi_test" and port == "54439"
        assert directory.replace("\\", "/").endswith("/.cache/test_runs/priority134_postgres/data")
    admin = PostgresStore(target_dsn)
    admin.migrate()
    role = f"tbr_{uuid.uuid4().hex[:12]}"
    tenant = f"tbr_{uuid.uuid4().hex[:12]}"
    other_tenant = f"tbr_other_{uuid.uuid4().hex[:12]}"
    info = psycopg2.extensions.parse_dsn(target_dsn)
    role_password = (uuid.uuid4().hex + uuid.uuid4().hex) if disposable else None
    with admin_connection:
        with admin_connection.cursor() as cursor:
            if disposable:
                cursor.execute(sql.SQL("CREATE ROLE {} LOGIN PASSWORD %s NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB NOREPLICATION").format(sql.Identifier(role)), (role_password,))
            else:
                cursor.execute(sql.SQL("CREATE ROLE {} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB NOREPLICATION").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA public TO {}").format(sql.Identifier(role)))
            for identifier in (tenant, other_tenant):
                cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Synthetic test')", (identifier,))
                cursor.execute("INSERT INTO projects(tenant_id,id,name) VALUES (%s,'project','Synthetic')", (identifier,))
                cursor.execute("INSERT INTO versions(tenant_id,project_id,id,version_number,checksum) VALUES (%s,'project','version',1,%s)", (identifier, "a" * 64))
    if disposable:
        runtime_dsn = (f"postgresql://{role}:{role_password}@"
                       f"{info['host']}:{info['port']}/{database_name}")
    else:
        runtime_dsn = f"postgresql://{role}@127.0.0.1:54439/dataviz_oi_test"
    store = PostgresStore(runtime_dsn, require_restricted_runtime_login=True)
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id="owner", tenant_id=tenant, role=Role.OWNER,
                             scope=ResourceScope.PROJECT, resource_id="project"))
    principal = Principal(id="owner", tenant_id=tenant, issuer="https://test.example",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime.now(UTC) + timedelta(hours=1))
    yield store, tenant, other_tenant, principal, auth
    store.close()
    admin.close()
    admin_connection.close()


def make_scheduler(store: PostgresStore, auth: AuthorizationService, *,
                   drift_after_save: bool = False):
    directory = SqlDirectory("pgsrc_" + "a" * 64, drift_after_save=drift_after_save)
    return TabularRefreshScheduler(TabularRefreshRepository(store), directory=directory,
                                   authorization=auth)


def expire_lease(store: PostgresStore, tenant: str, run_id: str) -> None:
    with store.transaction(tenant) as cursor:
        cursor.execute("""UPDATE tabular_refresh_runs SET lease_expires_at=clock_timestamp()
                          -interval '1 second' WHERE tenant_id=%s AND id=%s""", (tenant, run_id))


def test_due_schedule_limit_skips_already_active_runs(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    now = datetime.now(UTC)
    for index in range(20):
        scheduler.save(principal, project_id="project", profile_id=f"active-{index}",
                       interval_seconds=60, next_due_at=now - timedelta(minutes=2))
    assert len(scheduler.enqueue_due(tenant, as_of=now)) == 20
    ready = scheduler.save(principal, project_id="project", profile_id="ready",
                           interval_seconds=60, next_due_at=now)
    with store.transaction(tenant) as cursor:
        cursor.execute("""UPDATE tabular_refresh_schedules SET next_due_at=%s
                          WHERE tenant_id=%s AND id<>%s""",
                       (now - timedelta(minutes=1), tenant, ready.id))

    runs = scheduler.enqueue_due(tenant, as_of=now)

    assert len(runs) == 1
    assert TabularRefreshRepository(store).get_run(tenant, runs[0]).schedule_id == ready.id


def test_tick_cursor_is_fenced_against_schedule_edits_and_newer_ticks(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    old = scheduler.save(principal, project_id="project", profile_id="sales", interval_seconds=60)
    future = datetime.now(UTC) + timedelta(days=1)
    edited = scheduler.save(principal, project_id="project", profile_id="sales",
                            interval_seconds=3600, next_due_at=future)
    repository = TabularRefreshRepository(store)
    repository.advance_next_due(tenant, old.id, old.next_due_at + timedelta(seconds=60),
                                expected_generation=old.generation, expected_due_at=old.next_due_at)
    assert scheduler.get(tenant, old.id).next_due_at == future
    repository.advance_next_due(tenant, edited.id, future + timedelta(seconds=3600),
                                expected_generation=edited.generation, expected_due_at=future)
    repository.advance_next_due(tenant, edited.id, future + timedelta(seconds=60),
                                expected_generation=edited.generation, expected_due_at=future)
    assert scheduler.get(tenant, edited.id).next_due_at == future + timedelta(seconds=3600)


def test_import_replay_base_comes_from_the_tenant_scoped_durable_ledger(database):
    store, tenant, other_tenant, _, _ = database
    key = import_idempotency_key("run-committed")
    with store.transaction(tenant) as cursor:
        cursor.execute("""INSERT INTO versions(tenant_id,project_id,id,version_number,checksum)
                          VALUES (%s,'project','new-draft',2,%s)""", (tenant, "b" * 64))
        cursor.execute("""INSERT INTO authoring_mutations(tenant_id,project_id,idempotency_key,
                       request_sha256,base_version,base_checksum,result_version_id,created_by)
                       VALUES (%s,'project',%s,%s,1,%s,'new-draft','owner')""",
                       (tenant, key, "c" * 64, "a" * 64))
    repository = TabularRefreshRepository(store)
    with store.transaction(other_tenant) as cursor:
        cursor.execute("""INSERT INTO versions(tenant_id,project_id,id,version_number,checksum)
                          VALUES (%s,'project','other-head',2,%s)""", (other_tenant, "d" * 64))
    assert repository.project_head(tenant, "project") == (2, "b" * 64)
    assert repository.import_base(tenant, "project", key) == (1, "a" * 64)
    assert repository.import_base(tenant, "project", "uncommitted") == (2, "b" * 64)
    assert repository.import_base(other_tenant, "project", key) == (2, "d" * 64)


def test_duplicate_ticks_claim_fence_and_success_metadata(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    schedule = scheduler.save(principal, project_id="project", profile_id="sales",
                              interval_seconds=60,
                              next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    first = scheduler.enqueue_due(tenant)
    assert len(first) == 1
    assert scheduler.enqueue_due(tenant) == ()
    repository = TabularRefreshRepository(store)
    claimed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert claimed is not None
    run, token = claimed
    assert run.id == first[0] and run.status is TabularRefreshRunStatus.RUNNING
    stale = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert stale is None
    assert not repository.complete_run(tenant, run.id, "wrong-token",
                                       now=datetime.now(UTC), draft_version_id="version",
                                       source_rows=5)
    assert repository.complete_run(tenant, run.id, token, now=datetime.now(UTC),
                                   draft_version_id="version", source_rows=5)
    refreshed = scheduler.get(tenant, schedule.id)
    assert refreshed.last_success_run_id == run.id
    assert refreshed.last_success_version_id == "version" and refreshed.last_success_rows == 5
    assert repository.get_run(tenant, run.id).draft_version_id == "version"


def test_crash_reclaim_reuses_run_identity_and_exhaustion_metadata(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    schedule = scheduler.save(principal, project_id="project", profile_id="sales",
                              interval_seconds=60, max_attempts=2,
                              next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    scheduler.enqueue_due(tenant)
    repository = TabularRefreshRepository(store)
    crashed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert crashed is not None
    crashed_run, crashed_token = crashed
    expire_lease(store, tenant, crashed_run.id)
    reclaimed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert reclaimed is not None
    run, token = reclaimed
    assert (run.id, run.attempt) == (crashed_run.id, 2)
    assert not repository.complete_run(tenant, run.id, crashed_token,
                                       now=datetime.now(UTC), draft_version_id="version",
                                       source_rows=1)
    expire_lease(store, tenant, run.id)
    assert repository.sweep_stale_runs(tenant, now=datetime.now(UTC)) == 1
    failed = repository.get_run(tenant, run.id)
    assert failed.status is TabularRefreshRunStatus.FAILED
    assert failed.error_code == "LEASE_EXPIRED" and failed.draft_version_id is None
    assert scheduler.get(tenant, schedule.id).last_failure_code == "LEASE_EXPIRED"
    assert repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60) is None


def test_one_active_run_per_schedule_and_coalesced_slot(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    schedule = scheduler.save(principal, project_id="project", profile_id="sales",
                              interval_seconds=60,
                              next_due_at=datetime.now(UTC) - timedelta(minutes=10))
    repository = TabularRefreshRepository(store)
    assert len(scheduler.enqueue_due(tenant)) == 1
    first_run = repository.list_runs(tenant, schedule_id=schedule.id)[0]
    clash = first_run.model_copy(update={"id": str(uuid.uuid4()),
                                         "scheduled_for": first_run.scheduled_for
                                         + timedelta(seconds=60)})
    assert repository.insert_run(clash) is InsertRunOutcome.COALESCED
    moment = datetime.now(UTC) + timedelta(minutes=5)
    assert scheduler.enqueue_due(tenant, as_of=moment) == ()
    assert scheduler.get(tenant, schedule.id).next_due_at <= moment
    claimed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert claimed is not None
    run, token = claimed
    assert repository.complete_run(tenant, run.id, token, now=datetime.now(UTC),
                                   draft_version_id="version", source_rows=5)
    created = scheduler.enqueue_due(tenant, as_of=datetime.now(UTC) + timedelta(minutes=5))
    assert len(created) == 1


def test_runner_executes_reclaimed_run_with_stable_replay_key(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    scheduler.save(principal, project_id="project", profile_id="sales", interval_seconds=60,
                   next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    scheduler.enqueue_due(tenant)
    repository = TabularRefreshRepository(store)
    importer = RecordingImporter()
    from apps.dataviz_service.tabular.refresh import TabularRefreshRunner

    def resolver(tenant_id: str, principal_id: str) -> Principal:
        assert (tenant_id, principal_id) == (tenant, "owner")
        return principal

    runner = TabularRefreshRunner(repository, directory=SqlDirectory("pgsrc_" + "a" * 64),
                                  authorization=auth, principal_resolver=resolver,
                                  importer=importer, lease_seconds=60)
    crashed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert crashed is not None
    expire_lease(store, tenant, crashed[0].id)
    executed = runner.run_once(tenant)
    assert executed is not None and executed.status is TabularRefreshRunStatus.SUCCEEDED
    assert executed.id == crashed[0].id and executed.attempt == 2
    assert len(importer.calls) == 1
    assert importer.calls[0]["idempotency_key"] == import_idempotency_key(executed.id)
    assert importer.calls[0]["base_version"] == 1
    assert executed.draft_version_id == "version" and executed.source_rows == 5


def test_profile_drift_fences_run_without_import(database):
    store, tenant, _, principal, auth = database
    scheduler = make_scheduler(store, auth)
    scheduler.save(principal, project_id="project", profile_id="sales", interval_seconds=60,
                   next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    scheduler.enqueue_due(tenant)
    repository = TabularRefreshRepository(store)
    importer = RecordingImporter()
    from apps.dataviz_service.tabular.refresh import TabularRefreshRunner

    runner = TabularRefreshRunner(repository, directory=SqlDirectory("pgsrc_" + "b" * 64),
                                  authorization=auth,
                                  principal_resolver=lambda t, p: principal,
                                  importer=importer, lease_seconds=60)
    executed = runner.run_once(tenant)
    assert executed is not None and executed.status is TabularRefreshRunStatus.FAILED
    assert executed.error_code == "TABULAR_REFRESH_PROFILE_CHANGED"
    assert executed.draft_version_id is None and importer.calls == []


def test_rls_isolation_between_tenants(database):
    store, tenant, other, principal, auth = database
    scheduler = make_scheduler(store, auth)
    schedule = scheduler.save(principal, project_id="project", profile_id="sales",
                              interval_seconds=60,
                              next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    assert len(scheduler.enqueue_due(tenant)) == 1
    with store.transaction(other) as cursor:
        cursor.execute("""INSERT INTO tabular_refresh_schedules
            (tenant_id,id,project_id,profile_id,expected_source_id,principal_id,generation,
             interval_seconds,missed_run_policy,max_attempts,next_due_at,enabled)
            VALUES (%s,'other-schedule','project','sales',%s,'owner','g',60,'coalesce',3,
                    now()-interval '1 second',true)""", (other, "pgsrc_" + "c" * 64))
    repository = TabularRefreshRepository(store)
    assert scheduler.get(other, schedule.id) is None
    assert [item.id for item in scheduler.list(other)] == ["other-schedule"]
    assert len(scheduler.enqueue_due(other)) == 1
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT tenant_id FROM tabular_refresh_schedules")
        assert {row["tenant_id"] for row in cursor.fetchall()} == {tenant}
        cursor.execute("SELECT tenant_id FROM tabular_refresh_runs")
        assert {row["tenant_id"] for row in cursor.fetchall()} == {tenant}
    with store.transaction(other) as cursor:
        cursor.execute("SELECT tenant_id FROM tabular_refresh_runs")
        assert {row["tenant_id"] for row in cursor.fetchall()} == {other}
    claimed = repository.claim_run(tenant, now=datetime.now(UTC), lease_seconds=60)
    assert claimed is not None and claimed[0].tenant_id == tenant


def test_poller_tick_and_bounded_run_end_to_end_over_sql(database):
    store, tenant, other, principal, auth = database
    importer = RecordingImporter()
    service = build_tabular_refresh_service(
        store, directory=SqlDirectory("pgsrc_" + "a" * 64), authorization=auth,
        principal_resolver=lambda tenant_id, principal_id: principal,
        importer=importer, lease_seconds=60)
    service.scheduler.save(principal, project_id="project", profile_id="sales",
                           interval_seconds=60,
                           next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    poller = TabularRefreshPoller(service, runs_per_poll=1)

    assert poller.poll(tenant) == (1, 1)
    runs = service.repository.list_runs(tenant)
    assert [run.status for run in runs] == [TabularRefreshRunStatus.SUCCEEDED]
    assert runs[0].draft_version_id == "version" and runs[0].source_rows == 5
    assert runs[0].attempt == 1 and len(importer.calls) == 1
    refreshed = service.scheduler.get(tenant, runs[0].schedule_id)
    assert refreshed.last_success_run_id == runs[0].id

    assert poller.poll(tenant) == (0, 0)
    assert poller.poll(other) == (0, 0)
