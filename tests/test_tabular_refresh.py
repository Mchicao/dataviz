
from __future__ import annotations

import uuid
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from typing import Any

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.tabular.csv import TabularBudgetExceeded
from apps.dataviz_service.tabular.refresh import (
    InsertRunOutcome,
    TabularRefreshRun,
    TabularRefreshRunStatus,
    TabularRefreshSchedule,
    backoff_delay,
)

T0 = datetime(2026, 11, 11, 12, 0, 0, tzinfo=UTC)


ACTIVE_STATUSES = (TabularRefreshRunStatus.PENDING, TabularRefreshRunStatus.RUNNING)


class FakeRefreshRepository:

    def __init__(self) -> None:
        self.schedules: dict[tuple[str, str], dict[str, Any]] = {}
        self.runs: dict[tuple[str, str], dict[str, Any]] = {}
        self.heads: dict[tuple[str, str], tuple[int, str]] = {}
        self.import_bases: dict[tuple[str, str, str], tuple[int, str]] = {}

    def upsert_schedule(self, schedule: TabularRefreshSchedule) -> None:
        self.schedules[(schedule.tenant_id, schedule.id)] = schedule.model_dump()

    def import_base(self, tenant_id: str, project_id: str, idempotency_key: str) -> tuple[int, str] | None:
        return self.import_bases.get((tenant_id, project_id, idempotency_key), self.heads.get((tenant_id, project_id)))

    def get_schedule(self, tenant_id: str, schedule_id: str) -> TabularRefreshSchedule | None:
        row = self.schedules.get((tenant_id, schedule_id))
        return None if row is None else TabularRefreshSchedule.model_validate(row)

    def list_schedules(self, tenant_id: str, *, project_id: str | None = None,
                       limit: int = 50) -> list[TabularRefreshSchedule]:
        rows = [dict(row) for row in self.schedules.values() if row["tenant_id"] == tenant_id
                and (project_id is None or row["project_id"] == project_id)]
        return [TabularRefreshSchedule.model_validate(row)
                for row in sorted(rows, key=lambda r: (r["next_due_at"], r["id"]))][:limit]

    def disable_schedule(self, tenant_id: str, schedule_id: str, *, expected_generation: str,
                         new_generation: str) -> bool:
        row = self.schedules.get((tenant_id, schedule_id))
        if row is None or not row["enabled"] or row["generation"] != expected_generation:
            return False
        row["enabled"] = False
        row["generation"] = new_generation
        return True

    def due_schedules(self, tenant_id: str, *, now: datetime, limit: int = 20
                      ) -> list[TabularRefreshSchedule]:
        return [schedule for schedule in self.list_schedules(tenant_id)
                if schedule.enabled and schedule.next_due_at <= now][:limit]

    def advance_next_due(self, tenant_id: str, schedule_id: str, next_due_at: datetime, *,
                         expected_generation: str, expected_due_at: datetime) -> None:
        row = self.schedules[(tenant_id, schedule_id)]
        if row["enabled"] and row["generation"] == expected_generation and row["next_due_at"] == expected_due_at:
            row["next_due_at"] = next_due_at

    def record_schedule_failure(self, tenant_id: str, schedule_id: str, *, now: datetime,
                                error_code: str, error_message: str) -> None:
        row = self.schedules[(tenant_id, schedule_id)]
        row.update(last_failure_at=now, last_failure_code=error_code,
                   last_failure_message=error_message)

    def insert_run(self, run: TabularRefreshRun) -> InsertRunOutcome:
        for row in self.runs.values():
            if (row["tenant_id"] == run.tenant_id and row["schedule_id"] == run.schedule_id
                    and row["scheduled_for"] == run.scheduled_for):
                return InsertRunOutcome.EXISTS
        for row in self.runs.values():
            if (row["tenant_id"] == run.tenant_id and row["schedule_id"] == run.schedule_id
                    and row["status"] in ACTIVE_STATUSES):
                return InsertRunOutcome.COALESCED
        stored = run.model_dump()
        stored.update(_lease_token=None, _lease_expires_at=None)
        self.runs[(run.tenant_id, run.id)] = stored
        return InsertRunOutcome.INSERTED

    def _model(self, row: dict[str, Any]) -> TabularRefreshRun:
        return TabularRefreshRun.model_validate(
            {key: value for key, value in row.items() if not key.startswith("_")})

    def get_run(self, tenant_id: str, run_id: str) -> TabularRefreshRun | None:
        row = self.runs.get((tenant_id, run_id))
        return None if row is None else self._model(row)

    def list_runs(self, tenant_id: str, *, schedule_id: str | None = None,
                  limit: int = 20) -> list[TabularRefreshRun]:
        rows = [dict(row) for row in self.runs.values() if row["tenant_id"] == tenant_id
                and (schedule_id is None or row["schedule_id"] == schedule_id)]
        return [self._model(row) for row in
                sorted(rows, key=lambda r: (r["scheduled_for"], r["id"]), reverse=True)][:limit]

    def sweep_stale_runs(self, tenant_id: str, *, now: datetime) -> int:
        exhausted = 0
        for row in self.runs.values():
            schedule = self.schedules.get((row["tenant_id"], row["schedule_id"]))
            fenced = (schedule is None or not schedule["enabled"]
                      or schedule["generation"] != row["generation"])
            if (row["status"] == TabularRefreshRunStatus.PENDING and row["cancel_requested"]):
                row.update(status=TabularRefreshRunStatus.CANCELLED, error_code="CANCELLED",
                           error_message="Cancelled before execution.", finished_at=now)
            elif row["status"] in ACTIVE_STATUSES and fenced:
                row.update(status=TabularRefreshRunStatus.CANCELLED,
                           error_code="TABULAR_REFRESH_SCHEDULE_CHANGED",
                           error_message="Schedule changed or was disabled.", finished_at=now)
            elif (row["status"] == TabularRefreshRunStatus.RUNNING and row["_lease_expires_at"]
                    and row["_lease_expires_at"] <= now and row["attempt"] >= row["max_attempts"]):
                row.update(status=TabularRefreshRunStatus.FAILED, error_code="LEASE_EXPIRED",
                           error_message="Run lease expired before completion.", finished_at=now)
                row.update(_lease_token=None, _lease_expires_at=None)
                self.record_schedule_failure(row["tenant_id"], row["schedule_id"], now=now,
                                             error_code="LEASE_EXPIRED",
                                             error_message="Run lease expired before completion.")
                exhausted += 1
        return exhausted

    def claim_run(self, tenant_id: str, *, now: datetime,
                  lease_seconds: int) -> tuple[TabularRefreshRun, str] | None:
        self.sweep_stale_runs(tenant_id, now=now)
        candidates = [row for row in self.runs.values() if row["tenant_id"] == tenant_id and (
            (row["status"] == TabularRefreshRunStatus.PENDING
             and row["next_attempt_at"] <= now)
            or (row["status"] == TabularRefreshRunStatus.RUNNING
                and row["_lease_expires_at"] and row["_lease_expires_at"] <= now
                and row["attempt"] < row["max_attempts"]))]
        if not candidates:
            return None
        row = min(candidates, key=lambda r: (r["next_attempt_at"], r["id"]))
        token = uuid.uuid4().hex
        row.update(status=TabularRefreshRunStatus.RUNNING, _lease_token=token,
                   _lease_expires_at=now + timedelta(seconds=lease_seconds),
                   attempt=row["attempt"] + 1,
                   started_at=row["started_at"] or now)
        return self._model(row), token

    def _leased(self, tenant_id: str, run_id: str, lease_token: str, *,
                now: datetime) -> dict[str, Any] | None:
        row = self.runs.get((tenant_id, run_id))
        if (row is None or row["status"] != TabularRefreshRunStatus.RUNNING
                or row["_lease_token"] != lease_token
                or row["_lease_expires_at"] is None or row["_lease_expires_at"] <= now):
            return None
        return row

    def lease_state(self, tenant_id: str, run_id: str, lease_token: str, *,
                    now: datetime, lock: bool = False) -> tuple[bool, datetime | None]:
        row = self._leased(tenant_id, run_id, lease_token, now=now)
        if row is None or row["cancel_requested"]:
            return True, None
        return False, row["_lease_expires_at"]

    def heartbeat_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                      lease_seconds: int) -> bool:
        row = self._leased(tenant_id, run_id, lease_token, now=now)
        if row is None:
            return False
        row["_lease_expires_at"] = now + timedelta(seconds=lease_seconds)
        return True

    def complete_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                     draft_version_id: str, source_rows: int | None) -> bool:
        row = self._leased(tenant_id, run_id, lease_token, now=now)
        if row is None:
            return False
        row.update(status=TabularRefreshRunStatus.SUCCEEDED, draft_version_id=draft_version_id,
                   source_rows=source_rows, finished_at=now, error_code=None,
                   error_message=None, cancel_requested=False,
                   _lease_token=None, _lease_expires_at=None)
        schedule = self.schedules[(tenant_id, row["schedule_id"])]
        schedule.update(last_success_at=now, last_success_run_id=run_id,
                        last_success_version_id=draft_version_id, last_success_rows=source_rows)
        return True

    def fail_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                 error_code: str, error_message: str, retryable: bool) -> bool:
        row = self._leased(tenant_id, run_id, lease_token, now=now)
        if row is None:
            return False
        if retryable and row["attempt"] < row["max_attempts"]:
            row.update(status=TabularRefreshRunStatus.PENDING, _lease_token=None,
                       _lease_expires_at=None,
                       next_attempt_at=now + backoff_delay(row["attempt"]),
                       error_code=error_code, error_message=error_message)
            return True
        row.update(status=TabularRefreshRunStatus.FAILED, finished_at=now,
                   error_code=error_code, error_message=error_message,
                   _lease_token=None, _lease_expires_at=None)
        self.record_schedule_failure(tenant_id, row["schedule_id"], now=now,
                                     error_code=error_code, error_message=error_message)
        return True

    def cancel_run(self, tenant_id: str, run_id: str, *, now: datetime) -> bool:
        row = self.runs.get((tenant_id, run_id))
        if row is None:
            return False
        if row["status"] == TabularRefreshRunStatus.PENDING:
            row.update(status=TabularRefreshRunStatus.CANCELLED, error_code="CANCELLED",
                       error_message="Cancelled before execution.", finished_at=now,
                       _lease_token=None, _lease_expires_at=None)
            return True
        if row["status"] == TabularRefreshRunStatus.RUNNING:
            row["cancel_requested"] = True
            return True
        return False

    def cancel_claimed_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime) -> bool:
        row = self._leased(tenant_id, run_id, lease_token, now=now)
        if row is None:
            return False
        schedule = self.schedules[(tenant_id, row["schedule_id"])]
        if not row["cancel_requested"] and schedule["enabled"] and schedule["generation"] == row["generation"]:
            return False
        row.update(status=TabularRefreshRunStatus.CANCELLED, finished_at=now,
                   error_code="TABULAR_REFRESH_CANCELLED", error_message="Run was cancelled before completion.",
                   _lease_token=None, _lease_expires_at=None)
        return True

    def project_head(self, tenant_id: str, project_id: str) -> tuple[int, str] | None:
        return self.heads.get((tenant_id, project_id))


