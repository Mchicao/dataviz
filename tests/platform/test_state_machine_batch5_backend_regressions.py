from __future__ import annotations

import hashlib
from contextlib import nullcontext
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from starlette.applications import Starlette
from starlette.middleware import Middleware
from starlette.testclient import TestClient

from apps.dataviz_service.analysis.freshness import ArtifactSourceObservations, SourceObservation
from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.api import DataVizApi
from apps.dataviz_service.bootstrap import DurablePrincipalResolver
from apps.dataviz_service.connectors.enterprise import HttpResponse, JiraConnector
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    JobStatus,
    RequestContext,
    Scope,
    Tenant,
)
from apps.dataviz_service.jobs import StateStore
from apps.dataviz_service.legacy_jobs import JobStore
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.migration_job import (
    InvalidMigrationInput,
    PowerBIMigrationHandler,
    TableauMigrationHandler,
    validate_migration_source,
)
from apps.dataviz_service.motion.worker import MotionUnavailable
from apps.dataviz_service.observability import HttpMetricsMiddleware, MetricsRegistry
from apps.dataviz_service.platform.contracts import RefreshFrequency, RefreshRunStatus
from apps.dataviz_service.platform.services import RefreshScheduler
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.runtime.jobs import JobRuntime
from apps.dataviz_service.runtime.materializer import DashboardSnapshotReads
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tabular.csv import TabularBudgetExceeded
from apps.dataviz_service.tabular.refresh import TabularRefreshRepository
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_authoring_head_reads import sql_store as sql_store
from apps.dataviz_service.tests.test_dataset_snapshots import (
    RENDER_VERSION,
    snapshot_store,
    version,
)
from apps.dataviz_service.tests.test_enterprise_sources import CONTEXT, connector, issue
from apps.dataviz_service.tests.test_motion_pipeline import _snapshot, _spec, _worker
from apps.dataviz_service.tests.test_server import DummyStore
from apps.dataviz_service.tests.test_snapshot_lifecycle import age
from apps.dataviz_service.worker import execute_job
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission
from core.contracts.query_ast import QuerySpec
from tests.platform.test_migration_job import _job


def test_migration_source_requires_project_and_matches_actor_partition() -> None:
    owner = hashlib.sha256(b"owner").hexdigest()
    scoped = f"tenant-a/uploads/project-a/{owner}/source.twbx"
    assert validate_migration_source("tenant-a", "project-a", scoped, "owner") == scoped
    legacy = "tenant-a/uploads/project-a/source.twbx"
    assert validate_migration_source("tenant-a", "project-a", legacy) == legacy
    for project, key, actor in [
        ("project-b", scoped, "owner"),
        ("project-a", scoped, "another-actor"),
        ("project-a", "tenant-a/uploads/source.twbx", "owner"),
    ]:
        with pytest.raises(InvalidMigrationInput):
            validate_migration_source("tenant-a", project, key, actor)


def test_job_submission_persists_server_verified_upload_owner() -> None:
    _, _, principal, _ = analysis_fixture()
    actor = principal.model_copy(update={"scopes": {Scope.RUN}})
    owner = hashlib.sha256(actor.id.encode()).hexdigest()
    source = f"{actor.tenant_id}/uploads/project/{owner}/source.zip"
    store = DummyStore()
    verifier = Mock()
    verifier.verify.return_value = actor
    app = create_app(store=store, verifier=verifier, allowed_origins=("https://app.example.test",),
                     allowed_hosts=("testserver",))
    with TestClient(app) as client:
        response = client.post("/api/projects/project/versions/version/jobs", json={
            "source_key": source, "source_name": "source.zip", "source_kind": "power_bi",
        }, headers={"Authorization": "Bearer dummy", "Idempotency-Key": "first"})
    assert response.status_code == 201
    assert store.enqueued_jobs == [("POWER_BI_IMPORT", {
        "source_key": source, "source_name": "source.zip", "source_actor_id": actor.id, "display_name": None,
    })]


