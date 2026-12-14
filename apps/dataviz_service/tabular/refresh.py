
from __future__ import annotations

import logging
import uuid
from collections.abc import Callable, Mapping
from contextlib import AbstractContextManager
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from enum import StrEnum
from typing import Any, Literal, Protocol

from psycopg2 import errors as pg_errors
from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
    Version,
)
from apps.dataviz_service.rust_ops_engine import (
    dispatch,
    microseconds_between,
    result_as,
    text,
)
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.security.identity import Principal
from core.contracts.permissions import Permission

logger = logging.getLogger("dataviz_service.tabular.refresh")

MIN_INTERVAL_SECONDS = 60
MAX_INTERVAL_SECONDS = 604800
DEFAULT_MAX_ATTEMPTS = 3
MAX_RUN_ATTEMPTS = 5
DEFAULT_LEASE_SECONDS = 600
BASE_BACKOFF_SECONDS = 30
MAX_BACKOFF_SECONDS = 900
HEARTBEAT_RENEW_THRESHOLD = 0.5

NON_RETRYABLE_ERROR_CODES = frozenset({
    "ACCESS_DENIED",
    "REFRESH_IDENTITY_REVOKED",
    "TABULAR_REFRESH_PROFILE_CHANGED",
    "TABULAR_REFRESH_SCHEDULE_CHANGED",
    "TABULAR_REFRESH_CANCELLED",
    "TABULAR_REFRESH_NO_PROJECT_HEAD",
    "TABULAR_REFRESH_SOURCE_INVALID",
})


def utc_now() -> datetime:
    return datetime.now(UTC)


def backoff_delay(attempt: int) -> timedelta:
    return timedelta(seconds=dispatch(
        "backoff_delay",
        lambda: {"attempt": max(0, min(attempt, 6))},
        lambda: _backoff_seconds(attempt),
        lambda value: result_as(value, int),
    ))


def _backoff_seconds(attempt: int) -> int:
    if attempt < 1:
        raise ValueError("attempt must be >= 1")
    return min(BASE_BACKOFF_SECONDS * (2 ** min(attempt - 1, 5)), MAX_BACKOFF_SECONDS)


class TabularRefreshRunStatus(StrEnum):
    PENDING = "pending"
    RUNNING = "running"
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    CANCELLED = "cancelled"
    SKIPPED = "skipped"


