
import os
from datetime import UTC, datetime, timedelta

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.bootstrap import MaintenancePass
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore, _serialize_datasets
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tests import test_maintenance_purge_postgres as maintenance_pg
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from apps.dataviz_service.tests.test_snapshot_lifecycle import age
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec

pytestmark = pytest.mark.skipif(not os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL"),
                                reason="isolated priority134 PostgreSQL not enabled")
lifecycle_database = maintenance_pg.database


@pytest.fixture
def lifecycle(lifecycle_database, monkeypatch, tmp_path):
    store, tenant, other, _ = lifecycle_database
    monkeypatch.setenv("DATAVIZ_MAINTENANCE_GC_SECONDS", "1")
    monkeypatch.setenv("DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS", "1")
    store._lifecycle_enabled = True
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    store._snapshot_storage = storage
    collector = PostgresStore(store._lifecycle_dsn, snapshot_storage=storage)
    try:
        yield store, collector, tenant, other, backend, storage
    finally:
        collector.close()


def prepare(storage, tenant):
    return storage.prepare(tenant, "orders", Dataset.from_records("orders", [{"amount": 12}]))


def test_pg_reachable_never_collected(lifecycle):
    store, collector, tenant, _, backend, storage = lifecycle
    with store.lifecycle_lease(tenant):
        prepared = prepare(storage, tenant)
        with store.transaction(tenant) as cursor:
            store._bind_prepared_snapshots(cursor, tenant, "version", {"orders": prepared})
    age(backend)
    before = backend._snapshot()
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
    assert backend._snapshot() == before


def test_pg_live_lease_survives_gc_and_releases_after_failure(lifecycle):
    store, collector, tenant, _, backend, storage = lifecycle
    prepare(storage, tenant)
    age(backend)
    with pytest.raises(RuntimeError, match="failed binding"):
        with store.lifecycle_lease(tenant):
            assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
            assert len(backend.list("")) == 3
            raise RuntimeError("failed binding")
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 3


def test_pg_prepare_verified_then_binding_failed(lifecycle, monkeypatch):
    store, collector, tenant, _, backend, storage = lifecycle
    data = Dataset.from_records("orders", [{"amount": 12}])
    with store.transaction(tenant) as cursor:
        cursor.execute("UPDATE versions SET datasets=%s WHERE tenant_id=%s AND id='version'",
                       (Json(_serialize_datasets({"orders": data})), tenant))
    original = store._bind_prepared_snapshots

    def fail_after_binding(cursor, tenant_id, version_id, prepared):
        age(backend)
        assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
        original(cursor, tenant_id, version_id, prepared)
        raise RuntimeError("binding transaction failed")

    monkeypatch.setattr(store, "_bind_prepared_snapshots", fail_after_binding)
    with pytest.raises(RuntimeError, match="binding transaction failed"):
        store.backfill_dataset_snapshots(tenant, "version")
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT * FROM version_dataset_bindings WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchall() == []
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 3


def test_pg_metadata_then_binding_deleted_simulation(lifecycle, monkeypatch):
    store, collector, tenant, _, backend, storage = lifecycle
    prepared = prepare(storage, tenant)
    age(backend)
    row = {**version(1, 12), "status": "ready", "snapshot_manifest": prepared.manifest,
           "manifest_sha256": prepared.manifest_sha256, "dataset_name": "orders"}

    def metadata(*args):
        assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
        return row

    original = storage.load

    def download(*args, **kwargs):
        assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
        return original(*args, **kwargs)

    monkeypatch.setattr(store, "_snapshot_query_metadata", metadata)
    monkeypatch.setattr(storage, "load", download)
    assert store.execute_query(tenant, "version", QuerySpec(from_datasource="orders")).rows == ({"amount": 12},)
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 3


