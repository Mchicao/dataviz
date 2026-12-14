
from __future__ import annotations

from collections.abc import Callable
from datetime import UTC, date, datetime, time, timedelta
from decimal import Decimal
from typing import Any, Protocol
from uuid import uuid4

from apps.dataviz_service.analysis.freshness import SourceObservation, evaluate_freshness
from apps.dataviz_service.analysis.repository import AnalysisRepository
from apps.dataviz_service.contracts import AccessDeniedError, SanitizedServiceError, Scope
from apps.dataviz_service.runtime.query_planner import QueryPlanner
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    Permission,
    ResourceRef,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.head import read_authoring_head
from core.contracts.analysis import (
    AnalysisEvidence,
    AnalysisSnapshot,
    StoredAnalysis,
    analysis_checksum,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QueryPolicy, QuerySpec


class AnalysisStore(Protocol):

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]: ...
    def get_version(self, tenant_id: str, version_id: str) -> Any: ...
    def execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec, *, principal: Principal
    ) -> Dataset: ...
    def authorization_grants(
        self, tenant_id: str, principal_id: str, *, organization_id: str,
        project_id: str | None, version_id: str | None,
    ) -> tuple[set[str], set[str]]: ...


def _scalar(value: Any) -> str | int | float | bool | None:
    if value is None or isinstance(value, (str, int, float, bool)):
        return value
    if isinstance(value, (date, datetime, time)):
        return value.isoformat()
    if isinstance(value, Decimal):
        return str(value)
    raise ValueError("El resultado contiene un valor no escalar.")