@pytest.mark.parametrize("handler,suffix", [(TableauMigrationHandler, ".twbx"), (PowerBIMigrationHandler, ".zip")])
def test_migration_passes_size_budget_to_streaming_backend(handler, suffix) -> None:
    class StreamingOnly(InMemoryObjectBackend):
        def get(self, key):
            pytest.fail("migration tried to buffer the source")

        def download_to(self, key, destination, *, max_bytes):
            assert max_bytes == 17 and destination.writable()
            raise ValueError("budget exceeded")

    job = _job()
    filename = f"immutable-source{suffix}"
    with pytest.raises(InvalidMigrationInput, match="size limit"):
        handler(StreamingOnly(), max_source_bytes=17)(job, {
            "source_key": f"{job.tenant_id}/uploads/{job.project_id}/{filename}",
            "source_name": filename,
        }, lambda _: None)


def test_project_scoped_tableau_upload_materializes_runtime_artifacts() -> None:
    backend = InMemoryObjectBackend()
    source = Path("Demos/tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx")
    job = _job()
    key = f"{job.tenant_id}/uploads/{job.project_id}/{source.name}"
    assert backend.put_if_absent(key, source.read_bytes())
    result = TableauMigrationHandler(backend)(
        job, {"source_key": key, "source_name": source.name}, lambda _: None,
    )
    assert result.result["runtime_materialized"]
    assert len(result.materialization["runtime_results"]["visuals"]) == 32


@pytest.mark.parametrize("email", [None, "different@example.test"])
def test_stored_analysis_fences_trusted_identity_claims(email) -> None:
    store, authorization, principal, _ = analysis_fixture()
    repository = ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend()))
    service = AnalysisService(store=store, authorization=authorization, repository=repository)
    actor = principal.model_copy(update={"email": "reader@example.test"})
    snapshot = service.run(actor, "project", sum_query())
    assert service.get_snapshot(actor, "project", snapshot.snapshot_id) == snapshot
    with pytest.raises(AccessDeniedError):
        service.get_snapshot(actor.model_copy(update={"email": email}), "project", snapshot.snapshot_id)


def test_mcp_analysis_query_and_replay_each_charge_one_request() -> None:
    store, authorization, principal, _ = analysis_fixture()
    service = AnalysisService(store=store, authorization=authorization,
                              repository=ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend())))
    adapter = DataVizMCPAdapter(principal=principal, store=store, authorization=authorization,
                               knowledge=Mock(), knowledge_repository=Mock(), connector_registry=dict,
                               analysis=service)
    snapshot = adapter.analysis_query(project_id="project", query=sum_query().to_dict())
    assert store.requests == 1
    assert adapter.analysis_replay(project_id="project", snapshot_id=snapshot.snapshot_id).rows == snapshot.rows
    assert store.requests == 2


@pytest.mark.parametrize("transition", ["body", "delivery", "expiry"])
def test_runtime_query_rechecks_access_without_charging_again(monkeypatch, transition) -> None:
    from apps.dataviz_service import server

    _, _, principal, _ = analysis_fixture()
    timely = datetime.now(UTC)
    actor = principal.model_copy(update={"expires_at": timely + timedelta(minutes=1)})
    store = DummyStore()
    auth = Mock()
    auth.verify.return_value = actor
    old_read = server.read_bounded_body
    moment = timely
    original_query = store.execute_query

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return moment

    async def read_body(request):
        body = await old_read(request)
        if transition == "body":
            store.read_allowed = False
        return body

    def execute(*args, **kwargs):
        nonlocal moment
        if transition == "delivery":
            store.read_allowed = False
        if transition == "expiry":
            moment = actor.expires_at
        return original_query(*args, **kwargs)

    monkeypatch.setattr(server, "datetime", Clock)
    monkeypatch.setattr(server, "read_bounded_body", read_body)
    store.execute_query = Mock(side_effect=execute)
    with TestClient(create_app(store=store, verifier=auth, allowed_origins=("https://app.example.test",),
                               allowed_hosts=("testserver",))) as client:
        result = client.post("/api/versions/version/query", json=sum_query().to_dict(),
                             headers={"Authorization": "Bearer dummy"})
    assert result.status_code == 403
    assert result.json() == {"error": "ACCESS_DENIED"}
    assert store.consumed_tenants == [principal.tenant_id]
    assert store.execute_query.call_count == (0 if transition == "body" else 1)


def test_suspended_tenant_cannot_claim_tabular_refresh() -> None:
    cursor = Mock()
    cursor.fetchone.return_value = None
    repository = TabularRefreshRepository(SimpleNamespace(transaction=lambda _: nullcontext(cursor)))
    repository.sweep_stale_runs = Mock()
    assert repository.claim_run("tenant", now=datetime.now(UTC), lease_seconds=60) is None
    cursor.execute.assert_called_once()
    assert "status='active'" in cursor.execute.call_args.args[0]


