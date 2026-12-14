from __future__ import annotations

import asyncio
import hashlib
import json
import subprocess
import threading
from contextlib import contextmanager
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from types import SimpleNamespace
from typing import Any
from unittest.mock import Mock

import pytest
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.testclient import TestClient

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.bootstrap import _compose_before_poll
from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.governance.publication import PublicationConflictError
from apps.dataviz_service.job_worker import run_worker_loop
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.motion.worker import MotionUnavailable
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.server import (
    JsonModelEncoder,
    RequestBodyTooLargeError,
    read_bounded_body,
)
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_mcp_adapter import _adapter, _discovery_adapter
from apps.dataviz_service.tests.test_motion_api import motion_client
from apps.dataviz_service.tests.test_motion_pipeline import _snapshot, _spec, _worker
from apps.dataviz_service.tests.test_publication_approval import (
    configured_service,
    request_candidate,
)
from apps.dataviz_service.tests.test_rust_knowledge_projection import (
    _make_fake_pg_registry,
    _rich_model,
    _set_mode,
    _three_ir,
)
from apps.dataviz_service.workspaces import (
    InMemoryWorkspaceRepository,
    WorkspaceService,
    build_workspace_routes,
)
from core.contracts.provenance import OriginKind
from tests.workspaces.test_workspace_catalog_routes import NOW, T1, StaticVerifier
from tests.workspaces.test_workspace_catalog_routes import principal as workspace_principal


def _job(tenant_id: str) -> Job:
    return Job(id=f"job-{tenant_id}", tenant_id=tenant_id, project_id="project",
               version_id="version", job_type="compile", status=JobStatus.RUNNING,
               idempotency_key="request", created_at=datetime.now(UTC))


@dataclass
class FlakyClaimStore:
    pending: dict[str, list[tuple[Job, str]]]
    broken: set[str]
    completed: list[str] = field(default_factory=list)

    def recover_expired_jobs(self, tenant_id: str) -> tuple[int, int]:
        return 0, 0

    def claim_job(self, tenant_id: str, *, lease_seconds: int):
        if tenant_id in self.broken:
            raise OSError("database connection reset")
        queue = self.pending.get(tenant_id)
        return queue.pop(0) if queue else None

    def get_job_input(self, tenant_id: str, job_id: str) -> dict[str, Any]:
        return {}

    def get_job_checkpoint(self, tenant_id: str, job_id: str) -> None:
        return None

    def heartbeat_job(self, *args: Any, **kwargs: Any) -> bool:
        return True

    def complete_job(self, tenant_id: str, job_id: str, lease_token: str, result: Any) -> bool:
        self.completed.append(job_id)
        return True


def test_worker_loop_survives_transient_claim_failure_and_still_sleeps_when_idle() -> None:
    store = FlakyClaimStore(pending={"tenant-b": [(_job("tenant-b"), "lease")]}, broken={"tenant-a"})
    sleeps: list[float] = []

    def interrupting_sleep(seconds: float) -> None:
        sleeps.append(seconds)
        raise KeyboardInterrupt

    run_worker_loop(store, lambda job, payload, checkpoint: {"ok": True}, ("tenant-a", "tenant-b"),
                    idle_seconds=5.0, lease_seconds=10, heartbeat_seconds=1, sleep=interrupting_sleep)

    assert store.completed == ["job-tenant-b"]
    assert sleeps == [5.0]


def test_refresh_schedule_failure_does_not_skip_tabular_poll_or_maintenance() -> None:
    scheduler = Mock()
    scheduler.enqueue_due.side_effect = OSError("database unavailable")
    poller = Mock()
    maintenance = Mock()
    before_poll = _compose_before_poll(
        SimpleNamespace(refresh_scheduler=scheduler, tabular_poller=poller), maintenance)

    before_poll("tenant-a")

    poller.poll.assert_called_once_with("tenant-a")
    maintenance.run_due.assert_called_once_with()


class RecordingBackend(InMemoryObjectBackend):
    def __init__(self) -> None:
        super().__init__()
        self.events: list[str] = []

    def list(self, prefix: str) -> list[str]:
        self.events.append("list")
        return super().list(prefix)

    def get(self, key: str) -> bytes:
        self.events.append("get")
        return super().get(key)

    def delete(self, key: str) -> None:
        self.events.append("delete")
        super().delete(key)