@dataclass
class FakeProfile:
    tenant_id: str
    project_id: str
    profile_id: str
    source_id: str


class FakeDirectory:
    def __init__(self) -> None:
        self.profiles: dict[tuple[str, str, str], FakeProfile] = {}
        self.mutate_source_of: set[str] = set()

    def add(self, profile: FakeProfile) -> None:
        self.profiles[(profile.tenant_id, profile.project_id, profile.profile_id)] = profile

    def resolve(self, tenant_id: str, project_id: str, principal_id: str,
                profile_id: str) -> FakeProfile:
        profile = self.profiles.get((tenant_id, project_id, profile_id))
        if profile is None:
            raise AccessDeniedError("Configured source is unavailable or not authorized.")
        source_id = "pgsrc_" + "b" * 64 if profile.profile_id in self.mutate_source_of \
            else profile.source_id
        return FakeProfile(tenant_id, project_id, profile_id, source_id)


class FakeAuthorizer:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, str]] = []
        self.deny = False

    def authorize(self, principal: Principal, permission: Any, resource: Any) -> None:
        self.calls.append((principal.id, str(permission), str(resource.project_id)))
        if self.deny:
            raise AccessDeniedError("Revoked mid-run.")


class FakePrincipalResolver:
    def __init__(self, principal: Principal) -> None:
        self.principal = principal
        self.revoked = False

    def __call__(self, tenant_id: str, principal_id: str) -> Principal:
        if self.revoked:
            raise SanitizedServiceError("The refresh identity no longer exists.",
                                        status_code=403, error_code="REFRESH_IDENTITY_REVOKED")
        assert tenant_id == self.principal.tenant_id and principal_id == self.principal.id
        return self.principal


