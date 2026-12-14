
from __future__ import annotations

import hashlib
import json
import sqlite3
from collections.abc import Callable, Sequence
from datetime import UTC, datetime
from typing import Literal, Protocol
from urllib.parse import urlsplit

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.connectors.enterprise.sdk import EnterpriseConnector
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.authorization import AuthorizationService, ResourceRef
from apps.dataviz_service.security.identity import Principal
from core.contracts.enterprise_source import EnterpriseReadContext, EnterpriseReadResult
from core.contracts.permissions import Permission

MAX_DOCUMENT_RESULTS = 100


class EnterpriseDocument(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    id: str = Field(min_length=1, max_length=512)
    source_id: str = Field(min_length=1, max_length=200)
    title: str = Field(min_length=1, max_length=1000)
    text: str = Field(max_length=100_000)
    source_url: str = Field(max_length=2048)
    kind: Literal["document", "issue", "event", "metric", "metadata"] = "document"
    updated_at: datetime | None = None
    observed_at: datetime
    expires_at: datetime | None = None
    readers: tuple[str, ...] = Field(default=(), max_length=1000, exclude=True)

    @field_validator("updated_at", "observed_at", "expires_at")
    @classmethod
    def _aware(cls, value: datetime | None) -> datetime | None:
        if value is not None and (value.tzinfo is None or value.utcoffset() is None):
            raise ValueError("Timestamp de origen requiere zona horaria")
        return value

    @field_validator("source_url")
    @classmethod
    def _public_reference(cls, value: str) -> str:
        parsed = urlsplit(value)
        if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password:
            raise ValueError("Referencia de origen requiere HTTPS sin credenciales")
        if parsed.query or parsed.fragment:
            raise ValueError("Referencia de origen no admite tokens ni parámetros")
        return value

    @property
    def content_checksum(self) -> str:
        return hashlib.sha256(self.model_dump_json().encode()).hexdigest()


class DocumentSearchResult(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    schema_version: Literal["1.0.0"] = "1.0.0"
    project_id: str
    as_of: datetime
    items: tuple[EnterpriseDocument, ...] = Field(max_length=MAX_DOCUMENT_RESULTS)
    truncated: bool


class DocumentRepository(Protocol):

    def replace_source(self, tenant_id: str, project_id: str, source_id: str,
                       documents: Sequence[EnterpriseDocument]) -> None: ...

    def revoke_source(self, tenant_id: str, project_id: str, source_id: str) -> None: ...

    def search(self, tenant_id: str, project_id: str, principal_id: str,
                terms: tuple[str, ...], limit: int, as_of: datetime) -> tuple[list[EnterpriseDocument], bool]: ...

    def get_document(self, tenant_id: str, project_id: str, principal_id: str,
                     source_id: str, document_id: str) -> EnterpriseDocument | None: ...

    def get_documents(self, tenant_id: str, project_id: str, principal_id: str,
                      references: Sequence[tuple[str, str]]) -> list[EnterpriseDocument]: ...


class SQLiteDocumentRepository:

    def __init__(self, connection: sqlite3.Connection) -> None:
        self._connection = connection
        connection.execute("""CREATE TABLE IF NOT EXISTS oi_documents (
            tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, source_id TEXT NOT NULL,
            document_id TEXT NOT NULL, payload TEXT NOT NULL, readers TEXT NOT NULL,
            search_text TEXT NOT NULL,
            PRIMARY KEY (tenant_id, project_id, source_id, document_id))""")
        connection.commit()

    def replace_source(self, tenant_id: str, project_id: str, source_id: str,
                       documents: Sequence[EnterpriseDocument]) -> None:
        if any(item.source_id != source_id for item in documents):
            raise ValueError("Documento ajeno al origen de sincronización")
        if len({item.id for item in documents}) != len(documents):
            raise ValueError("IDs duplicados en snapshot de origen")
        with self._connection:
            self._connection.execute(
                "DELETE FROM oi_documents WHERE tenant_id=? AND project_id=? AND source_id=?",
                (tenant_id, project_id, source_id),
            )
            self._connection.executemany(
                "INSERT INTO oi_documents VALUES (?,?,?,?,?,?,?)",
                [(tenant_id, project_id, source_id, item.id,
                  item.model_dump_json(), json.dumps(item.readers),
                  f"{item.title}\n{item.text}".casefold()) for item in documents],
            )

    def revoke_source(self, tenant_id: str, project_id: str, source_id: str) -> None:
        with self._connection:
            self._connection.execute(
                "DELETE FROM oi_documents WHERE tenant_id=? AND project_id=? AND source_id=?",
                (tenant_id, project_id, source_id),
            )

    def search(self, tenant_id: str, project_id: str, principal_id: str,
                terms: tuple[str, ...], limit: int, as_of: datetime) -> tuple[list[EnterpriseDocument], bool]:
        predicates = " AND ".join("instr(search_text,?) > 0" for _ in terms)
        rows = self._connection.execute(
            "SELECT payload,readers,source_id,document_id,search_text FROM oi_documents WHERE tenant_id=? AND project_id=?"
            + (f" AND {predicates}" if predicates else "")
            + " AND EXISTS (SELECT 1 FROM json_each(readers) WHERE value=?)"
            + " AND (json_extract(payload,'$.expires_at') IS NULL"
            + " OR julianday(json_extract(payload,'$.expires_at')) > julianday(?))"
            + " ORDER BY source_id,document_id LIMIT ?",
            (tenant_id, project_id, *terms, principal_id, as_of.isoformat(), limit + 1),
        ).fetchall()
        page = runtime_bridge.dispatch(
            "document_page", lambda: {
                "principal": principal_id, "terms": terms,
                "rows": [(source, document, json.loads(readers), searchable)
                         for _, readers, source, document, searchable in rows],
            }, lambda: list(range(len(rows))),
            lambda value: runtime_bridge.index_list_result(value, upper_bound=len(rows), unique=True),
        )
        return [EnterpriseDocument.model_validate({
            **json.loads(payload), "readers": json.loads(readers)
        }) for payload, readers, *_ in (rows[i] for i in page[:limit])], len(page) > limit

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
        placeholders = ",".join("(?,?)" for _ in references)
        rows = self._connection.execute(
            "SELECT payload,readers FROM oi_documents WHERE tenant_id=? AND project_id=?"
            f" AND (source_id,document_id) IN ({placeholders})"
            " AND EXISTS (SELECT 1 FROM json_each(readers) WHERE value=?)",
            (tenant_id, project_id, *(value for pair in references for value in pair), principal_id),
        ).fetchall()
        return [EnterpriseDocument.model_validate({
            **json.loads(row[0]), "readers": json.loads(row[1]),
        }) for row in rows]


class EnterpriseKnowledgeService:

    def __init__(self, *, authorization: AuthorizationService,
                 repository: DocumentRepository,
                 clock: Callable[[], datetime] = lambda: datetime.now(UTC)) -> None:
        self._authorization = authorization
        self._repository = repository
        self._clock = clock

    def _authorize(self, principal: Principal, resource: ResourceRef,
                   permission: Permission) -> None:
        now = self._clock()
        expiry = principal.expires_at
        if expiry.tzinfo is None:
            expiry = expiry.replace(tzinfo=UTC)
        if expiry <= now:
            raise AccessDeniedError("Identidad expirada")
        scope = Scope.READ if permission is Permission.READ else Scope.WRITE
        if not runtime_bridge.boolean(
            "has_scope", lambda: bool(principal.scopes & {scope, Scope.ADMIN}),
            scopes=sorted(principal.scopes), required=[scope],
        ):
            raise AccessDeniedError("Scope insuficiente")
        self._authorization.authorize(principal, permission, resource)

    def synchronize(self, principal: Principal, resource: ResourceRef, *,
                    source_id: str, documents: Sequence[EnterpriseDocument],
                    complete: bool) -> None:
        self._authorize(principal, resource, Permission.MANAGE_CONNECTIONS)
        if not complete:
            raise ValueError("Snapshot parcial: no puede reemplazar el índice")
        if not resource.project_id or not source_id.strip() or len(documents) > 10_000:
            raise ValueError("Origen vacío o límite de ingestión excedido")
        self._repository.replace_source(resource.tenant_id, resource.project_id or "",
                                        source_id, documents)

    def revoke_source(self, principal: Principal, resource: ResourceRef,
                      source_id: str) -> None:
        self._authorize(principal, resource, Permission.MANAGE_CONNECTIONS)
        if not resource.project_id:
            raise ValueError("Revocación requiere proyecto")
        self._repository.revoke_source(resource.tenant_id, resource.project_id or "", source_id)

    def synchronize_connector(self, principal: Principal, resource: ResourceRef,
                              connector: EnterpriseConnector, *, max_records: int = 500,
                              max_pages: int = 10,
                              cancelled: Callable[[], bool] = lambda: False) -> EnterpriseReadResult:
        self._authorize(principal, resource, Permission.MANAGE_CONNECTIONS)
        if not resource.project_id or connector.binding.tenant_id != resource.tenant_id:
            raise AccessDeniedError("Conector ajeno al proyecto o tenant")
        result = connector.read(EnterpriseReadContext(
            tenant_id=principal.tenant_id, principal_id=principal.id,
            max_records=max_records, max_pages=max_pages,
        ), cancelled=cancelled)
        self._authorize(principal, resource, Permission.MANAGE_CONNECTIONS)
        if not result.complete or cancelled():
            return result
        documents = []
        for record in result.records:
            if (record.tenant_id != resource.tenant_id
                    or record.source_id != connector.binding.source_id
                    or record.allowed_principals != connector.binding.allowed_principals):
                raise ValueError("Evidencia ajena al binding autorizado")
            documents.append(EnterpriseDocument(
                id=record.record_id, source_id=record.source_id, title=record.title,
                text=record.text, source_url=record.source_url, kind=record.kind,
                updated_at=datetime.fromisoformat(record.source_updated_at) if record.source_updated_at else None,
                observed_at=record.observed_at, expires_at=record.expires_at,
                readers=record.allowed_principals,
            ))
        self.synchronize(principal, resource, source_id=connector.binding.source_id,
                         documents=documents, complete=True)
        return result

    def search(self, principal: Principal, resource: ResourceRef, *,
               query: str, limit: int = 20) -> DocumentSearchResult:
        self._authorize(principal, resource, Permission.READ)
        def python() -> list[str] | None:
            return list(dict.fromkeys(query.casefold().split())) if query.strip() and len(query) <= 500 else None

        terms = runtime_bridge.dispatch(
            "document_terms", lambda: {"folded": query.casefold(), "length": len(query)}, python,
            lambda value: None if value is None else runtime_bridge.str_list_result(value),
        ) if resource.project_id else None
        if terms is None:
            raise ValueError("Búsqueda requiere proyecto y texto de 1 a 500 caracteres")
        if len(terms) > 20 or isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= MAX_DOCUMENT_RESULTS:
            raise ValueError("Límite de búsqueda inválido")
        as_of = self._clock()
        items, truncated = self._repository.search(resource.tenant_id, resource.project_id,
                                                    principal.id, tuple(terms), limit, as_of)
        result = DocumentSearchResult(project_id=resource.project_id, as_of=as_of,
                                      items=tuple(items), truncated=truncated)
        self.validate_result(principal, resource, result)
        return result

    def validate_result(self, principal: Principal, resource: ResourceRef,
                        result: DocumentSearchResult) -> None:
        self._authorize(principal, resource, Permission.READ)
        if not resource.project_id or result.project_id != resource.project_id:
            raise AccessDeniedError("Evidencia ajena al proyecto")
        documents = self._repository.get_documents(
            resource.tenant_id, resource.project_id, principal.id,
            [(item.source_id, item.id) for item in result.items],
        )
        current_by_reference = {(item.source_id, item.id): item for item in documents}
        for observed in result.items:
            current = current_by_reference.get((observed.source_id, observed.id))
            if (current is None or current.content_checksum != observed.content_checksum
                    or (current.expires_at is not None and current.expires_at <= self._clock())):
                raise AccessDeniedError("Evidencia expirada, modificada o revocada")
        self._authorize(principal, resource, Permission.READ)

    def context(self, principal: Principal, project_id: str, query: str) -> dict[str, object]:
        resource = ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                               project_id=project_id)
        result = self.search(principal, resource, query=query, limit=10)
        identity = [principal.tenant_id, project_id, principal.id,
                    [(item.source_id, item.id, item.content_checksum) for item in result.items]]
        checksum = hashlib.sha256(json.dumps(identity, ensure_ascii=False).encode()).hexdigest()
        return {"kind": "enterprise_documents", "reference": f"documents:{checksum}",
                "evidence_available": bool(result.items), "payload": result.model_dump(mode="json")}

    def validate_context(self, principal: Principal, project_id: str,
                         context: dict[str, object]) -> None:
        result = DocumentSearchResult.model_validate(context["payload"])
        resource = ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                               project_id=project_id)
        self.validate_result(principal, resource, result)