def _expired_analysis(backend: RecordingBackend) -> tuple[str, bytes, bytes]:
    _, _, principal, service = analysis_fixture()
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
    expired_bytes = record.model_copy(update={"snapshot": expired}).model_dump_json().encode()
    backend._objects[key] = expired_bytes
    return key, expired_bytes, record.model_dump_json().encode()


def test_analysis_gc_scans_outside_lease_and_skips_corrupt_objects() -> None:
    backend = RecordingBackend()
    key, _, _ = _expired_analysis(backend)
    corrupt = f"tenant/tenant/project/other/analysis-{'0' * 64}.json"
    backend._objects[corrupt] = b"not json"
    repository = ArtifactAnalysisRepository(ArtifactService(backend))
    backend.events.clear()

    @contextmanager
    def exclusive():
        backend.events.append("lease")
        yield True
        backend.events.append("release")

    assert repository.purge_expired("tenant", datetime.now(UTC), exclusive=exclusive) == 1
    lease = backend.events.index("lease")
    assert "list" in backend.events[:lease]
    assert backend.events[lease:].count("delete") == 1
    assert backend.events[-1] == "release"
    assert not backend.exists(key)
    assert backend.exists(corrupt)


def test_analysis_gc_takes_no_lease_without_candidates_and_respects_denied_lease() -> None:
    backend = RecordingBackend()
    key, _, _ = _expired_analysis(backend)
    repository = ArtifactAnalysisRepository(ArtifactService(backend))
    leases: list[str] = []

    @contextmanager
    def denied():
        leases.append("denied")
        yield False

    assert repository.purge_expired("tenant", datetime.now(UTC), exclusive=denied) == 0
    assert backend.exists(key) and leases == ["denied"]
    backend.delete(key)
    assert repository.purge_expired("tenant", datetime.now(UTC), exclusive=denied) == 0
    assert leases == ["denied"]


def test_analysis_gc_keeps_object_rewritten_between_scan_and_delete() -> None:
    backend = RecordingBackend()
    key, _, fresh_bytes = _expired_analysis(backend)
    repository = ArtifactAnalysisRepository(ArtifactService(backend))

    @contextmanager
    def exclusive():
        backend._objects[key] = fresh_bytes
        yield True

    assert repository.purge_expired("tenant", datetime.now(UTC), exclusive=exclusive) == 0
    assert backend.exists(key)


def test_motion_cancel_refuses_terminal_jobs_and_is_idempotent(tmp_path) -> None:
    snapshot = _snapshot()
    worker = _worker(tmp_path, snapshot)
    prepared = worker.prepare(_spec(snapshot), snapshot)
    assert worker.cancel(prepared.job_id)["status"] == "cancelled"
    assert worker.cancel(prepared.job_id)["status"] == "cancelled"
    for status in ("completed", "failed", "interrupted"):
        job = worker.prepare(_spec(snapshot), snapshot)
        worker._results[job.job_id]["status"] = status
        with pytest.raises(ValueError):
            worker.cancel(job.job_id)
        assert worker.metadata(job.job_id)["status"] == status


@pytest.mark.parametrize("error", [KeyError("missing"), subprocess.TimeoutExpired(["ffprobe"], 30)])
def test_motion_unexpected_execution_error_marks_job_failed(tmp_path, monkeypatch, error) -> None:
    snapshot = _snapshot()
    worker = _worker(tmp_path, snapshot)
    prepared = worker.prepare(_spec(snapshot), snapshot)

    def explode(job_id: str, *, render: bool) -> dict[str, object]:
        raise error

    monkeypatch.setattr(worker, "_execute", explode)
    with pytest.raises(type(error)):
        worker.execute(prepared.job_id)
    metadata = worker.metadata(prepared.job_id)
    assert metadata["status"] == "failed"
    assert metadata["error"] == "fallo inesperado del worker"


def test_motion_claim_is_single_use_and_failed_claimed_execution_is_not_stuck(tmp_path) -> None:
    snapshot = _snapshot()
    approved = {"job_id": None}
    worker = _worker(tmp_path, snapshot, approve_render=lambda job_id: job_id == approved["job_id"])
    prepared = worker.prepare(_spec(snapshot), snapshot)
    worker.claim(prepared.job_id)
    assert worker.metadata(prepared.job_id)["status"] == "building"
    with pytest.raises(ValueError):
        worker.claim(prepared.job_id)
    with pytest.raises(PermissionError, match="aprobación"):
        worker.execute(prepared.job_id, render=True)
    assert worker.metadata(prepared.job_id)["status"] == "failed"
    approved["job_id"] = prepared.job_id
    with pytest.raises(ValueError):
        worker.execute(prepared.job_id, render=True)
    assert worker.metadata(prepared.job_id)["status"] == "failed"