def test_pg_exclusive_gc_blocks_new_publication_and_query_lease(lifecycle):
    store, collector, tenant, _, _, _ = lifecycle
    with collector.lifecycle_lease(tenant, exclusive=True) as acquired:
        assert acquired
        with pytest.raises(RuntimeMaterializationError, match="maintenance is active"):
            with store.lifecycle_lease(tenant):
                pytest.fail("reader entered during collection")


def test_pg_ttl_exceeded_keeps_live_io_protected_then_fails_closed(lifecycle, monkeypatch):
    store, collector, tenant, _, backend, storage = lifecycle
    prepare(storage, tenant)
    age(backend)
    monkeypatch.setattr(store, "_lifecycle_ttl", -1)
    with pytest.raises(RuntimeMaterializationError, match="budget exceeded"):
        with store.lifecycle_lease(tenant):
            assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 3


def test_pg_tenant_lease_does_not_block_other_tenant(lifecycle):
    store, collector, tenant, other, _, _ = lifecycle
    with store.lifecycle_lease(tenant):
        with collector.lifecycle_lease(other, exclusive=True) as acquired:
            assert acquired


def test_pg_maintenance_deletes_expired_analysis_under_coordination(lifecycle):
    store, _, tenant, _, backend, _ = lifecycle
    _, _, principal, service = analysis_fixture()
    source_repository = ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend()))
    service._repository = source_repository
    snapshot = service.run(principal, "project", sum_query())
    record = source_repository.get(principal, "project", snapshot.snapshot_id)
    principal = principal.model_copy(update={"tenant_id": tenant})
    old = datetime.now(UTC) - timedelta(hours=2)
    expired = snapshot.model_copy(update={
        "tenant_id": tenant, "created_at": old, "expires_at": old + timedelta(hours=1),
        "evidence": tuple(item.model_copy(update={"observed_at": old}) for item in snapshot.evidence)})
    repository = ArtifactAnalysisRepository(ArtifactService(backend))
    repository.save(principal, record.model_copy(update={"snapshot": expired}))
    with pytest.raises(AccessDeniedError):
        service.validate_snapshot(principal, repository.get(principal, "project", snapshot.snapshot_id).snapshot)
    MaintenancePass(store, PostgresDocumentRepository(store), (tenant,), gc_seconds=1,
                    analysis_repository=repository).run_due()
    with pytest.raises(ResourceNotFoundError):
        repository.get(principal, "project", snapshot.snapshot_id)


def test_pg_grace_protects_young_orphan(lifecycle):
    _, collector, tenant, _, backend, storage = lifecycle
    prepare(storage, tenant)
    before = backend._snapshot()
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0
    assert backend._snapshot() == before


def seed_legacy(store, tenant):
    data = Dataset.from_records("orders", [{"amount": 12}])
    with store.transaction(tenant) as cursor:
        cursor.execute("UPDATE versions SET datasets=%s WHERE tenant_id=%s AND id='version'",
                       (Json(_serialize_datasets({"orders": data})), tenant))


@pytest.mark.parametrize("create", [False, True])
def test_pg_csv_import_authorization_reenters_the_publication_transaction(lifecycle, create):
    store, _, tenant, _, _, _ = lifecycle
    initial = version(1, 12)
    with store.transaction(tenant) as cursor:
        cursor.execute("""UPDATE versions SET checksum=%s,semantic_model=%s,presentation_ir=%s,
                       interaction_ir=%s,datasets=%s WHERE tenant_id=%s AND id='version'""",
                       (initial["checksum"], Json(initial["semantic_model"]), Json(initial["presentation_ir"]),
                        Json(initial["interaction_ir"]), Json(initial["datasets"]), tenant))
    store.backfill_dataset_snapshots(tenant, "version")
    checks = []

    def authorize():
        checks.append(store.authorization_grants(tenant, "synthetic-author", organization_id=tenant,
                                                project_id="project", version_id=None))

    method = store.create_tabular_csv if create else store.reimport_tabular_csv
    extra = {"schema": [{"name": "amount", "physical_type": "int64", "nullable": False}]} if create else {}
    result = method(tenant, "project", datasource="added" if create else "orders", body=b"amount\n2\n3\n",
                    principal_id="synthetic-author", base_version=1, base_checksum=initial["checksum"],
                    idempotency_key="nested-authorization", authorize=authorize, **extra)
    assert checks and result["version"].version_number == 2
    assert result["source_rows"] == result["target_rows"] == 2
    assert store.tabular_source_state(tenant, "project")["base_version"] == 2