class TabularRefreshSchedule(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    tenant_id: str
    id: str
    project_id: str
    profile_id: str = Field(min_length=1, max_length=128)
    expected_source_id: str = Field(pattern=r"^pgsrc_[0-9a-f]{64}$")
    principal_id: str = Field(min_length=1, max_length=200)
    generation: str = Field(min_length=1, max_length=64)
    interval_seconds: int = Field(ge=MIN_INTERVAL_SECONDS, le=MAX_INTERVAL_SECONDS, strict=True)
    missed_run_policy: Literal["coalesce", "skip"] = "coalesce"
    max_attempts: int = Field(default=DEFAULT_MAX_ATTEMPTS, ge=1, le=MAX_RUN_ATTEMPTS, strict=True)
    next_due_at: datetime
    enabled: bool = True
    last_success_at: datetime | None = None
    last_success_run_id: str | None = None
    last_success_version_id: str | None = None
    last_success_rows: int | None = None
    last_failure_at: datetime | None = None
    last_failure_code: str | None = Field(default=None, max_length=64)
    last_failure_message: str | None = Field(default=None, max_length=300)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("next_due_at", "last_success_at", "last_failure_at")
    @classmethod
    def _require_timezone(cls, value: datetime | None) -> datetime | None:
        if value is not None and (value.tzinfo is None or value.utcoffset() is None):
            raise ValueError("Tabular refresh timestamps require an explicit timezone")
        return value


class TabularRefreshRun(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    tenant_id: str
    id: str
    schedule_id: str
    project_id: str
    profile_id: str
    generation: str
    scheduled_for: datetime
    status: TabularRefreshRunStatus = TabularRefreshRunStatus.PENDING
    attempt: int = Field(default=0, ge=0, strict=True)
    max_attempts: int = Field(default=DEFAULT_MAX_ATTEMPTS, ge=1, le=MAX_RUN_ATTEMPTS, strict=True)
    next_attempt_at: datetime = Field(default_factory=utc_now)
    cancel_requested: bool = False
    draft_version_id: str | None = None
    source_rows: int | None = Field(default=None, ge=0)
    error_code: str | None = Field(default=None, max_length=64)
    error_message: str | None = Field(default=None, max_length=300)
    created_at: datetime = Field(default_factory=utc_now)
    started_at: datetime | None = None
    finished_at: datetime | None = None

    @field_validator("scheduled_for", "next_attempt_at", "started_at", "finished_at")
    @classmethod
    def _require_timezone(cls, value: datetime) -> datetime:
        if value is not None and (value.tzinfo is None or value.utcoffset() is None):
            raise ValueError("Tabular refresh timestamps require an explicit timezone")
        return value


def refresh_run_id(tenant_id: str, schedule_id: str, scheduled_for: datetime) -> str:
    scheduled = scheduled_for.isoformat()
    return text(
        "refresh_run_id",
        lambda: str(uuid.uuid5(uuid.NAMESPACE_URL, f"tabular-refresh:{tenant_id}:{schedule_id}:{scheduled}")),
        tenant=tenant_id, schedule=schedule_id, scheduled_for=scheduled,
    )


def import_idempotency_key(run_id: str) -> str:
    return text("import_idempotency_key", lambda: _import_idempotency_key(run_id), id=run_id)


def _import_idempotency_key(run_id: str) -> str:
    key = f"tabular-refresh:{run_id}"
    if len(key) > 255:
        raise ValueError("idempotency key must stay within 255 characters")
    return key


def _lease_valid(row: Mapping[str, Any], now: datetime) -> bool:
    return dispatch(
        "refresh_lease",
        lambda: {
            "status": row["status"],
            "cancelled": row["cancel_requested"],
            "remaining": microseconds_between(row["lease_expires_at"], now)
            if row["lease_expires_at"] is not None else None,
        },
        lambda: row["status"] == "running" and not row["cancel_requested"]
        and row["lease_expires_at"] is not None and row["lease_expires_at"] > now,
        lambda value: result_as(value, bool),
    )


def _failure_transition(row: Mapping[str, Any], retryable: bool) -> str:
    def decide() -> str:
        if row["status"] != "running":
            return "unchanged"
        return "pending" if retryable and row["attempt"] < row["max_attempts"] else "failed"

    return text(
        "refresh_failure_transition", decide, status=row["status"], retryable=retryable,
        attempt=row.get("attempt"), maximum=row.get("max_attempts"),
    )


@dataclass(frozen=True)
class RefreshTickPlan:

    slot: datetime
    next_due_at: datetime
    missed_slots: int
    skip: bool


def plan_refresh_tick(*, next_due_at: datetime, interval_seconds: int,
                      missed_run_policy: str, now: datetime) -> RefreshTickPlan:
    if interval_seconds < MIN_INTERVAL_SECONDS:
        raise ValueError("interval_seconds below the minimum")
    if next_due_at.tzinfo is None or now.tzinfo is None or next_due_at > now:
        raise ValueError("tick requires timezone-aware timestamps and a due schedule")
    missed = int((now - next_due_at).total_seconds() // interval_seconds) + 1
    last_slot = next_due_at + timedelta(seconds=interval_seconds * (missed - 1))
    return RefreshTickPlan(
        slot=last_slot,
        next_due_at=last_slot + timedelta(seconds=interval_seconds),
        missed_slots=missed,
        skip=missed >= 2 and missed_run_policy == "skip",
    )


class TransactionStore(Protocol):

    def transaction(self, tenant_id: str) -> AbstractContextManager[Any]: ...


class SourceProfileDirectory(Protocol):

    def resolve(self, tenant_id: str, project_id: str, principal_id: str,
                profile_id: str) -> Any: ...


class Authorizer(Protocol):
    def authorize(self, principal: Principal, permission: Permission,
                  resource: ResourceRef) -> None: ...


class PrincipalResolver(Protocol):

    def __call__(self, tenant_id: str, principal_id: str) -> Principal: ...


class TabularImportExecutor(Protocol):

    def __call__(self, tenant_id: str, project_id: str, *, directory: Any,
                 profile_id: str, mode: str, principal_id: str, base_version: int,
                 base_checksum: str, idempotency_key: str,
                 authorize: Callable[[], None],
                 cancel: Callable[[], bool] = lambda: False) -> Mapping[str, Any]: ...


def _authorize_tabular_refresh(authorizer: Authorizer, principal: Principal,
                               project_id: str) -> None:
    expiry = principal.expires_at
    if expiry.tzinfo is None:
        expiry = expiry.replace(tzinfo=UTC)
    if expiry <= datetime.now(UTC) or not principal.scopes & {Scope.WRITE, Scope.ADMIN}:
        raise AccessDeniedError("An unexpired write scope is required.")
    resource = ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                           project_id=project_id)
    authorizer.authorize(principal, Permission.AUTHOR, resource)
    authorizer.authorize(principal, Permission.WRITE, resource)


class InsertRunOutcome(StrEnum):
    INSERTED = "inserted"
    EXISTS = "exists"
    COALESCED = "coalesced"

_SCHEDULE_COLUMNS = """tenant_id,id,project_id,profile_id,expected_source_id,principal_id,
generation,interval_seconds,missed_run_policy,max_attempts,next_due_at,enabled,
last_success_at,last_success_run_id,last_success_version_id,last_success_rows,
last_failure_at,last_failure_code,last_failure_message,created_at"""

_RUN_COLUMNS = """tenant_id,id,schedule_id,project_id,profile_id,generation,scheduled_for,
status,attempt,max_attempts,next_attempt_at,cancel_requested,draft_version_id,source_rows,
error_code,error_message,created_at,started_at,finished_at"""


class TabularRefreshRepository:

    def __init__(self, store: TransactionStore) -> None:
        self._store = store

    def upsert_schedule(self, schedule: TabularRefreshSchedule) -> None:
        with self._store.transaction(schedule.tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO tabular_refresh_schedules
                   (tenant_id,id,project_id,profile_id,expected_source_id,principal_id,
                    generation,interval_seconds,missed_run_policy,max_attempts,next_due_at,
                    enabled)
                   VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                   ON CONFLICT (tenant_id,id) DO UPDATE SET
                     project_id=EXCLUDED.project_id, profile_id=EXCLUDED.profile_id,
                     expected_source_id=EXCLUDED.expected_source_id,
                     principal_id=EXCLUDED.principal_id, generation=EXCLUDED.generation,
                     interval_seconds=EXCLUDED.interval_seconds,
                     missed_run_policy=EXCLUDED.missed_run_policy,
                     max_attempts=EXCLUDED.max_attempts, next_due_at=EXCLUDED.next_due_at,
                     enabled=EXCLUDED.enabled""",
                (schedule.tenant_id, schedule.id, schedule.project_id, schedule.profile_id,
                 schedule.expected_source_id, schedule.principal_id, schedule.generation,
                 schedule.interval_seconds, schedule.missed_run_policy, schedule.max_attempts,
                 schedule.next_due_at, schedule.enabled),
            )

    def get_schedule(self, tenant_id: str, schedule_id: str) -> TabularRefreshSchedule | None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(f"""SELECT {_SCHEDULE_COLUMNS} FROM tabular_refresh_schedules
                               WHERE tenant_id=%s AND id=%s""", (tenant_id, schedule_id))
            row = cursor.fetchone()
        return None if row is None else TabularRefreshSchedule.model_validate(dict(row))

    def list_schedules(self, tenant_id: str, *, project_id: str | None = None,
                       limit: int = 50) -> list[TabularRefreshSchedule]:
        if not 1 <= limit <= 200:
            raise ValueError("limit must stay within 1..200")
        predicate = "" if project_id is None else " AND project_id=%s"
        params: tuple[Any, ...] = (tenant_id, limit) if project_id is None \
            else (tenant_id, project_id, limit)
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(f"""SELECT {_SCHEDULE_COLUMNS} FROM tabular_refresh_schedules
                               WHERE tenant_id=%s{predicate}
                               ORDER BY next_due_at, id LIMIT %s""", params)
            rows = cursor.fetchall()
        return [TabularRefreshSchedule.model_validate(dict(row)) for row in rows]

    def disable_schedule(self, tenant_id: str, schedule_id: str, *, expected_generation: str,
                         new_generation: str) -> bool:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_schedules SET enabled=false, generation=%s
                   WHERE tenant_id=%s AND id=%s AND enabled AND generation=%s""",
                (new_generation, tenant_id, schedule_id, expected_generation))
            return cursor.rowcount == 1

    def due_schedules(self, tenant_id: str, *, now: datetime, limit: int = 20
                      ) -> list[TabularRefreshSchedule]:
        if not 1 <= limit <= 100:
            raise ValueError("limit must stay within 1..100")
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                f"""SELECT {_SCHEDULE_COLUMNS} FROM tabular_refresh_schedules s
                    WHERE tenant_id=%s AND enabled AND next_due_at<=%s AND NOT EXISTS (
                        SELECT 1 FROM tabular_refresh_runs r WHERE r.tenant_id=s.tenant_id
                        AND r.schedule_id=s.id AND r.status IN ('pending','running'))
                    ORDER BY next_due_at, id LIMIT %s FOR UPDATE SKIP LOCKED""",
                (tenant_id, now, limit))
            rows = cursor.fetchall()
        return [TabularRefreshSchedule.model_validate(dict(row)) for row in rows]

    def advance_next_due(self, tenant_id: str, schedule_id: str, next_due_at: datetime, *,
                         expected_generation: str, expected_due_at: datetime) -> None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_schedules SET next_due_at=%s
                   WHERE tenant_id=%s AND id=%s AND enabled AND generation=%s
                     AND next_due_at=%s""",
                (next_due_at, tenant_id, schedule_id, expected_generation, expected_due_at))

    def record_schedule_failure(self, tenant_id: str, schedule_id: str, *, now: datetime,
                                error_code: str, error_message: str) -> None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_schedules SET last_failure_at=%s,
                   last_failure_code=%s, last_failure_message=%s
                   WHERE tenant_id=%s AND id=%s""",
                (now, error_code[:64], error_message[:300], tenant_id, schedule_id))

    def insert_run(self, run: TabularRefreshRun) -> InsertRunOutcome:
        try:
            with self._store.transaction(run.tenant_id) as cursor:
                cursor.execute(
                    """INSERT INTO tabular_refresh_runs
                       (tenant_id,id,schedule_id,project_id,profile_id,generation,scheduled_for,
                        status,max_attempts,next_attempt_at,error_code,error_message,finished_at)
                       VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                       ON CONFLICT (tenant_id,schedule_id,scheduled_for) DO NOTHING""",
                    (run.tenant_id, run.id, run.schedule_id, run.project_id, run.profile_id,
                     run.generation, run.scheduled_for, str(run.status), run.max_attempts,
                     run.next_attempt_at, run.error_code, run.error_message, run.finished_at))
                if cursor.rowcount == 1:
                    return InsertRunOutcome.INSERTED
        except pg_errors.UniqueViolation as exc:
            if exc.diag.constraint_name == "tabular_refresh_one_active":
                return InsertRunOutcome.COALESCED
            raise
        with self._store.transaction(run.tenant_id) as cursor:
            cursor.execute(
                """SELECT 1 FROM tabular_refresh_runs WHERE tenant_id=%s AND schedule_id=%s
                   AND scheduled_for=%s""", (run.tenant_id, run.schedule_id, run.scheduled_for))
            return (InsertRunOutcome.EXISTS if cursor.fetchone() is not None
                    else InsertRunOutcome.COALESCED)

    def get_run(self, tenant_id: str, run_id: str) -> TabularRefreshRun | None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(f"""SELECT {_RUN_COLUMNS} FROM tabular_refresh_runs
                               WHERE tenant_id=%s AND id=%s""", (tenant_id, run_id))
            row = cursor.fetchone()
        return None if row is None else TabularRefreshRun.model_validate(dict(row))

    def list_runs(self, tenant_id: str, *, schedule_id: str | None = None,
                  limit: int = 20) -> list[TabularRefreshRun]:
        if not 1 <= limit <= 200:
            raise ValueError("limit must stay within 1..200")
        predicate = "" if schedule_id is None else " AND schedule_id=%s"
        params: tuple[Any, ...] = (tenant_id, limit) if schedule_id is None \
            else (tenant_id, schedule_id, limit)
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(f"""SELECT {_RUN_COLUMNS} FROM tabular_refresh_runs
                               WHERE tenant_id=%s{predicate}
                               ORDER BY scheduled_for DESC, id DESC LIMIT %s""", params)
            rows = cursor.fetchall()
        return [TabularRefreshRun.model_validate(dict(row)) for row in rows]

    def sweep_stale_runs(self, tenant_id: str, *, now: datetime) -> int:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='cancelled', error_code='CANCELLED',
                   error_message='Cancelled before completion.', finished_at=%s,
                   lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND cancel_requested AND
                     (status='pending' OR (status='running' AND lease_expires_at<=%s))""",
                (now, tenant_id, now))
            cursor.execute(
                """UPDATE tabular_refresh_runs r SET status='cancelled',
                   error_code='TABULAR_REFRESH_SCHEDULE_CHANGED',
                   error_message='Schedule changed or was disabled.', finished_at=%s,
                   lease_token=NULL, lease_expires_at=NULL
                   WHERE r.tenant_id=%s AND r.status IN ('pending','running') AND NOT EXISTS (
                       SELECT 1 FROM tabular_refresh_schedules s WHERE s.tenant_id=r.tenant_id
                       AND s.id=r.schedule_id AND s.enabled AND s.generation=r.generation)""",
                (now, tenant_id))
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='failed', error_code='LEASE_EXPIRED',
                   error_message='Run lease expired before completion.', finished_at=%s,
                   lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND status='running' AND lease_expires_at<=%s
                     AND attempt>=max_attempts RETURNING schedule_id""",
                (now, tenant_id, now))
            exhausted = [row["schedule_id"] for row in cursor.fetchall()]
            for schedule_id in exhausted:
                cursor.execute(
                    """UPDATE tabular_refresh_schedules SET last_failure_at=%s,
                       last_failure_code='LEASE_EXPIRED',
                       last_failure_message='Run lease expired before completion.'
                       WHERE tenant_id=%s AND id=%s""", (now, tenant_id, schedule_id))
            return len(exhausted)

    def claim_run(self, tenant_id: str, *, now: datetime,
                  lease_seconds: int) -> tuple[TabularRefreshRun, str] | None:
        if lease_seconds <= 0:
            raise ValueError("lease_seconds must be positive")
        self.sweep_stale_runs(tenant_id, now=now)
        token = uuid.uuid4().hex
        expires = now + timedelta(seconds=lease_seconds)
        with self._store.transaction(tenant_id) as cursor:
            if not self.active_tenant(cursor, tenant_id):
                return None
            cursor.execute(
                f"""SELECT {_RUN_COLUMNS} FROM tabular_refresh_runs
                    WHERE tenant_id=%s AND NOT cancel_requested AND (
                        (status='pending' AND next_attempt_at<=%s)
                        OR (status='running' AND lease_expires_at<=%s AND attempt<max_attempts))
                    ORDER BY next_attempt_at, id LIMIT 1 FOR UPDATE SKIP LOCKED""",
                (tenant_id, now, now))
            row = cursor.fetchone()
            if row is None:
                return None
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='running', lease_token=%s,
                   lease_expires_at=%s, attempt=attempt+1, started_at=COALESCE(started_at,%s)
                   WHERE tenant_id=%s AND id=%s RETURNING id""",
                (token, expires, now, tenant_id, row["id"]))
            if cursor.rowcount != 1:
                return None
        return TabularRefreshRun.model_validate({**dict(row), "status": "running",
                                                 "attempt": row["attempt"] + 1}), token

    @staticmethod
    def active_tenant(cursor: Any, tenant_id: str) -> bool:
        cursor.execute("SELECT id FROM tenants WHERE id=%s AND status='active' FOR SHARE", (tenant_id,))
        return cursor.fetchone() is not None

    def lease_state(self, tenant_id: str, run_id: str, lease_token: str, *,
                    now: datetime, lock: bool = False) -> tuple[bool, datetime | None]:
        locking = " FOR SHARE OF s FOR UPDATE OF r" if lock else ""
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT r.status, r.lease_token, r.lease_expires_at, r.cancel_requested
                   FROM tabular_refresh_runs r JOIN tabular_refresh_schedules s
                     ON s.tenant_id=r.tenant_id AND s.id=r.schedule_id
                   JOIN tenants t ON t.id=r.tenant_id
                   WHERE r.tenant_id=%s AND r.id=%s AND t.status='active'
                     AND s.enabled AND s.generation=r.generation"""
                + locking, (tenant_id, run_id))
            row = cursor.fetchone()
            if lock and row is not None:
                cursor.execute("SELECT clock_timestamp() AS checked_at")
                now = max(now, cursor.fetchone()["checked_at"])
        if row is None or row["lease_token"] != lease_token or not _lease_valid(row, now):
            return True, None
        return False, row["lease_expires_at"]

    def heartbeat_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                      lease_seconds: int) -> bool:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id FROM tabular_refresh_runs WHERE tenant_id=%s AND id=%s FOR UPDATE",
                (tenant_id, run_id),
            )
            if cursor.fetchone() is None:
                return False
            cursor.execute(
                """UPDATE tabular_refresh_runs
                   SET lease_expires_at=GREATEST(%s, clock_timestamp()) + %s * interval '1 second'
                   WHERE tenant_id=%s AND id=%s AND status='running' AND lease_token=%s
                   AND lease_expires_at>GREATEST(%s, clock_timestamp())
                   AND NOT cancel_requested""",
                (now, lease_seconds, tenant_id, run_id, lease_token, now))
            return cursor.rowcount == 1

    def complete_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                     draft_version_id: str, source_rows: int | None) -> bool:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='succeeded',
                   draft_version_id=%s, source_rows=%s, finished_at=%s, lease_token=NULL,
                   lease_expires_at=NULL, error_code=NULL, error_message=NULL,
                   cancel_requested=false
                   WHERE tenant_id=%s AND id=%s AND status='running' AND lease_token=%s
                      AND lease_expires_at>%s AND NOT cancel_requested
                   RETURNING schedule_id""",
                (draft_version_id, source_rows, now, tenant_id, run_id, lease_token, now))
            row = cursor.fetchone()
            if row is None:
                return False
            cursor.execute(
                """UPDATE tabular_refresh_schedules SET last_success_at=%s, last_success_run_id=%s,
                   last_success_version_id=%s, last_success_rows=%s
                   WHERE tenant_id=%s AND id=%s""",
                (now, run_id, draft_version_id, source_rows, tenant_id, row["schedule_id"]))
            return True

    def finalize_import(self, cursor: Any, run: TabularRefreshRun, lease_token: str,
                        version: Version, source_rows: int | None) -> None:
        from apps.dataviz_service.tabular.csv import TabularBudgetExceeded

        if not self.active_tenant(cursor, run.tenant_id):
            raise AccessDeniedError("Access denied. Tenant is suspended.")
        cursor.execute(
            "SELECT id FROM tabular_refresh_runs WHERE tenant_id=%s AND id=%s FOR UPDATE",
            (run.tenant_id, run.id),
        )
        if cursor.fetchone() is None:
            raise TabularBudgetExceeded("Source extraction cancelled.")
        cursor.execute(
            """SELECT id FROM tabular_refresh_schedules WHERE tenant_id=%s AND id=%s
               AND enabled AND generation=%s FOR UPDATE""",
            (run.tenant_id, run.schedule_id, run.generation),
        )
        if cursor.fetchone() is None:
            raise TabularBudgetExceeded("Source extraction cancelled.")
        cursor.execute(
            """UPDATE tabular_refresh_runs SET status='succeeded',
               draft_version_id=%s, source_rows=%s, finished_at=clock_timestamp(),
               lease_token=NULL, lease_expires_at=NULL, error_code=NULL, error_message=NULL
               WHERE tenant_id=%s AND id=%s AND schedule_id=%s AND generation=%s
                 AND status='running' AND lease_token=%s AND NOT cancel_requested
                 AND lease_expires_at>clock_timestamp() RETURNING finished_at""",
            (version.id, source_rows, run.tenant_id, run.id, run.schedule_id,
             run.generation, lease_token),
        )
        finished = cursor.fetchone()
        if finished is None:
            raise TabularBudgetExceeded("Source extraction cancelled.")
        cursor.execute(
            """UPDATE tabular_refresh_schedules SET last_success_at=%s, last_success_run_id=%s,
               last_success_version_id=%s, last_success_rows=%s
               WHERE tenant_id=%s AND id=%s""",
            (finished["finished_at"], run.id, version.id, source_rows, run.tenant_id, run.schedule_id),
        )

    def fail_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime,
                 error_code: str, error_message: str, retryable: bool) -> bool:
        message = error_message[:300]
        code = error_code[:64]
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT attempt, max_attempts, status FROM tabular_refresh_runs
                   WHERE tenant_id=%s AND id=%s FOR UPDATE""",
                (tenant_id, run_id))
            row = cursor.fetchone()
            if row is None:
                return False
            transition = _failure_transition(row, retryable)
            if transition == "unchanged":
                return False
            if transition == "pending":
                cursor.execute(
                    """UPDATE tabular_refresh_runs SET status='pending', lease_token=NULL,
                       lease_expires_at=NULL, next_attempt_at=%s, error_code=%s, error_message=%s
                       WHERE tenant_id=%s AND id=%s AND status='running' AND lease_token=%s
                          AND lease_expires_at>%s AND NOT cancel_requested""",
                    (now + backoff_delay(row["attempt"]), code, message, tenant_id, run_id,
                     lease_token, now))
                return cursor.rowcount == 1
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='failed', finished_at=%s,
                   lease_token=NULL, lease_expires_at=NULL, error_code=%s, error_message=%s
                   WHERE tenant_id=%s AND id=%s AND status='running' AND lease_token=%s
                      AND lease_expires_at>%s AND NOT cancel_requested RETURNING schedule_id""",
                (now, code, message, tenant_id, run_id, lease_token, now))
            terminal = cursor.fetchone()
            if terminal is None:
                return False
            cursor.execute(
                """UPDATE tabular_refresh_schedules SET last_failure_at=%s,
                   last_failure_code=%s, last_failure_message=%s
                   WHERE tenant_id=%s AND id=%s""",
                (now, code, message, tenant_id, terminal["schedule_id"]))
            return True

    def cancel_claimed_run(self, tenant_id: str, run_id: str, lease_token: str, *, now: datetime) -> bool:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_runs r SET status='cancelled', finished_at=%s,
                   lease_token=NULL, lease_expires_at=NULL, error_code='TABULAR_REFRESH_CANCELLED',
                   error_message='Run was cancelled before completion.'
                   WHERE r.tenant_id=%s AND r.id=%s AND r.status='running' AND r.lease_token=%s
                     AND r.lease_expires_at>%s AND (r.cancel_requested OR NOT EXISTS (
                        SELECT 1 FROM tabular_refresh_schedules s WHERE s.tenant_id=r.tenant_id
                        AND s.id=r.schedule_id AND s.enabled AND s.generation=r.generation))""",
                (now, tenant_id, run_id, lease_token, now))
            return cursor.rowcount == 1

    def cancel_run(self, tenant_id: str, run_id: str, *, now: datetime) -> bool:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE tabular_refresh_runs SET status='cancelled', error_code='CANCELLED',
                   error_message='Cancelled before execution.', finished_at=%s, lease_token=NULL,
                   lease_expires_at=NULL
                   WHERE tenant_id=%s AND id=%s AND status='pending'""",
                (now, tenant_id, run_id))
            if cursor.rowcount == 1:
                return True
            cursor.execute(
                """UPDATE tabular_refresh_runs SET cancel_requested=true
                   WHERE tenant_id=%s AND id=%s AND status='running'""",
                (tenant_id, run_id))
            return cursor.rowcount == 1

    def project_head(self, tenant_id: str, project_id: str) -> tuple[int, str] | None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT version_number, checksum FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1""", (tenant_id, project_id))
            row = cursor.fetchone()
        return None if row is None else (int(row["version_number"]), str(row["checksum"]))

    def import_base(self, tenant_id: str, project_id: str, idempotency_key: str) -> tuple[int, str] | None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT base_version, base_checksum FROM authoring_mutations
                   WHERE tenant_id=%s AND project_id=%s AND idempotency_key=%s""",
                (tenant_id, project_id, idempotency_key))
            row = cursor.fetchone()
        return (int(row["base_version"]), str(row["base_checksum"])) if row else self.project_head(tenant_id, project_id)


class TabularRefreshScheduler:

    def __init__(self, repository: TabularRefreshRepository, *, directory: SourceProfileDirectory,
                 authorization: Authorizer, now: Callable[[], datetime] = utc_now) -> None:
        self._repository = repository
        self._directory = directory
        self._authorization = authorization
        self._now = now

    def save(self, principal: Principal, *, project_id: str, profile_id: str,
             interval_seconds: int, next_due_at: datetime | None = None, enabled: bool = True,
             missed_run_policy: Literal["coalesce", "skip"] = "coalesce",
             max_attempts: int = DEFAULT_MAX_ATTEMPTS) -> TabularRefreshSchedule:
        _authorize_tabular_refresh(self._authorization, principal, project_id)
        profile = self._directory.resolve(principal.tenant_id, project_id, principal.id, profile_id)
        if self._repository.project_head(principal.tenant_id, project_id) is None:
            raise ResourceNotFoundError("Project", project_id)
        due = next_due_at or self._now()
        if due.tzinfo is None or due.utcoffset() is None:
            raise ValueError("next_due_at requires an explicit timezone")
        schedule = TabularRefreshSchedule(
            tenant_id=principal.tenant_id,
            id=str(uuid.uuid5(uuid.NAMESPACE_URL,
                              f"{principal.tenant_id}:{project_id}:{profile_id}")),
            project_id=project_id, profile_id=profile_id,
            expected_source_id=profile.source_id, principal_id=principal.id,
            generation=uuid.uuid4().hex, interval_seconds=interval_seconds,
            missed_run_policy=missed_run_policy, max_attempts=max_attempts,
            next_due_at=due, enabled=enabled)
        self._repository.upsert_schedule(schedule)
        return schedule

    def get(self, tenant_id: str, schedule_id: str) -> TabularRefreshSchedule | None:
        return self._repository.get_schedule(tenant_id, schedule_id)

    def list(self, tenant_id: str, *, project_id: str | None = None
             ) -> list[TabularRefreshSchedule]:
        return self._repository.list_schedules(tenant_id, project_id=project_id)

    def cancel(self, tenant_id: str, schedule_id: str, *, now: datetime | None = None
               ) -> TabularRefreshSchedule | None:
        moment = now or self._now()
        schedule = self._repository.get_schedule(tenant_id, schedule_id)
        if schedule is None:
            return None
        while schedule.enabled:
            if self._repository.disable_schedule(
                    tenant_id, schedule_id, expected_generation=schedule.generation,
                    new_generation=uuid.uuid4().hex):
                break
            schedule = self._repository.get_schedule(tenant_id, schedule_id)
            if schedule is None:
                return None
        for run in self._repository.list_runs(tenant_id, schedule_id=schedule_id, limit=200):
            if run.status in (TabularRefreshRunStatus.PENDING, TabularRefreshRunStatus.RUNNING):
                self._repository.cancel_run(tenant_id, run.id, now=moment)
        return self._repository.get_schedule(tenant_id, schedule_id)

    def enqueue_due(self, tenant_id: str, *, as_of: datetime | None = None,
                    limit: int = 20) -> tuple[str, ...]:
        now = as_of or self._now()
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("tick requires a timezone-aware timestamp")
        created: list[str] = []
        for schedule in self._repository.due_schedules(tenant_id, now=now, limit=limit):
            plan = plan_refresh_tick(next_due_at=schedule.next_due_at,
                                     interval_seconds=schedule.interval_seconds,
                                     missed_run_policy=schedule.missed_run_policy, now=now)
            run = TabularRefreshRun(
                tenant_id=tenant_id, id=refresh_run_id(tenant_id, schedule.id, plan.slot),
                schedule_id=schedule.id, project_id=schedule.project_id,
                profile_id=schedule.profile_id, generation=schedule.generation,
                scheduled_for=plan.slot,
                status=(TabularRefreshRunStatus.SKIPPED if plan.skip
                        else TabularRefreshRunStatus.PENDING),
                max_attempts=schedule.max_attempts, next_attempt_at=now,
                error_code="MISSED_WINDOW_SKIPPED" if plan.skip else None,
                error_message="Missed cadence window skipped by policy." if plan.skip else None,
                finished_at=now if plan.skip else None)
            try:
                outcome = self._repository.insert_run(run)
            except (pg_errors.UniqueViolation, pg_errors.ForeignKeyViolation):
                continue
            if outcome is InsertRunOutcome.COALESCED:
                continue
            self._repository.advance_next_due(tenant_id, schedule.id, plan.next_due_at,
                                               expected_generation=schedule.generation,
                                               expected_due_at=schedule.next_due_at)
            if outcome is InsertRunOutcome.INSERTED and not plan.skip:
                created.append(run.id)
        return tuple(created)


class TabularRefreshRunner:

    def __init__(self, repository: TabularRefreshRepository, *, directory: SourceProfileDirectory,
                 authorization: Authorizer, principal_resolver: PrincipalResolver,
                 importer: TabularImportExecutor,
                 atomic_import: bool = False,
                 lease_seconds: int = DEFAULT_LEASE_SECONDS,
                 now: Callable[[], datetime] = utc_now) -> None:
        self._repository = repository
        self._directory = directory
        self._authorization = authorization
        self._principal_resolver = principal_resolver
        self._importer = importer
        self._atomic_import = atomic_import
        self._lease_seconds = lease_seconds
        self._now = now

    def run_once(self, tenant_id: str) -> TabularRefreshRun | None:
        claimed = self._repository.claim_run(tenant_id, now=self._now(),
                                             lease_seconds=self._lease_seconds)
        if claimed is None:
            return None
        run, token = claimed
        try:
            self._execute(tenant_id, run, token)
        except Exception as exc:
            logger.error("tabular_refresh_run_failed tenant=%s run=%s error=%s",
                         tenant_id, run.id, type(exc).__name__)
        return self._repository.get_run(tenant_id, run.id)

    def _fail(self, tenant_id: str, run: TabularRefreshRun, token: str, *, code: str,
              message: str, retryable: bool, now: datetime) -> None:
        if self._repository.cancel_claimed_run(tenant_id, run.id, token, now=now):
            return
        recorded = self._repository.fail_run(tenant_id, run.id, token, now=now, error_code=code,
                                             error_message=message, retryable=retryable)
        if not recorded:
            logger.warning("tabular_refresh_lease_lost tenant=%s run=%s code=%s",
                           tenant_id, run.id, code)

    def _execute(self, tenant_id: str, run: TabularRefreshRun, token: str) -> None:
        from apps.dataviz_service.tabular.csv import TabularBudgetExceeded

        now = self._now()
        schedule = self._repository.get_schedule(tenant_id, run.schedule_id)
        if (schedule is None or not schedule.enabled or schedule.generation != run.generation):
            self._repository.cancel_claimed_run(tenant_id, run.id, token, now=now)
            return
        try:
            principal = self._principal_resolver(tenant_id, schedule.principal_id)
            if principal.tenant_id != tenant_id or principal.id != schedule.principal_id:
                raise AccessDeniedError("Refresh identity does not match the schedule.")
            profile = self._directory.resolve(tenant_id, run.project_id, principal.id,
                                              schedule.profile_id)
            if profile.source_id != schedule.expected_source_id:
                self._fail(tenant_id, run, token, code="TABULAR_REFRESH_PROFILE_CHANGED",
                           message="Configured source identity changed; review and recreate "
                                   "the schedule.", retryable=False, now=now)
                return

            def authorize() -> None:
                current = self._principal_resolver(tenant_id, schedule.principal_id)
                _authorize_tabular_refresh(self._authorization, current, run.project_id)
                current_profile = self._directory.resolve(tenant_id, run.project_id, current.id,
                                                          schedule.profile_id)
                if current_profile.source_id != schedule.expected_source_id:
                    raise AccessDeniedError("Configured source identity changed during refresh.")
                inactive, _ = self._repository.lease_state(
                    tenant_id, run.id, token, now=self._now(), lock=not self._atomic_import)
                if inactive:
                    raise TabularBudgetExceeded("Source extraction cancelled.")

            def cancel() -> bool:
                moment = self._now()
                cancelled, expires_at = self._repository.lease_state(tenant_id, run.id, token,
                                                                    now=moment)
                if cancelled or expires_at is None:
                    return True
                if (expires_at - moment).total_seconds() <= self._lease_seconds * (
                        1 - HEARTBEAT_RENEW_THRESHOLD):
                    return not self._repository.heartbeat_run(
                        tenant_id, run.id, token, now=moment, lease_seconds=self._lease_seconds)
                return False

            head = self._repository.import_base(tenant_id, run.project_id, import_idempotency_key(run.id))
            if head is None:
                self._fail(tenant_id, run, token, code="TABULAR_REFRESH_NO_PROJECT_HEAD",
                           message="Project has no version head to refresh from.",
                           retryable=False, now=now)
                return
            def finalize(cursor: Any, version: Version, source_rows: int | None) -> None:
                self._repository.finalize_import(cursor, run, token, version, source_rows)

            kwargs: dict[str, Any] = {"finalize": finalize} if self._atomic_import else {}
            result = self._importer(tenant_id, run.project_id, directory=self._directory,
                                    profile_id=schedule.profile_id, mode="refresh",
                                    principal_id=schedule.principal_id, base_version=head[0],
                                    base_checksum=head[1],
                                    idempotency_key=import_idempotency_key(run.id),
                                    authorize=authorize, cancel=cancel, **kwargs)
        except TabularBudgetExceeded:
            moment = self._now()
            cancelled, _ = self._repository.lease_state(tenant_id, run.id, token, now=moment)
            if cancelled:
                self._repository.cancel_claimed_run(tenant_id, run.id, token, now=moment)
            else:
                self._fail(tenant_id, run, token, code="TABULAR_REFRESH_BUDGET",
                           message="Source extraction exceeded its budgets.", retryable=True,
                           now=moment)
            return
        except AccessDeniedError as exc:
            self._fail(tenant_id, run, token, code=exc.error_code, message=exc.message,
                       retryable=False, now=self._now())
            return
        except SanitizedServiceError as exc:
            self._fail(tenant_id, run, token, code=exc.error_code, message=exc.message,
                       retryable=exc.error_code not in NON_RETRYABLE_ERROR_CODES,
                       now=self._now())
            return
        except ValueError:
            self._fail(tenant_id, run, token, code="TABULAR_REFRESH_SOURCE_INVALID",
                       message="Configured source schema or binding is invalid for refresh.",
                       retryable=False, now=self._now())
            return
        except Exception:
            self._fail(tenant_id, run, token, code="TABULAR_REFRESH_INTERNAL",
                       message="The refresh run failed unexpectedly.", retryable=True,
                       now=self._now())
            return
        if self._atomic_import:
            return
        version = result.get("version")
        version_id = getattr(version, "id", None)
        if not isinstance(version_id, str) or not version_id:
            self._fail(tenant_id, run, token, code="TABULAR_REFRESH_INTERNAL",
                       message="The import result did not expose a version identity.",
                       retryable=True, now=self._now())
            return
        rows = result.get("source_rows")
        completed = self._repository.complete_run(tenant_id, run.id, token, now=self._now(),
                                                  draft_version_id=version_id,
                                                  source_rows=int(rows) if rows is not None
                                                  else None)
        if not completed:
            logger.warning("tabular_refresh_commit_lease_lost tenant=%s run=%s version=%s",
                           tenant_id, run.id, version_id)


@dataclass(frozen=True)
class TabularRefreshService:

    repository: TabularRefreshRepository
    scheduler: TabularRefreshScheduler
    runner: TabularRefreshRunner


def build_tabular_refresh_service(
    store: TransactionStore, *, directory: SourceProfileDirectory,
    authorization: Authorizer, principal_resolver: PrincipalResolver,
    importer: TabularImportExecutor | None = None,
    lease_seconds: int = DEFAULT_LEASE_SECONDS,
    now: Callable[[], datetime] = utc_now,
) -> TabularRefreshService:
    atomic_import = importer is None
    if importer is None:
        importer = getattr(store, "import_tabular_postgres", None)
        if importer is None:
            raise ValueError("An importer is required when the store does not expose "
                             "import_tabular_postgres.")
    repository = TabularRefreshRepository(store)
    return TabularRefreshService(
        repository=repository,
        scheduler=TabularRefreshScheduler(repository, directory=directory,
                                          authorization=authorization, now=now),
        runner=TabularRefreshRunner(repository, directory=directory, authorization=authorization,
                                    principal_resolver=principal_resolver, importer=importer,
                                    atomic_import=atomic_import, lease_seconds=lease_seconds, now=now),
    )


class TabularRefreshPoller:

    def __init__(self, service: TabularRefreshService, *, runs_per_poll: int = 1,
                 enqueue_limit: int = 20) -> None:
        if not 1 <= runs_per_poll <= 5:
            raise ValueError("runs_per_poll must stay within 1..5")
        if not 1 <= enqueue_limit <= 100:
            raise ValueError("enqueue_limit must stay within 1..100")
        self._service = service
        self._runs_per_poll = runs_per_poll
        self._enqueue_limit = enqueue_limit

    def poll(self, tenant_id: str) -> tuple[int, int]:
        enqueued = 0
        try:
            enqueued = len(self._service.scheduler.enqueue_due(tenant_id,
                                                               limit=self._enqueue_limit))
        except Exception as exc:
            logger.error("tabular_refresh_tick_failed tenant=%s error=%s",
                         tenant_id, type(exc).__name__)
        executed = 0
        while executed < self._runs_per_poll:
            try:
                if self._service.runner.run_once(tenant_id) is None:
                    break
            except Exception as exc:
                logger.error("tabular_refresh_poll_failed tenant=%s error=%s",
                             tenant_id, type(exc).__name__)
                break
            executed += 1
        if enqueued or executed:
            logger.info("tabular_refresh_poll tenant=%s enqueued=%d executed=%d",
                        tenant_id, enqueued, executed)
        return enqueued, executed
