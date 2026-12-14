
import uuid
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import MagicMock

import psycopg2
import pytest

from apps.dataviz_service import job_worker
from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.job_dispatch import make_dispatcher, production_handlers
from apps.dataviz_service.job_worker import (
    LeaseLostError,
    PostgresJobListener,
    ProductionWorker,
    _accepts_resume,
    _valid_tenant_payload,
    run_worker_loop,
)
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR


def _job() -> Job:
    return Job(
        id="job-1",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="compile",
        status=JobStatus.RUNNING,
        idempotency_key="request-1",
        created_at=datetime.now(UTC),
    )


@dataclass
class FakeStore:
    claimed: tuple[Job, str] | None = field(default_factory=lambda: (_job(), "lease"))
    checkpoint_ok: bool = True
    complete_ok: bool = True
    persisted_checkpoint: dict[str, Any] | None = None
    events: list[str] = field(default_factory=list)
    cancelled: bool = False

    def recover_expired_jobs(self, tenant_id: str) -> tuple[int, int]:
        self.events.append(f"recover:{tenant_id}")
        return 0, 0

    def claim_job(self, tenant_id: str, *, lease_seconds: int):
        self.events.append(f"claim:{tenant_id}:{lease_seconds}")
        return self.claimed

    def get_job_input(self, tenant_id: str, job_id: str) -> dict[str, Any]:
        return {"source": "artifact-1"}

    def get_job_checkpoint(self, tenant_id: str, job_id: str) -> dict[str, Any] | None:
        self.events.append(f"load_checkpoint:{tenant_id}:{job_id}")
        return self.persisted_checkpoint

    def heartbeat_job(self, *args, **kwargs) -> bool:
        self.events.append("heartbeat")
        return not self.cancelled

    def checkpoint_job(self, tenant_id, job_id, lease_token, checkpoint) -> bool:
        self.events.append("checkpoint")
        return self.checkpoint_ok and not self.cancelled

    def complete_job(self, tenant_id, job_id, lease_token, result) -> bool:
        self.events.append("complete")
        return self.complete_ok and not self.cancelled

    def fail_job(self, *args, **kwargs) -> bool:
        self.events.append(f"fail:{kwargs['error_code']}:{kwargs['retryable']}")
        return not self.cancelled

    def cancel_job(self, tenant_id: str, job_id: str) -> bool:
        self.cancelled = True
        return True


def test_worker_recovers_claims_checkpoints_and_completes() -> None:
    store = FakeStore()

    ProductionWorker(
        store,
        lambda job, payload, checkpoint: checkpoint({"step": "compiled"}) or {"ok": True},
        lease_seconds=10,
        heartbeat_seconds=1,
    ).run_once("tenant-a")

    assert store.events == [
        "recover:tenant-a",
        "claim:tenant-a:10",
        "load_checkpoint:tenant-a:job-1",
        "checkpoint",
        "complete",
    ]