def test_tabular_finalization_requires_current_run_lease_and_schedule() -> None:
    cursor = Mock()
    cursor.fetchone.side_effect = [{"id": "tenant"}, {"id": "run"}, {"id": "schedule"}, None]
    repository = TabularRefreshRepository(Mock())
    run = SimpleNamespace(id="run", tenant_id="tenant", schedule_id="schedule", generation="current")
    with pytest.raises(TabularBudgetExceeded):
        repository.finalize_import(cursor, run, "expired", SimpleNamespace(id="draft"), 4)
    tenant, job, schedule, change = cursor.execute.call_args_list
    assert "FOR SHARE" in tenant.args[0]
    assert "FOR UPDATE" in job.args[0] and "FOR UPDATE" in schedule.args[0]
    assert "lease_expires_at>clock_timestamp()" in change.args[0]
    assert "NOT cancel_requested" in change.args[0]


def test_direct_refresh_grant_creates_a_write_identity() -> None:
    store = SimpleNamespace(principal_identity_grants=lambda *_: (set(), {Permission.MANAGE_CONNECTIONS.value}))
    assert Scope.WRITE in DurablePrincipalResolver(store)("tenant", "actor").scopes


def test_http_metrics_bucket_extensions_together() -> None:
    metrics = MetricsRegistry()
    app = Starlette(middleware=[Middleware(HttpMetricsMiddleware, registry=metrics)])
    with TestClient(app) as client:
        client.request("TRACE", "/missing")
        client.request("CUSTOM-METHOD", "/missing")
        client.get("/missing")
    observed = metrics.render()
    assert 'method="OTHER"' in observed and 'method="GET"' in observed
    assert "TRACE" not in observed and "CUSTOM-METHOD" not in observed
    assert any('method="OTHER"' in line and line.endswith(" 2")
               for line in observed.splitlines() if "http_requests_total" in line)


@pytest.mark.parametrize("operation", ["heartbeat", "succeed", "fail"])
def test_sqlite_expired_lease_cannot_change_a_running_job(tmp_path, operation) -> None:
    store = JobStore(tmp_path / "jobs.sqlite")
    store.initialize()
    source = tmp_path / "source.twb"
    source.write_text("<workbook/>", encoding="utf-8")
    store.enqueue(source, tmp_path / "output")
    job = store.claim_next()
    with store._connect() as connection:
        connection.execute("UPDATE migration_jobs SET lease_expires_at=? WHERE id=?",
                           ((datetime.now(UTC) - timedelta(seconds=1)).isoformat(), job.id))
    args = ("late failure",) if operation == "fail" else ()
    with pytest.raises(ValueError, match="lease"):
        getattr(store, operation)(job.id, job.lease_id, *args)
    assert store.recover_expired() == 1


def test_local_job_sweeper_reconciles_a_running_job_without_lease(tmp_path) -> None:
    store = StateStore(base_dir=tmp_path)
    runtime = JobRuntime(store)
    job, _ = runtime.launch("tenant", "request", "project", "version", "compile")
    store.save_job("tenant", job.model_copy(update={"status": JobStatus.RUNNING}))
    assert runtime.sweep_expired("tenant") == 1
    assert store.get_job("tenant", job.id).error_code == "LEASE_EXPIRED"
    assert store.get_idempotency_states("tenant")["request"].status is JobStatus.FAILED
    assert runtime.sweep_expired("tenant") == 0


def test_postgres_job_heartbeat_validates_after_locking_the_row() -> None:
    cursor = Mock(rowcount=0)
    cursor.fetchone.return_value = {"id": "job"}
    store = object.__new__(PostgresStore)
    store.transaction = lambda _: nullcontext(cursor)
    assert not store.heartbeat_job("tenant", "job", "stale", lease_seconds=15)
    first, update = cursor.execute.call_args_list
    assert "FOR UPDATE" in first.args[0]
    assert "clock_timestamp() + %s" in update.args[0]
    assert "lease_expires_at > clock_timestamp()" in update.args[0]
    assert update.args[1] == (15, "tenant", "job", "stale")


