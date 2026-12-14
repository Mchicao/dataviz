
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import timedelta
from typing import Any

import pytest

from apps.dataviz_service.bootstrap import WorkerRuntime, _compose_before_poll
from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.tabular.refresh import (
    TabularRefreshPoller,
    TabularRefreshRunner,
    TabularRefreshRunStatus,
    TabularRefreshScheduler,
    TabularRefreshService,
)
from tests.test_tabular_refresh import (
    T0,
    FakeAuthorizer,
    FakeDirectory,
    FakeImporter,
    FakePrincipalResolver,
    FakeProfile,
    FakeRefreshRepository,
    make_principal,
)


def make_service(repository: FakeRefreshRepository, directory: FakeDirectory,
                 importer: FakeImporter, *, clock: Any) -> TabularRefreshService:
    authorizer = FakeAuthorizer()
    resolver = FakePrincipalResolver(make_principal())
    scheduler = TabularRefreshScheduler(repository, directory=directory,
                                        authorization=authorizer, now=clock)
    runner = TabularRefreshRunner(repository, directory=directory, authorization=authorizer,
                                  principal_resolver=resolver, importer=importer,
                                  lease_seconds=600, now=clock)
    return TabularRefreshService(repository=repository, scheduler=scheduler, runner=runner)


@dataclass
class FakeClock:
    now: Any = T0

    def __call__(self) -> Any:
        return self.now

    def advance(self, delta: timedelta) -> None:
        self.now += delta


def seed_due_schedule(service: TabularRefreshService, repository: FakeRefreshRepository,
                      *, profile_id: str = "sales") -> None:
    repository.heads.setdefault(("tenant-a", "project-a"), (3, "d" * 64))
    service.scheduler.save(make_principal(), project_id="project-a", profile_id=profile_id,
                           interval_seconds=120, next_due_at=T0)


def test_poller_ticks_due_schedules_and_runs_the_batch():
    repository = FakeRefreshRepository()
    directory = FakeDirectory()
    directory.add(FakeProfile("tenant-a", "project-a", "sales", "pgsrc_" + "a" * 64))
    importer = FakeImporter()
    clock = FakeClock()
    service = make_service(repository, directory, importer, clock=clock)
    seed_due_schedule(service, repository)
    poller = TabularRefreshPoller(service)

    enqueued, executed = poller.poll("tenant-a")

    assert (enqueued, executed) == (1, 1)
    runs = repository.list_runs("tenant-a")
    assert [run.status for run in runs] == [TabularRefreshRunStatus.SUCCEEDED]
    assert runs[0].draft_version_id is not None and len(importer.calls) == 1


def test_poller_batch_is_bounded_and_spreads_work_across_polls():
    repository = FakeRefreshRepository()
    directory = FakeDirectory()
    directory.add(FakeProfile("tenant-a", "project-a", "sales", "pgsrc_" + "a" * 64))
    directory.add(FakeProfile("tenant-a", "project-a", "stock", "pgsrc_" + "f" * 64))
    importer = FakeImporter()
    clock = FakeClock()
    service = make_service(repository, directory, importer, clock=clock)
    seed_due_schedule(service, repository)
    seed_due_schedule(service, repository, profile_id="stock")
    poller = TabularRefreshPoller(service, runs_per_poll=1)

    assert poller.poll("tenant-a") == (2, 1)
    pending = [run for run in repository.list_runs("tenant-a")
               if run.status is TabularRefreshRunStatus.PENDING]
    assert len(pending) == 1
    assert poller.poll("tenant-a") == (0, 1)
    statuses = [run.status for run in repository.list_runs("tenant-a")]
    assert statuses == [TabularRefreshRunStatus.SUCCEEDED] * 2


def test_poller_isolates_tick_and_run_failures(caplog):
    repository = FakeRefreshRepository()
    directory = FakeDirectory()
    directory.add(FakeProfile("tenant-a", "project-a", "sales", "pgsrc_" + "a" * 64))
    importer = FakeImporter()
    clock = FakeClock()
    service = make_service(repository, directory, importer, clock=clock)
    seed_due_schedule(service, repository)
    original_enqueue = service.scheduler.enqueue_due
    original_run_once = service.runner.run_once

    def broken_enqueue(tenant_id: str, **kwargs: Any) -> tuple[str, ...]:
        raise RuntimeError("driver leak postgres://secret@host")

    def broken_run(tenant_id: str) -> None:
        raise RuntimeError("driver leak postgres://secret@host")

    service.scheduler.enqueue_due = broken_enqueue
    service.runner.run_once = broken_run
    poller = TabularRefreshPoller(service)
    assert poller.poll("tenant-a") == (0, 0)
    assert "postgres://secret@host" not in caplog.text
    assert all(record.exc_info is None for record in caplog.records)

    service.scheduler.enqueue_due = original_enqueue
    service.runner.run_once = original_run_once
    assert poller.poll("tenant-a") == (1, 1)
    assert repository.list_runs("tenant-a")[0].status is TabularRefreshRunStatus.SUCCEEDED


