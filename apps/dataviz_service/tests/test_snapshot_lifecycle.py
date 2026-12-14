
import json
from contextlib import contextmanager, nullcontext
from datetime import UTC, datetime, timedelta
from unittest.mock import Mock

import psycopg2
import pytest
from psycopg2.extensions import STATUS_BEGIN, STATUS_READY

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.bootstrap import MaintenancePass, _maintenance_interval
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore, _lifecycle_seconds
from apps.dataviz_service.storage.s3 import S3ObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from core.contracts.dataset import Dataset


@pytest.mark.parametrize("denied", [False, True])
def test_publication_authorization_keeps_the_outer_transaction_atomic(monkeypatch, denied):
    class Connection:
        closed = False
        status = STATUS_READY
        _autocommit = True
        commits = 0
        rollbacks = 0

        @property
        def autocommit(self):
            return self._autocommit

        @autocommit.setter
        def autocommit(self, value):
            if self.status != STATUS_READY:
                raise psycopg2.ProgrammingError("set_session cannot be used inside a transaction")
            self._autocommit = value

        @contextmanager
        def cursor(self, **kwargs):
            yield Cursor(self)

        def __enter__(self):
            return self

        def __exit__(self, error, *_):
            self.commits += error is None
            self.rollbacks += error is not None
            self.status = STATUS_READY

        def close(self):
            self.closed = True

    class Cursor:
        def __init__(self, connection):
            self.connection = connection

        def execute(self, sql, params=None):
            if not self.connection.autocommit:
                self.connection.status = STATUS_BEGIN

        def fetchone(self):
            return (True,)

        def fetchall(self):
            return []

    connection = Connection()
    monkeypatch.setattr(psycopg2, "connect", lambda *args, **kwargs: connection)
    store = object.__new__(PostgresStore)
    store._lifecycle_enabled = True
    store._lifecycle_dsn = "synthetic"
    store._lifecycle_ttl = 300
    store._snapshot_storage = None
    store._pool = Mock()
    expected = pytest.raises(AccessDeniedError) if denied else nullcontext()
    with expected, store.lifecycle_lease("tenant", publication_version="draft"):
        with store.transaction("tenant") as cursor:
            cursor.execute("SELECT id FROM projects FOR UPDATE")
            assert store.authorization_grants("tenant", "author", organization_id="tenant",
                                              project_id="project", version_id=None) == (set(), set())
            assert connection.commits == connection.rollbacks == 0
            assert not connection.autocommit
            if denied:
                raise AccessDeniedError("Revoked before commit")
            cursor.execute("INSERT INTO versions VALUES (...) ")
    assert (connection.commits, connection.rollbacks) == ((0, 1) if denied else (1, 0))
    assert connection.autocommit and connection.closed
    store._pool.getconn.assert_not_called()


@pytest.fixture
def objects(tmp_path):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    prepared = storage.prepare("tenant", "orders", Dataset.from_records("orders", [{"amount": 12}]))
    return backend, storage, prepared


def collect(storage, reachable=()):
    fence = storage.begin_collection("tenant")
    result = storage.collect_unreachable("tenant", set(reachable), as_of=datetime.now(UTC),
                                        grace=timedelta(seconds=1), fence=fence)
    storage.finish_collection("tenant", fence)
    return result


def age(backend):
    for key in backend.list(""):
        backend._uploaded_at[key] = datetime.now(UTC) - timedelta(hours=2)


@pytest.fixture
def disconnected_gc(objects, monkeypatch):
    backend, storage, prepared = objects
    sessions = []

    class Connection:
        def __init__(self):
            self.closed = False
            self.exclusive = False
            self.shared = False
            self.result = None
            self.autocommit = True

        @contextmanager
        def cursor(self):
            yield self

        def execute(self, sql, parameters=None):
            if self.closed:
                raise psycopg2.OperationalError("synthetic session lost")
            if "pg_try_advisory_lock" in sql:
                exclusive = "_shared" not in sql
                self.result = (not any(not other.closed and (
                    other.exclusive or exclusive and other.shared) for other in sessions),)
                self.exclusive = exclusive and self.result[0]
                self.shared = not exclusive and self.result[0]

        def fetchone(self):
            return self.result

        def close(self):
            self.closed = True

    def connect(*args, **kwargs):
        connection = Connection()
        sessions.append(connection)
        return connection

    @contextmanager
    def transaction(tenant):
        cursor = Mock()
        cursor.fetchall.return_value = []
        yield cursor

    def store():
        instance = object.__new__(PostgresStore)
        instance._lifecycle_enabled = True
        instance._lifecycle_ttl = 300
        instance._lifecycle_dsn = "synthetic"
        instance._snapshot_storage = storage
        instance.transaction = transaction
        return instance

    monkeypatch.setattr("apps.dataviz_service.storage.postgres.psycopg2.connect", connect)
    age(backend)
    return backend, storage, prepared, store(), store(), sessions


