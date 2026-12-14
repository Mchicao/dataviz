
from __future__ import annotations

import dataclasses
import json
import logging
import math
import threading
import uuid
from collections.abc import Callable, Generator, Iterable, Mapping, Sequence
from datetime import UTC, date, datetime
from decimal import Decimal
from io import BytesIO
from itertools import zip_longest
from typing import Any, Literal, Protocol, cast

import anyio
from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator
from starlette.applications import Starlette
from starlette.concurrency import run_in_threadpool
from starlette.middleware import Middleware
from starlette.middleware.cors import CORSMiddleware
from starlette.middleware.trustedhost import TrustedHostMiddleware
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route
from starlette.status import (
    HTTP_403_FORBIDDEN,
    HTTP_413_CONTENT_TOO_LARGE,
    HTTP_503_SERVICE_UNAVAILABLE,
)

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisProvider, NativeAnalysisAgent
from apps.dataviz_service.agent_tools.approval import approve_proposal
from apps.dataviz_service.agent_tools.zai import AssistantError
from apps.dataviz_service.analysis.http import analysis_routes as build_analysis_routes
from apps.dataviz_service.analysis.repository import AnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.authoring_read import AuthoringReadError, AuthoringReadService
from apps.dataviz_service.bookmarks import (
    BookmarkRepository,
    BookmarkService,
    build_bookmark_routes,
)
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    Job,
    JobStatus,
    Project,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.governance.publication import PublicationService
from apps.dataviz_service.intelligence import RefreshScheduleDirectory
from apps.dataviz_service.knowledge.documents import EnterpriseKnowledgeService
from apps.dataviz_service.knowledge.read import DEFAULT_LIST_LIMIT, KnowledgeReadService
from apps.dataviz_service.mcp.adapter import MCPStore
from apps.dataviz_service.mcp.authoring_http import build_authoring_mcp_routes
from apps.dataviz_service.migration_job import InvalidMigrationInput, validate_migration_source
from apps.dataviz_service.motion.worker import MotionWorker
from apps.dataviz_service.motion_api import MotionAPI
from apps.dataviz_service.observability import (
    HttpMetricsMiddleware,
    MetricsRegistry,
)
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.runtime.duckdb_executor import (
    QueryDeadlineExceededError,
    QueryResultTooLargeError,
)
from apps.dataviz_service.runtime.errors import (
    OpaqueDAXExecutionUnavailableError,
    QueryInputTooLargeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.materializer import RuntimeMaterializationChangedError
from apps.dataviz_service.runtime.query_planner import PolicyViolationError, QueryPlanner
from apps.dataviz_service.runtime.rust_executor import MAX_AST_NODES, MAX_COLUMNS
from apps.dataviz_service.security.authorization import (
    AuthorizationRepository,
    AuthorizationService,
    ResourceRef,
)
from apps.dataviz_service.security.connector_credentials import (
    ConnectorCredentialSecret,
    ConnectorCredentialService,
)
from apps.dataviz_service.security.http_headers import PrivateAPIMiddleware
from apps.dataviz_service.security.identity import JWTVerifier, OIDCTokenError, Principal
from apps.dataviz_service.storage.postgres import QUERY_BATCH_LIMIT
from apps.dataviz_service.tabular.csv import MAX_IMPORT_BYTES, TabularBudgetExceeded, preview_csv
from apps.dataviz_service.tabular.postgres import PostgresSourceDirectory, SourceReadError
from apps.dataviz_service.tabular.refresh import (
    TabularRefreshService,
    build_tabular_refresh_service,
)
from apps.dataviz_service.tabular.refresh_routes import build_tabular_refresh_routes
from apps.dataviz_service.workspaces import WorkspaceService, build_workspace_routes
from core.authoring.interaction_operations import InteractionOperation
from core.authoring.operations import Operation
from core.authoring.presentation_operations import PresentationOperation
from core.contracts.dataset import Dataset
from core.contracts.knowledge import AssetKind
from core.contracts.permissions import AuthoringAction, Permission
from core.contracts.query_ast import QuerySpec

logger = logging.getLogger("dataviz_service.server")

JOB_TYPE_TABLEAU_IMPORT = "TABLEAU_IMPORT"
JOB_TYPE_POWER_BI_IMPORT = "POWER_BI_IMPORT"


class TabularStore(Protocol):

    def tabular_source_state(self, tenant_id: str, project_id: str) -> dict[str, Any]: ...

    def import_tabular_postgres(self, tenant_id: str, project_id: str, *, directory: PostgresSourceDirectory,
                                profile_id: str, mode: str, principal_id: str,
                                base_version: int, base_checksum: str, idempotency_key: str,
                                authorize: Callable[[], None], cancel: Callable[[], bool]) -> dict[str, Any]: ...

    def create_tabular_csv(self, tenant_id: str, project_id: str, *, datasource: str,
                           body: bytes, schema: object, principal_id: str, base_version: int,
                           base_checksum: str, idempotency_key: str,
                           authorize: Callable[[], None]) -> dict[str, Any]: ...

    def reimport_tabular_csv(self, tenant_id: str, project_id: str, *, datasource: str,
                             body: bytes, principal_id: str, base_version: int, base_checksum: str,
                             idempotency_key: str, authorize: Callable[[], None]) -> dict[str, Any]: ...


class PostgresImportRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    profile_id: str = Field(min_length=1, max_length=128)
    mode: Literal["import", "refresh"]
    base_version: int = Field(ge=1, le=999999999)
    base_checksum: str = Field(pattern=r"^[a-f0-9]{64}$")


class RuntimeStore(Protocol):

    def ready(self) -> bool: ...

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool: ...

    def can_run_version_jobs(
        self, tenant_id: str, principal_id: str, project_id: str, version_id: str
    ) -> bool: ...

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
        page_id: str | None = None, first_page: bool = False,
        materialization_token: str | None = None,
    ) -> dict[str, Any]: ...

    def consume_api_request(self, tenant_id: str, units: int = 1) -> None: ...

    def get_project(self, tenant_id: str, project_id: str) -> Project: ...

    def execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
        materialization_token: str | None = None,
    ) -> Dataset | dict[str, Any]: ...

    def execute_query_batch(
        self, tenant_id: str, version_id: str, queries: Sequence[QuerySpec],
        *, principal: Principal | None = None,
        materialization_token: str | None = None,
    ) -> Iterable[Dataset | Exception]: ...

    def enqueue_job(
        self,
        *,
        tenant_id: str,
        job_id: str,
        project_id: str,
        version_id: str,
        job_type: str,
        input_payload: Mapping[str, Any],
        idempotency_key: str,
    ) -> tuple[Job, bool]: ...

    def get_job(self, tenant_id: str, job_id: str) -> Job: ...

    def cancel_job(self, tenant_id: str, job_id: str) -> bool: ...

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]: ...

    def apply_authoring_operations_to_draft(
        self,
        tenant_id: str,
        project_id: str,
        *,
        principal_id: str,
        idempotency_key: str,
        base_version: int,
        base_checksum: str,
        semantic_ops: list[Operation],
        presentation_ops: list[PresentationOperation],
        interaction_ops: list[InteractionOperation],
        message: str = "",
        can_manage_rls: bool = False,
    ) -> Any: ...

    def rollback_authoring_to_draft(
        self,
        tenant_id: str,
        project_id: str,
        *,
        principal_id: str,
        idempotency_key: str,
        base_version: int,
        base_checksum: str,
        target_version: int,
        message: str = "",
        can_manage_rls: bool = False,
    ) -> Any: ...


