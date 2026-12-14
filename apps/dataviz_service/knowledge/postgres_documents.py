
from __future__ import annotations

from collections.abc import Mapping, Sequence
from datetime import datetime
from typing import Any

from psycopg2.extras import Json

from apps.dataviz_service.contracts import Job, SanitizedServiceError
from apps.dataviz_service.job_worker import LeaseLostError
from apps.dataviz_service.knowledge.documents import MAX_DOCUMENT_RESULTS, EnterpriseDocument
from apps.dataviz_service.security.connector_credentials import (
    CONNECTOR_BINDING_STALE,
    ConnectorCredentialService,
)
from apps.dataviz_service.storage.postgres import PostgresStore


class PostgresDocumentRepository:
    def __init__(
        self,
        store: PostgresStore,
        credentials: ConnectorCredentialService | None = None,
    ) -> None:
        self._store = store
        self._credentials = credentials

    def _enforce_binding_commit(
        self,
        tenant_id: str,
        project_id: str,
        source_id: str,
        documents: Sequence[EnterpriseDocument],
        *,
        expected_binding_generation: int | None,
    ) -> None:
        credentials = self._credentials
        readers = [item.readers for item in documents]
        if expected_binding_generation is not None:
            if credentials is None:
                raise SanitizedServiceError(
                    "Connector credential binding generation is stale or revoked.",
                    status_code=409,
                    error_code=CONNECTOR_BINDING_STALE,
                )
            credentials.validate_commit(
                tenant_id,
                project_id,
                source_id,
                expected_generation=expected_binding_generation,
                document_readers=readers,
            )
            return
        if credentials is None:
            return
        current_generation = credentials.binding_generation(tenant_id, project_id, source_id)
        if current_generation > 0:
            credentials.validate_commit(
                tenant_id,
                project_id,
                source_id,
                expected_generation=current_generation,
                document_readers=readers,
            )

    def _source_allows_reader(
        self, tenant_id: str, project_id: str, source_id: str, principal_id: str
    ) -> bool:
        credentials = self._credentials
        if credentials is None:
            return True
        if credentials.binding_generation(tenant_id, project_id, source_id) == 0:
            return True
        allowed = credentials.allowed_principals(tenant_id, project_id, source_id)
        return allowed is not None and principal_id in allowed

    def replace_source(
        self,
        tenant_id: str,
        project_id: str,
        source_id: str,
        documents: Sequence[EnterpriseDocument],
        *,
        expected_binding_generation: int | None = None,
    ) -> None:
        if any(item.source_id != source_id for item in documents):
            raise ValueError("Documento ajeno al origen de sincronización")
        if len({item.id for item in documents}) != len(documents):
            raise ValueError("IDs duplicados en snapshot de origen")
        self._enforce_binding_commit(
            tenant_id,
            project_id,
            source_id,
            documents,
            expected_binding_generation=expected_binding_generation,
        )
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute("SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                           (tenant_id, project_id))
            if cursor.fetchone() is None:
                raise ValueError("Proyecto de conocimiento inexistente")
            self._enforce_binding_commit(
                tenant_id,
                project_id,
                source_id,
                documents,
                expected_binding_generation=expected_binding_generation,
            )
            self._write_source(cursor, tenant_id, project_id, source_id, documents)

    @staticmethod
    def _write_source(cursor: Any, tenant_id: str, project_id: str, source_id: str,
                      documents: Sequence[EnterpriseDocument]) -> None:
        cursor.execute(
            "DELETE FROM enterprise_documents WHERE tenant_id=%s AND project_id=%s AND source_id=%s",
            (tenant_id, project_id, source_id),
        )
        cursor.executemany(
            """INSERT INTO enterprise_documents
               (tenant_id,project_id,source_id,document_id,payload,readers,search_text,expires_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
            [(tenant_id, project_id, source_id, item.id,
              Json(item.model_dump(mode="json")), list(item.readers),
              f"{item.title}\n{item.text}".casefold(), item.expires_at) for item in documents],
        )

    def revoke_source(self, tenant_id: str, project_id: str, source_id: str) -> None:
        if self._credentials is not None:
            self._credentials.invalidate_binding(tenant_id, project_id, source_id)
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE enterprise_refresh_schedules SET enabled=false
                   WHERE tenant_id=%s AND project_id=%s AND source_id=%s""",
                (tenant_id, project_id, source_id),
            )
            cursor.execute("SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                           (tenant_id, project_id))
            cursor.execute(
                "DELETE FROM enterprise_documents WHERE tenant_id=%s AND project_id=%s AND source_id=%s",
                (tenant_id, project_id, source_id),
            )

    def search(self, tenant_id: str, project_id: str, principal_id: str,
               terms: tuple[str, ...], limit: int, as_of: datetime) -> tuple[list[EnterpriseDocument], bool]:
        predicates = " AND ".join("strpos(search_text,%s)>0" for _ in terms)
        disallowed = (
            self._credentials.disallowed_sources_for_reader(tenant_id, project_id, principal_id)
            if self._credentials is not None
            else ()
        )
        acl_clause = " AND NOT (source_id=ANY(%s))" if disallowed else ""
        params: list[Any] = [tenant_id, project_id, principal_id, as_of]
        if disallowed:
            params.append(list(disallowed))
        params.extend(terms)
        params.append(limit + 1)
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT payload,readers FROM enterprise_documents
                   WHERE tenant_id=%s AND project_id=%s AND %s=ANY(readers)
                   AND (expires_at IS NULL OR expires_at>%s)"""
                + acl_clause
                + (f" AND {predicates}" if predicates else "")
                + " ORDER BY source_id,document_id LIMIT %s",
                tuple(params),
            )
            rows = cursor.fetchall()
        documents = [
            EnterpriseDocument.model_validate({**row["payload"], "readers": row["readers"]})
            for row in rows
        ]
        documents = [
            item
            for item in documents
            if self._source_allows_reader(tenant_id, project_id, item.source_id, principal_id)
        ]
        return documents[:limit], len(documents) > limit

    def get_document(self, tenant_id: str, project_id: str, principal_id: str,
                     source_id: str, document_id: str) -> EnterpriseDocument | None:
        documents = self.get_documents(tenant_id, project_id, principal_id, [(source_id, document_id)])
        return documents[0] if documents else None

    def get_documents(self, tenant_id: str, project_id: str, principal_id: str,
                      references: Sequence[tuple[str, str]]) -> list[EnterpriseDocument]:
        if len(references) > MAX_DOCUMENT_RESULTS:
            raise ValueError("Límite de citas excedido")
        if not references:
            return []
        filtered_refs = [
            pair
            for pair in references
            if self._source_allows_reader(tenant_id, project_id, pair[0], principal_id)
        ]
        if not filtered_refs:
            return []
        placeholders = ",".join("(%s,%s)" for _ in filtered_refs)
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT payload,readers FROM enterprise_documents WHERE tenant_id=%s
                   AND project_id=%s AND %s=ANY(readers)"""
                + f" AND (source_id,document_id) IN ({placeholders})",
                (tenant_id, project_id, principal_id, *(value for pair in filtered_refs for value in pair)),
            )
            rows = cursor.fetchall()
        documents = [
            EnterpriseDocument.model_validate({**row["payload"], "readers": row["readers"]})
            for row in rows
        ]
        return [
            item
            for item in documents
            if self._source_allows_reader(tenant_id, project_id, item.source_id, principal_id)
        ]

    def purge_expired(self, tenant_id: str, as_of: datetime) -> int:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                "DELETE FROM enterprise_documents WHERE tenant_id=%s AND expires_at<=%s",
                (tenant_id, as_of),
            )
            return cursor.rowcount

    def complete_refresh_job(
        self,
        job: Job,
        lease_token: str,
        *,
        source_id: str,
        documents: Sequence[EnterpriseDocument],
        result: Mapping[str, Any],
        schedule_id: str,
        generation: str,
        binding_generation: int | None = None,
    ) -> bool:
        if any(item.source_id != source_id for item in documents):
            raise ValueError("Documento ajeno al origen de sincronización")
        if len({item.id for item in documents}) != len(documents):
            raise ValueError("IDs duplicados en snapshot de origen")
        with self._store.transaction(job.tenant_id) as cursor:
            cursor.execute(
                """SELECT id,created_at FROM jobs WHERE tenant_id=%s AND id=%s AND status='RUNNING'
                   AND lease_token=%s AND lease_expires_at>clock_timestamp() FOR UPDATE""",
                (job.tenant_id, job.id, lease_token),
            )
            job_row = cursor.fetchone()
            if job_row is None:
                return False
            cursor.execute(
                """SELECT id FROM enterprise_refresh_schedules WHERE tenant_id=%s AND id=%s
                   AND generation=%s AND enabled AND project_id=%s AND version_id=%s AND source_id=%s
                   FOR SHARE""",
                (job.tenant_id, schedule_id, generation, job.project_id, job.version_id, source_id),
            )
            if cursor.fetchone() is None:
                raise SanitizedServiceError("Refresh deshabilitado o modificado", status_code=409,
                                            error_code="REFRESH_SCHEDULE_CHANGED")
            cursor.execute("SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                           (job.tenant_id, job.project_id))
            if cursor.fetchone() is None:
                return False
            cursor.execute(
                """SELECT id FROM jobs WHERE tenant_id=%s AND project_id=%s
                   AND job_type='ENTERPRISE_REFRESH' AND status='COMPLETED'
                   AND input->>'schedule_id'=%s AND created_at>%s LIMIT 1""",
                (job.tenant_id, job.project_id, schedule_id, job_row["created_at"]),
            )
            superseded = cursor.fetchone() is not None
            if not superseded:
                self._enforce_binding_commit(
                    job.tenant_id,
                    job.project_id,
                    source_id,
                    documents,
                    expected_binding_generation=binding_generation,
                )
                self._write_source(cursor, job.tenant_id, job.project_id, source_id, documents)
            outcome = {**result, "superseded": superseded}
            cursor.execute(
                """UPDATE jobs SET status='COMPLETED',result=%s,completed_at=clock_timestamp(),
                   lease_token=NULL,lease_expires_at=NULL WHERE tenant_id=%s AND id=%s
                   AND lease_expires_at>clock_timestamp()""",
                (Json(outcome), job.tenant_id, job.id),
            )
            if cursor.rowcount != 1:
                raise LeaseLostError("Lease expirado durante la escritura: índice anterior conservado")
            return True
