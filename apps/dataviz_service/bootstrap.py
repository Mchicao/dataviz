
from __future__ import annotations

import json
import logging
import math
import os
import time
from collections.abc import Callable, Sequence
from contextlib import asynccontextmanager
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Any

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.contracts import SanitizedServiceError, Scope
from apps.dataviz_service.env_secrets import read_secret
from apps.dataviz_service.job_dispatch import make_dispatcher, production_handlers
from apps.dataviz_service.job_worker import (
    DEFAULT_FALLBACK_SECONDS,
    MAX_FALLBACK_SECONDS,
    JobHandler,
    PostgresJobListener,
    run_worker_loop,
)
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.knowledge.refresh import (
    EnterpriseRefreshHandler,
    PostgresRefreshScheduler,
)
from apps.dataviz_service.runtime.duckdb_executor import DuckDBLimits, DuckDBQueryExecutor
from apps.dataviz_service.security.authorization import AuthorizationService, Role
from apps.dataviz_service.security.connector_credentials import (
    ConnectorCredentialService,
    CredentialCipher,
    StoredCredentialConnectorResolver,
)
from apps.dataviz_service.security.identity import JWTVerifier, Principal
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import StreamingObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.storage.s3 import S3ObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.contracts.permissions import Permission

if TYPE_CHECKING:
    from apps.dataviz_service.connectors.enterprise.sdk import EnterpriseConnector
    from apps.dataviz_service.tabular.postgres import PostgresSourceDirectory
    from apps.dataviz_service.tabular.refresh import TabularRefreshPoller, TabularRefreshService

logger = logging.getLogger("dataviz_service.bootstrap")


@dataclass(frozen=True)
class ServiceSettings:

    database_url: str
    jwks_by_issuer: dict[str, dict[str, Any]]
    audiences: tuple[str, ...]
    cors_origins: tuple[str, ...]
    allowed_hosts: tuple[str, ...]
    s3_endpoint_url: str
    s3_bucket: str
    s3_access_key_id: str
    s3_secret_access_key: str
    s3_allow_http: bool = False
    port: int = 8000
    workspace_accept_url: str | None = None

    @classmethod
    def from_environment(cls) -> ServiceSettings:
        database_url = read_secret("DATAVIZ_DATABASE_URL")
        jwks_raw = read_secret("DATAVIZ_JWKS_JSON")
        try:
            jwks = json.loads(jwks_raw)
        except json.JSONDecodeError as exc:
            raise ValueError("DATAVIZ_JWKS_JSON must be valid JSON") from exc
        if not isinstance(jwks, dict) or not jwks:
            raise ValueError("DATAVIZ_JWKS_JSON must map issuers to JWKS documents")
        audiences = _csv("DATAVIZ_OIDC_AUDIENCES")
        origins = _csv("DATAVIZ_CORS_ORIGINS")
        hosts = _csv("DATAVIZ_ALLOWED_HOSTS")
        s3_endpoint = read_secret("DATAVIZ_S3_ENDPOINT_URL")
        s3_bucket = read_secret("DATAVIZ_S3_BUCKET")
        s3_access_key = read_secret("DATAVIZ_S3_ACCESS_KEY_ID")
        s3_secret_key = read_secret("DATAVIZ_S3_SECRET_ACCESS_KEY")
        port = int(os.environ.get("PORT", "8000"))
        if not 1 <= port <= 65535:
            raise ValueError("PORT must be between 1 and 65535")
        return cls(
            database_url=database_url,
            jwks_by_issuer=jwks,
            audiences=audiences,
            cors_origins=origins,
            allowed_hosts=hosts,
            s3_endpoint_url=s3_endpoint,
            s3_bucket=s3_bucket,
            s3_access_key_id=s3_access_key,
            s3_secret_access_key=s3_secret_key,
            s3_allow_http=os.environ.get("DATAVIZ_S3_ALLOW_HTTP", "false").lower() == "true",
            port=port,
            workspace_accept_url=os.environ.get("DATAVIZ_WORKSPACE_ACCEPT_URL", "").strip() or None,
        )