def test_motion_claimed_then_cancelled_job_stays_cancelled(tmp_path) -> None:
    snapshot = _snapshot()
    worker = _worker(tmp_path, snapshot)
    prepared = worker.prepare(_spec(snapshot), snapshot)
    worker.claim(prepared.job_id)
    worker.cancel(prepared.job_id)
    with pytest.raises(MotionUnavailable):
        worker.execute(prepared.job_id)
    assert worker.metadata(prepared.job_id)["status"] == "cancelled"


def test_motion_authorization_io_runs_without_holding_worker_lock(tmp_path) -> None:
    snapshot = _snapshot()
    observed: list[bool] = []
    holder: dict[str, Any] = {}

    def authorize(_snapshot: Any) -> bool:
        worker = holder.get("worker")
        if worker is not None:
            acquired: list[bool] = []

            def probe() -> None:
                acquired.append(worker._lock.acquire(timeout=1))
                if acquired[0]:
                    worker._lock.release()

            thread = threading.Thread(target=probe)
            thread.start()
            thread.join()
            observed.append(acquired[0])
        return True

    worker = _worker(tmp_path, snapshot, authorize=authorize)
    holder["worker"] = worker
    prepared = worker.prepare(_spec(snapshot), snapshot)
    observed.clear()
    worker.metadata(prepared.job_id)
    worker.cancel(prepared.job_id)
    assert observed and all(observed)


def test_motion_render_endpoint_claims_job_before_background_execution(tmp_path, monkeypatch) -> None:
    client, worker, analysis, principal, _, _ = motion_client(tmp_path)
    snapshot = analysis.run(principal, "project", sum_query())
    headers = {"Authorization": "Bearer owner"}
    base = "/api/projects/project/motion"
    spec = client.post(base + "/draft", headers=headers,
                       json={"snapshot_id": snapshot.snapshot_id}).json()["spec"]
    job = client.post(base, headers=headers, json={"snapshot_id": snapshot.snapshot_id, "spec": spec}).json()
    release = threading.Event()
    started = threading.Event()

    def blocked(job_id: str, *, render: bool) -> dict[str, object]:
        started.set()
        release.wait(timeout=5)
        raise MotionUnavailable("stopped by test")

    monkeypatch.setattr(worker, "_execute", blocked)
    route = f"{base}/{job['job_id']}"
    with client:
        rendered = client.post(route + "/render", headers=headers, json={"spec_hash": job["spec_hash"]})
        assert rendered.status_code == 200
        assert rendered.json()["status"] == "building"
        assert started.wait(timeout=5)
        again = client.post(route + "/render", headers=headers, json={"spec_hash": job["spec_hash"]})
        assert again.status_code == 400
        release.set()


def test_motion_oversized_json_body_is_rejected_with_413(tmp_path) -> None:
    client, _, _, _, _, _ = motion_client(tmp_path)
    response = client.post("/api/projects/project/motion/draft",
                           headers={"Authorization": "Bearer owner", "Content-Type": "application/json"},
                           content=b'{"snapshot_id": "' + b"x" * (2 * 1024 * 1024) + b'"}')
    assert response.status_code == 413
    assert response.json()["error"] == "REQUEST_BODY_TOO_LARGE"


def test_bounded_body_reader_enforces_limit_while_streaming_without_content_length() -> None:
    def request(chunks: list[bytes]) -> Request:
        async def receive() -> dict[str, Any]:
            body = chunks.pop(0)
            return {"type": "http.request", "body": body, "more_body": bool(chunks)}

        return Request({"type": "http", "method": "POST", "headers": []}, receive)

    async def scenario() -> bytes:
        with pytest.raises(RequestBodyTooLargeError):
            await read_bounded_body(request([b"x" * 600, b"x" * 600]), 1000)
        return await read_bounded_body(request([b"x" * 600, b"y" * 400]), 1000)

    assert asyncio.run(scenario()) == b"x" * 600 + b"y" * 400