def test_authoring_checks_membership_before_idempotent_replay() -> None:
    cursor = Mock()
    cursor.fetchone.return_value = {"allowed": False}
    store = object.__new__(PostgresStore)
    store.transaction = lambda _: nullcontext(cursor)
    with pytest.raises(AccessDeniedError):
        store.apply_authoring_operations_to_draft(
            "tenant", "project", principal_id="revoked", idempotency_key="first-request",
            base_version=1, base_checksum="a" * 64, semantic_ops=[], presentation_ops=[], interaction_ops=[],
        )
    lock, check = cursor.execute.call_args_list
    assert "pg_advisory_xact_lock" in lock.args[0]
    assert "permission_assignments" in check.args[0]
    assert check.args[1]["permissions"] == [Permission.AUTHOR.value]


def test_cancel_at_final_validation_blocks_local_result_publication(tmp_path, monkeypatch) -> None:
    store = StateStore(base_dir=tmp_path)
    original = _job()
    store.save_tenant(Tenant(id=original.tenant_id, name="Test tenant"))
    job = original.model_copy(update={"status": JobStatus.PENDING})
    store.save_job(job.tenant_id, job)
    source = store._get_tenant_dir(job.tenant_id) / "projects" / job.project_id / "versions" / job.version_id
    source.mkdir(parents=True)
    (source / "source.twb").write_text("<workbook/>", encoding="utf-8")
    context = RequestContext(tenant_id=job.tenant_id, scopes={Scope.RUN})

    def validate(_):
        DataVizApi(store).cancel_job(context, job.id)
        return {"exito": True}

    monkeypatch.setattr("core.pbip_manager.PBIPManager", Mock())
    monkeypatch.setattr("core.validation.validate_pbip_output.validar_proyecto", validate)
    execute_job(store, job.tenant_id, job.id)
    assert store.get_job(job.tenant_id, job.id).status is JobStatus.CANCELLED
    assert not store.get_result_dir(job.tenant_id, job.id).exists()


def test_enterprise_checks_cancellation_at_a_bounded_cadence() -> None:
    source = connector(JiraConnector, lambda *_: HttpResponse(200, {
        "issues": [issue(f"OPS-{number}") for number in range(100)], "isLast": True,
    }))
    cancelled = Mock(return_value=False)
    result = source.read(CONTEXT, cancelled=cancelled)
    assert result.complete and len(result.records) == 100
    assert 2 <= cancelled.call_count < 12


def test_failed_motion_claim_is_retryable(tmp_path, monkeypatch) -> None:
    snapshot = _snapshot()
    worker = _worker(tmp_path, snapshot)
    prepared = worker.prepare(_spec(snapshot), snapshot)
    with monkeypatch.context() as patch:
        patch.setattr(worker, "_persist", Mock(side_effect=OSError("disk failure")))
        with pytest.raises(OSError):
            worker.claim(prepared.job_id)
    assert worker.metadata(prepared.job_id)["status"] == "prepared"
    assert worker.metadata(prepared.job_id)["attempts"] == 0
    worker.claim(prepared.job_id)
    assert worker.metadata(prepared.job_id)["status"] == "building"


def test_motion_admission_counts_active_jobs_and_evicts_terminal_jobs(tmp_path) -> None:
    snapshot = _snapshot()
    worker = _worker(tmp_path, snapshot, max_jobs=1)
    spec = _spec(snapshot)
    prepared = worker.prepare(spec, snapshot)
    with pytest.raises(MotionUnavailable):
        worker.prepare(spec, snapshot)
    assert prepared.directory.is_dir()
    worker.cancel(prepared.job_id)
    replacement = worker.prepare(spec, snapshot)
    assert replacement.directory.is_dir() and not prepared.directory.exists()
    with pytest.raises(KeyError):
        worker.metadata(prepared.job_id)


def test_refresh_completion_does_not_restore_deleted_schedule() -> None:
    context = RequestContext(tenant_id="tenant", scopes={Scope.READ, Scope.RUN, Scope.WRITE})

    def delete_during_execution(ctx, schedule):
        scheduler.delete_schedule(ctx, schedule.id)

    scheduler = RefreshScheduler(refresh_runner=delete_during_execution)
    schedule = scheduler.create_schedule(context, project_id="p", dataset_id="d",
                                         frequency=RefreshFrequency.MANUAL)
    run = scheduler.trigger_refresh(context, schedule.id)
    assert run.status is RefreshRunStatus.COMPLETED
    assert scheduler.list_schedules(context) == []