def test_worker_sanitizes_unexpected_failure_and_retries() -> None:
    store = FakeStore()

    def fail(*args):
        raise RuntimeError("secret connection string")

    ProductionWorker(store, fail, lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")

    assert store.events[-1] == "fail:INTERNAL_JOB_ERROR:True"


def test_worker_refuses_to_complete_after_lease_loss() -> None:
    store = FakeStore(complete_ok=False)

    with pytest.raises(LeaseLostError):
        ProductionWorker(
            store,
            lambda *args: {"ok": True},
            lease_seconds=10,
            heartbeat_seconds=1,
        ).run_once("tenant-a")


def test_worker_resumes_from_persisted_checkpoint_when_handler_opts_in() -> None:
    store = FakeStore(persisted_checkpoint={"step": "neutral_ir"})

    seen: dict[str, Any] = {}

    def resumable_handler(job, payload, checkpoint, resume):
        seen["resume"] = resume
        checkpoint({"step": "runtime_results"})
        return {"ok": True}

    ProductionWorker(store, resumable_handler, lease_seconds=10, heartbeat_seconds=1).run_once(
        "tenant-a"
    )

    assert seen["resume"] == {"step": "neutral_ir"}
    assert "complete" in store.events


def test_worker_starts_from_scratch_when_no_checkpoint_persisted() -> None:
    store = FakeStore(persisted_checkpoint=None)

    seen: dict[str, Any] = {}

    def resumable_handler(job, payload, checkpoint, resume):
        seen["resume"] = resume
        return {"ok": True}

    ProductionWorker(store, resumable_handler, lease_seconds=10, heartbeat_seconds=1).run_once(
        "tenant-a"
    )

    assert seen["resume"] is None


def test_accepts_resume_detects_fourth_parameter() -> None:
    class ThreeArgHandler:
        def __call__(self, job, payload, checkpoint): ...

    class FourArgHandler:
        def __call__(self, job, payload, checkpoint, resume): ...

    def kwarg_handler(job, payload, checkpoint, *, resume=None): ...

    def plain_handler(job, payload, checkpoint): ...

    assert _accepts_resume(FourArgHandler()) is True
    assert _accepts_resume(kwarg_handler) is True
    assert _accepts_resume(ThreeArgHandler()) is False
    assert _accepts_resume(plain_handler) is False


def test_cancellation_is_observed_at_checkpoint_boundary() -> None:
    store = FakeStore()

    def handler(job, payload, checkpoint):
        checkpoint({"step": "source_ast"})
        store.cancel_job(job.tenant_id, job.id)
        checkpoint({"step": "neutral_ir"})

    with pytest.raises(LeaseLostError):
        ProductionWorker(store, handler, lease_seconds=10, heartbeat_seconds=1).run_once(
            "tenant-a"
        )
    assert "complete" not in store.events


def _typed_job(job_type: str) -> Job:
    base = _job()
    return Job.model_validate({**base.model_dump(mode="json"), "job_type": job_type})


def test_dispatcher_routes_registered_job_type() -> None:
    def echo(job, payload, checkpoint):
        return {"handled": job.job_type}

    dispatch = make_dispatcher({"TABLEAU_TO_PBIP": echo})
    result = dispatch(_typed_job("TABLEAU_TO_PBIP"), {}, lambda _payload: None)
    assert result == {"handled": "TABLEAU_TO_PBIP"}


def test_dispatcher_unknown_job_type_fails_sanitized_and_non_retryable() -> None:
    store = FakeStore()

    def handler(job, payload, checkpoint):
        raise AssertionError("handler must not run for unknown job types")

    dispatch = make_dispatcher({"TABLEAU_TO_PBIP": handler})
    unknown = _typed_job("POWER_BI_IMPORT")
    store.claimed = (unknown, "lease")

    ProductionWorker(store, dispatch, lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")

    assert store.events[-1] == "fail:UNSUPPORTED_JOB_TYPE:False"


def test_production_handlers_registry_contains_supported_import_origins() -> None:
    handlers = production_handlers(object())
    assert set(handlers) == {"TABLEAU_IMPORT", "TABLEAU_TO_PBIP", "POWER_BI_IMPORT"}
    assert type(handlers["TABLEAU_IMPORT"]) is type(handlers["TABLEAU_TO_PBIP"])


@dataclass
class SequencedStore(FakeStore):
    queues: dict[str, list[tuple[Job, str]]] = field(default_factory=dict)
    claim_order: list[str] = field(default_factory=list)

    def claim_job(self, tenant_id: str, *, lease_seconds: int):
        self.claim_order.append(tenant_id)
        queue = self.queues.get(tenant_id)
        if not queue:
            return None
        return queue.pop(0)


def _queued_job(job_id: str, tenant_id: str) -> tuple[Job, str]:
    base = _job()
    job = Job.model_validate(
        {**base.model_dump(mode="json"), "id": job_id, "tenant_id": tenant_id}
    )
    return job, f"lease-{job_id}"


def test_worker_loop_rotates_fairly_and_sleeps_only_when_idle() -> None:
    store = SequencedStore(
        queues={
            "tenant-a": [_queued_job("job-a", "tenant-a")],
            "tenant-b": [_queued_job("job-b", "tenant-b")],
        }
    )
    sleeps: list[float] = []

    def interrupting_sleep(seconds: float) -> None:
        sleeps.append(seconds)
        raise KeyboardInterrupt

    run_worker_loop(
        store,
        lambda job, payload, checkpoint: {"ok": True},
        ("tenant-a", "tenant-b"),
        idle_seconds=5.0,
        lease_seconds=10,
        heartbeat_seconds=1,
        sleep=interrupting_sleep,
    )

    assert store.claim_order == ["tenant-a", "tenant-b", "tenant-b", "tenant-a"]
    assert sleeps == [5.0]


def test_worker_loop_continues_after_lease_loss() -> None:
    store = SequencedStore(queues={"tenant-a": [_queued_job("job-a", "tenant-a")]})
    store.complete_ok = False
    sleeps: list[float] = []

    def interrupting_sleep(seconds: float) -> None:
        sleeps.append(seconds)
        raise KeyboardInterrupt

    run_worker_loop(
        store,
        lambda job, payload, checkpoint: {"ok": True},
        ("tenant-a",),
        idle_seconds=5.0,
        lease_seconds=10,
        heartbeat_seconds=1,
        sleep=interrupting_sleep,
    )

    assert store.claim_order == ["tenant-a"]
    assert sleeps == [5.0]


def test_worker_loop_requires_explicit_tenants() -> None:
    with pytest.raises(ValueError):
        run_worker_loop(FakeStore(), lambda *args: {"ok": True}, (), sleep=lambda _s: None)
    with pytest.raises(ValueError):
        run_worker_loop(
            FakeStore(),
            lambda *args: {"ok": True},
            ("tenant-a",),
            idle_seconds=61.0,
            sleep=lambda _s: None,
        )


@dataclass
class WorkerClock:
    now: float = 0.0
    sleeps: list[float] = field(default_factory=list)

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.now += seconds


@dataclass
class FakeListener:
    wait: Callable[[float], Sequence[str]]
    closed: bool = False

    def close(self) -> None:
        self.closed = True


@pytest.mark.parametrize("at_deadline", [(), ("tenant-b",)])
def test_notifications_target_and_drain_one_tenant_without_postponing_fallback(
    at_deadline: tuple[str, ...],
) -> None:
    store = SequencedStore()
    clock = WorkerClock()
    timeouts: list[float] = []
    ticks: list[str] = []
    handled: list[tuple[str, float]] = []
    responses = iter(((1, ("tenant-foreign", " tenant-a", "")), (1, ("tenant-b", "tenant-b")),
                      (0, ()), (0, ()), (58, at_deadline)))

    def wait(timeout: float) -> Sequence[str]:
        timeouts.append(timeout)
        event = next(responses, None)
        if event is None:
            raise KeyboardInterrupt
        elapsed, payloads = event
        clock.now += elapsed
        if clock.now == 2 and payloads:
            store.queues["tenant-b"] = [
                _queued_job("one", "tenant-b"), _queued_job("two", "tenant-b"),
            ]
        return payloads

    def handle(job: Job, *_args: object) -> dict[str, Any]:
        handled.append((job.id, clock.now))
        return {}

    listener = FakeListener(wait)
    run_worker_loop(
        store, handle, ("tenant-a", "tenant-b"),
        before_poll=ticks.append, listener_factory=lambda: listener,
        sleep=clock.sleep, clock=lambda: clock.now,
    )

    assert timeouts == [60, 59, 0, 0, 58, 60]
    assert store.claim_order == ticks == [
        "tenant-a", "tenant-b", "tenant-b", "tenant-b", "tenant-b", "tenant-a", "tenant-b",
    ]
    assert handled == [("one", 2), ("two", 2)]
    assert store.events.count("complete") == 2
    assert clock.sleeps == []
    assert listener.closed


def test_worker_falls_back_to_polling_and_resubscribes_before_catchup() -> None:
    store = SequencedStore()
    clock = WorkerClock()
    attempts: list[float] = []
    handled: list[str] = []

    def disconnect(timeout: float) -> Sequence[str]:
        assert timeout == 60
        raise OSError("connection lost")

    def interrupt(timeout: float) -> Sequence[str]:
        if timeout == 0:
            return ()
        assert timeout == 60
        raise KeyboardInterrupt

    dropped = FakeListener(disconnect)
    restored = FakeListener(interrupt)

    def connect() -> FakeListener:
        attempts.append(clock.now)
        if len(attempts) == 1:
            return dropped
        assert dropped.closed
        if len(attempts) in (2, 3):
            store.queues["tenant-a"] = [_queued_job(f"offline-{len(attempts)}", "tenant-a")]
            raise psycopg2.OperationalError("unreachable")
        store.queues["tenant-b"] = [_queued_job("missed-notification", "tenant-b")]
        return restored

    def handle(job: Job, *_args: object) -> dict[str, Any]:
        handled.append(job.id)
        return {}

    run_worker_loop(
        store, handle, ("tenant-a", "tenant-b"), idle_seconds=1,
        listener_factory=connect, sleep=clock.sleep, clock=lambda: clock.now,
    )

    assert attempts == [0, 1, 3, 7]
    assert clock.sleeps == [1] * 7
    assert handled == ["offline-2", "offline-3", "missed-notification"]
    assert restored.closed


@pytest.mark.parametrize("payload", ["", "*", " tenant-a", "tenant-a\t", "a\x00b", "a\nb", "é" * 4000])
def test_invalid_tenant_notification_payloads(payload: str) -> None:
    assert not _valid_tenant_payload(payload)


def test_postgres_listener_reads_pending_notifications_and_polls_its_socket(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = MagicMock(notifies=[SimpleNamespace(channel="dataviz_jobs", payload="tenant-á")])
    cursor = connection.cursor.return_value.__enter__.return_value
    connect = MagicMock(return_value=connection)
    select_ready = MagicMock(return_value=([connection], [], []))
    monkeypatch.setattr(job_worker.psycopg2, "connect", connect)
    monkeypatch.setattr(job_worker.select, "select", select_ready)
    listener = PostgresJobListener("test-dsn")
    assert connection.autocommit is True
    assert cursor.execute.call_count == 1

    assert listener.wait(0) == ["tenant-á"]
    select_ready.assert_not_called()
    connection.poll.side_effect = lambda: connection.notifies.extend([
        SimpleNamespace(channel="dataviz_jobs", payload="tenant-b"),
        SimpleNamespace(channel="other", payload="tenant-a"),
    ])
    assert listener.wait(2) == ["tenant-b"]
    select_ready.assert_called_once_with([connection], [], [], 2)
    connection.poll.assert_called_once_with()
    assert connection.notifies == []
    listener.close()
    connection.close.assert_called_once_with()


@pytest.fixture()
def worker_env(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in (
        "DATAVIZ_DATABASE_URL",
        "DATAVIZ_S3_ENDPOINT_URL",
        "DATAVIZ_S3_BUCKET",
        "DATAVIZ_S3_ACCESS_KEY_ID",
        "DATAVIZ_S3_SECRET_ACCESS_KEY",
    ):
        monkeypatch.setenv(name, f"value-{name}")
    monkeypatch.delenv("DATAVIZ_WORKER_TENANTS", raising=False)
    monkeypatch.delenv("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH", raising=False)
    monkeypatch.delenv("DATAVIZ_WORKER_IDLE_SECONDS", raising=False)
    monkeypatch.delenv("DATAVIZ_WORKER_FALLBACK_SECONDS", raising=False)


def test_worker_settings_fail_closed_without_tenants(
    worker_env: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    from apps.dataviz_service.bootstrap import WorkerSettings

    with pytest.raises(ValueError, match="DATAVIZ_WORKER_TENANTS"):
        WorkerSettings.from_environment()
    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", "  ,")
    with pytest.raises(ValueError, match="DATAVIZ_WORKER_TENANTS"):
        WorkerSettings.from_environment()
    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", "*")
    with pytest.raises(ValueError, match="DATAVIZ_WORKER_TENANTS"):
        WorkerSettings.from_environment()


def test_worker_settings_parses_explicit_tenant_csv(
    worker_env: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    from apps.dataviz_service.bootstrap import WorkerSettings

    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", " tenant-a , tenant-b ,tenant-a")
    settings = WorkerSettings.from_environment()
    assert settings.tenants == ("tenant-a", "tenant-b")
    assert settings.idle_seconds == 5.0
    assert settings.fallback_seconds == 60.0


@pytest.mark.parametrize("fallback", ["0", "301", "inf", "NaN", "invalid"])
def test_worker_settings_reject_out_of_bounds_fallback(
    worker_env: None, monkeypatch: pytest.MonkeyPatch, fallback: str,
) -> None:
    from apps.dataviz_service.bootstrap import WorkerSettings

    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", "tenant-a")
    monkeypatch.setenv("DATAVIZ_WORKER_FALLBACK_SECONDS", fallback)
    with pytest.raises(ValueError, match="DATAVIZ_WORKER_FALLBACK_SECONDS"):
        WorkerSettings.from_environment()


def test_worker_settings_validate_embedded_decoder_path(worker_env, monkeypatch, tmp_path):
    from apps.dataviz_service.bootstrap import WorkerSettings

    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", "tenant-a")
    assert WorkerSettings.from_environment().embedded_m_decoder_path is None
    for invalid in ("relative-decoder", str(tmp_path / "missing")):
        monkeypatch.setenv("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH", invalid)
        with pytest.raises(ValueError, match="DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH"):
            WorkerSettings.from_environment()
    decoder = tmp_path / "embedded.exe"
    decoder.write_bytes(b"fixture")
    monkeypatch.setenv("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH", str(decoder))
    assert WorkerSettings.from_environment().embedded_m_decoder_path == str(decoder)


def test_worker_bootstrap_configured_decoder_hydrates_source_zip(worker_env, monkeypatch):
    from io import BytesIO
    from zipfile import ZIP_DEFLATED, ZipFile

    import apps.dataviz_service.bootstrap as bootstrap
    from apps.dataviz_service.job_dispatch import JOB_TYPE_POWER_BI_IMPORT
    from apps.dataviz_service.storage.backend import InMemoryObjectBackend
    from tests.importers.test_materialize_powerbi import _decoder

    decoder = _decoder()
    monkeypatch.setenv("DATAVIZ_WORKER_TENANTS", "tenant-a")
    monkeypatch.setenv("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH", str(decoder.binary))
    backend = InMemoryObjectBackend()
    monkeypatch.setattr(bootstrap, "S3ObjectBackend", lambda **kwargs: backend)
    monkeypatch.setattr(bootstrap, "PostgresStore", lambda *args, **kwargs: FakeStore())
    monkeypatch.setattr(bootstrap.CredentialCipher, "from_environment", lambda: None)
    source = Path(__file__).resolve().parents[2] / "Demos/migration_showcase/powerbi"
    archive = BytesIO()
    with ZipFile(archive, "w", ZIP_DEFLATED) as zipped:
        for path in sorted(source.rglob("*")):
            if path.is_file():
                zipped.write(path, path.relative_to(source).as_posix())
    backend.put_if_absent("tenant-a/uploads/project-a/source.zip", archive.getvalue())
    runtime = bootstrap._build_worker_runtime(bootstrap.WorkerSettings.from_environment())
    result = runtime.handler(
        _job().model_copy(update={"job_type": JOB_TYPE_POWER_BI_IMPORT}),
        {"source_key": "tenant-a/uploads/project-a/source.zip", "source_name": "source.zip"},
        lambda checkpoint: None,
    )
    dataset = result.materialization["datasets"]["Orders"]
    assert len(dataset.rows) == 12
    assert sum(row["Revenue"] for row in dataset.rows) == 3090
    assert sum(row["Revenue"] for row in dataset.rows if row["Region"] == "North") == 790
    assert result.result["runtime_materialized"] is True
    states = result.materialization["runtime_results"]["visuals"].values()
    assert [state["measure:TotalRevenue"] for state in states
            if "measure:TotalRevenue" in state and not isinstance(state["measure:TotalRevenue"], list)] == [790]
    assert [state["measure:GrossProfit"] for state in states
            if "measure:GrossProfit" in state and not isinstance(state["measure:GrossProfit"], list)] == [376]

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


@pytest.mark.usefixtures("s04_listener")
def test_live_postgres_job_rbac_enqueue_and_cancel() -> None:
    from apps.dataviz_service.storage.postgres import PostgresStore

    run = uuid.uuid4().hex[:8]
    tenant_id = f"t_jobctl_{run}"
    project_id = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        store.migrate()
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "INSERT INTO tenants(id, name) VALUES (%s, %s)", (tenant_id, "Job Ctrl")
            )
            cursor.execute(
                "INSERT INTO projects(tenant_id, id, name) VALUES (%s, %s, %s)",
                (tenant_id, project_id, "P"),
            )
            cursor.execute(
                """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum)
                   VALUES (%s, %s, %s, 1, %s)""",
                (tenant_id, project_id, version_id, "0" * 64),
            )
            cursor.execute(
                """INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                   VALUES (%s, 'editor-1', 'project', %s, 'editor'),
                          (%s, 'viewer-1', 'version', %s, 'viewer')""",
                (tenant_id, project_id, tenant_id, version_id),
            )

        assert store.can_run_version_jobs(tenant_id, "editor-1", project_id, version_id)
        assert not store.can_run_version_jobs(tenant_id, "viewer-1", project_id, version_id)
        assert not store.can_run_version_jobs(tenant_id, "editor-1", "p_other", version_id)

        job, created = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"job-{run}",
            project_id=project_id,
            version_id=version_id,
            job_type="TABLEAU_TO_PBIP",
            input_payload={"source_key": f"{tenant_id}/x.twbx", "source_name": "x.twbx"},
            idempotency_key=f"idem-{run}",
        )
        replay, created_replay = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"job2-{run}",
            project_id=project_id,
            version_id=version_id,
            job_type="TABLEAU_TO_PBIP",
            input_payload={"source_key": f"{tenant_id}/x.twbx", "source_name": "x.twbx"},
            idempotency_key=f"idem-{run}",
        )
        assert created and not created_replay and job.id == replay.id

        claimed = store.claim_job(tenant_id, lease_seconds=60)
        assert claimed is not None and claimed[0].status is JobStatus.RUNNING
        job_id, lease_token = claimed[0].id, claimed[1]

        assert store.heartbeat_job(tenant_id, job_id, lease_token, lease_seconds=60)
        assert store.checkpoint_job(tenant_id, job_id, lease_token, {"step": "source_ast"})
        assert store.get_job_checkpoint(tenant_id, job_id) == {"step": "source_ast"}
        assert not store.checkpoint_job(
            tenant_id, job_id, "forged-token", {"step": "tampered"}
        )
        assert store.get_job_checkpoint(tenant_id, job_id) == {"step": "source_ast"}

        assert store.fail_job(
            tenant_id,
            job_id,
            lease_token,
            error_code="INTERNAL_JOB_ERROR",
            error_message="The job failed unexpectedly.",
            retryable=True,
        )
        assert store.get_job(tenant_id, job_id).status is JobStatus.PENDING
        reclaimed = store.claim_job(tenant_id, lease_seconds=60)
        assert reclaimed is not None and reclaimed[0].id == job_id

        assert store.cancel_job(tenant_id, job_id) is True
        assert store.get_job(tenant_id, job_id).status is JobStatus.CANCELLED
        assert store.cancel_job(tenant_id, job_id) is False
    finally:
        try:
            with store.transaction(tenant_id) as cursor:
                cursor.execute("DELETE FROM tenants WHERE id = %s", (tenant_id,))
        finally:
            store.close()


@pytest.mark.usefixtures("s04_listener")
def test_live_postgres_fences_version_replay_and_claim_quota() -> None:
    from apps.dataviz_service.contracts import IdempotencyConflictError
    from apps.dataviz_service.platform.contracts import QuotaExceededError
    from apps.dataviz_service.storage.postgres import PostgresStore
    from core.contracts.dataset import Dataset
    from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel

    run = uuid.uuid4().hex[:8]
    tenant_id = f"t_fence_{run}"
    project_id = f"p_{run}"
    version_a = f"va_{run}"
    version_b = f"vb_{run}"
    payload_a = {"source_key": f"{tenant_id}/a.twbx", "source_name": "a.twbx"}
    payload_b = {"source_key": f"{tenant_id}/b.twbx", "source_name": "b.twbx"}
    store = PostgresStore(S04_DSN)
    try:
        store.migrate()
        with store.transaction(tenant_id) as cursor:
            cursor.execute("INSERT INTO tenants(id, name) VALUES (%s, %s)", (tenant_id, "Fence"))
            cursor.execute(
                "INSERT INTO projects(tenant_id, id, name) VALUES (%s, %s, %s)",
                (tenant_id, project_id, "P"),
            )
            cursor.execute(
                """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum)
                   VALUES (%s,%s,%s,1,%s), (%s,%s,%s,2,%s)""",
                (
                    tenant_id,
                    project_id,
                    version_a,
                    "a" * 64,
                    tenant_id,
                    project_id,
                    version_b,
                    "b" * 64,
                ),
            )
            cursor.execute(
                """INSERT INTO api_quotas(
                       tenant_id, requests_per_minute, requests_per_day, concurrent_jobs
                   ) VALUES (%s,120,10000,1)
                   ON CONFLICT (tenant_id) DO UPDATE SET concurrent_jobs=EXCLUDED.concurrent_jobs""",
                (tenant_id,),
            )

        first, created = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"job-a-{run}",
            project_id=project_id,
            version_id=version_a,
            job_type="TABLEAU_TO_PBIP",
            input_payload=payload_a,
            idempotency_key=f"idem-a-{run}",
        )
        second, created_second = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"job-b-{run}",
            project_id=project_id,
            version_id=version_b,
            job_type="TABLEAU_TO_PBIP",
            input_payload=payload_b,
            idempotency_key=f"idem-b-{run}",
        )
        assert created and created_second

        claimed_a = store.claim_job(tenant_id, lease_seconds=60)
        assert claimed_a is not None and claimed_a[0].id == first.id

        replay, replay_created = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"ignored-replay-{run}",
            project_id=project_id,
            version_id=version_a,
            job_type="TABLEAU_TO_PBIP",
            input_payload=payload_a,
            idempotency_key=f"idem-a-{run}",
        )
        assert not replay_created and replay.id == first.id

        with pytest.raises(IdempotencyConflictError):
            store.enqueue_job(
                tenant_id=tenant_id,
                job_id=f"bad-replay-{run}",
                project_id=project_id,
                version_id=version_a,
                job_type="TABLEAU_TO_PBIP",
                input_payload={**payload_a, "source_name": "different.twbx"},
                idempotency_key=f"idem-a-{run}",
            )

        with pytest.raises(QuotaExceededError):
            store.enqueue_job(
                tenant_id=tenant_id,
                job_id=f"job-c-{run}",
                project_id=project_id,
                version_id=version_a,
                job_type="TABLEAU_TO_PBIP",
                input_payload=payload_a,
                idempotency_key=f"idem-c-blocked-{run}",
            )

        assert store.claim_job(tenant_id, lease_seconds=60) is None
        assert store.cancel_job(tenant_id, first.id)

        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE api_quotas SET concurrent_jobs=0 WHERE tenant_id=%s", (tenant_id,)
            )
        assert store.claim_job(tenant_id, lease_seconds=60) is None
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE api_quotas SET concurrent_jobs=1 WHERE tenant_id=%s", (tenant_id,)
            )

        claimed_b = store.claim_job(tenant_id, lease_seconds=60)
        assert claimed_b is not None and claimed_b[0].id == second.id
        token_b = claimed_b[1]
        assert store.cancel_job(tenant_id, second.id)

        materialization = {
            "render_plan": {"schema_version": "2.0.0", "visuals": [], "interactions": []},
            "runtime_results": {"schema_version": "2.0.0", "visuals": {}, "forecast_models": {}},
            "datasets": {"ds": Dataset(name="ds", columns=("x",), rows=({"x": 1},))},
            "semantic_model": SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="report"),
            "presentation_ir": PresentationIR(doc_id="report"),
            "interaction_ir": InteractionIR(doc_id="report"),
            "credential_scan": {"findings": []},
        }

        assert not store.complete_version_job(
            tenant_id,
            second.id,
            token_b,
            project_id=project_id,
            version_id=version_b,
            result={"ok": True},
            materialization=materialization,
        )
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT render_plan, runtime_results FROM versions WHERE tenant_id=%s AND id=%s",
                (tenant_id, version_b),
            )
            untouched = cursor.fetchone()
        assert untouched["render_plan"] is None and untouched["runtime_results"] is None

        third, third_created = store.enqueue_job(
            tenant_id=tenant_id,
            job_id=f"job-c-{run}",
            project_id=project_id,
            version_id=version_a,
            job_type="TABLEAU_TO_PBIP",
            input_payload=payload_a,
            idempotency_key=f"idem-c-{run}",
        )
        assert third_created
        claimed_c = store.claim_job(tenant_id, lease_seconds=60)
        assert claimed_c is not None and claimed_c[0].id == third.id
        assert store.complete_version_job(
            tenant_id,
            third.id,
            claimed_c[1],
            project_id=project_id,
            version_id=version_a,
            result={"artifact_keys": ["staged/object"]},
            materialization=materialization,
        )
        assert store.get_job(tenant_id, third.id).status is JobStatus.COMPLETED
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT render_plan, runtime_results, datasets, semantic_model FROM versions "
                "WHERE tenant_id=%s AND id=%s",
                (tenant_id, version_a),
            )
            committed = cursor.fetchone()
        assert committed["render_plan"]["schema_version"] == "2.0.0"
        assert committed["datasets"]["ds"]["rows"] == [{"x": 1}]
        assert committed["semantic_model"]["name"] == "report"
    finally:
        try:
            with store.transaction(tenant_id) as cursor:
                cursor.execute("DELETE FROM tenants WHERE id = %s", (tenant_id,))
        finally:
            store.close()


