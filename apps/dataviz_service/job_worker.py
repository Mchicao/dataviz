
from __future__ import annotations

import inspect
import logging
import select
import threading
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import Any, Protocol

import psycopg2
from psycopg2 import sql

from apps.dataviz_service.contracts import Job, SanitizedServiceError

logger = logging.getLogger("dataviz_service.job_worker")

CheckpointWriter = Callable[[Mapping[str, Any]], None]
DEFAULT_FALLBACK_SECONDS = 60.0
MAX_FALLBACK_SECONDS = 300.0
_JOB_NOTIFY_CHANNEL = "dataviz_jobs"
_LISTENER_ERRORS = (psycopg2.Error, OSError, ValueError)


@dataclass(frozen=True)
class VersionJobCompletion:

    result: Mapping[str, Any]
    materialization: Mapping[str, Any]


@dataclass(frozen=True)
class EnterpriseRefreshCompletion:

    commit: Callable[[str], bool]

JobHandlerResult = Mapping[str, Any] | VersionJobCompletion | EnterpriseRefreshCompletion
JobHandler = Callable[[Job, Mapping[str, Any], CheckpointWriter], JobHandlerResult]
ResumableJobHandler = Callable[
    [Job, Mapping[str, Any], CheckpointWriter, Mapping[str, Any] | None], JobHandlerResult
]


class DurableJobStore(Protocol):
    def recover_expired_jobs(self, tenant_id: str) -> tuple[int, int]: ...

    def claim_job(self, tenant_id: str, *, lease_seconds: int) -> tuple[Job, str] | None: ...

    def get_job_input(self, tenant_id: str, job_id: str) -> dict[str, Any]: ...

    def get_job_checkpoint(self, tenant_id: str, job_id: str) -> Mapping[str, Any] | None: ...

    def heartbeat_job(
        self, tenant_id: str, job_id: str, lease_token: str, *, lease_seconds: int
    ) -> bool: ...

    def checkpoint_job(
        self, tenant_id: str, job_id: str, lease_token: str, checkpoint: Mapping[str, Any]
    ) -> bool: ...

    def complete_job(
        self, tenant_id: str, job_id: str, lease_token: str, result: Mapping[str, Any]
    ) -> bool: ...

    def complete_version_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        *,
        project_id: str,
        version_id: str,
        result: Mapping[str, Any],
        materialization: Mapping[str, Any],
    ) -> bool: ...

    def fail_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        *,
        error_code: str,
        error_message: str,
        retryable: bool,
    ) -> bool: ...


class LeaseLostError(RuntimeError):
    pass


def _accepts_resume(handler: Callable[..., Any]) -> bool:
    try:
        params = inspect.signature(handler).parameters
    except (TypeError, ValueError):
        return False
    return "resume" in params or len(params) >= 4