def test_workspace_oversized_body_returns_413_before_validation() -> None:
    repository = InMemoryWorkspaceRepository()
    repository.add_tenant(T1, "Acme Analytics")
    authorization = AuthorizationService(repository)
    authorization.grant(RoleAssignment(principal_id="owner", tenant_id=T1, role=Role.OWNER,
                                       scope=ResourceScope.ORGANIZATION, resource_id=T1))
    service = WorkspaceService(repository=repository, authorization=authorization,
                               clock=lambda: NOW, accept_url_base="https://app.example/")
    client = TestClient(Starlette(routes=build_workspace_routes(
        service, StaticVerifier(workspace_principal("owner")))))
    headers = {"Authorization": "Bearer owner"}
    url = f"/api/workspaces/{T1}/invitations"
    oversized = client.post(url, headers=headers, content=b"{" + b" " * 20_000 + b"}")
    assert oversized.status_code == 413
    assert oversized.json() == {"error": "REQUEST_BODY_TOO_LARGE"}
    assert client.post(url, headers=headers, json={"role": "owner"}).status_code == 400


def test_json_encoder_serializes_decimal_as_finite_number_or_null() -> None:
    encoded = JsonModelEncoder.encode({
        "finite": Decimal("12.50"), "nan": Decimal("NaN"), "signal": Decimal("sNaN"),
        "infinite": Decimal("-Infinity"), "overflow": Decimal("1e400"), "nested": [Decimal("3")],
    })
    assert encoded == {"finite": 12.5, "nan": None, "signal": None, "infinite": None,
                       "overflow": None, "nested": [3.0]}


class CountingStore:
    def __init__(self, inner: Any) -> None:
        self._inner = inner
        self.requests = 0

    def consume_api_request(self, tenant_id: str) -> None:
        self.requests += 1

    def __getattr__(self, name: str) -> Any:
        return getattr(self._inner, name)


@pytest.mark.parametrize("tool, kwargs", [
    ("authoring_head_context", {"project_id": "project-a"}),
    ("search_semantic_elements", {"project_id": "project-a", "search": "revenue"}),
])
def test_mcp_tool_consumes_quota_exactly_once(tool: str, kwargs: dict[str, Any]) -> None:
    adapter = _discovery_adapter() if tool == "search_semantic_elements" else _adapter()
    store = CountingStore(adapter._store)
    adapter._store = store
    getattr(adapter, tool)(**kwargs)
    assert store.requests == 1


def test_publish_candidate_cannot_restore_previously_published_version() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    v1 = request_candidate(service, versions, requester, project, target_version=1, diff={"v": 1})
    service.publish(approver, v1.id, approval_id=service.approve(approver, v1.id).id)
    v2 = request_candidate(service, versions, requester, project, target_version=2,
                           base_version=1, diff={"v": 2})
    service.publish(approver, v2.id, approval_id=service.approve(approver, v2.id).id)
    versions.put(project, 1, base_version=2, diff={"restore": 1}, version_checksum=v1.target_checksum)
    with pytest.raises(PublicationConflictError, match="rollback"):
        service.request_publication(requester, project, target_version=1)


def test_knowledge_projection_validates_canonical_version_once(monkeypatch) -> None:
    _set_mode(monkeypatch, "python")
    registry, cursor = _make_fake_pg_registry(monkeypatch)
    semantic = _rich_model("SingleValidation")
    presentation, interaction, checksum = _three_ir(semantic)
    cursor.add_version(tenant_id="tenant-pg", version_id="ver-1", semantic=semantic,
                       presentation=presentation, interaction=interaction, checksum=checksum)
    real = PostgresKnowledgeRegistry._version_snapshot
    calls: list[str] = []

    def counting(cursor_: Any, tenant_id: str, version_id: str) -> Any:
        calls.append(version_id)
        return real(cursor_, tenant_id, version_id)

    monkeypatch.setattr(PostgresKnowledgeRegistry, "_version_snapshot", staticmethod(counting))
    result = registry.project_canonical_version(tenant_id="tenant-pg", version_id="ver-1",
                                                origin_kind=OriginKind.TABLEAU, created_by="user:author")
    assert calls == ["ver-1"]
    assert result.ir_checksum == checksum
    expected = {
        metric["name"]: hashlib.sha256(json.dumps(
            metric, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()
        for metric in semantic.to_dict()["metrics"]
    }
    assert expected
    assert {entry.node_path.split("/", 1)[1]: entry.metric_checksum
            for entry in result.metric_entries} == expected