@pytest.mark.usefixtures("s04_listener")
def test_live_postgres_concurrent_claims_respect_running_quota() -> None:
    from concurrent.futures import ThreadPoolExecutor

    from apps.dataviz_service.storage.postgres import PostgresStore

    run = uuid.uuid4().hex[:8]
    tenant_id = f"t_claimrace_{run}"
    project_id = f"p_{run}"
    version_id = f"v_{run}"
    seed = PostgresStore(S04_DSN)
    store_a = PostgresStore(S04_DSN)
    store_b = PostgresStore(S04_DSN)
    try:
        seed.migrate()
        with seed.transaction(tenant_id) as cursor:
            cursor.execute("INSERT INTO tenants(id, name) VALUES (%s, %s)", (tenant_id, "Claim Race"))
            cursor.execute(
                "INSERT INTO projects(tenant_id, id, name) VALUES (%s, %s, %s)",
                (tenant_id, project_id, "P"),
            )
            cursor.execute(
                """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum)
                   VALUES (%s,%s,%s,1,%s)""",
                (tenant_id, project_id, version_id, "c" * 64),
            )
            cursor.execute(
                """INSERT INTO api_quotas(
                       tenant_id, requests_per_minute, requests_per_day, concurrent_jobs
                   ) VALUES (%s,120,10000,1)
                   ON CONFLICT (tenant_id) DO UPDATE SET concurrent_jobs=1""",
                (tenant_id,),
            )
        for suffix in ("a", "b"):
            seed.enqueue_job(
                tenant_id=tenant_id,
                job_id=f"job-{suffix}-{run}",
                project_id=project_id,
                version_id=version_id,
                job_type="TABLEAU_TO_PBIP",
                input_payload={
                    "source_key": f"{tenant_id}/{suffix}.twbx",
                    "source_name": f"{suffix}.twbx",
                },
                idempotency_key=f"idem-{suffix}-{run}",
            )

        with ThreadPoolExecutor(max_workers=2) as pool:
            futures = [
                pool.submit(store_a.claim_job, tenant_id, lease_seconds=60),
                pool.submit(store_b.claim_job, tenant_id, lease_seconds=60),
            ]
            results = [future.result(timeout=10) for future in futures]

        claimed = [item for item in results if item is not None]
        assert len(claimed) == 1
        assert seed.count_jobs_by_status(tenant_id, "RUNNING") == 1
        assert seed.count_jobs_by_status(tenant_id, "PENDING") == 1
    finally:
        try:
            with seed.transaction(tenant_id) as cursor:
                cursor.execute("DELETE FROM tenants WHERE id = %s", (tenant_id,))
        finally:
            store_a.close()
            store_b.close()
            seed.close()