def test_pg_normal_publication_reuses_lease_session_without_idle_transaction(lifecycle, monkeypatch):
    store, collector, tenant, _, backend, storage = lifecycle
    seed_legacy(store, tenant)
    original_prepare = storage.prepare
    original_bind = store._bind_prepared_snapshots
    sessions = []

    def prepare(*args, **kwargs):
        import psycopg2

        with psycopg2.connect(os.environ["DATAVIZ_OI_TEST_DATABASE_URL"]) as admin:
            with admin.cursor() as cursor:
                cursor.execute("""SELECT a.pid,a.state,a.xact_start FROM pg_locks l
                    JOIN pg_stat_activity a ON a.pid=l.pid
                    WHERE l.locktype='advisory' AND l.mode='ShareLock' AND a.usename=%s""",
                    (psycopg2.extensions.parse_dsn(store._lifecycle_dsn)["user"],))
                row = cursor.fetchone()
                assert row is not None and row[1:] == ("idle", None)
                sessions.append(row[0])
        return original_prepare(*args, **kwargs)

    def bind(cursor, *args):
        assert cursor.connection.get_backend_pid() == sessions[0]
        original_bind(cursor, *args)

    monkeypatch.setattr(storage, "prepare", prepare)
    monkeypatch.setattr(store, "_bind_prepared_snapshots", bind)
    assert len(store.backfill_dataset_snapshots(tenant, "version")) == 64
    age(backend)
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0


@pytest.mark.parametrize("phase", ["after_upload", "before_binding", "during_binding"])
def test_pg_publication_session_death_cannot_commit_binding(lifecycle, monkeypatch, phase):
    import psycopg2

    store, collector, tenant, _, backend, storage = lifecycle
    seed_legacy(store, tenant)
    original = store._bind_prepared_snapshots
    admin = psycopg2.connect(os.environ["DATAVIZ_OI_TEST_DATABASE_URL"])
    admin.autocommit = True
    role = psycopg2.extensions.parse_dsn(store._lifecycle_dsn)["user"]

    def terminate():
        with admin.cursor() as killer:
            killer.execute("""SELECT pg_terminate_backend(l.pid) FROM pg_locks l
                JOIN pg_stat_activity a ON a.pid=l.pid
                WHERE l.locktype='advisory' AND l.mode='ShareLock'
                  AND a.usename=%s""", (role,))
            assert killer.fetchall()

    def kill_session(cursor, tenant_id, version_id, prepared):
        if phase == "during_binding":
            original(cursor, tenant_id, version_id, prepared)
        terminate()
        if phase == "before_binding":
            original(cursor, tenant_id, version_id, prepared)

    if phase == "after_upload":
        original_prepare = storage.prepare

        def prepare_then_kill(*args, **kwargs):
            prepared = original_prepare(*args, **kwargs)
            terminate()
            return prepared

        monkeypatch.setattr(storage, "prepare", prepare_then_kill)
    else:
        monkeypatch.setattr(store, "_bind_prepared_snapshots", kill_session)
    try:
        with pytest.raises(psycopg2.Error):
            store.backfill_dataset_snapshots(tenant, "version")
    finally:
        admin.close()
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT count(*) AS n FROM version_dataset_bindings WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchone()["n"] == 0
    assert len(backend.list("")) == 3
    age(backend)
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 3