class ProductionWorker:

    def __init__(
        self,
        store: DurableJobStore,
        handler: JobHandler,
        *,
        lease_seconds: int = 300,
        heartbeat_seconds: int = 30,
    ) -> None:
        if not 0 < heartbeat_seconds < lease_seconds:
            raise ValueError("heartbeat_seconds must be within the lease interval")
        self.store = store
        self.handler = handler
        self.lease_seconds = lease_seconds
        self.heartbeat_seconds = heartbeat_seconds
        self._resume_capable = _accepts_resume(handler)

    def run_once(self, tenant_id: str) -> Job | None:
        self.store.recover_expired_jobs(tenant_id)
        claimed = self.store.claim_job(tenant_id, lease_seconds=self.lease_seconds)
        if claimed is None:
            return None
        job, token = claimed
        stop = threading.Event()
        lease_lost = threading.Event()
        heartbeat = threading.Thread(
            target=self._heartbeat,
            args=(job, token, stop, lease_lost),
            name=f"dataviz-heartbeat-{job.id}",
            daemon=True,
        )
        heartbeat.start()
        try:
            input_payload = self.store.get_job_input(tenant_id, job.id)
            resume_checkpoint = self.store.get_job_checkpoint(tenant_id, job.id)

            def checkpoint(payload: Mapping[str, Any]) -> None:
                if lease_lost.is_set() or not self.store.checkpoint_job(
                    tenant_id, job.id, token, payload
                ):
                    lease_lost.set()
                    raise LeaseLostError("Job lease was lost while checkpointing")

            if self._resume_capable:
                completion = self.handler(job, input_payload, checkpoint, resume_checkpoint)
            else:
                completion = self.handler(job, input_payload, checkpoint)

            if lease_lost.is_set():
                raise LeaseLostError("Job lease was lost before completion")
            if isinstance(completion, EnterpriseRefreshCompletion):
                completed = completion.commit(token)
            elif isinstance(completion, VersionJobCompletion):
                completed = self.store.complete_version_job(
                    tenant_id,
                    job.id,
                    token,
                    project_id=job.project_id,
                    version_id=job.version_id,
                    result=completion.result,
                    materialization=completion.materialization,
                )
            else:
                completed = self.store.complete_job(tenant_id, job.id, token, completion)
            if not completed:
                raise LeaseLostError("Job lease was lost before completion")
        except LeaseLostError:
            logger.warning("job_lease_lost tenant=%s job=%s", tenant_id, job.id)
            raise
        except SanitizedServiceError as exc:
            logger.log(
                logging.ERROR if exc.status_code >= 500 else logging.WARNING,
                "job_failed_sanitized tenant=%s job=%s job_type=%s error_code=%s status=%s",
                tenant_id, job.id, job.job_type, exc.error_code, exc.status_code,
            )
            self.store.fail_job(
                tenant_id,
                job.id,
                token,
                error_code=exc.error_code,
                error_message=exc.message,
                retryable=False,
            )
        except Exception:
            logger.exception("job_failed tenant=%s job=%s", tenant_id, job.id)
            self.store.fail_job(
                tenant_id,
                job.id,
                token,
                error_code="INTERNAL_JOB_ERROR",
                error_message="The job failed unexpectedly.",
                retryable=True,
            )
        finally:
            stop.set()
            heartbeat.join(timeout=self.heartbeat_seconds + 1)
        return job

    def _heartbeat(
        self,
        job: Job,
        token: str,
        stop: threading.Event,
        lease_lost: threading.Event,
    ) -> None:
        while not stop.wait(self.heartbeat_seconds):
            if not self.store.heartbeat_job(
                job.tenant_id, job.id, token, lease_seconds=self.lease_seconds
            ):
                lease_lost.set()
                return


class JobNotificationListener(Protocol):
    def wait(self, timeout: float) -> Sequence[str]: ...

    def close(self) -> None: ...


class PostgresJobListener:
    def __init__(self, database_url: str) -> None:
        connection = psycopg2.connect(
            database_url, application_name="dataviz-worker-listener", connect_timeout=2,
            keepalives_idle=30, keepalives_interval=10, keepalives_count=3,
        )
        try:
            connection.autocommit = True
            with connection.cursor() as cursor:
                cursor.execute(sql.SQL("LISTEN {}").format(sql.Identifier(_JOB_NOTIFY_CHANNEL)))
        except BaseException:
            connection.close()
            raise
        self._connection = connection

    def wait(self, timeout: float) -> list[str]:
        connection = self._connection
        if not connection.notifies and select.select([connection], [], [], timeout)[0]:
            connection.poll()
        payloads = [note.payload for note in connection.notifies if note.channel == _JOB_NOTIFY_CHANNEL]
        connection.notifies.clear()
        return payloads

    def close(self) -> None:
        self._connection.close()


def _valid_tenant_payload(payload: str) -> bool:
    return (
        payload != "*" and payload == payload.strip() and payload.isprintable()
        and 0 < len(payload.encode("utf-8")) < 8000
    )