def _snapshot_store(database_url: str, object_store: StreamingObjectBackend) -> PostgresStore:
    limits = DuckDBLimits.from_environment()
    staging = os.getenv("DATAVIZ_SNAPSHOT_STAGING_DIRECTORY", ".cache/dataset_snapshots")
    work_dir = os.getenv("DATAVIZ_DUCKDB_WORK_DIR", ".cache/duckdb_workers")
    if not staging.strip() or not work_dir.strip():
        raise ValueError("Snapshot staging and DuckDB work directories must be non-empty")
    default_cache = min(64 * 1024**2, limits.session_cache_bytes // 8)
    storage = DatasetSnapshotStorage(
        object_store, staging_directory=Path(staging),
        max_snapshot_bytes=int(os.getenv("DATAVIZ_SNAPSHOT_MAX_BYTES", 1024**3)),
        max_cache_bytes=int(os.getenv("DATAVIZ_SNAPSHOT_CACHE_BYTES", default_cache)),
        max_cache_entries=int(os.getenv("DATAVIZ_SNAPSHOT_CACHE_ENTRIES", 32)),
        max_disk_cache_bytes=int(os.getenv("DATAVIZ_SNAPSHOT_DISK_CACHE_BYTES", 4 * 1024**3)),
        max_disk_cache_entries=int(os.getenv("DATAVIZ_SNAPSHOT_DISK_CACHE_ENTRIES", 1024)),
        batch_rows=int(os.getenv("DATAVIZ_SNAPSHOT_BATCH_ROWS", 8192)),
        row_group_rows=int(os.getenv("DATAVIZ_SNAPSHOT_ROW_GROUP_ROWS", 122_880)),
        row_group_bytes=int(os.getenv("DATAVIZ_SNAPSHOT_ROW_GROUP_BYTES", 64 * 1024**2)),
    )
    return PostgresStore(
        database_url, require_restricted_runtime_login=True,
        snapshot_storage=storage,
        duckdb_executor=DuckDBQueryExecutor(limits=limits, work_dir=Path(work_dir)),
    )


def build_application(settings: ServiceSettings | None = None, *, postgres_sources: PostgresSourceDirectory | None = None):
    from apps.dataviz_service.agent_tools.analysis_agent import ZaiAnalysisProvider
    from apps.dataviz_service.agent_tools.zai import ZaiSettings
    from apps.dataviz_service.intelligence import build_intelligence
    from apps.dataviz_service.mcp.http import build_http_app
    from apps.dataviz_service.motion_api import build_motion_worker
    from apps.dataviz_service.server import create_app

    effective = settings or ServiceSettings.from_environment()
    object_store = S3ObjectBackend(
        bucket=effective.s3_bucket,
        endpoint_url=effective.s3_endpoint_url,
        access_key_id=effective.s3_access_key_id,
        secret_access_key=effective.s3_secret_access_key,
        allow_http=effective.s3_allow_http,
    )
    store = _snapshot_store(effective.database_url, object_store)
    verifier = JWTVerifier(
        jwks_by_issuer=effective.jwks_by_issuer,
        trusted_audiences=set(effective.audiences),
    )
    provider_settings = ZaiSettings.from_environment()
    intelligence = build_intelligence(
        store, object_store,
        ZaiAnalysisProvider(provider_settings) if provider_settings.api_key else None,
    )
    motion_paths = {key: os.environ.get(key, "").strip() for key in (
        "DATAVIZ_MOTION_ROOT", "DATAVIZ_MOTION_FONT_FILE", "DATAVIZ_MOTION_CARGO_LOCK")}
    if any(motion_paths.values()) and not all(motion_paths.values()):
        raise ValueError("Motion requiere root, font_file y Cargo.lock juntos.")
    motion_worker = (build_motion_worker(intelligence.analysis,
        root=Path(motion_paths["DATAVIZ_MOTION_ROOT"]),
        font_file=Path(motion_paths["DATAVIZ_MOTION_FONT_FILE"]),
        font_family=os.environ.get("DATAVIZ_MOTION_FONT_FAMILY", "Inter"),
        cargo_lock=Path(motion_paths["DATAVIZ_MOTION_CARGO_LOCK"]))
        if all(motion_paths.values()) else None)
    app = create_app(
        store=store,
        verifier=verifier,
        allowed_origins=effective.cors_origins,
        allowed_hosts=effective.allowed_hosts,
        readiness_checks=(object_store.ready,),
        analysis=intelligence.analysis,
        analysis_agent=intelligence.agent,
        knowledge=intelligence.knowledge,
        enterprise_knowledge=intelligence.enterprise,
        motion_worker=motion_worker,
        postgres_sources=postgres_sources,
        workspace_accept_url=effective.workspace_accept_url,
    )
    app.state.store = store
    app.state.object_store = object_store
    remote = build_http_app(verifier=verifier, adapter_factory=intelligence.adapter,
                            allowed_hosts=effective.allowed_hosts,
                            allowed_origins=effective.cors_origins, path="/")
    app.mount("/mcp", remote)
    original_lifespan = app.router.lifespan_context

    @asynccontextmanager
    async def lifespan(application):
        try:
            async with original_lifespan(application), remote.app.router.lifespan_context(remote.app):
                yield
        finally:
            store.close()

    app.router.lifespan_context = lifespan
    return app


@dataclass(frozen=True)
class WorkerSettings:

    database_url: str
    s3_endpoint_url: str
    s3_bucket: str
    s3_access_key_id: str
    s3_secret_access_key: str
    s3_allow_http: bool
    tenants: tuple[str, ...]
    maintenance_purge_seconds: float | None = None
    maintenance_jobs_seconds: float | None = None
    maintenance_proposals_seconds: float | None = None
    maintenance_api_usage_seconds: float | None = None
    maintenance_gc_seconds: float | None = None
    idle_seconds: float = 5.0
    lease_seconds: int = 300
    heartbeat_seconds: int = 30
    embedded_m_decoder_path: str | None = None
    fallback_seconds: float = DEFAULT_FALLBACK_SECONDS

    @classmethod
    def from_environment(cls) -> WorkerSettings:
        tenants = _tenant_csv("DATAVIZ_WORKER_TENANTS")
        idle_seconds = float(os.environ.get("DATAVIZ_WORKER_IDLE_SECONDS", "5"))
        if not 0 < idle_seconds <= 60:
            raise ValueError("DATAVIZ_WORKER_IDLE_SECONDS must be in (0, 60]")
        try:
            fallback_seconds = float(os.environ.get(
                "DATAVIZ_WORKER_FALLBACK_SECONDS", str(DEFAULT_FALLBACK_SECONDS),
            ))
        except ValueError as exc:
            raise ValueError("DATAVIZ_WORKER_FALLBACK_SECONDS must be a number") from exc
        if not 1 <= fallback_seconds <= MAX_FALLBACK_SECONDS:
            raise ValueError(f"DATAVIZ_WORKER_FALLBACK_SECONDS must be in [1, {MAX_FALLBACK_SECONDS:g}]")
        maintenance_purge_seconds = _maintenance_interval("DATAVIZ_MAINTENANCE_PURGE_SECONDS")
        maintenance_jobs_seconds = _maintenance_interval("DATAVIZ_MAINTENANCE_JOBS_SECONDS")
        maintenance_proposals_seconds = _maintenance_interval("DATAVIZ_MAINTENANCE_PROPOSALS_SECONDS")
        maintenance_api_usage_seconds = _maintenance_interval("DATAVIZ_MAINTENANCE_API_USAGE_SECONDS")
        embedded_m_decoder_path = os.environ.get("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH", "").strip() or None
        if embedded_m_decoder_path is not None:
            decoder_path = Path(embedded_m_decoder_path)
            if not decoder_path.is_absolute() or not decoder_path.is_file():
                raise ValueError("DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH must be an existing absolute file path")
        return cls(
            database_url=read_secret("DATAVIZ_DATABASE_URL"),
            s3_endpoint_url=read_secret("DATAVIZ_S3_ENDPOINT_URL"),
            s3_bucket=read_secret("DATAVIZ_S3_BUCKET"),
            s3_access_key_id=read_secret("DATAVIZ_S3_ACCESS_KEY_ID"),
            s3_secret_access_key=read_secret("DATAVIZ_S3_SECRET_ACCESS_KEY"),
            s3_allow_http=os.environ.get("DATAVIZ_S3_ALLOW_HTTP", "false").lower() == "true",
            tenants=tenants,
            embedded_m_decoder_path=embedded_m_decoder_path,
            maintenance_purge_seconds=maintenance_purge_seconds,
            maintenance_jobs_seconds=maintenance_jobs_seconds,
            maintenance_proposals_seconds=maintenance_proposals_seconds,
            maintenance_api_usage_seconds=maintenance_api_usage_seconds,
            maintenance_gc_seconds=_maintenance_interval("DATAVIZ_MAINTENANCE_GC_SECONDS"),
            idle_seconds=idle_seconds,
            fallback_seconds=fallback_seconds,
        )

_DURABLE_ROLE_SCOPES: dict[str, frozenset[Scope]] = {
    Role.VIEWER.value: frozenset({Scope.READ}),
    Role.EDITOR.value: frozenset({Scope.READ, Scope.WRITE}),
    Role.OWNER.value: frozenset({Scope.READ, Scope.WRITE, Scope.ADMIN}),
}


class DurablePrincipalResolver:

    def __init__(self, store: PostgresStore, *, ttl_seconds: int = 3600) -> None:
        self._store = store
        self._ttl_seconds = ttl_seconds

    def __call__(self, tenant_id: str, principal_id: str) -> Principal:
        roles, grants = self._store.principal_identity_grants(tenant_id, principal_id)
        if not roles and not grants:
            raise SanitizedServiceError(
                "The refresh identity no longer exists.",
                status_code=403,
                error_code="REFRESH_IDENTITY_REVOKED",
            )
        scopes: set[Scope] = set()
        for role in roles:
            scopes.update(_DURABLE_ROLE_SCOPES.get(role, frozenset()))
        if grants & {Permission.MANAGE_CONNECTIONS.value, Permission.AUTHOR.value}:
            scopes.add(Scope.WRITE)
        return Principal(
            id=principal_id,
            tenant_id=tenant_id,
            issuer="dataviz://worker/refresh",
            audiences=frozenset({"dataviz-worker"}),
            scopes=frozenset(scopes),
            expires_at=datetime.now(UTC) + timedelta(seconds=self._ttl_seconds),
        )


class UnresolvedEnterpriseConnectorResolver:

    def __call__(self, tenant_id: str, project_id: str, source_id: str) -> EnterpriseConnector:
        raise SanitizedServiceError(
            "Enterprise source credentials are not resolvable yet.",
            status_code=409,
            error_code="REFRESH_CONNECTOR_UNRESOLVED",
        )


@dataclass(frozen=True)
class WorkerRuntime:

    store: PostgresStore
    handler: JobHandler
    refresh_scheduler: PostgresRefreshScheduler
    analysis_repository: ArtifactAnalysisRepository | None = None
    tabular_refresh: TabularRefreshService | None = None
    tabular_poller: TabularRefreshPoller | None = None


def _build_worker_runtime(settings: WorkerSettings, *,
                          postgres_sources: PostgresSourceDirectory | None = None
                          ) -> WorkerRuntime:
    embedded_m_decoder = None
    if settings.embedded_m_decoder_path is not None:
        from core.materialize_powerbi import EmbeddedMDecoder

        embedded_m_decoder = EmbeddedMDecoder.from_path(settings.embedded_m_decoder_path)
    object_store = S3ObjectBackend(
        bucket=settings.s3_bucket,
        endpoint_url=settings.s3_endpoint_url,
        access_key_id=settings.s3_access_key_id,
        secret_access_key=settings.s3_secret_access_key,
        allow_http=settings.s3_allow_http,
    )
    store = _snapshot_store(settings.database_url, object_store)
    authorization = AuthorizationService(store)
    scheduler = PostgresRefreshScheduler(store, authorization)
    tabular_refresh: TabularRefreshService | None = None
    tabular_poller: TabularRefreshPoller | None = None
    if postgres_sources is not None:
        from apps.dataviz_service.tabular.refresh import (
            TabularRefreshPoller,
            build_tabular_refresh_service,
        )

        tabular_refresh = build_tabular_refresh_service(
            store, directory=postgres_sources, authorization=authorization,
            principal_resolver=DurablePrincipalResolver(store),
            lease_seconds=settings.lease_seconds,
        )
        tabular_poller = TabularRefreshPoller(tabular_refresh)
    cipher = CredentialCipher.from_environment()
    connector_resolver = (
        StoredCredentialConnectorResolver(
            ConnectorCredentialService(store, cipher)
        )
        if cipher is not None
        else UnresolvedEnterpriseConnectorResolver()
    )
    refresh_handler = EnterpriseRefreshHandler(
        store=store,
        scheduler=scheduler,
        repository=PostgresDocumentRepository(store),
        authorization=authorization,
        principal_resolver=DurablePrincipalResolver(store),
        connector_resolver=connector_resolver,
    )
    handler = make_dispatcher(
        production_handlers(
            object_store,
            embedded_m_decoder=embedded_m_decoder,
            enterprise_refresh=refresh_handler,
        )
    )
    return WorkerRuntime(store=store, handler=handler, refresh_scheduler=scheduler,
                         analysis_repository=ArtifactAnalysisRepository(ArtifactService(object_store)),
                         tabular_refresh=tabular_refresh,
                         tabular_poller=tabular_poller)


def build_worker(settings: WorkerSettings, *,
                 postgres_sources: PostgresSourceDirectory | None = None
                 ) -> tuple[PostgresStore, JobHandler]:
    runtime = _build_worker_runtime(settings, postgres_sources=postgres_sources)
    return runtime.store, runtime.handler


def _utc_now() -> datetime:
    return datetime.now(UTC)


class MaintenancePass:

    def __init__(
        self,
        store: PostgresStore,
        documents: PostgresDocumentRepository,
        tenants: Sequence[str],
        *,
        purge_seconds: float | None = None,
        jobs_seconds: float | None = None,
        proposals_seconds: float | None = None,
        api_usage_seconds: float | None = None,
        gc_seconds: float | None = None,
        analysis_repository: ArtifactAnalysisRepository | None = None,
        clock: Callable[[], float] = time.monotonic,
        now: Callable[[], datetime] = _utc_now,
    ) -> None:
        intervals: dict[str, float] = {}
        for name, interval in (
            ("purge", purge_seconds),
            ("jobs", jobs_seconds),
            ("proposals", proposals_seconds),
            ("api_usage", api_usage_seconds),
            ("gc", gc_seconds),
        ):
            if interval is None:
                continue
            if not 0 < interval:
                raise ValueError("interval_seconds must be positive")
            if name == "gc" and (not math.isfinite(interval) or interval < 1):
                raise ValueError("gc_seconds must be finite and >= 1")
            intervals[name] = interval
        self._intervals = intervals
        self._store = store
        self._documents = documents
        self._analysis_repository = analysis_repository
        self._tenants = tuple(tenants)
        self._clock = clock
        self._now = now
        self._last_pass: dict[str, float] = {}

    def run_due(self) -> None:
        current = self._clock()
        due = frozenset(
            name
            for name, interval in self._intervals.items()
            if name not in self._last_pass or current - self._last_pass[name] >= interval
        )
        if not due:
            return
        for name in due:
            self._last_pass[name] = current
        as_of = self._now()
        if "purge" in due:
            self._purge_documents(as_of)
        if "jobs" in due:
            self._prune_table("jobs", self._store.prune_terminal_jobs, as_of)
        if "proposals" in due:
            self._prune_table("proposals", self._store.prune_settled_proposals, as_of)
        if "api_usage" in due:
            self._prune_table("api_usage", self._store.prune_api_usage, as_of)
        if "gc" in due:
            for tenant_id in self._tenants:
                try:
                    self._store.collect_snapshot_garbage(tenant_id, as_of)
                except Exception:
                    logger.exception("maintenance_snapshot_gc_failed tenant=%s", tenant_id)
                if self._analysis_repository is not None:
                    try:
                        self._analysis_repository.purge_expired(
                            tenant_id, as_of,
                            exclusive=partial(self._store.lifecycle_lease, tenant_id, exclusive=True),
                        )
                    except Exception:
                        logger.exception("maintenance_analysis_gc_failed tenant=%s", tenant_id)

    def _purge_documents(self, as_of: datetime) -> None:
        for tenant_id in self._tenants:
            try:
                purged = self._documents.purge_expired(tenant_id, as_of)
            except Exception:
                logger.exception("maintenance_purge_failed tenant=%s", tenant_id)
                continue
            if purged:
                logger.info("maintenance_purge tenant=%s purged=%d", tenant_id, purged)

    def _prune_table(self, name: str, action: Callable[..., int], as_of: datetime) -> None:
        horizon = timedelta(seconds=self._intervals[name])
        for tenant_id in self._tenants:
            try:
                pruned = action(tenant_id, horizon, as_of)
            except Exception:
                logger.exception("maintenance_prune_failed table=%s tenant=%s", name, tenant_id)
                continue
            if pruned:
                logger.info("maintenance_prune table=%s tenant=%s pruned=%d", name, tenant_id, pruned)


def _compose_before_poll(runtime: WorkerRuntime, maintenance: MaintenancePass
                         ) -> Callable[[str], None]:

    def before_poll(tenant_id: str) -> None:
        try:
            runtime.refresh_scheduler.enqueue_due(tenant_id)
        except Exception as exc:
            logger.error("refresh_schedule_tick_failed tenant=%s error=%s",
                         tenant_id, type(exc).__name__)
        if runtime.tabular_poller is not None:
            runtime.tabular_poller.poll(tenant_id)
        maintenance.run_due()

    return before_poll


def run_worker(settings: WorkerSettings, *,
               postgres_sources: PostgresSourceDirectory | None = None) -> None:
    runtime = _build_worker_runtime(settings, postgres_sources=postgres_sources)
    if runtime.tabular_poller is None:
        logger.info("tabular_refresh_disabled reason=source_directory_not_injected")
    maintenance = MaintenancePass(
        runtime.store,
        PostgresDocumentRepository(runtime.store),
        settings.tenants,
        purge_seconds=settings.maintenance_purge_seconds,
        jobs_seconds=settings.maintenance_jobs_seconds,
        proposals_seconds=settings.maintenance_proposals_seconds,
        api_usage_seconds=settings.maintenance_api_usage_seconds,
        gc_seconds=settings.maintenance_gc_seconds,
        analysis_repository=runtime.analysis_repository,
    )

    try:
        run_worker_loop(
            runtime.store,
            runtime.handler,
            settings.tenants,
            idle_seconds=settings.idle_seconds,
            fallback_seconds=settings.fallback_seconds,
            lease_seconds=settings.lease_seconds,
            heartbeat_seconds=settings.heartbeat_seconds,
            before_poll=_compose_before_poll(runtime, maintenance),
            listener_factory=partial(PostgresJobListener, settings.database_url),
        )
    finally:
        runtime.store.close()


@dataclass(frozen=True)
class MigrationSettings:

    admin_database_url: str

    @classmethod
    def from_environment(cls) -> MigrationSettings:
        return cls(admin_database_url=read_secret("DATAVIZ_ADMIN_DATABASE_URL"))


def build_migration_store(settings: MigrationSettings) -> PostgresStore:
    return PostgresStore(settings.admin_database_url)


def _tenant_csv(name: str) -> tuple[str, ...]:
    values = tuple(dict.fromkeys(v.strip() for v in os.environ.get(name, "").split(",") if v.strip()))
    if not values or "*" in values:
        raise ValueError(f"{name} must list explicit tenant ids")
    return values


def _maintenance_interval(name: str) -> float | None:
    raw = os.environ.get(name, "").strip()
    try:
        value = float(raw) if raw else None
    except ValueError as exc:
        raise ValueError(f"{name} must be a number") from exc
    if value is not None and value < 1:
        raise ValueError(f"{name} must be at least 1 second")
    if name == "DATAVIZ_MAINTENANCE_GC_SECONDS" and value is not None and not math.isfinite(value):
        raise ValueError(f"{name} must be finite")
    return value


def _csv(name: str) -> tuple[str, ...]:
    values = tuple(value.strip() for value in read_secret(name).split(",") if value.strip())
    if not values or "*" in values:
        raise ValueError(f"{name} must contain explicit values")
    return values