def test_gc_session_loss_before_delete_cannot_publish_reused_orphan(disconnected_gc, monkeypatch):
    backend, storage, _, collector, publisher, sessions = disconnected_gc
    original_delete = backend.delete
    committed = []
    attempted = []

    def delete_after_session_loss(key):
        if not attempted:
            attempted.append(key)
            sessions[0].close()
            try:
                with publisher.lifecycle_lease("tenant", publication_version="version"):
                    committed.append(storage.prepare(
                        "tenant", "orders", Dataset.from_records("orders", [{"amount": 12}])))
            except RuntimeMaterializationError:
                pass
            with pytest.raises(RuntimeMaterializationError, match="quiescence"):
                collector.collect_snapshot_garbage("tenant", datetime.now(UTC))
        original_delete(key)

    monkeypatch.setattr(backend, "delete", delete_after_session_loss)
    with pytest.raises(psycopg2.OperationalError, match="session lost"):
        collector.collect_snapshot_garbage("tenant", datetime.now(UTC))
    assert attempted
    assert committed == [], "a publisher reused the orphan while the disconnected GC deleted it"


@pytest.mark.parametrize("after_marker", [False, True])
def test_gc_session_loss_while_fencing_cannot_delete_a_published_orphan(
        disconnected_gc, monkeypatch, after_marker):
    backend, storage, prepared, collector, publisher, sessions = disconnected_gc
    original_put = backend.put_if_absent
    original_objects = backend._snapshot()
    committed = []

    def put_after_session_loss(key, data):
        if key != storage._collection_fence_key("tenant"):
            return original_put(key, data)
        if after_marker:
            result = original_put(key, data)
        sessions[0].close()
        try:
            with publisher.lifecycle_lease("tenant", publication_version="version"):
                committed.append(storage.prepare(
                    "tenant", "orders", Dataset.from_records("orders", [{"amount": 12}])))
        except RuntimeMaterializationError:
            pass
        return result if after_marker else original_put(key, data)

    monkeypatch.setattr(backend, "put_if_absent", put_after_session_loss)
    with pytest.raises(psycopg2.OperationalError, match="session lost"):
        collector.collect_snapshot_garbage("tenant", datetime.now(UTC))
    assert committed == ([] if after_marker else [prepared])
    assert all(backend.get(key) == value for key, value in original_objects.items())


def test_interrupted_gc_keeps_durable_fence_across_restart_and_ttl(disconnected_gc, monkeypatch):
    backend, storage, _, collector, publisher, sessions = disconnected_gc
    original_delete = backend.delete

    def interrupted_delete(key):
        original_delete(key)
        raise OSError("delete response lost")

    monkeypatch.setattr(backend, "delete", interrupted_delete)
    with pytest.raises(OSError, match="response lost"):
        collector.collect_snapshot_garbage("tenant", datetime.now(UTC))
    assert sessions[0].closed
    age(backend)
    restarted = DatasetSnapshotStorage(backend, staging_directory=storage.staging_directory)
    publisher._snapshot_storage = restarted
    collector._snapshot_storage = restarted
    before = backend._snapshot()
    with pytest.raises(RuntimeMaterializationError, match="quiescence"):
        with publisher.lifecycle_lease("tenant", publication_version="version"):
            pytest.fail("publication entered an interrupted collection")
    with publisher.lifecycle_lease("tenant") as acquired:
        assert acquired
    with pytest.raises(RuntimeMaterializationError, match="quiescence"):
        collector.collect_snapshot_garbage("tenant", datetime.now(UTC) + timedelta(days=365))
    assert backend._snapshot() == before
    monkeypatch.setattr(backend, "delete", original_delete)
    owner = json.loads(backend.get(restarted._collection_fence_key("tenant")))["owner"]
    restarted.finish_collection("tenant", owner)
    assert collector.collect_snapshot_garbage("tenant", datetime.now(UTC)) == 2
    assert backend.list("") == []
    with publisher.lifecycle_lease("tenant", publication_version="version"):
        restarted.prepare("tenant", "orders", Dataset.from_records("orders", [{"amount": 12}]))
    assert len(backend.list("")) == 3