class _WorkerWakeup:
    def __init__(
        self,
        tenants: frozenset[str],
        listener_factory: Callable[[], JobNotificationListener] | None,
        idle_seconds: float,
        fallback_seconds: float,
        sleep: Callable[[float], None],
        clock: Callable[[], float],
    ) -> None:
        self._tenants = tenants
        self._listener_factory = listener_factory
        self._idle_seconds = idle_seconds
        self._fallback_seconds = fallback_seconds
        self._sleep = sleep
        self._clock = clock
        self._listener: JobNotificationListener | None = None
        self._full_sweep_at = 0.0
        self._reconnect_at = float("-inf")
        self._reconnect_delay = 1.0

    def close(self) -> None:
        if self._listener is not None:
            self._listener.close()
            self._listener = None

    def _listener_failed(self, exc: Exception) -> None:
        self.close()
        self._reconnect_at = self._clock() + self._reconnect_delay
        self._reconnect_delay = min(self._reconnect_delay * 2, 60.0)
        logger.warning("worker_listener_failed error=%s", type(exc).__name__)

    def _full_sweep(self) -> frozenset[str]:
        self._full_sweep_at = self._clock() + self._fallback_seconds
        return self._tenants

    def next_sweep(self, progressed: set[str]) -> frozenset[str] | set[str]:
        if (self._listener is None and self._listener_factory is not None
                and self._clock() >= self._reconnect_at):
            try:
                self._listener = self._listener_factory()
            except _LISTENER_ERRORS as exc:
                self._listener_failed(exc)
            else:
                self._reconnect_delay = 1.0
                return self._full_sweep()

        if self._listener is None:
            if not progressed:
                self._sleep(self._idle_seconds)
            return self._tenants

        while True:
            remaining = self._full_sweep_at - self._clock()
            if remaining <= 0:
                return self._full_sweep()
            try:
                payloads = self._listener.wait(0.0 if progressed else remaining)
            except _LISTENER_ERRORS as exc:
                self._listener_failed(exc)
                return self._tenants
            notified = {
                payload for payload in payloads
                if payload in self._tenants and _valid_tenant_payload(payload)
            }
            if progressed or notified:
                if self._clock() >= self._full_sweep_at:
                    return self._full_sweep()
                return progressed | notified


def run_worker_loop(
    store: DurableJobStore,
    handler: JobHandler,
    tenants: Sequence[str],
    *,
    idle_seconds: float = 5.0,
    fallback_seconds: float = DEFAULT_FALLBACK_SECONDS,
    lease_seconds: int = 300,
    heartbeat_seconds: int = 30,
    sleep: Callable[[float], None] = time.sleep,
    before_poll: Callable[[str], None] | None = None,
    listener_factory: Callable[[], JobNotificationListener] | None = None,
    clock: Callable[[], float] = time.monotonic,
) -> None:
    rotation_order = tuple(tenants)
    if not rotation_order:
        raise ValueError("At least one tenant is required")
    if not 0 < idle_seconds <= 60:
        raise ValueError("idle_seconds must be in (0, 60]")
    if not 1 <= fallback_seconds <= MAX_FALLBACK_SECONDS:
        raise ValueError(f"fallback_seconds must be in [1, {MAX_FALLBACK_SECONDS:g}]")
    worker = ProductionWorker(
        store, handler, lease_seconds=lease_seconds, heartbeat_seconds=heartbeat_seconds
    )
    wakeup = _WorkerWakeup(
        frozenset(rotation_order), listener_factory, idle_seconds, fallback_seconds, sleep, clock,
    )
    rotation = 0
    progressed = set(rotation_order)
    try:
        while True:
            active = wakeup.next_sweep(progressed)
            progressed = set()
            for offset in range(len(rotation_order)):
                tenant_id = rotation_order[(rotation + offset) % len(rotation_order)]
                if tenant_id not in active:
                    continue
                try:
                    if before_poll is not None:
                        before_poll(tenant_id)
                    if worker.run_once(tenant_id) is not None:
                        progressed.add(tenant_id)
                except LeaseLostError:
                    logger.warning("job_lease_lost_in_loop tenant=%s", tenant_id)
                except Exception as exc:
                    logger.error("worker_poll_failed tenant=%s error=%s",
                                 tenant_id, type(exc).__name__)
            rotation = (rotation + 1) % len(rotation_order)
    except KeyboardInterrupt:
        logger.info("worker_loop_stopped signal=keyboard_interrupt")
    finally:
        wakeup.close()
