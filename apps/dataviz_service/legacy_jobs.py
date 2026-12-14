
from __future__ import annotations

import sqlite3
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from enum import StrEnum
from pathlib import Path
from uuid import uuid4

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge

_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)
_MICROSECOND = timedelta(microseconds=1)

class JobStatus(StrEnum):

    QUEUED = "queued"
    RUNNING = "running"
    SUCCEEDED = "succeeded"
    FAILED = "failed"


@dataclass(frozen=True, slots=True)
class Job:

    id: str
    source: Path
    output: Path
    name: str | None
    status: JobStatus
    created_at: str
    started_at: str | None
    finished_at: str | None
    error: str | None
    lease_id: str | None
    heartbeat_at: str | None
    lease_expires_at: str | None


class JobStore:

    def __init__(self, database: Path) -> None:
        self.database = Path(database).resolve()

    def initialize(self) -> None:
        self.database.parent.mkdir(parents=True, exist_ok=True)
        with self._connect() as connection:
            connection.execute(
                """
                CREATE TABLE IF NOT EXISTS migration_jobs (
                    id TEXT PRIMARY KEY,
                    source TEXT NOT NULL,
                    output TEXT NOT NULL,
                    name TEXT,
                    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
                    created_at TEXT NOT NULL,
                    started_at TEXT,
                    finished_at TEXT,
                    error TEXT,
                    lease_id TEXT,
                    heartbeat_at TEXT,
                    lease_expires_at TEXT
                )
                """
            )
            columns = {
                row["name"] for row in connection.execute("PRAGMA table_info(migration_jobs)")
            }
            for column in ("lease_id", "heartbeat_at", "lease_expires_at"):
                if column not in columns:
                    connection.execute(f"ALTER TABLE migration_jobs ADD COLUMN {column} TEXT")

    def enqueue(self, source: Path, output: Path, name: str | None = None) -> Job:
        source = Path(source).resolve()
        if not source.is_file() or source.suffix.lower() not in {".twb", ".twbx"}:
            raise ValueError("source debe ser un archivo .twb o .twbx existente")
        job_id = str(uuid4())
        with self._connect() as connection:
            connection.execute(
                "INSERT INTO migration_jobs (id, source, output, name, status, created_at) VALUES (?, ?, ?, ?, 'queued', ?)",
                (job_id, str(source), str(Path(output).resolve()), name, _utc_now()),
            )
        job = self.get(job_id)
        assert job is not None
        return job

    def claim_next(self, lease_seconds: int = 60) -> Job | None:
        _validate_lease_seconds(lease_seconds)
        before, after = _transition("claim")
        claimed_at = datetime.now(UTC)
        lease_id = str(uuid4())
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute(
                "SELECT * FROM migration_jobs WHERE status = ? ORDER BY created_at, id LIMIT 1",
                (before,),
            ).fetchone()
            if row is None:
                connection.commit()
                return None
            connection.execute(
                """UPDATE migration_jobs SET status=?, started_at=?, lease_id=?, heartbeat_at=?, lease_expires_at=?
                   WHERE id=? AND status=?""",
                (
                    after,
                    claimed_at.isoformat(),
                    lease_id,
                    claimed_at.isoformat(),
                    _lease_deadline(claimed_at, lease_seconds),
                    row["id"],
                    before,
                ),
            )
        return self.get(row["id"])

    def heartbeat(self, job_id: str, lease_id: str, lease_seconds: int = 60) -> Job:
        _validate_lease_seconds(lease_seconds)
        before, _ = _transition("heartbeat")
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            now = datetime.now(UTC)
            cursor = connection.execute(
                "UPDATE migration_jobs SET heartbeat_at=?, lease_expires_at=? "
                "WHERE id=? AND status=? AND lease_id=? AND lease_expires_at>=?",
                (
                    now.isoformat(),
                    _lease_deadline(now, lease_seconds),
                    job_id,
                    before,
                    lease_id,
                    now.isoformat(),
                ),
            )
        if cursor.rowcount != 1:
            raise ValueError(f"lease inválido para job {job_id}")
        job = self.get(job_id)
        assert job is not None
        return job

    def recover_expired(self, now: str | None = None) -> int:
        before, after = _transition("recover")
        with self._connect() as connection:
            cursor = connection.execute(
                """UPDATE migration_jobs SET status=?, started_at=NULL, lease_id=NULL,
                   heartbeat_at=NULL, lease_expires_at=NULL WHERE status=? AND lease_expires_at < ?""",
                (after, before, now or _utc_now()),
            )
        return cursor.rowcount

    def succeed(self, job_id: str, lease_id: str) -> Job:
        return self._finish(job_id, lease_id, JobStatus.SUCCEEDED, None)

    def fail(self, job_id: str, lease_id: str, error: str) -> Job:
        return self._finish(job_id, lease_id, JobStatus.FAILED, error[:2000])

    def get(self, job_id: str) -> Job | None:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT * FROM migration_jobs WHERE id=?", (job_id,)
            ).fetchone()
        return _row_to_job(row) if row else None

    def ready(self) -> bool:
        try:
            with self._connect() as connection:
                connection.execute("SELECT 1 FROM migration_jobs LIMIT 1")
            return True
        except sqlite3.Error:
            return False

    def _finish(self, job_id: str, lease_id: str, status: JobStatus, error: str | None) -> Job:
        before, after = _transition(status.value)
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            now = _utc_now()
            cursor = connection.execute(
                "UPDATE migration_jobs SET status=?, finished_at=?, error=?, lease_expires_at=NULL "
                "WHERE id=? AND status=? AND lease_id=? AND lease_expires_at>=?",
                (after, now, error, job_id, before, lease_id, now),
            )
        if cursor.rowcount != 1:
            raise ValueError(f"lease inválido para job {job_id}")
        job = self.get(job_id)
        assert job is not None
        return job

    def _connect(self) -> sqlite3.Connection:
        connection = sqlite3.connect(self.database, timeout=5)
        connection.row_factory = sqlite3.Row
        return connection