def test_successful_gc_releases_fence_for_retry_and_new_publication(disconnected_gc):
    backend, storage, prepared, collector, publisher, _ = disconnected_gc
    assert collector.collect_snapshot_garbage("tenant", datetime.now(UTC)) == 3
    assert backend.list("") == []
    assert collector.collect_snapshot_garbage("tenant", datetime.now(UTC)) == 0
    with publisher.lifecycle_lease("tenant", publication_version="version"):
        assert storage.prepare("tenant", "orders", Dataset.from_records("orders", [{"amount": 12}])) == prepared
    assert len(backend.list("")) == 3


def test_gc_integrity_failure_before_deletion_releases_fence(disconnected_gc, monkeypatch):
    backend, storage, _, collector, _, _ = disconnected_gc
    original_download = backend.download_to
    deleted = Mock(wraps=backend.delete)
    monkeypatch.setattr(backend, "delete", deleted)
    monkeypatch.setattr(backend, "download_to", Mock(side_effect=ValueError("verification failed")))

    with pytest.raises(ValueError, match="verification failed"):
        collector.collect_snapshot_garbage("tenant", datetime.now(UTC))

    deleted.assert_called_once_with(storage._collection_fence_key("tenant"))
    storage.assert_publication_unfenced("tenant")
    monkeypatch.setattr(backend, "download_to", original_download)
    assert collector.collect_snapshot_garbage("tenant", datetime.now(UTC)) == 3


def test_nested_shared_lifecycle_leases_reuse_one_session(disconnected_gc):
    _, _, _, store, _, sessions = disconnected_gc
    with store.lifecycle_lease("tenant"), store.lifecycle_lease("tenant"):
        assert len(sessions) == 1 and not sessions[0].closed
    assert sessions[0].closed


def test_collection_fence_cannot_be_removed_by_another_owner(objects):
    backend, storage, _ = objects
    owner = storage.begin_collection("tenant")
    before = backend._snapshot()
    with pytest.raises(RuntimeMaterializationError, match="ownership"):
        storage.finish_collection("tenant", "another-owner")
    assert backend._snapshot() == before
    storage.finish_collection("tenant", owner)
    storage.assert_publication_unfenced("tenant")


@pytest.mark.parametrize("operation", ["read", "create"])
def test_unavailable_durable_fencing_fails_before_publication_or_deletion(
        disconnected_gc, monkeypatch, operation):
    backend, _, _, collector, publisher, _ = disconnected_gc
    before = backend._snapshot()

    def unavailable(*args, **kwargs):
        raise OSError("fencing unavailable")

    monkeypatch.setattr(backend, "exists" if operation == "read" else "put_if_absent", unavailable)
    with pytest.raises(OSError, match="fencing unavailable"):
        if operation == "read":
            with publisher.lifecycle_lease("tenant", publication_version="version"):
                pytest.fail("publication entered without a fence read")
        else:
            collector.collect_snapshot_garbage("tenant", datetime.now(UTC))
    assert backend._snapshot() == before


def test_young_orphan_survives_grace(objects):
    backend, storage, _ = objects
    before = backend._snapshot()
    assert collect(storage) == 0
    assert backend._snapshot() == before


def test_reachable_objects_never_collected(objects):
    backend, storage, prepared = objects
    age(backend)
    reachable = {prepared.manifest_key, *(file.reference for file in prepared.manifest.files),
                 f"tenants/tenant/datasets/logical/{prepared.manifest.logical_content_sha256}.json"}
    before = backend._snapshot()
    assert collect(storage, reachable) == 0
    assert backend._snapshot() == before