def test_source_observation_renewal_is_monotonic() -> None:
    _, _, principal, _ = analysis_fixture()
    backend = InMemoryObjectBackend()
    observation_store = ArtifactSourceObservations(ArtifactService(backend))
    now = datetime.now(UTC)
    first = SourceObservation(version_id="version", datasource="orders", checked_at=now,
                              valid_until=now + timedelta(minutes=3))
    latest = SourceObservation(version_id="version", datasource="orders",
                               checked_at=now + timedelta(minutes=1),
                               valid_until=now + timedelta(minutes=5))
    observation_store.record(principal, "project", latest)
    observation_store.record(principal, "project", first)
    observation_store.record(principal, "project", latest)
    assert len(backend.list("")) == 2
    assert observation_store.read(principal, "project", "version", "orders") == latest


def test_authoring_state_summary_hydrates_only_head(sql_store) -> None:
    result = sql_store.get_authoring_state_summary("tenant", "project")
    assert sql_store.reads.ir_rows == 1
    assert result["head"]["id"] == "v1000"
    assert len(result["history"]) == 100
    assert result["history"][-1]["id"] == "v1000"
    assert "semantic" not in result["history"][-1]


def test_gc_respects_reachability_established_after_scan(tmp_path) -> None:
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    prepared = storage.prepare("tenant", "orders", Dataset.from_records("orders", [{"amount": 12}]))
    age(backend)
    as_of, grace = datetime.now(UTC), timedelta(seconds=1)
    scan = storage.scan_unreachable("tenant", set(), as_of=as_of, grace=grace)
    assert len(scan[0]) == 3
    before = backend._snapshot()
    fence = storage.begin_collection("tenant")
    reachable = {prepared.manifest_key, *(file.reference for file in prepared.manifest.files),
                 storage._prefix("tenant") + "/logical/" + prepared.manifest.logical_content_sha256 + ".json"}
    assert storage.collect_unreachable("tenant", reachable, as_of=as_of, grace=grace,
                                       fence=fence, scan=scan) == 0
    storage.finish_collection("tenant", fence)
    assert backend._snapshot() == before


def test_dashboard_cache_reuses_verified_inputs_and_rejects_changed_binding() -> None:
    read = Mock(return_value={"checksum": "checksum", "dataset_binding_sha256": "binding"})
    load = Mock(return_value=Dataset.from_records("orders", [{"amount": 1}]))
    cache = DashboardSnapshotReads("tenant", "version", "checksum", "binding", None, max_rows=2)
    for _ in range(2):
        assert cache.metadata("orders", read)["dataset_binding_sha256"] == "binding"
        assert cache.dataset("manifest", "orders", load).rows == ({"amount": 1},)
    read.assert_called_once()
    load.assert_called_once()
    read.return_value = {"checksum": "checksum", "dataset_binding_sha256": "changed"}
    with pytest.raises(RuntimeMaterializationError, match="binding changed"):
        cache.metadata("other-source", read)


def test_dashboard_reuses_inputs_across_distinct_rls_visuals(tmp_path, monkeypatch) -> None:
    from apps.dataviz_service.storage import postgres as pg

    fixture, _, principal, _ = analysis_fixture()
    row = version(1, 0)
    row["semantic_model"] = fixture.model.to_dict()
    row["checksum"] = pg._publication_ir_payload(
        row["semantic_model"], row["presentation_ir"], row["interaction_ir"],
    )[1]
    row["datasets"] = pg._serialize_datasets({"orders": fixture.dataset})
    row["runtime_results"] = None
    row["render_plan"] = RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name="total", kind="card", data_roles={"value": "measure:total"}, query=sum_query()),
        VisualSpec(name="rows", kind="table", data_roles={"value": "field:amount"},
                   query=QuerySpec(from_datasource="orders")),
    ]).to_dict()
    store, _, _ = snapshot_store(tmp_path, [row])
    store.backfill_dataset_snapshots("tenant", "v1")
    metadata = Mock(wraps=store._snapshot_query_metadata)
    load = Mock(wraps=store._snapshot_storage.load)
    monkeypatch.setattr(store, "_snapshot_query_metadata", metadata)
    monkeypatch.setattr(store._snapshot_storage, "load", load)

    for _ in range(2):
        result = store.get_runtime_payload("tenant", "v1", principal=principal)
        assert result["results"]["visuals"] == {"total": {"measure:total": 20},
                                              "rows": {"field:amount": [12, 8]}}
    assert metadata.call_count == load.call_count == 2