class AnalysisService:

    def __init__(
        self, *, authorization: AuthorizationService, store: AnalysisStore,
        policy: QueryPolicy | None = None, snapshot_ttl_seconds: int = 300,
        repository: AnalysisRepository | None = None,
        source_observer: Callable[[Principal, str, str, str], SourceObservation | None] | None = None,
    ) -> None:
        if not 1 <= snapshot_ttl_seconds <= 3600:
            raise ValueError("snapshot_ttl_seconds debe estar entre 1 y 3600.")
        self._authorization = authorization
        self._store = store
        self._planner = QueryPlanner(policy or QueryPolicy(
            default_limit=1000, max_limit=1000, require_non_empty_select=True,
        ))
        self._ttl = snapshot_ttl_seconds
        self._repository = repository
        self._source_observer = source_observer

    @property
    def persistence_enabled(self) -> bool:
        return self._repository is not None

    def plan_query(self, query: QuerySpec) -> QuerySpec:
        return self._planner.plan(query).query

    def _stored(self, principal: Principal, project_id: str, snapshot_id: str) -> StoredAnalysis:
        resource = self.authorize(principal, project_id)
        if self._repository is None:
            raise SanitizedServiceError("Analysis persistence is not configured.", status_code=503,
                                        error_code="ANALYSIS_PERSISTENCE_UNAVAILABLE")
        record = self._repository.get(principal, resource.project_id or "", snapshot_id)
        if (record.principal_id != principal.id or record.snapshot.tenant_id != principal.tenant_id
                or record.snapshot.project_id != resource.project_id
                or record.snapshot.snapshot_id != snapshot_id):
            raise AccessDeniedError()
        return record

    def get_snapshot(self, principal: Principal, project_id: str, snapshot_id: str) -> AnalysisSnapshot:
        snapshot = self._stored(principal, project_id, snapshot_id).snapshot
        self.validate_snapshot(principal, snapshot)
        return snapshot

    def replay(self, principal: Principal, project_id: str, snapshot_id: str) -> AnalysisSnapshot:
        record = self._stored(principal, project_id, snapshot_id)
        return self.run(principal, project_id, QuerySpec.from_dict(record.query),
                        version_id=record.snapshot.version_ref, replay_of=snapshot_id)

    def _policy_ref(self, principal: Principal, project_id: str, version_id: str) -> str:
        roles, grants = self._store.authorization_grants(
            principal.tenant_id, principal.id, organization_id=principal.tenant_id,
            project_id=project_id, version_id=version_id,
        )
        return analysis_checksum({"principal": principal.id, "roles": sorted(roles), "grants": sorted(grants),
                      "identity": {"tenant": principal.tenant_id, "issuer": principal.issuer,
                                   "email": principal.email},
                      "query_policy": self._planner.policy.to_dict()})

    def validate_snapshot(self, principal: Principal, snapshot: AnalysisSnapshot) -> None:
        if snapshot.tenant_id != principal.tenant_id or snapshot.expires_at <= datetime.now(UTC):
            raise AccessDeniedError()
        self.authorize(principal, snapshot.project_id, version_id=snapshot.version_ref)
        version = self._store.get_version(principal.tenant_id, snapshot.version_ref)
        if version.project_id != snapshot.project_id:
            raise AccessDeniedError()
        if self._policy_ref(principal, snapshot.project_id, snapshot.version_ref) != snapshot.policy_ref:
            raise AccessDeniedError()

    def authorize(self, principal: Principal, project_id: str, *, version_id: str | None = None) -> ResourceRef:
        if not isinstance(principal, Principal) or not project_id or not project_id.strip():
            raise AccessDeniedError()
        expiry = principal.expires_at
        if expiry.tzinfo is None:
            expiry = expiry.replace(tzinfo=UTC)
        if expiry <= datetime.now(UTC):
            raise AccessDeniedError()
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            raise AccessDeniedError()
        resource = ResourceRef(
            tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
            project_id=project_id.strip(), version_id=version_id,
        )
        self._authorization.authorize(principal, Permission.READ, resource)
        return resource

    def context(self, principal: Principal, project_id: str, *, version_id: str | None = None) -> dict[str, Any]:
        resource = self.authorize(principal, project_id, version_id=version_id)
        head = read_authoring_head(self._store, principal.tenant_id, resource.project_id or "")
        if version_id is not None and head.get("id") != version_id:
            raise ValueError("El contexto del agente requiere la versión head actual.")
        semantic = head.get("semantic")
        if not isinstance(semantic, dict):
            raise ValueError("No hay modelo semántico disponible.")
        return {"version_id": head["id"], "semantic_model": semantic}

    def run(
        self, principal: Principal, project_id: str, query: QuerySpec,
        *, version_id: str | None = None, replay_of: str | None = None,
    ) -> AnalysisSnapshot:
        resource = self.authorize(principal, project_id, version_id=version_id)
        if not isinstance(query, QuerySpec):
            raise TypeError("query requiere QuerySpec.")
        planned = self._planner.plan(query)
        if version_id is None:
            head = read_authoring_head(self._store, principal.tenant_id, resource.project_id or "")
            version_id = head["id"]
        if not isinstance(version_id, str) or not version_id.strip():
            raise ValueError("version_id es obligatorio.")
        version = self._store.get_version(principal.tenant_id, version_id)
        if version.project_id != resource.project_id:
            raise AccessDeniedError()
        self.authorize(principal, project_id, version_id=version_id)
        policy_ref = self._policy_ref(principal, resource.project_id or "", version_id)
        result = self._store.execute_query(
            principal.tenant_id, version_id, planned.query, principal=principal,
        )
        rows = tuple({key: _scalar(value) for key, value in row.items()} for row in result.rows)
        query_hash = analysis_checksum(planned.query.to_dict())
        source_ref = f"version:{version_id}/datasource:{planned.query.from_datasource}"
        content_hash = analysis_checksum({"columns": result.columns, "rows": rows})
        self.authorize(principal, project_id, version_id=version_id)
        if self._policy_ref(principal, resource.project_id or "", version_id) != policy_ref:
            raise AccessDeniedError()
        now = datetime.now(UTC)
        observation = (self._source_observer(principal, resource.project_id or "", version_id,
                                           planned.query.from_datasource)
                       if self._source_observer is not None else None)
        if observation is not None and (observation.checked_at > now
                or observation.version_id != version_id
                or observation.datasource != planned.query.from_datasource):
            raise ValueError("Atestación de origen inválida.")
        freshness = evaluate_freshness(observation, now)
        snapshot = AnalysisSnapshot(
            snapshot_id=str(uuid4()), tenant_id=principal.tenant_id,
            project_id=resource.project_id or "", query_hash=query_hash,
            version_ref=version_id, created_at=now,
            expires_at=(min(now + timedelta(seconds=self._ttl), observation.valid_until)
                        if freshness == "fresh" else now + timedelta(seconds=self._ttl)), source_refs=(source_ref,),
            policy_ref=policy_ref,
            columns=result.columns, rows=rows,
            evidence=(AnalysisEvidence(
                evidence_id=f"query:{query_hash[:16]}:{content_hash[:16]}", source_ref=source_ref,
                observed_at=now, content_hash=content_hash, query_ref=query_hash,
            ),),
            freshness=freshness,
            source_checked_at=observation.checked_at if observation else None,
            source_valid_until=observation.valid_until if observation else None,
            lineage_refs=(f"version:{version_id}", source_ref),
            policy_decisions=planned.applied,
        )
        if self._repository is not None:
            self._repository.save(principal, StoredAnalysis(principal_id=principal.id,
                query=planned.query.to_dict(), snapshot=snapshot, replay_of=replay_of))
        self.validate_snapshot(principal, snapshot)
        return snapshot