def test_failed_binding_orphan_is_collected_and_can_be_prepared_again(objects):
    backend, storage, prepared = objects
    age(backend)
    assert collect(storage) == 3
    assert backend.list("") == []
    retry = storage.prepare("tenant", "orders", Dataset.from_records("orders", [{"amount": 12}]))
    assert retry == prepared


def test_hash_mismatch_aborts_before_any_delete(objects):
    backend, storage, prepared = objects
    backend._objects[prepared.manifest.files[0].reference] = b"corrupt"
    age(backend)
    before = backend._snapshot()
    with pytest.raises(ValueError, match="integrity"):
        collect(storage)
    assert {key: value for key, value in backend._snapshot().items() if key in before} == before
    with pytest.raises(RuntimeMaterializationError, match="quiescence"):
        storage.assert_publication_unfenced("tenant")


def test_unknown_age_defaults_to_now(objects, monkeypatch):
    backend, storage, _ = objects
    age(backend)
    monkeypatch.setattr(backend, "list_uploaded", None)
    assert collect(storage) == 0


def test_young_logical_index_preserves_old_dependencies(objects):
    backend, storage, prepared = objects
    age(backend)
    logical = f"tenants/tenant/datasets/logical/{prepared.manifest.logical_content_sha256}.json"
    backend._uploaded_at[logical] = datetime.now(UTC)
    before = backend._snapshot()
    assert collect(storage) == 0
    assert backend._snapshot() == before


def test_upload_age_is_creation_time_and_listing_is_additive():
    backend = InMemoryObjectBackend()
    assert backend.put_if_absent("tenant/key", b"original")
    uploaded = backend.list_uploaded("tenant/")
    assert not backend.put_if_absent("tenant/key", b"replacement")
    assert backend.list_uploaded("tenant/") == uploaded
    assert backend.list("tenant/") == ["tenant/key"]
    backend.delete("tenant/key")
    assert backend.list_uploaded("tenant/") == {}


def test_s3_listing_adds_last_modified_without_changing_list():
    client = Mock()
    old = datetime.now(UTC) - timedelta(hours=2)
    client.get_paginator.return_value.paginate.return_value = [
        {"Contents": [{"Key": "tenant/old", "LastModified": old}, {"Key": "tenant/unknown"}]}]
    backend = S3ObjectBackend(bucket="synthetic", endpoint_url="https://s3.invalid",
                              access_key_id="synthetic", secret_access_key="synthetic", client=client)
    before = datetime.now(UTC)
    listing = backend.list_uploaded("tenant/")
    assert listing["tenant/old"] == old
    assert listing["tenant/unknown"] >= before
    assert backend.list("tenant/") == ["tenant/old", "tenant/unknown"]


def test_expired_analysis_physically_deleted_reads_fail_before_and_after():
    _, _, principal, service = analysis_fixture()
    backend = InMemoryObjectBackend()
    repository = ArtifactAnalysisRepository(ArtifactService(backend))
    service._repository = repository
    snapshot = service.run(principal, "project", sum_query())
    record = repository.get(principal, "project", snapshot.snapshot_id)
    key = repository._ref(principal, "project", snapshot.snapshot_id).object_key
    old = datetime.now(UTC) - timedelta(hours=2)
    expired = snapshot.model_copy(update={
        "created_at": old, "expires_at": old + timedelta(hours=1),
        "evidence": tuple(item.model_copy(update={"observed_at": old}) for item in snapshot.evidence),
    })
    backend._objects[key] = record.model_copy(update={"snapshot": expired}).model_dump_json().encode()
    with pytest.raises(AccessDeniedError):
        service.get_snapshot(principal, "project", snapshot.snapshot_id)
    assert repository.purge_expired("other", datetime.now(UTC)) == 0
    assert repository.purge_expired("tenant", datetime.now(UTC)) == 1
    assert not backend.exists(key)
    with pytest.raises(ResourceNotFoundError):
        service.get_snapshot(principal, "project", snapshot.snapshot_id)
    assert repository.purge_expired("tenant", datetime.now(UTC)) == 0