def _utc_now() -> str:
    return datetime.now(UTC).isoformat()


def _validate_lease_seconds(lease_seconds: int) -> None:
    if lease_seconds <= 0:
        raise ValueError("lease_seconds debe ser mayor que cero")


def _lease_deadline(now: datetime, lease_seconds: int) -> str:
    duration = timedelta(seconds=lease_seconds)
    return runtime_bridge.dispatch(
        "lease_deadline", lambda: {
            "start_us": (now - _EPOCH) // _MICROSECOND,
            "duration_us": duration // _MICROSECOND,
        }, lambda: (now + duration).isoformat(),
        lambda value: (_EPOCH + timedelta(microseconds=runtime_bridge.result_as(value, int))).isoformat(),
    )


def _transition(action: str) -> tuple[JobStatus, JobStatus]:
    def python() -> list[str]:
        return {
            "claim": ["queued", "running"],
            "heartbeat": ["running", "running"],
            "recover": ["running", "queued"],
            "succeeded": ["running", "succeeded"],
            "failed": ["running", "failed"],
        }[action]

    before, after = runtime_bridge.dispatch(
        "job_transition", lambda: {"action": action}, python,
        lambda value: runtime_bridge.str_list_result(value, exact_len=2),
    )
    return JobStatus(before), JobStatus(after)


def _row_to_job(row: sqlite3.Row) -> Job:
    return Job(
        id=row["id"],
        source=Path(row["source"]),
        output=Path(row["output"]),
        name=row["name"],
        status=JobStatus(row["status"]),
        created_at=row["created_at"],
        started_at=row["started_at"],
        finished_at=row["finished_at"],
        error=row["error"],
        lease_id=row["lease_id"],
        heartbeat_at=row["heartbeat_at"],
        lease_expires_at=row["lease_expires_at"],
    )