@dataclass
class FakeVersion:
    id: str


class FakeImporter:

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.behavior = "success"
        self.version_seq = 0
        self.on_admission: Any = None
        self.before_commit: Any = None

    def __call__(self, tenant_id: str, project_id: str, *, directory: Any, profile_id: str,
                 mode: str, principal_id: str, base_version: int, base_checksum: str,
                 idempotency_key: str, authorize: Any,
                 cancel: Any = lambda: False) -> dict[str, Any]:
        self.calls.append({"tenant": tenant_id, "project": project_id, "profile": profile_id,
                           "mode": mode, "principal": principal_id, "base_version": base_version,
                           "base_checksum": base_checksum, "idempotency_key": idempotency_key})
        if self.on_admission is not None:
            self.on_admission()
        authorize()
        if self.behavior == "boom":
            raise RuntimeError("synthetic source outage")
        if self.behavior == "cancelled" and cancel():
            raise TabularBudgetExceeded("Source extraction cancelled.")
        if self.before_commit is not None:
            self.before_commit()
        authorize()
        self.version_seq += 1
        return {"version": FakeVersion(id=f"draft-{idempotency_key[-8:]}-{self.version_seq}"),
                "replayed": False, "source_rows": 7, "target_rows": 7}


def make_principal(tenant_id: str = "tenant-a") -> Principal:
    return Principal(id="owner", tenant_id=tenant_id, issuer="https://test.example",
                     audiences=frozenset({"dataviz"}),
                     scopes=frozenset({Scope.READ, Scope.WRITE}),
                      expires_at=datetime.now(UTC) + timedelta(hours=1))