class JobSubmitRequest(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    source_key: str = Field(max_length=512)
    source_name: str = Field(max_length=255)
    source_kind: Literal["tableau", "power_bi"] = "tableau"
    display_name: str | None = Field(default=None, max_length=200)

    @field_validator("source_key", "source_name")
    @classmethod
    def _reject_blank(cls, value: str) -> str:
        stripped = value.strip()
        if not stripped:
            raise ValueError("must not be blank")
        return stripped

    @field_validator("display_name")
    @classmethod
    def _blank_display_name_is_none(cls, value: str | None) -> str | None:
        if value is None or not value.strip():
            return None
        return value.strip()


class AuthoringDraftRequest(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    base_version: int = Field(gt=0)
    base_checksum: str = Field(pattern=r"^[0-9a-f]{64}$")
    semantic_ops: list[dict[str, Any]] = Field(default_factory=list, max_length=200)
    presentation_ops: list[dict[str, Any]] = Field(default_factory=list, max_length=200)
    interaction_ops: list[dict[str, Any]] = Field(default_factory=list, max_length=200)
    message: str = Field(default="", max_length=500)


class AuthoringRollbackRequest(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    base_version: int = Field(gt=0)
    base_checksum: str = Field(pattern=r"^[0-9a-f]{64}$")
    target_version: int = Field(gt=0)
    message: str = Field(default="", max_length=500)


class PublicationRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    target_version: int = Field(gt=0)


class PublicationActivationRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    approval_id: str = Field(min_length=1, max_length=200)


class RefreshScheduleRequest(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    version_id: str = Field(min_length=1, max_length=200)
    source_id: str = Field(min_length=1, max_length=200)
    interval_seconds: int = Field(ge=60, le=604800, strict=True)
    enabled: bool = True
    next_due_at: datetime | None = None


class AgentDecisionRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    base_checksum: str = Field(pattern=r"^[0-9a-f]{64}$")
    confirm_destructive: bool = False
    confirm_high_cost: bool = False


MAX_JSON_BODY_BYTES = 2 * 1024 * 1024


class RequestBodyTooLargeError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__("Request body too large.", status_code=413, error_code="REQUEST_BODY_TOO_LARGE")


async def read_bounded_body(request: Request, limit: int = MAX_JSON_BODY_BYTES) -> bytes:
    declared = request.headers.get("content-length", "")
    if declared.isascii() and declared.isdecimal() and int(declared) > limit:
        raise RequestBodyTooLargeError()
    raw = bytearray()
    async for chunk in request.stream():
        if len(raw) + len(chunk) > limit:
            raise RequestBodyTooLargeError()
        raw.extend(chunk)
    return bytes(raw)


async def read_json_body(request: Request, limit: int = MAX_JSON_BODY_BYTES) -> Any:
    return json.loads(await read_bounded_body(request, limit))


class JsonModelEncoder:

    @classmethod
    def encode(cls, value: Any) -> Any:
        if isinstance(value, Decimal):
            value = float(value) if value.is_finite() else math.inf
        if isinstance(value, float) and not math.isfinite(value):
            return None
        if isinstance(value, (datetime, date)):
            return value.isoformat()
        if isinstance(value, BaseModel):
            return value.model_dump(mode="json")
        if dataclasses.is_dataclass(value):
            return {
                field.name: cls.encode(getattr(value, field.name))
                for field in dataclasses.fields(value)
            }
        if hasattr(value, "to_dict"):
            return cls.encode(value.to_dict())
        if isinstance(value, dict):
            return {str(key): cls.encode(item) for key, item in value.items()}
        if isinstance(value, (list, tuple, set, frozenset)):
            return [cls.encode(item) for item in value]
        return value

    @classmethod
    def render(cls, value: Any, *, max_bytes: int | None = None) -> bytes:
        encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"), default=cls._native)

        def render_value(item: Any) -> bytes:
            if max_bytes is None:
                return encoder.encode(item).encode("utf-8")
            output = BytesIO()
            for fragment in encoder.iterencode(item):
                chunk = fragment.encode("utf-8")
                if output.tell() + len(chunk) > max_bytes:
                    raise QueryResultTooLargeError("Query batch exceeds the response byte budget.")
                output.write(chunk)
            return output.getvalue()

        try:
            return render_value(value)
        except (TypeError, ValueError):
            return render_value(cls.encode(value))

    @staticmethod
    def _native(value: Any) -> Any:
        if isinstance(value, Decimal):
            return float(value) if value.is_finite() else None
        if isinstance(value, (datetime, date)):
            return value.isoformat()
        if isinstance(value, BaseModel):
            return value.model_dump(mode="json")
        if dataclasses.is_dataclass(value):
            return {field.name: getattr(value, field.name) for field in dataclasses.fields(value)}
        if hasattr(value, "to_dict"):
            return value.to_dict()
        if isinstance(value, (set, frozenset)):
            return list(value)
        raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")


QUERY_BATCH_MAX_BYTES = 16 * 1024 * 1024
QUERY_JSON_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}


def _json_bytes_response(value: Any) -> Response:
    return Response(JsonModelEncoder.render(value), media_type="application/json", headers=QUERY_JSON_HEADERS)


def _query_failure(exc: Exception, version_id: str) -> tuple[int, str]:
    if isinstance(exc, ResourceNotFoundError):
        return HTTP_403_FORBIDDEN, "ACCESS_DENIED"
    if isinstance(exc, SanitizedServiceError):
        raise exc
    if isinstance(exc, (NotImplementedError, AttributeError)):
        return 409, "RUNTIME_NOT_MATERIALIZED"
    if isinstance(exc, SemanticRLSUnavailableError):
        return HTTP_403_FORBIDDEN, "SEMANTIC_RLS_UNAVAILABLE"
    if isinstance(exc, QueryInputTooLargeError):
        return HTTP_413_CONTENT_TOO_LARGE, "QUERY_INPUT_TOO_LARGE"
    if isinstance(exc, QueryResultTooLargeError):
        return HTTP_413_CONTENT_TOO_LARGE, "QUERY_RESULT_TOO_LARGE"
    if isinstance(exc, QueryDeadlineExceededError):
        return 504, "QUERY_DEADLINE_EXCEEDED"
    if isinstance(exc, OpaqueDAXExecutionUnavailableError):
        return 409, "OPAQUE_DAX_EXECUTION_UNAVAILABLE"
    if isinstance(exc, RuntimeMaterializationChangedError):
        return 412, "RUNTIME_MATERIALIZATION_CHANGED"
    if isinstance(exc, RuntimeMaterializationError):
        logger.error("Persisted materialization invalid version_id=%s", version_id)
        return 500, "RUNTIME_MATERIALIZATION_ERROR"
    logger.error("Query execution error version_id=%s error=%s", version_id, type(exc).__name__)
    return 400, "QUERY_EXECUTION_ERROR"


def _plan_query(planner: QueryPlanner, raw: Any) -> QuerySpec | str:
    clauses = ("select", "group_by", "sort_by", "filters", "selections")
    if (not isinstance(raw, dict) or not isinstance(raw.get("from_datasource"), str)
            or not isinstance(raw.get("parameters", {}), dict)
            or any(not isinstance(raw.get(key, []), list) for key in clauses)):
        return "INVALID_QUERY"
    if (max(len(raw.get("select", ())), len(raw.get("group_by", ()))) > MAX_COLUMNS
            or sum(len(raw.get(key, ())) for key in clauses) > MAX_AST_NODES):
        return "POLICY_VIOLATION"
    try:
        specification = QuerySpec.from_dict(raw)
    except (KeyError, TypeError, ValueError, RecursionError):
        return "INVALID_QUERY"
    try:
        return planner.plan(specification).query
    except PolicyViolationError:
        return "POLICY_VIOLATION"


def _batch_response(
    outcomes: Iterable[Dataset | Exception], positions: Iterable[list[int]], items: list[bytes], version_id: str,
) -> Response:
    remaining = QUERY_BATCH_MAX_BYTES - len(b'{"results":[]}') - (len(items) - 1) - sum(map(len, items))
    try:
        if remaining < 0:
            raise QueryResultTooLargeError("Query batch exceeds the response byte budget.")
        for indexes, outcome in zip_longest(positions, outcomes):
            if indexes is None or not isinstance(outcome, (Dataset, Exception)):
                raise RuntimeMaterializationError("Invalid batch result sequence.")
            if isinstance(outcome, (SanitizedServiceError, RuntimeMaterializationChangedError)):
                raise outcome
            if isinstance(outcome, Exception):
                status, code = _query_failure(outcome, version_id)
                item = {"status": status, "error": code}
            else:
                item = {"status": 200, "dataset": outcome}
            encoded = JsonModelEncoder.render(item, max_bytes=remaining // len(indexes))
            remaining -= len(encoded) * len(indexes)
            for index in indexes:
                items[index] = encoded
    finally:
        if isinstance(outcomes, Generator):
            outcomes.close()
    return Response(b'{"results":[' + b','.join(items) + b']}', media_type="application/json", headers=QUERY_JSON_HEADERS)


def create_app(
    *,
    store: RuntimeStore,
    verifier: JWTVerifier,
    allowed_origins: Sequence[str],
    allowed_hosts: Sequence[str],
    readiness_checks: Sequence[Callable[[], bool]] = (),
    knowledge: KnowledgeReadService | None = None,
    analysis: AnalysisService | None = None,
    analysis_agent: NativeAnalysisAgent | None = None,
    enterprise_knowledge: EnterpriseKnowledgeService | None = None,
    analysis_provider: AnalysisProvider | None = None,
    analysis_repository: AnalysisRepository | None = None,
    motion_worker: MotionWorker | None = None,
    refresh: RefreshScheduleDirectory | None = None,
    credentials: ConnectorCredentialService | None = None,
    metrics: MetricsRegistry | None = None,
    tabular_store: TabularStore | None = None,
    postgres_sources: PostgresSourceDirectory | None = None,
    workspaces: WorkspaceService | None = None,
    workspace_accept_url: str | None = None,
    tabular_refresh: TabularRefreshService | None = None,
    bookmarks: BookmarkService | None = None,
) -> Starlette:
    registry = metrics if metrics is not None else MetricsRegistry()
    origins = tuple(origin for origin in allowed_origins if origin and origin != "*")
    hosts = tuple(host for host in allowed_hosts if host and host != "*")
    if not origins:
        raise ValueError("At least one explicit CORS origin is required")
    if not hosts:
        raise ValueError("At least one explicit trusted host is required")
    authorization = AuthorizationService(cast(AuthorizationRepository, store))
    publication = PublicationService(authorization, cast(Any, store), cast(Any, store))

    if workspaces is None:
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore):
            workspaces = WorkspaceService(
                repository=store, authorization=authorization, accept_url_base=workspace_accept_url
            )

    if bookmarks is None and isinstance(store, BookmarkRepository):
        bookmarks = BookmarkService(repository=store)

    if tabular_store is None:
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore) and getattr(store, "_snapshot_storage", None) is not None:
            tabular_store = store

    if refresh is None:
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore):
            refresh = RefreshScheduleDirectory(store, authorization)

    if tabular_refresh is None and postgres_sources is not None and tabular_store is not None:
        from apps.dataviz_service.bootstrap import DurablePrincipalResolver
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore):
            tabular_refresh = build_tabular_refresh_service(
                store, directory=postgres_sources, authorization=authorization,
                principal_resolver=DurablePrincipalResolver(store))

    if credentials is None:
        from apps.dataviz_service.security.connector_credentials import CredentialCipher
        from apps.dataviz_service.storage.postgres import PostgresStore

        cipher = CredentialCipher.from_environment()
        if isinstance(store, PostgresStore) and cipher is not None:
            credentials = ConnectorCredentialService(store, cipher)

    knowledge_service = knowledge
    if knowledge_service is None:
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore):
            from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry

            knowledge_repository = PostgresKnowledgeRegistry(store)
            knowledge_service = KnowledgeReadService(
                authorization=authorization,
                repository=knowledge_repository,
                project_authority=knowledge_repository,
            )
    if analysis is None:
        from apps.dataviz_service.storage.postgres import PostgresStore

        if isinstance(store, PostgresStore):
            analysis = AnalysisService(authorization=authorization, store=store, repository=analysis_repository)

    if analysis_agent is None and analysis_provider is not None and analysis is not None:
        analysis_agent = NativeAnalysisAgent(analysis=analysis, provider=analysis_provider,
                                            enterprise_knowledge=enterprise_knowledge)

    def project_resource(principal: Principal, project_id: str) -> ResourceRef:
        return ResourceRef(
            tenant_id=principal.tenant_id,
            organization_id=principal.tenant_id,
            project_id=project_id,
        )

    def health(_: Request) -> JSONResponse:
        return JSONResponse({"status": "ok"})

    async def project_access(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if not principal.scopes & {Scope.ADMIN, Scope.READ}:
            return _error(403, "ACCESS_DENIED")
        if request.query_params:
            return _error(400, "INVALID_PROJECT_ACCESS_REQUEST")
        resource = project_resource(principal, request.path_params["project_id"])
        permissions = await run_in_threadpool(authorization.effective_permissions, principal, resource)
        if Permission.READ not in permissions:
            return _error(403, "ACCESS_DENIED")
        try:
            await run_in_threadpool(store.get_project, principal.tenant_id, resource.project_id)
        except ResourceNotFoundError:
            return _error(403, "ACCESS_DENIED")
        if not principal.scopes & {Scope.ADMIN, Scope.WRITE}:
            permissions = permissions & {Permission.READ, Permission.CONSUME}
        return JSONResponse({
            "schema_version": "1.0", "project_id": resource.project_id,
            "principal": {"id": principal.id, "tenant_id": principal.tenant_id,
                          "organization_id": resource.organization_id},
            "permissions": sorted(permission.value for permission in permissions),
        })

    def metrics_endpoint(_: Request) -> Response:
        return Response(
            registry.render(),
            media_type="text/plain; version=0.0.4; charset=utf-8",
        )

    async def health_db(_: Request) -> JSONResponse:
        try:
            healthy = await run_in_threadpool(store.ready)
        except Exception as exc:
            logger.warning("health_db_ping_failed error=%s", exc)
            healthy = False
        if not healthy:
            return JSONResponse(
                {"status": "db_unavailable"}, status_code=HTTP_503_SERVICE_UNAVAILABLE
            )
        return JSONResponse({"status": "ok"})

    def ready(_: Request) -> JSONResponse:
        if not store.ready() or not all(check() for check in readiness_checks):
            return JSONResponse({"status": "not_ready"}, status_code=HTTP_503_SERVICE_UNAVAILABLE)
        return JSONResponse({"status": "ready"})

    async def connector_registry(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return JSONResponse(to_registry_dict())

    def can_deliver(principal: Principal, version_id: str) -> bool:
        return (store.can_read_version(principal.tenant_id, principal.id, version_id)
                and _principal_unexpired(principal))

    def runtime(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        store.consume_api_request(principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        version_id = request.path_params["version_id"]
        if not can_deliver(principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        pages = request.query_params.getlist("page")
        first = request.query_params.getlist("first_page")
        token = request.query_params.get("materialization_token")
        if len(pages) > 1 or pages == [""] or (first and (first != ["true"] or pages)):
            return _error(400, "INVALID_RUNTIME_PAGE_SELECTION")
        if token is not None and (not pages or len(request.query_params.getlist("materialization_token")) != 1
                                  or not _valid_runtime_materialization_token(token)):
            return _error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN")
        try:
            if pages or first:
                payload = store.get_runtime_payload(
                    principal.tenant_id, version_id, principal=principal,
                    page_id=pages[0] if pages else None, first_page=bool(first),
                    materialization_token=token,
                )
            else:
                payload = store.get_runtime_payload(principal.tenant_id, version_id, principal=principal)
        except (SemanticRLSUnavailableError, QueryInputTooLargeError, QueryResultTooLargeError,
                QueryDeadlineExceededError, RuntimeMaterializationError) as exc:
            return _error(*_query_failure(exc, version_id))
        if payload.get("plan") is None or payload.get("results") is None:
            return _error(409, "RUNTIME_NOT_MATERIALIZED")
        credential_scan = payload.get("credential_scan")
        body = {"plan": payload["plan"], "results": payload["results"]}
        if credential_scan is not None:
            body["credential_scan"] = credential_scan
        if "page_id" in payload:
            body["page_id"] = payload["page_id"]
            body["materialization_token"] = payload["materialization_token"]
        response = _json_bytes_response(body)
        if not can_deliver(principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return response

    async def query(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        version_id = request.path_params["version_id"]

        if not await run_in_threadpool(can_deliver, principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        token = request.query_params.get("materialization_token")
        if token is not None and (len(request.query_params.getlist("materialization_token")) != 1
                                  or not _valid_runtime_materialization_token(token)):
            return _error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN")
        body_bytes = await read_bounded_body(request)
        try:
            raw_body = json.loads(body_bytes)
        except (ValueError, RecursionError):
            return _error(400, "INVALID_QUERY")
        planned = await run_in_threadpool(_plan_query, QueryPlanner(), raw_body)
        if isinstance(planned, str):
            return _error(400, planned)

        if not hasattr(store, "execute_query"):
            return _error(409, "RUNTIME_NOT_MATERIALIZED")

        if not await run_in_threadpool(can_deliver, principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        try:
            result = await run_in_threadpool(
                store.execute_query, principal.tenant_id, version_id, planned,
                principal=principal, **({"materialization_token": token} if token is not None else {}),
            )
        except Exception as exc:
            return _error(*_query_failure(exc, version_id))

        response = await run_in_threadpool(_json_bytes_response, result)
        if not await run_in_threadpool(can_deliver, principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return response

    async def query_batch(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        version_id = request.path_params["version_id"]
        token = request.query_params.get("materialization_token")
        if set(request.query_params) - {"materialization_token"} or len(
                request.query_params.getlist("materialization_token")) > 1:
            return _error(400, "INVALID_QUERY_BATCH")
        if token is not None and not _valid_runtime_materialization_token(token):
            return _error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN")
        body = await read_bounded_body(request)
        return await run_in_threadpool(run_query_batch, principal, version_id, token, body)

    def run_query_batch(principal: Principal, version_id: str, token: str | None, body: bytes) -> Response:
        try:
            raw_body = json.loads(body)
        except (ValueError, RecursionError):
            return _error(400, "INVALID_QUERY_BATCH")
        raw_queries = raw_body.get("queries") if isinstance(raw_body, dict) and raw_body.keys() == {"queries"} else None
        if not isinstance(raw_queries, list) or not 1 <= len(raw_queries) <= QUERY_BATCH_LIMIT:
            return _error(400, "INVALID_QUERY_BATCH")
        store.consume_api_request(principal.tenant_id, len(raw_queries))
        if not can_deliver(principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        planner = QueryPlanner()
        items = [b""] * len(raw_queries)
        planned: list[QuerySpec] = []
        positions: dict[str, list[int]] = {}
        for index, raw_query in enumerate(raw_queries):
            try:
                key = json.dumps(raw_query, sort_keys=True, allow_nan=False, separators=(",", ":"))
            except (ValueError, RecursionError):
                items[index] = JsonModelEncoder.render({"status": 400, "error": "INVALID_QUERY"})
                continue
            if key in positions:
                positions[key].append(index)
                continue
            result = _plan_query(planner, raw_query)
            if isinstance(result, str):
                items[index] = JsonModelEncoder.render({"status": 400, "error": result})
            else:
                positions[key] = [index]
                planned.append(result)
        if not can_deliver(principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        try:
            outcomes = store.execute_query_batch(
                principal.tenant_id, version_id, planned, principal=principal, materialization_token=token,
            ) if planned else ()
            response = _batch_response(outcomes, positions.values(), items, version_id)
        except Exception as exc:
            return _error(*_query_failure(exc, version_id))
        if not can_deliver(principal, version_id):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return response

    async def authoring_state(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        project_id = request.path_params["project_id"]
        if project_id != project_id.strip() or "\x00" in project_id:
            return _error(400, "INVALID_PROJECT_ID")
        service = AuthoringReadService(store=store, authorization=authorization)
        try:
            await run_in_threadpool(service.authorize_delivery, principal, project_id)
            read_state = getattr(store, "get_authoring_state_summary", store.get_authoring_state)
            state = await run_in_threadpool(
                read_state, principal.tenant_id, project_id
            )
            response = JSONResponse(JsonModelEncoder.encode(state), headers={
                "Cache-Control": "private, no-store", "Vary": "Authorization",
            })
            await run_in_threadpool(
                service.authorize_delivery,
                principal, project_id,
            )
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return response

    async def authoring_versions_read(request: Request) -> Response:
        headers = {"Cache-Control": "private, no-store", "Vary": "Authorization"}
        try:
            principal = _authenticate(request, verifier)
            project_id = request.path_params["project_id"]
            version_id = request.path_params.get("version_id")
            service = AuthoringReadService(store=store, authorization=authorization)
            if version_id is not None:
                if request.query_params:
                    raise ValueError("Unexpected query parameters")
                payload = await run_in_threadpool(
                    service.get_authoring_version, principal, project_id, version_id,
                )
            else:
                query = request.query_params
                if (set(query) - {"limit", "cursor"}
                        or any(len(query.getlist(key)) != 1 for key in query)):
                    raise ValueError("Unexpected query parameters")
                raw_limit = query.get("limit", "50")
                if (not raw_limit.isascii() or not raw_limit.isdecimal()
                        or not 1 <= len(raw_limit) <= 3):
                    raise ValueError("Invalid limit")
                payload = await run_in_threadpool(
                    service.list_versions_page, principal, project_id,
                    limit=int(raw_limit), cursor=query.get("cursor"),
                )
            response = JSONResponse(JsonModelEncoder.encode(payload), headers=headers)
            await run_in_threadpool(service.authorize_delivery, principal, project_id, version_id)
            return response
        except AuthoringReadError as exc:
            return JSONResponse({"error": exc.error_code}, status_code=exc.status_code, headers=headers)
        except ResourceNotFoundError:
            return JSONResponse({"error": "RESOURCE_NOT_FOUND"}, status_code=404, headers=headers)
        except SanitizedServiceError as exc:
            return JSONResponse({"error": exc.error_code}, status_code=exc.status_code, headers=headers)
        except (ValueError, TypeError, KeyError):
            return JSONResponse({"error": "INVALID_AUTHORING_READ"}, status_code=400, headers=headers)
        except Exception as exc:
            logger.error("Authoring history read failed error=%s", type(exc).__name__)
            return JSONResponse({"error": "AUTHORING_READ_FAILED"}, status_code=500, headers=headers)

    async def create_authoring_draft(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        idempotency_key = request.headers.get("idempotency-key", "").strip()
        if not idempotency_key or len(idempotency_key) > 255:
            return _error(400, "INVALID_IDEMPOTENCY_KEY")
        body_bytes = await read_bounded_body(request)
        try:
            body = json.loads(body_bytes)
            if not isinstance(body, dict):
                return _error(400, "INVALID_AUTHORING_REQUEST")
            payload = AuthoringDraftRequest.model_validate(body)
            semantic_ops = [Operation.from_dict(item) for item in payload.semantic_ops]
            presentation_ops = [
                PresentationOperation.from_dict(item) for item in payload.presentation_ops
            ]
            interaction_ops = [
                InteractionOperation.from_dict(item) for item in payload.interaction_ops
            ]
        except (KeyError, TypeError, ValueError):
            return _error(400, "INVALID_AUTHORING_REQUEST")
        if not semantic_ops and not presentation_ops and not interaction_ops:
            return _error(400, "EMPTY_AUTHORING_REQUEST")
        project_id = request.path_params["project_id"]
        resource = project_resource(principal, project_id)
        await run_in_threadpool(
            authorization.authorize_action, principal, AuthoringAction.AUTHOR, resource
        )
        can_manage_rls = (
            authorization.is_authorized(principal, Permission.MANAGE_SECURITY, resource)
            or authorization.is_authorized(principal, Permission.MANAGE_RLS, resource)
        )
        try:
            version = await run_in_threadpool(
                store.apply_authoring_operations_to_draft,
                principal.tenant_id,
                project_id,
                principal_id=principal.id,
                idempotency_key=idempotency_key,
                base_version=payload.base_version,
                base_checksum=payload.base_checksum,
                semantic_ops=semantic_ops,
                presentation_ops=presentation_ops,
                interaction_ops=interaction_ops,
                message=payload.message,
                can_manage_rls=can_manage_rls,
            )
        except IdempotencyConflictError as exc:
            msg = str(exc)
            if "security capability" in msg.lower() or "rls" in msg.lower():
                return _error(HTTP_403_FORBIDDEN, "SEMANTIC_RLS_FORBIDDEN", msg)
            return _error(409, "AUTHORING_CONFLICT", msg)
        except (ValueError, KeyError, TypeError) as exc:
            return _error(400, "INVALID_AUTHORING_REQUEST", str(exc))
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return JSONResponse(JsonModelEncoder.encode(version), status_code=201)

    async def rollback_authoring(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        idempotency_key = request.headers.get("idempotency-key", "").strip()
        if not idempotency_key or len(idempotency_key) > 255:
            return _error(400, "INVALID_IDEMPOTENCY_KEY")
        body_bytes = await read_bounded_body(request)
        try:
            body = json.loads(body_bytes)
            if not isinstance(body, dict):
                return _error(400, "INVALID_AUTHORING_ROLLBACK")
            payload = AuthoringRollbackRequest.model_validate(body)
        except (KeyError, TypeError, ValueError):
            return _error(400, "INVALID_AUTHORING_ROLLBACK")
        project_id = request.path_params["project_id"]
        resource = project_resource(principal, project_id)
        await run_in_threadpool(
            authorization.authorize_action, principal, AuthoringAction.REVERT, resource
        )
        can_manage_rls = (
            authorization.is_authorized(principal, Permission.MANAGE_SECURITY, resource)
            or authorization.is_authorized(principal, Permission.MANAGE_RLS, resource)
        )
        try:
            version = await run_in_threadpool(
                store.rollback_authoring_to_draft,
                principal.tenant_id,
                project_id,
                principal_id=principal.id,
                idempotency_key=idempotency_key,
                base_version=payload.base_version,
                base_checksum=payload.base_checksum,
                target_version=payload.target_version,
                message=payload.message,
                can_manage_rls=can_manage_rls,
            )
        except IdempotencyConflictError as exc:
            msg = str(exc)
            if "security capability" in msg.lower() or "rls" in msg.lower():
                return _error(HTTP_403_FORBIDDEN, "SEMANTIC_RLS_FORBIDDEN", msg)
            return _error(409, "AUTHORING_CONFLICT", msg)
        except (ValueError, KeyError, TypeError) as exc:
            return _error(400, "INVALID_AUTHORING_ROLLBACK", str(exc))
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return JSONResponse(JsonModelEncoder.encode(version), status_code=201)

    async def request_publication(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        body_bytes = await read_bounded_body(request)
        try:
            raw = json.loads(body_bytes)
            payload = PublicationRequest.model_validate(raw)
        except Exception:
            return _error(400, "INVALID_PUBLICATION_REQUEST")
        project_id = request.path_params["project_id"]
        create_candidate = (publication.request_rollback
                            if request.url.path.endswith("/publication-rollback-requests")
                            else publication.request_publication)
        candidate = await run_in_threadpool(
            create_candidate,
            principal,
            project_resource(principal, project_id),
            target_version=payload.target_version,
        )
        return JSONResponse(JsonModelEncoder.encode(candidate), status_code=201)

    async def approve_publication(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        approval = await run_in_threadpool(
            publication.approve, principal, request.path_params["candidate_id"]
        )
        return JSONResponse(JsonModelEncoder.encode(approval), status_code=201)

    async def activate_publication(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        body_bytes = await read_bounded_body(request)
        try:
            raw = json.loads(body_bytes)
            payload = PublicationActivationRequest.model_validate(raw)
        except Exception:
            return _error(400, "INVALID_PUBLICATION_ACTIVATION")
        record = await run_in_threadpool(
            publication.activate,
            principal,
            request.path_params["candidate_id"],
            approval_id=payload.approval_id,
        )
        return JSONResponse(JsonModelEncoder.encode(record))

    async def review_publication(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if not principal.scopes & {Scope.ADMIN, Scope.READ}:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if request.query_params:
            return _error(400, "INVALID_PUBLICATION_REVIEW")
        try:
            review = await run_in_threadpool(
                publication.review_candidate, principal, request.path_params["candidate_id"]
            )
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return JSONResponse(JsonModelEncoder.encode(review), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization"})

    async def submit_job(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.RUN not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        idempotency_key = request.headers.get("idempotency-key", "").strip()
        if not idempotency_key or len(idempotency_key) > 255:
            return _error(400, "INVALID_IDEMPOTENCY_KEY")
        body_bytes = await read_bounded_body(request)
        try:
            raw_body = json.loads(body_bytes)
            if not isinstance(raw_body, dict):
                return _error(400, "INVALID_JOB_REQUEST")
            payload = JobSubmitRequest.model_validate(raw_body)
        except Exception:
            return _error(400, "INVALID_JOB_REQUEST")
        project_id = request.path_params["project_id"]
        version_id = request.path_params["version_id"]
        allowed = await run_in_threadpool(
            store.can_run_version_jobs,
            principal.tenant_id,
            principal.id,
            project_id,
            version_id,
        )
        if not allowed or not _principal_unexpired(principal):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        job_type = (
            JOB_TYPE_POWER_BI_IMPORT
            if payload.source_kind == "power_bi"
            else JOB_TYPE_TABLEAU_IMPORT
        )
        job_payload = payload.model_dump(mode="json")
        job_payload.pop("source_kind", None)
        try:
            validate_migration_source(principal.tenant_id, project_id, payload.source_key, principal.id)
        except InvalidMigrationInput:
            return _error(400, "INVALID_JOB_REQUEST")
        if payload.source_key.count("/") == 4:
            job_payload["source_actor_id"] = principal.id
        job, created = await run_in_threadpool(
            store.enqueue_job,
            tenant_id=principal.tenant_id,
            job_id=str(uuid.uuid4()),
            project_id=project_id,
            version_id=version_id,
            job_type=job_type,
            input_payload=job_payload,
            idempotency_key=idempotency_key,
        )
        return JSONResponse(JsonModelEncoder.encode(job), status_code=201 if created else 200)

    async def job_status(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if not principal.scopes & {Scope.READ, Scope.RUN, Scope.ADMIN}:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        job_id = request.path_params["job_id"]
        try:
            job = await run_in_threadpool(store.get_job, principal.tenant_id, job_id)
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if not await run_in_threadpool(
            store.can_read_version, principal.tenant_id, principal.id, job.version_id
        ):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        return JSONResponse(JsonModelEncoder.encode(job))

    async def cancel_job(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if Scope.ADMIN not in principal.scopes and Scope.RUN not in principal.scopes:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        job_id = request.path_params["job_id"]
        try:
            job = await run_in_threadpool(store.get_job, principal.tenant_id, job_id)
        except ResourceNotFoundError:
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if not await run_in_threadpool(
            store.can_run_version_jobs,
            principal.tenant_id,
            principal.id,
            job.project_id,
            job.version_id,
        ):
            return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if job.status == JobStatus.CANCELLED:
            return JSONResponse(JsonModelEncoder.encode(job))
        if not await run_in_threadpool(store.cancel_job, principal.tenant_id, job_id):
            return _error(409, "JOB_NOT_CANCELABLE")
        return JSONResponse(JsonModelEncoder.encode(
            await run_in_threadpool(store.get_job, principal.tenant_id, job_id)))

    async def sanitized_error_handler(_: Request, exc: Exception) -> JSONResponse:
        correlation_id = str(uuid.uuid4())
        if isinstance(exc, SanitizedServiceError):
            return JSONResponse(
                {"error": exc.error_code, "correlation_id": exc.correlation_id},
                status_code=exc.status_code,
            )
        logger.exception("Unhandled API error correlation_id=%s", correlation_id)
        return JSONResponse(
            {"error": "INTERNAL_SERVER_ERROR", "correlation_id": correlation_id},
            status_code=500,
        )

    middleware = [
        Middleware(PrivateAPIMiddleware),
        Middleware(HttpMetricsMiddleware, registry=registry),
        Middleware(TrustedHostMiddleware, allowed_hosts=list(hosts)),
        Middleware(
            CORSMiddleware,
            allow_origins=list(origins),
            allow_credentials=False,
            allow_methods=["GET", "POST", "DELETE"],
            allow_headers=["Authorization", "Content-Type", "Idempotency-Key"],
            max_age=600,
        ),
    ]
    async def tabular_sources(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        resource = project_resource(principal, request.path_params["project_id"])
        await run_in_threadpool(authorization.authorize, principal, Permission.AUTHOR, resource)
        if tabular_store is None:
            return _error(503, "TABULAR_STORAGE_UNAVAILABLE")
        try:
            state = await run_in_threadpool(tabular_store.tabular_source_state, principal.tenant_id, resource.project_id)
        except ResourceNotFoundError:
            return _error(403, "ACCESS_DENIED")
        except RuntimeMaterializationError:
            return _error(409, "TABULAR_INTEGRITY_ERROR")
        await run_in_threadpool(authorization.authorize, principal, Permission.AUTHOR, resource)
        profiles = [] if postgres_sources is None else postgres_sources.available(
            principal.tenant_id, resource.project_id, principal.id)
        for source in state["sources"]:
            profile = next((item for item in profiles if item["source_id"] == source["id"]), None)
            if profile is not None:
                source.update(name=profile["name"], refresh_modes=["postgres_on_demand"], profile_id=profile["id"])
        return JSONResponse({**state, "connectors": to_registry_dict(),
                              "remote_import_modes": ["csv_reimport", "csv_create"],
                              "postgres_status": "unconfigured" if postgres_sources is None else "configured",
                               "postgres_profiles": profiles,
                               "dataset_refresh_status": "configured" if tabular_refresh is not None else "unconfigured",
                             "max_import_bytes": MAX_IMPORT_BYTES})

    async def tabular_postgres(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        resource = project_resource(principal, request.path_params["project_id"])

        def authorize_import() -> None:
            expires = principal.expires_at
            if expires.tzinfo is None or expires.utcoffset() is None:
                expires = expires.replace(tzinfo=UTC)
            if expires <= datetime.now(UTC) or not ({Scope.WRITE, Scope.ADMIN} & principal.scopes):
                raise AccessDeniedError("An unexpired write scope is required.")
            authorization.authorize(principal, Permission.AUTHOR, resource)
            authorization.authorize(principal, Permission.WRITE, resource)

        await run_in_threadpool(authorize_import)
        if tabular_store is None or postgres_sources is None:
            return _error(503, "POSTGRES_SOURCES_UNCONFIGURED")
        key = request.headers.get("idempotency-key", "").strip()
        if not key or len(key) > 255:
            return _error(400, "INVALID_TABULAR_REQUEST")
        if request.headers.get("content-type", "").split(";", 1)[0] != "application/json":
            return _error(415, "JSON_CONTENT_TYPE_REQUIRED")
        body = bytearray()
        async for chunk in request.stream():
            if len(body) + len(chunk) > 4096:
                return _error(413, "TABULAR_INPUT_TOO_LARGE")
            body.extend(chunk)
        try:
            payload = PostgresImportRequest.model_validate_json(bytes(body))
        except (ValidationError, ValueError):
            return _error(400, "INVALID_TABULAR_REQUEST")
        cancelled = threading.Event()

        async def disconnect() -> None:
            while True:
                message = await request.receive()
                if message["type"] == "http.disconnect":
                    cancelled.set()
                    return

        async with anyio.create_task_group() as group:
            group.start_soon(disconnect)
            try:
                result = await run_in_threadpool(tabular_store.import_tabular_postgres,
                    principal.tenant_id, resource.project_id, directory=postgres_sources,
                    profile_id=payload.profile_id, mode=payload.mode, principal_id=principal.id,
                    base_version=payload.base_version, base_checksum=payload.base_checksum,
                    idempotency_key=key, authorize=authorize_import, cancel=cancelled.is_set)
            except (AccessDeniedError, ResourceNotFoundError):
                return _error(403, "ACCESS_DENIED")
            except IdempotencyConflictError:
                return _error(409, "TABULAR_CONFLICT")
            except TabularBudgetExceeded:
                return _error(413, "TABULAR_INPUT_TOO_LARGE")
            except (ValueError, TypeError):
                return _error(400, "POSTGRES_SCHEMA_DRIFT")
            except SourceReadError:
                return _error(502, "POSTGRES_SOURCE_READ_FAILED")
            except RuntimeMaterializationError:
                return _error(409, "TABULAR_INTEGRITY_ERROR")
            finally:
                group.cancel_scope.cancel()
        await run_in_threadpool(authorize_import)
        return JSONResponse(JsonModelEncoder.encode(result), status_code=200 if result["replayed"] else 201)

    async def tabular_reimport(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        resource = project_resource(principal, request.path_params["project_id"])

        def authorize_import() -> None:
            expires_at = principal.expires_at
            if expires_at.tzinfo is None or expires_at.utcoffset() is None:
                expires_at = expires_at.replace(tzinfo=UTC)
            if expires_at <= datetime.now(UTC):
                raise AccessDeniedError("Authentication has expired.")
            if Scope.WRITE not in principal.scopes and Scope.ADMIN not in principal.scopes:
                raise AccessDeniedError("A write scope is required.")
            authorization.authorize(principal, Permission.AUTHOR, resource)
            authorization.authorize(principal, Permission.WRITE, resource)

        await run_in_threadpool(authorize_import)
        if tabular_store is None:
            return _error(503, "TABULAR_STORAGE_UNAVAILABLE")
        key = request.headers.get("idempotency-key", "").strip()
        mode = request.path_params.get("operation", "reimport")
        if mode not in {"reimport", "create", "preview"}:
            return _error(404, "NOT_FOUND")
        base = request.query_params.get("base_version", "")
        checksum = request.query_params.get("base_checksum", "")
        if mode != "preview" and (not key or len(key) > 255 or not base.isascii() or not base.isdecimal()
                or len(base) > 9 or int(base) < 1 or len(checksum) != 64
                or any(ch not in "0123456789abcdef" for ch in checksum)):
            return _error(400, "INVALID_TABULAR_REQUEST")
        if request.headers.get("content-type", "").split(";", 1)[0] != "text/csv":
            return _error(415, "CSV_CONTENT_TYPE_REQUIRED")
        body = bytearray()
        async for chunk in request.stream():
            if len(body) + len(chunk) > MAX_IMPORT_BYTES:
                return _error(413, "TABULAR_INPUT_TOO_LARGE")
            body.extend(chunk)
        try:
            if mode == "preview":
                result = await run_in_threadpool(preview_csv, bytes(body))
                await run_in_threadpool(authorize_import)
                return JSONResponse(result)
            extra = {}
            if mode == "create":
                raw_schema = request.query_params.get("schema", "")
                if len(raw_schema) > 32768:
                    return _error(400, "INVALID_TABULAR_SCHEMA")
                try:
                    extra["schema"] = json.loads(raw_schema)
                except RecursionError:
                    return _error(400, "INVALID_TABULAR_SCHEMA")
            method = tabular_store.create_tabular_csv if mode == "create" else tabular_store.reimport_tabular_csv
            result = await run_in_threadpool(method,
                principal.tenant_id, resource.project_id,
                datasource=request.path_params.get("source_id", request.query_params.get("source_id", "")), body=bytes(body), principal_id=principal.id,
                base_version=int(base), base_checksum=checksum, idempotency_key=key,
                authorize=authorize_import, **extra)
        except IdempotencyConflictError:
            return _error(409, "TABULAR_CONFLICT")
        except ResourceNotFoundError:
            return _error(403, "ACCESS_DENIED")
        except TabularBudgetExceeded:
            return _error(413, "TABULAR_INPUT_TOO_LARGE")
        except (ValueError, TypeError):
            return _error(400, "INVALID_TABULAR_CSV")
        except RuntimeMaterializationError:
            return _error(409, "TABULAR_INTEGRITY_ERROR")
        await run_in_threadpool(authorize_import)
        return JSONResponse(JsonModelEncoder.encode(result), status_code=200 if result["replayed"] else 201)

    routes = [
        Route("/api/projects/{project_id:str}/access", project_access, methods=["GET"]),
        Route("/api/projects/{project_id:str}/tabular-sources", tabular_sources, methods=["GET"]),
        Route("/api/projects/{project_id:str}/tabular-sources/postgres", tabular_postgres, methods=["POST"]),
        Route("/api/projects/{project_id:str}/tabular-sources/{operation:str}", tabular_reimport, methods=["POST"]),
        Route("/api/projects/{project_id:str}/tabular-sources/{source_id:str}/reimport", tabular_reimport, methods=["POST"]),
        Route("/healthz", health, methods=["GET"]),
        Route("/readyz", ready, methods=["GET"]),
        Route("/health", health_db, methods=["GET"]),
        Route("/metrics", metrics_endpoint, methods=["GET"]),
        Route("/api/connectors", connector_registry, methods=["GET"]),
        Route("/api/versions/{version_id:str}/runtime", runtime, methods=["GET"]),
        Route("/api/versions/{version_id:str}/query", query, methods=["POST"]),
        Route("/api/versions/{version_id:str}/queries", query_batch, methods=["POST"]),
        *build_analysis_routes(store, verifier, can_deliver),
        *build_authoring_mcp_routes(
            store=cast(MCPStore, store), verifier=verifier, authorization=authorization,
            analysis=analysis,
        ),
        Route(
            "/api/projects/{project_id:str}/authoring",
            authoring_state,
            methods=["GET"],
        ),
        Route(
            "/api/projects/{project_id:str}/authoring/versions",
            authoring_versions_read,
            methods=["GET"],
        ),
        Route(
            "/api/projects/{project_id:str}/authoring/versions/{version_id:str}",
            authoring_versions_read,
            methods=["GET"],
        ),
        Route(
            "/api/projects/{project_id:str}/authoring/drafts",
            create_authoring_draft,
            methods=["POST"],
        ),
        Route(
            "/api/projects/{project_id:str}/authoring/rollback",
            rollback_authoring,
            methods=["POST"],
        ),
        Route(
            "/api/projects/{project_id:str}/publication-requests",
            request_publication,
            methods=["POST"],
        ),
        Route(
            "/api/projects/{project_id:str}/publication-rollback-requests",
            request_publication,
            methods=["POST"],
        ),
        Route(
            "/api/publication-candidates/{candidate_id:str}",
            review_publication,
            methods=["GET"],
        ),
        Route(
            "/api/publication-candidates/{candidate_id:str}/approve",
            approve_publication,
            methods=["POST"],
        ),
        Route(
            "/api/publication-candidates/{candidate_id:str}/activate",
            activate_publication,
            methods=["POST"],
        ),
        Route(
            "/api/projects/{project_id:str}/versions/{version_id:str}/jobs",
            submit_job,
            methods=["POST"],
        ),
        Route("/api/jobs/{job_id:str}", job_status, methods=["GET"]),
        Route("/api/jobs/{job_id:str}/cancel", cancel_job, methods=["POST"]),
    ]
    if bookmarks is not None:
        routes.extend(build_bookmark_routes(
            bookmarks, verifier, consume_api_request=store.consume_api_request
        ))
    if workspaces is not None:
        routes.extend(build_workspace_routes(
            workspaces, verifier, consume_api_request=store.consume_api_request
        ))
    if tabular_refresh is not None:
        routes.extend(build_tabular_refresh_routes(
            tabular_refresh, verifier, authorization=authorization,
            consume_api_request=store.consume_api_request))

    async def analysis_request(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        project_id = request.path_params["project_id"]
        await run_in_threadpool(authorization.authorize, principal, Permission.READ,
                               project_resource(principal, project_id))
        if not principal.scopes & {Scope.ADMIN, Scope.READ}:
            return _error(403, "ACCESS_DENIED")
        is_agent = request.url.path.endswith("/agent/analysis")
        service = analysis_agent if is_agent else analysis
        if service is None:
            return _error(503, "ANALYSIS_AGENT_UNAVAILABLE" if is_agent else "ANALYSIS_UNAVAILABLE")
        body_bytes = await read_bounded_body(request)
        try:
            body = json.loads(body_bytes)
            allowed = {"version_id", "question" if is_agent else "query"}
            if not isinstance(body, dict) or body.keys() - allowed:
                return _error(400, "INVALID_ANALYSIS_REQUEST")
            version_id = body.get("version_id")
            if version_id is not None and (not isinstance(version_id, str) or not version_id.strip()):
                return _error(400, "INVALID_ANALYSIS_REQUEST")
            if is_agent:
                result = await run_in_threadpool(analysis_agent.answer, principal, project_id,
                    body["question"], version_id=version_id)
            else:
                specification = QuerySpec.from_dict(body["query"])
                result = await run_in_threadpool(analysis.run, principal, project_id,
                    specification, version_id=version_id)
        except (KeyError, TypeError, ValueError, PolicyViolationError):
            return _error(400, "INVALID_ANALYSIS_REQUEST")
        except AssistantError as exc:
            return _error(exc.status, "ANALYSIS_PROVIDER_ERROR")
        except SemanticRLSUnavailableError:
            return _error(403, "SEMANTIC_RLS_UNAVAILABLE")
        except ResourceNotFoundError:
            return _error(403, "ACCESS_DENIED")
        except NotImplementedError:
            return _error(409, "RUNTIME_NOT_MATERIALIZED")
        return JSONResponse(JsonModelEncoder.encode(result), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization"})

    async def stored_analysis(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if not principal.scopes & {Scope.ADMIN, Scope.READ}:
            return _error(403, "ACCESS_DENIED")
        project_id = request.path_params["project_id"]
        await run_in_threadpool(authorization.authorize, principal, Permission.READ,
                               project_resource(principal, project_id))
        if analysis is None:
            return _error(503, "ANALYSIS_UNAVAILABLE")
        if request.method == "POST" and await read_bounded_body(request):
            return _error(400, "INVALID_ANALYSIS_REQUEST")
        operation = analysis.replay if request.method == "POST" else analysis.get_snapshot
        try:
            result = await run_in_threadpool(operation, principal, project_id,
                                            request.path_params["snapshot_id"])
        except (TypeError, ValueError, PolicyViolationError):
            return _error(400, "INVALID_ANALYSIS_REQUEST")
        except (ResourceNotFoundError, SemanticRLSUnavailableError):
            return _error(403, "ACCESS_DENIED")
        return JSONResponse(JsonModelEncoder.encode(result), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization"})

    async def knowledge_search(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        resource = project_resource(principal, request.path_params["project_id"])
        await run_in_threadpool(authorization.authorize, principal, Permission.READ, resource)
        if not principal.scopes & {Scope.ADMIN, Scope.READ}:
            return _error(403, "ACCESS_DENIED")
        if enterprise_knowledge is None:
            return _error(503, "ENTERPRISE_KNOWLEDGE_UNAVAILABLE")
        try:
            limit = int(request.query_params.get("limit", "20"))
            result = await run_in_threadpool(enterprise_knowledge.search, principal, resource,
                                            query=request.query_params.get("q", ""), limit=limit)
        except ValueError:
            return _error(400, "INVALID_KNOWLEDGE_SEARCH")
        return JSONResponse(JsonModelEncoder.encode(result), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization"})

    async def refresh_gate(request: Request, write: bool) -> tuple[Principal, Response] | None:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        allowed = Scope.WRITE if write else Scope.READ
        if Scope.ADMIN not in principal.scopes and allowed not in principal.scopes:
            return principal, _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if refresh is None:
            return principal, _error(HTTP_503_SERVICE_UNAVAILABLE, "REFRESH_UNAVAILABLE")
        if not write:
            await run_in_threadpool(
                authorization.authorize, principal, Permission.READ,
                project_resource(principal, request.path_params["project_id"]),
            )
        return principal, None

    async def credential_gate(request: Request, write: bool) -> tuple[Principal, Response] | None:
        principal = _authenticate(request, verifier)
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        allowed = Scope.WRITE if write else Scope.READ
        if Scope.ADMIN not in principal.scopes and allowed not in principal.scopes:
            return principal, _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
        if credentials is None:
            return principal, _error(HTTP_503_SERVICE_UNAVAILABLE, "CONNECTOR_CREDENTIALS_UNAVAILABLE")
        await run_in_threadpool(
            authorization.authorize, principal, Permission.MANAGE_CONNECTIONS,
            project_resource(principal, request.path_params["project_id"]),
        )
        return principal, None

    async def save_refresh_schedule(request: Request) -> Response:
        principal, failure = await refresh_gate(request, write=True)
        if failure is not None:
            return failure
        try:
            payload = RefreshScheduleRequest.model_validate(await read_json_body(request))
        except (TypeError, ValueError):
            return _error(400, "INVALID_REFRESH_SCHEDULE")
        if payload.next_due_at is not None and (
            payload.next_due_at.tzinfo is None or payload.next_due_at.utcoffset() is None
        ):
            return _error(400, "INVALID_REFRESH_SCHEDULE")
        schedule = await run_in_threadpool(
            refresh.save,
            principal,
            project_id=request.path_params["project_id"],
            version_id=payload.version_id,
            source_id=payload.source_id,
            interval_seconds=payload.interval_seconds,
            next_due_at=payload.next_due_at,
            enabled=payload.enabled,
        )
        return JSONResponse(JsonModelEncoder.encode(schedule), status_code=201)

    async def list_refresh_schedules(request: Request) -> Response:
        principal, failure = await refresh_gate(request, write=False)
        if failure is not None:
            return failure
        project_id = request.path_params["project_id"]
        schedules = await run_in_threadpool(refresh.list, principal.tenant_id, project_id)
        return JSONResponse(JsonModelEncoder.encode({"schedules": schedules}), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization",
        })

    async def get_refresh_schedule(request: Request) -> Response:
        principal, failure = await refresh_gate(request, write=False)
        if failure is not None:
            return failure
        project_id = request.path_params["project_id"]
        schedule = await run_in_threadpool(
            refresh.get, principal.tenant_id, request.path_params["schedule_id"]
        )
        if schedule is None or schedule.project_id != project_id:
            return _error(404, "RESOURCE_NOT_FOUND")
        return JSONResponse(JsonModelEncoder.encode(schedule), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization",
        })

    async def decide_agent_proposal(request: Request) -> Response:
        principal = _authenticate(request, verifier)
        project_id = request.path_params["project_id"]
        await run_in_threadpool(store.consume_api_request, principal.tenant_id)
        if not principal.scopes & {Scope.ADMIN, Scope.WRITE}:
            return _error(403, "ACCESS_DENIED")
        await run_in_threadpool(authorization.authorize, principal, Permission.AUTHOR,
                               project_resource(principal, project_id))
        try:
            body = AgentDecisionRequest.model_validate(await read_json_body(request))
        except (TypeError, ValueError):
            return _error(400, "INVALID_PROPOSAL_DECISION")
        proposal_id = request.path_params["proposal_id"]
        repository = cast(Any, store)
        reviewed = await run_in_threadpool(repository.review_agent_proposal,
                                          principal.tenant_id, project_id, proposal_id)
        if (reviewed["proposal_sha256"] != body.proposal_sha256
                or reviewed["base_checksum"] != body.base_checksum):
            return _error(409, "PROPOSAL_REVIEW_CHANGED")
        if request.path_params["decision"] == "reject":
            result = await run_in_threadpool(repository.reject_agent_proposal,
                principal.tenant_id, project_id, proposal_id, principal_id=principal.id,
                expected_sha256=body.proposal_sha256)
        elif request.path_params["decision"] == "approve":
            result = await run_in_threadpool(approve_proposal, repository, proposal_id,
                tenant_id=principal.tenant_id, approver_id=principal.id,
                confirm_destructive=body.confirm_destructive, confirm_high_cost=body.confirm_high_cost)
        else:
            return _error(404, "UNKNOWN_PROPOSAL_DECISION")
        return JSONResponse(JsonModelEncoder.encode(result), headers={"Cache-Control": "private, no-store"})

    async def save_connector_credential(request: Request) -> Response:
        principal, failure = await credential_gate(request, write=True)
        if failure is not None:
            return failure
        try:
            payload = ConnectorCredentialSecret.model_validate(await read_json_body(request))
            record = await run_in_threadpool(
                credentials.save, principal.tenant_id, principal.id,
                request.path_params["project_id"], request.path_params["source_id"], payload,
            )
        except (TypeError, ValueError):
            return _error(400, "INVALID_CONNECTOR_CREDENTIAL")
        return JSONResponse(JsonModelEncoder.encode(record), status_code=201, headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization",
        })

    async def list_connector_credentials(request: Request) -> Response:
        principal, failure = await credential_gate(request, write=False)
        if failure is not None:
            return failure
        records = await run_in_threadpool(
            credentials.list, principal.tenant_id, request.path_params["project_id"],
        )
        return JSONResponse(JsonModelEncoder.encode({"credentials": records}), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization",
        })

    async def get_connector_credential(request: Request) -> Response:
        principal, failure = await credential_gate(request, write=False)
        if failure is not None:
            return failure
        record = await run_in_threadpool(
            credentials.get, principal.tenant_id, request.path_params["project_id"],
            request.path_params["source_id"],
        )
        if record is None:
            return _error(404, "RESOURCE_NOT_FOUND")
        return JSONResponse(JsonModelEncoder.encode(record), headers={
            "Cache-Control": "private, no-store", "Vary": "Authorization",
        })

    async def delete_connector_credential(request: Request) -> Response:
        principal, failure = await credential_gate(request, write=True)
        if failure is not None:
            return failure
        deleted = await run_in_threadpool(
            credentials.delete, principal.tenant_id, request.path_params["project_id"],
            request.path_params["source_id"],
        )
        if not deleted:
            return _error(404, "RESOURCE_NOT_FOUND")
        return JSONResponse({"deleted": True}, headers={"Cache-Control": "private, no-store"})

    routes.extend([
        Route("/api/projects/{project_id:str}/agent/proposals/{proposal_id:str}/{decision:str}",
              decide_agent_proposal, methods=["POST"]),
        Route("/api/projects/{project_id:str}/analysis", analysis_request, methods=["POST"]),
        Route("/api/projects/{project_id:str}/analysis/{snapshot_id:str}", stored_analysis, methods=["GET"]),
        Route("/api/projects/{project_id:str}/analysis/{snapshot_id:str}/replay", stored_analysis, methods=["POST"]),
        Route("/api/projects/{project_id:str}/agent/analysis", analysis_request, methods=["POST"]),
        Route("/api/projects/{project_id:str}/knowledge/search", knowledge_search, methods=["GET"]),
        Route("/api/projects/{project_id:str}/refresh-schedules", list_refresh_schedules, methods=["GET"]),
        Route("/api/projects/{project_id:str}/refresh-schedules", save_refresh_schedule, methods=["POST"]),
        Route(
            "/api/projects/{project_id:str}/refresh-schedules/{schedule_id:str}",
            get_refresh_schedule,
            methods=["GET"],
        ),
        Route("/api/projects/{project_id:str}/connector-credentials", list_connector_credentials, methods=["GET"]),
        Route("/api/projects/{project_id:str}/connector-credentials/{source_id:str}",
              save_connector_credential, methods=["POST"]),
        Route("/api/projects/{project_id:str}/connector-credentials/{source_id:str}",
              get_connector_credential, methods=["GET"]),
        Route("/api/projects/{project_id:str}/connector-credentials/{source_id:str}",
              delete_connector_credential, methods=["DELETE"]),
    ])
    motion_api = (MotionAPI(analysis, motion_worker, verifier, authorization,
                            consume_api_request=store.consume_api_request)
                  if analysis is not None else None)
    if motion_api is not None:
        routes.extend(motion_api.routes())
    if knowledge_service is not None:
        async def knowledge_assets(request: Request) -> Response:
            principal = _authenticate(request, verifier)
            await run_in_threadpool(store.consume_api_request, principal.tenant_id)
            if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            params = request.query_params
            raw_kind = params.get("asset_kind")
            try:
                asset_kind = AssetKind(raw_kind) if raw_kind else None
            except ValueError:
                return _error(400, "INVALID_ASSET_KIND")
            try:
                limit = int(params.get("limit", DEFAULT_LIST_LIMIT))
                offset = int(params.get("offset", "0"))
            except ValueError:
                return _error(400, "INVALID_PAGINATION")
            project_id = request.path_params["project_id"]
            resource = project_resource(principal, project_id)
            try:
                envelope = await run_in_threadpool(
                    knowledge_service.list_assets,
                    principal,
                    resource,
                    asset_kind=asset_kind,
                    limit=limit,
                    offset=offset,
                    project_id=project_id,
                )
            except AccessDeniedError:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            except ValueError:
                return _error(400, "INVALID_PAGINATION")
            return JSONResponse(JsonModelEncoder.encode(envelope))

        async def knowledge_asset(request: Request) -> Response:
            principal = _authenticate(request, verifier)
            await run_in_threadpool(store.consume_api_request, principal.tenant_id)
            if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            project_id = request.path_params["project_id"]
            resource = project_resource(principal, project_id)
            try:
                envelope = await run_in_threadpool(
                    knowledge_service.get_asset,
                    principal,
                    resource,
                    asset_id=request.path_params["asset_id"],
                    project_id=project_id,
                )
            except AccessDeniedError:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            except ResourceNotFoundError:
                return _error(404, "RESOURCE_NOT_FOUND")
            return JSONResponse(JsonModelEncoder.encode(envelope))

        async def knowledge_metric(request: Request) -> Response:
            principal = _authenticate(request, verifier)
            await run_in_threadpool(store.consume_api_request, principal.tenant_id)
            if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            project_id = request.path_params["project_id"]
            resource = project_resource(principal, project_id)
            try:
                envelope = await run_in_threadpool(
                    knowledge_service.get_metric,
                    principal,
                    resource,
                    metric_id=request.path_params["metric_id"],
                    project_id=project_id,
                )
            except AccessDeniedError:
                return _error(HTTP_403_FORBIDDEN, "ACCESS_DENIED")
            except ResourceNotFoundError:
                return _error(404, "RESOURCE_NOT_FOUND")
            return JSONResponse(JsonModelEncoder.encode(envelope))

        routes.extend(
            [
                Route(
                    "/api/projects/{project_id:str}/knowledge/assets",
                    knowledge_assets,
                    methods=["GET"],
                ),
                Route(
                    "/api/projects/{project_id:str}/knowledge/assets/{asset_id:str}",
                    knowledge_asset,
                    methods=["GET"],
                ),
                Route(
                    "/api/projects/{project_id:str}/knowledge/metrics/{metric_id:str}",
                    knowledge_metric,
                    methods=["GET"],
                ),
            ]
        )
    return Starlette(
        debug=False,
        routes=routes,
        middleware=middleware,
        exception_handlers={
            SanitizedServiceError: sanitized_error_handler,
            Exception: sanitized_error_handler,
        },
    )


def _authenticate(request: Request, verifier: JWTVerifier) -> Principal:
    value = request.headers.get("authorization", "")
    scheme, separator, token = value.partition(" ")
    if separator != " " or scheme.lower() != "bearer" or not token.strip():
        raise OIDCTokenError()
    return verifier.verify(token.strip())


def _principal_unexpired(principal: Principal) -> bool:
    expiry = principal.expires_at
    if expiry.tzinfo is None or expiry.utcoffset() is None:
        expiry = expiry.replace(tzinfo=UTC)
    return expiry > datetime.now(UTC)


def _valid_runtime_materialization_token(value: str) -> bool:
    return len(value) == 64 and all(character in "0123456789abcdef" for character in value)


def _error(status_code: int, code: str, detail: str | None = None) -> JSONResponse:
    body: dict[str, str] = {"error": code}
    if detail:
        body["detail"] = detail
    return JSONResponse(body, status_code=status_code, headers={
        "Cache-Control": "private, no-store", "Vary": "Authorization",
    })