def test_gc_default_off_and_disabled_lease_does_no_io(monkeypatch):
    monkeypatch.delenv("DATAVIZ_MAINTENANCE_GC_SECONDS", raising=False)
    assert _lifecycle_seconds("DATAVIZ_MAINTENANCE_GC_SECONDS") is None
    store = object.__new__(PostgresStore)
    with store.lifecycle_lease("tenant") as acquired:
        assert acquired
    fake = Mock()
    MaintenancePass(fake, Mock(), ("tenant",)).run_due()
    fake.collect_snapshot_garbage.assert_not_called()


@pytest.mark.parametrize("raw", ["0", "0.5", "-1", "nan", "inf", "wrong"])
def test_gc_configuration_fails_closed(monkeypatch, raw):
    monkeypatch.setenv("DATAVIZ_MAINTENANCE_GC_SECONDS", raw)
    with pytest.raises(ValueError):
        _lifecycle_seconds("DATAVIZ_MAINTENANCE_GC_SECONDS")
    with pytest.raises(ValueError):
        _maintenance_interval("DATAVIZ_MAINTENANCE_GC_SECONDS")


def test_gc_failure_contained_per_tenant_and_analysis_continues():
    store = Mock()
    store.collect_snapshot_garbage.side_effect = [OSError("unavailable"), 0]
    from contextlib import nullcontext
    store.lifecycle_lease.side_effect = lambda *args, **kwargs: nullcontext(True)
    repository = Mock()
    maintenance = MaintenancePass(store, Mock(), ("tenant", "other"), gc_seconds=1,
                                  analysis_repository=repository)
    maintenance.run_due()
    assert store.collect_snapshot_garbage.call_count == 2
    assert repository.purge_expired.call_count == 2


def test_gc_without_storage_is_explicit(caplog):
    store = object.__new__(PostgresStore)
    with pytest.raises(RuntimeError, match="Snapshot storage is not configured"):
        store.collect_snapshot_garbage("tenant", datetime.now(UTC))
    assert "snapshot_gc_not_configured" in caplog.text


@pytest.mark.parametrize("enabled", [False, True])
def test_worker_uses_configured_object_backend_for_snapshots(monkeypatch, enabled):
    from apps.dataviz_service import bootstrap

    backend = InMemoryObjectBackend()
    factory = Mock()
    monkeypatch.setattr(bootstrap, "PostgresStore", factory)
    monkeypatch.setattr(bootstrap, "S3ObjectBackend", lambda **kwargs: backend)
    monkeypatch.setattr(bootstrap.CredentialCipher, "from_environment", lambda: None)
    settings = bootstrap.WorkerSettings(
        database_url="postgresql://synthetic", s3_endpoint_url="https://synthetic.invalid",
        s3_bucket="synthetic", s3_access_key_id="synthetic", s3_secret_access_key="synthetic",
        s3_allow_http=False, tenants=("tenant",), maintenance_gc_seconds=1 if enabled else None)
    bootstrap._build_worker_runtime(settings)
    storage = factory.call_args.kwargs["snapshot_storage"]
    assert isinstance(storage, DatasetSnapshotStorage)
    assert storage.backend is backend


def test_api_uses_configured_object_backend_for_snapshot_reads(monkeypatch):
    from apps.dataviz_service import bootstrap

    backend = InMemoryObjectBackend()
    factory = Mock(side_effect=RuntimeError("stop after store construction"))
    monkeypatch.setattr(bootstrap, "PostgresStore", factory)
    monkeypatch.setattr(bootstrap, "S3ObjectBackend", lambda **kwargs: backend)
    settings = bootstrap.ServiceSettings(
        database_url="postgresql://synthetic", jwks_by_issuer={}, audiences=(),
        cors_origins=(), allowed_hosts=(), s3_endpoint_url="https://synthetic.invalid",
        s3_bucket="synthetic", s3_access_key_id="synthetic", s3_secret_access_key="synthetic")
    with pytest.raises(RuntimeError, match="stop after store construction"):
        bootstrap.build_application(settings)
    storage = factory.call_args.kwargs["snapshot_storage"]
    assert isinstance(storage, DatasetSnapshotStorage)
    assert storage.backend is backend