@pytest.mark.parametrize("committed", [False, True])
def test_pg_expired_publication_budget_checks_durable_binding(lifecycle, monkeypatch, caplog, committed):
    import time

    store, collector, tenant, _, backend, _ = lifecycle
    seed_legacy(store, tenant)
    original = store._bind_prepared_snapshots
    monkeypatch.setattr(store, "_lifecycle_ttl", 1)

    def bind(*args):
        if committed:
            original(*args)
        time.sleep(1.2)
        assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == 0

    monkeypatch.setattr(store, "_bind_prepared_snapshots", bind)
    if committed:
        assert len(store.backfill_dataset_snapshots(tenant, "version")) == 64
        assert "lease_expired=true" in caplog.text
    else:
        with pytest.raises(RuntimeMaterializationError, match="budget exceeded"):
            store.backfill_dataset_snapshots(tenant, "version")
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT count(*) AS n FROM version_dataset_bindings WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchone()["n"] == int(committed)
    age(backend)
    assert collector.collect_snapshot_garbage(tenant, datetime.now(UTC)) == (0 if committed else 3)


@pytest.mark.parametrize("phase", ["before_marker", "after_marker", "before_delete"])
def test_pg_gc_session_death_fences_publication_and_retry(lifecycle, monkeypatch, phase):
    import psycopg2

    store, collector, tenant, _, backend, storage = lifecycle
    seed_legacy(store, tenant)
    prepared = prepare(storage, tenant)
    age(backend)
    admin = psycopg2.connect(os.environ["DATAVIZ_OI_TEST_DATABASE_URL"])
    admin.autocommit = True
    role = psycopg2.extensions.parse_dsn(store._lifecycle_dsn)["user"]
    attempted = []
    published = []
    original_put = backend.put_if_absent
    original_delete = backend.delete

    def disconnect_and_publish():
        attempted.append(phase)
        with admin.cursor() as killer:
            killer.execute("""SELECT pg_terminate_backend(l.pid) FROM pg_locks l
                JOIN pg_stat_activity a ON a.pid=l.pid
                WHERE l.locktype='advisory' AND l.mode='ExclusiveLock'
                  AND a.usename=%s""", (role,))
            assert killer.fetchall()
        if phase == "before_marker":
            published.append(store.backfill_dataset_snapshots(tenant, "version"))
        else:
            with pytest.raises(RuntimeMaterializationError, match="quiescence"):
                store.backfill_dataset_snapshots(tenant, "version")

    def put(key, body):
        if key == storage._collection_fence_key(tenant) and not attempted:
            if phase == "before_marker":
                disconnect_and_publish()
            result = original_put(key, body)
            if phase == "after_marker":
                disconnect_and_publish()
            return result
        return original_put(key, body)

    def delete(key):
        if phase == "before_delete" and not attempted:
            disconnect_and_publish()
        original_delete(key)

    monkeypatch.setattr(backend, "put_if_absent", put)
    monkeypatch.setattr(backend, "delete", delete)
    try:
        with pytest.raises(psycopg2.Error):
            collector.collect_snapshot_garbage(tenant, datetime.now(UTC))
    finally:
        admin.close()
    assert attempted == [phase]
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT count(*) AS n FROM version_dataset_bindings WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchone()["n"] == int(phase == "before_marker")
    if published:
        assert storage.load(tenant, prepared.manifest, dataset_name="orders",
                            manifest_sha256=prepared.manifest_sha256).rows == ({"amount": 12},)
    assert len(backend.list(storage._prefix(tenant) + "/")) == (0 if phase == "before_delete" else 3)
    before = backend._snapshot()
    if phase == "before_delete":
        with pytest.raises(RuntimeMaterializationError, match="quiescence"):
            collector.collect_snapshot_garbage(tenant, datetime.now(UTC) + timedelta(days=365))
        assert backend._snapshot() == before
    else:
        storage.assert_publication_unfenced(tenant)
