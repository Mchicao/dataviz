
from __future__ import annotations

import uuid
from collections.abc import Callable, Mapping
from datetime import UTC, datetime, timedelta
from typing import Any

from pydantic import BaseModel, ConfigDict, Field

from apps.dataviz_service.connectors.enterprise.sdk import EnterpriseConnector
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    Job,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.job_worker import CheckpointWriter, EnterpriseRefreshCompletion
from apps.dataviz_service.knowledge.documents import EnterpriseDocument
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.platform.contracts import QuotaExceededError
from apps.dataviz_service.security.authorization import AuthorizationService, ResourceRef
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.enterprise_source import EnterpriseReadContext
from core.contracts.permissions import Permission

JOB_TYPE_ENTERPRISE_REFRESH = "ENTERPRISE_REFRESH"


class RefreshSchedule(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    tenant_id: str
    id: str
    project_id: str
    version_id: str
    source_id: str = Field(min_length=1, max_length=200)
    principal_id: str
    generation: str
    interval_seconds: int = Field(ge=60, le=604800, strict=True)
    next_due_at: datetime
    enabled: bool = True


def authorize_refresh(authorization: AuthorizationService, principal: Principal,
                      project_id: str) -> None:
    expiry = principal.expires_at
    if expiry.tzinfo is None:
        expiry = expiry.replace(tzinfo=UTC)
    if expiry <= datetime.now(UTC) or not principal.scopes & {Scope.WRITE, Scope.ADMIN}:
        raise AccessDeniedError("Identidad de refresh expirada o scope insuficiente")
    authorization.authorize(principal, Permission.MANAGE_CONNECTIONS, ResourceRef(
        tenant_id=principal.tenant_id, organization_id=principal.tenant_id, project_id=project_id,
    ))


class PostgresRefreshScheduler:

    def __init__(self, store: PostgresStore, authorization: AuthorizationService) -> None:
        self._store = store
        self._authorization = authorization

    def save(self, principal: Principal, *, project_id: str, version_id: str,
             source_id: str, interval_seconds: int,
             next_due_at: datetime | None = None, enabled: bool = True) -> RefreshSchedule:
        authorize_refresh(self._authorization, principal, project_id)
        version = self._store.get_version(principal.tenant_id, version_id)
        if version.project_id != project_id:
            raise AccessDeniedError("Versión ajena al proyecto")
        due = next_due_at or datetime.now(UTC)
        if due.tzinfo is None or due.utcoffset() is None:
            raise ValueError("Refresh requiere fecha con zona horaria")
        schedule = RefreshSchedule(
            tenant_id=principal.tenant_id,
            id=str(uuid.uuid5(uuid.NAMESPACE_URL, f"{principal.tenant_id}:{project_id}:{source_id}")),
            project_id=project_id, version_id=version_id, source_id=source_id,
            principal_id=principal.id, generation=str(uuid.uuid4()),
            interval_seconds=interval_seconds, next_due_at=due, enabled=enabled,
        )
        with self._store.transaction(principal.tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO enterprise_refresh_schedules
                   (tenant_id,id,project_id,version_id,source_id,principal_id,generation,
                    interval_seconds,next_due_at,enabled) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                   ON CONFLICT (tenant_id,id) DO UPDATE SET version_id=EXCLUDED.version_id,
                     principal_id=EXCLUDED.principal_id,generation=EXCLUDED.generation,
                     interval_seconds=EXCLUDED.interval_seconds,next_due_at=EXCLUDED.next_due_at,
                     enabled=EXCLUDED.enabled""",
                (schedule.tenant_id, schedule.id, schedule.project_id, schedule.version_id,
                 schedule.source_id, schedule.principal_id, schedule.generation,
                 schedule.interval_seconds, schedule.next_due_at, schedule.enabled),
            )
        return schedule

    def get(self, tenant_id: str, schedule_id: str) -> RefreshSchedule | None:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute("SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND id=%s",
                           (tenant_id, schedule_id))
            row = cursor.fetchone()
        return None if row is None else RefreshSchedule.model_validate(dict(row))

    def enqueue_due(self, tenant_id: str, *, as_of: datetime | None = None,
                    limit: int = 20) -> tuple[str, ...]:
        now = as_of or datetime.now(UTC)
        if now.tzinfo is None or not 1 <= limit <= 100:
            raise ValueError("Tick requiere zona horaria y presupuesto acotado")
        jobs = []
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND enabled
                   AND next_due_at<=%s ORDER BY next_due_at,id LIMIT %s FOR UPDATE SKIP LOCKED""",
                (tenant_id, now, limit),
            )
            for row in cursor.fetchall():
                schedule = RefreshSchedule.model_validate(dict(row))
                key = f"refresh:{schedule.id}:{schedule.generation}:{schedule.next_due_at.isoformat()}"
                try:
                    job, _ = self._store.enqueue_job(
                        tenant_id=tenant_id, job_id=str(uuid.uuid4()), project_id=schedule.project_id,
                        version_id=schedule.version_id, job_type=JOB_TYPE_ENTERPRISE_REFRESH,
                        input_payload={"schedule_id": schedule.id, "generation": schedule.generation},
                        idempotency_key=key,
                    )
                except QuotaExceededError:
                    continue
                jobs.append(job.id)
                cursor.execute(
                    "UPDATE enterprise_refresh_schedules SET next_due_at=%s WHERE tenant_id=%s AND id=%s",
                    (now + timedelta(seconds=schedule.interval_seconds), tenant_id, schedule.id),
                )
        return tuple(jobs)


class EnterpriseRefreshHandler:

    def __init__(self, *, store: PostgresStore, scheduler: PostgresRefreshScheduler,
                 repository: PostgresDocumentRepository, authorization: AuthorizationService,
                 principal_resolver: Callable[[str, str], Principal],
                 connector_resolver: Callable[[str, str, str], EnterpriseConnector]) -> None:
        self._scheduler = scheduler
        self._repository = repository
        self._authorization = authorization
        self._principal_resolver = principal_resolver
        self._connector_resolver = connector_resolver

    def __call__(self, job: Job, input_payload: Mapping[str, Any], checkpoint: CheckpointWriter,
                 resume: Mapping[str, Any] | None = None) -> EnterpriseRefreshCompletion:
        if set(input_payload) != {"schedule_id", "generation"}:
            raise ValueError("Job de refresh inválido")
        schedule = self._scheduler.get(job.tenant_id, str(input_payload["schedule_id"]))
        if (schedule is None or not schedule.enabled or schedule.generation != input_payload["generation"]
                or schedule.project_id != job.project_id or schedule.version_id != job.version_id):
            raise SanitizedServiceError("Refresh deshabilitado o modificado", status_code=409,
                                        error_code="REFRESH_SCHEDULE_CHANGED")
        principal = self._principal_resolver(job.tenant_id, schedule.principal_id)
        if principal.tenant_id != job.tenant_id or principal.id != schedule.principal_id:
            raise AccessDeniedError("Identidad ajena al refresh")
        authorize_refresh(self._authorization, principal, job.project_id)
        connector = self._connector_resolver(job.tenant_id, schedule.project_id, schedule.source_id)
        if connector.binding.tenant_id != job.tenant_id or connector.binding.source_id != schedule.source_id:
            raise AccessDeniedError("Conector ajeno al refresh")

        def cancelled() -> bool:
            checkpoint({"stage": "reading", "source_id": schedule.source_id})
            return False

        result = connector.read(EnterpriseReadContext(
            tenant_id=job.tenant_id, principal_id=principal.id,
        ), cancelled=cancelled)
        if not result.complete:
            raise SanitizedServiceError("Lectura parcial: índice anterior conservado", status_code=409,
                                        error_code="REFRESH_INCOMPLETE")
        documents = []
        for record in result.records:
            if (record.tenant_id != job.tenant_id or record.source_id != schedule.source_id
                    or record.allowed_principals != connector.binding.allowed_principals):
                raise ValueError("Evidencia ajena al binding autorizado")
            documents.append(EnterpriseDocument(
                id=record.record_id, source_id=record.source_id, title=record.title,
                text=record.text, source_url=record.source_url, kind=record.kind,
                updated_at=datetime.fromisoformat(record.source_updated_at) if record.source_updated_at else None,
                observed_at=record.observed_at, expires_at=record.expires_at,
                readers=record.allowed_principals,
            ))
        checkpoint({"stage": "ready", "source_id": schedule.source_id, "documents": len(documents)})
        outcome = {"source_id": schedule.source_id, "documents": len(documents), "pages": result.pages_read}

        def commit(lease_token: str) -> bool:
            current = self._principal_resolver(job.tenant_id, schedule.principal_id)
            if current.id != principal.id or current.tenant_id != job.tenant_id:
                raise AccessDeniedError("Identidad de refresh modificada")
            authorize_refresh(self._authorization, current, job.project_id)
            return self._repository.complete_refresh_job(
                job, lease_token, source_id=schedule.source_id, documents=documents, result=outcome,
                schedule_id=schedule.id, generation=schedule.generation,
            )

        return EnterpriseRefreshCompletion(commit=commit)