def test_poller_rejects_out_of_bounds_configuration():
    service = make_service(FakeRefreshRepository(), FakeDirectory(), FakeImporter(),
                           clock=FakeClock())
    with pytest.raises(ValueError):
        TabularRefreshPoller(service, runs_per_poll=0)
    with pytest.raises(ValueError):
        TabularRefreshPoller(service, enqueue_limit=0)


def _job() -> Job:
    return Job(id="job-1", tenant_id="tenant-a", project_id="project-a",
               version_id="version-a", job_type="compile", status=JobStatus.RUNNING,
               idempotency_key="request-1", created_at=T0)


@dataclass
class FakeJobStore:
    claims_left: int = 2
    events: list[str] = field(default_factory=list)

    def recover_expired_jobs(self, tenant_id: str) -> tuple[int, int]:
        self.events.append(f"recover:{tenant_id}")
        return 0, 0

    def claim_job(self, tenant_id: str, *, lease_seconds: int) -> tuple[Job, str] | None:
        if self.claims_left <= 0:
            return None
        self.claims_left -= 1
        self.events.append(f"claim:{tenant_id}")
        return _job(), "lease"

    def get_job_input(self, tenant_id: str, job_id: str) -> dict[str, Any]:
        return {}

    def get_job_checkpoint(self, tenant_id: str, job_id: str) -> dict[str, Any] | None:
        return None

    def heartbeat_job(self, *args: Any, **kwargs: Any) -> bool:
        return True

    def checkpoint_job(self, *args: Any, **kwargs: Any) -> bool:
        return True

    def complete_job(self, tenant_id: str, job_id: str, lease_token: str,
                     result: Any) -> bool:
        self.events.append(f"complete:{job_id}")
        return True


class StopLoop(KeyboardInterrupt):
    pass


def test_worker_loop_runs_tabular_refresh_without_starving_job_polling():
    from apps.dataviz_service.job_worker import run_worker_loop

    repository = FakeRefreshRepository()
    directory = FakeDirectory()
    directory.add(FakeProfile("tenant-a", "project-a", "sales", "pgsrc_" + "a" * 64))
    importer = FakeImporter()
    clock = FakeClock()
    service = make_service(repository, directory, importer, clock=clock)
    seed_due_schedule(service, repository)

    @dataclass
    class FakeEnterpriseScheduler:
        ticks: list[str] = field(default_factory=list)

        def enqueue_due(self, tenant_id: str) -> tuple[str, ...]:
            self.ticks.append(tenant_id)
            return ()

    class FakeMaintenance:
        def __init__(self) -> None:
            self.passes: list[str] = []

        def run_due(self) -> None:
            self.passes.append("run")

    enterprise = FakeEnterpriseScheduler()
    maintenance = FakeMaintenance()
    runtime = WorkerRuntime(store=FakeJobStore(), handler=lambda *args: {"ok": True},
                            refresh_scheduler=enterprise,
                            tabular_poller=TabularRefreshPoller(service))
    job_store: Any = runtime.store
    polls: list[str] = []

    def sleep(seconds: float) -> None:
        raise StopLoop()

    real_poll = runtime.tabular_poller.poll
    assert real_poll is not None
    runtime.tabular_poller.poll = lambda tenant_id: polls.append(tenant_id) or real_poll(tenant_id)

    run_worker_loop(
        job_store, runtime.handler, ["tenant-a", "tenant-b"],
        idle_seconds=0.01, lease_seconds=10, heartbeat_seconds=1,
        sleep=sleep, before_poll=_compose_before_poll(runtime, maintenance),
    )

    assert job_store.events == [
        "recover:tenant-a", "claim:tenant-a", "complete:job-1",
        "recover:tenant-b", "claim:tenant-b", "complete:job-1",
        "recover:tenant-b", "recover:tenant-a",
    ]
    assert polls == ["tenant-a", "tenant-b", "tenant-b", "tenant-a"]
    assert enterprise.ticks == polls
    assert len(maintenance.passes) == 4
    runs = repository.list_runs("tenant-a")
    assert [run.status for run in runs] == [TabularRefreshRunStatus.SUCCEEDED]
    assert len(importer.calls) == 1


def test_compose_before_poll_skips_tabular_when_directory_not_injected():
    @dataclass
    class FakeEnterpriseScheduler:
        ticks: list[str] = field(default_factory=list)

        def enqueue_due(self, tenant_id: str) -> tuple[str, ...]:
            self.ticks.append(tenant_id)
            return ()

    class FakeMaintenance:
        def __init__(self) -> None:
            self.passes = 0

        def run_due(self) -> None:
            self.passes += 1

    enterprise = FakeEnterpriseScheduler()
    maintenance = FakeMaintenance()
    runtime = WorkerRuntime(store=FakeJobStore(), handler=lambda *args: {"ok": True},
                            refresh_scheduler=enterprise)
    before_poll = _compose_before_poll(runtime, maintenance)

    before_poll("tenant-a")

    assert enterprise.ticks == ["tenant-a"] and maintenance.passes == 1
