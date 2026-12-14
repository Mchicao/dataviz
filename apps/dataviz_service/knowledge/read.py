
from __future__ import annotations

from collections.abc import Callable
from datetime import UTC, datetime
from typing import Any, Protocol, cast

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    Permission,
    ResourceRef,
)
from apps.dataviz_service.security.identity import Principal
from core.contracts.knowledge import SCHEMA_VERSION, AssetKind, KnowledgeAsset

DEFAULT_LIST_LIMIT = 50
MAX_LIST_LIMIT = 100
MAX_LINEAGE_EDGES = 100
LINEAGE_DEPTH_LIMIT = 1


def _utc_now() -> datetime:
    return datetime.now(UTC)


class KnowledgeReadRepository(Protocol):

    def get_asset(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None: ...

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None: ...

    def list_assets(
        self,
        tenant_id: str,
        *,
        asset_kind: AssetKind | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> tuple[list[KnowledgeAsset], bool]: ...

    def describe_metric(self, tenant_id: str, metric_id: str) -> dict[str, Any]: ...


class ProjectVersionAuthority(Protocol):

    def get_version(self, tenant_id: str, version_id: str) -> Any: ...

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None: ...


class KnowledgeReadEnvelope(BaseModel):

    model_config = ConfigDict(frozen=True)

    schema_version: str = SCHEMA_VERSION
    as_of: datetime = Field(default_factory=_utc_now)
    tenant_id: str

    @field_validator("as_of")
    @classmethod
    def _as_of_aware(cls, value: datetime) -> datetime:
        offset = value.tzinfo.utcoffset(value) if value.tzinfo is not None else None
        if not runtime_bridge.boolean("read_timestamp", lambda: offset is not None, aware=offset is not None):
            raise ValueError("as_of must be timezone-aware (UTC)")
        return value

    @field_validator("tenant_id")
    @classmethod
    def _tenant_non_empty(cls, value: str) -> str:
        normalized = runtime_bridge.text("read_tenant", value.strip, tenant=value)
        if not normalized:
            raise ValueError("tenant_id must not be empty")
        return normalized


class AssetListEnvelope(KnowledgeReadEnvelope):

    asset_kind: AssetKind | None = None
    limit: int
    offset: int
    has_more: bool = False
    items: list[KnowledgeAsset] = Field(default_factory=list)


class AssetEnvelope(KnowledgeReadEnvelope):

    asset: KnowledgeAsset


class MetricEnvelope(KnowledgeReadEnvelope):

    metric: dict[str, Any]
    used_by: list[dict[str, Any]] = Field(default_factory=list)
    business_rules: list[dict[str, Any]] = Field(default_factory=list)
    insights: list[dict[str, Any]] = Field(default_factory=list)
    lineage_depth: int = LINEAGE_DEPTH_LIMIT
    lineage_truncated: bool = False


class KnowledgeReadService:

    def __init__(
        self,
        *,
        authorization: AuthorizationService,
        repository: KnowledgeReadRepository,
        project_authority: ProjectVersionAuthority | None = None,
    ) -> None:
        self._authorization = authorization
        self._repository = repository
        self._project_authority = project_authority

    def _authorize_read(
        self, principal: Principal, resource: ResourceRef, project_id: str | None
    ) -> str | None:
        if principal.tenant_id != resource.tenant_id:
            raise AccessDeniedError()
        effective_project = resource.project_id
        if effective_project is not None or resource.version_id is not None:
            if self._project_authority is None:
                raise AccessDeniedError()
            if resource.version_id is not None:
                try:
                    version = self._project_authority.get_version(resource.tenant_id, resource.version_id)
                except ResourceNotFoundError as exc:
                    raise AccessDeniedError() from exc
                owning_project = getattr(version, "project_id", None)
                if not owning_project or (effective_project is not None and effective_project != owning_project):
                    raise AccessDeniedError()
                effective_project = owning_project
        if project_id is not None and project_id != effective_project:
            raise AccessDeniedError()
        self._authorization.authorize(
            principal, Permission.READ, resource.model_copy(update={"project_id": effective_project})
        )
        return effective_project

    def _version_belongs_to_project(
        self, tenant_id: str, project_id: str, version_id: str | None,
        *, required_version_id: str | None = None,
    ) -> bool:
        if self._project_authority is None:
            raise AccessDeniedError()
        if not version_id:
            return False
        if required_version_id is not None and version_id != required_version_id:
            return False
        try:
            version = self._project_authority.get_version(tenant_id, version_id)
        except ResourceNotFoundError:
            return False
        return getattr(version, "project_id", None) == project_id

    def _scan_project_page(
        self,
        tenant_id: str,
        project_id: str,
        *,
        asset_kind: AssetKind | None,
        limit: int,
        offset: int,
        version_id: str | None = None,
    ) -> tuple[list[KnowledgeAsset], bool]:
        wanted = offset + limit + 1
        matches: list[KnowledgeAsset] = []
        version_projects: dict[str | None, bool] = {None: False, "": False}
        scan_offset = 0
        while len(matches) < wanted:
            items, has_more = self._repository.list_assets(
                tenant_id,
                asset_kind=asset_kind,
                limit=MAX_LIST_LIMIT,
                offset=scan_offset,
            )
            for asset in items:
                asset_version = self._repository.get_asset_version_ref(tenant_id, asset.asset_id)
                if asset_version not in version_projects:
                    version_projects[asset_version] = self._version_belongs_to_project(
                        tenant_id, project_id, asset_version, required_version_id=version_id,
                    )
                if version_projects[asset_version]:
                    matches.append(asset)
                    if len(matches) >= wanted:
                        break
            if len(matches) >= wanted or not has_more:
                break
            if not items:
                raise ValueError("knowledge pagination did not make progress")
            scan_offset += len(items)
        return matches[offset : offset + limit], len(matches) > offset + limit

    def list_assets(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        asset_kind: AssetKind | None = None,
        limit: int = DEFAULT_LIST_LIMIT,
        offset: int = 0,
        project_id: str | None = None,
    ) -> AssetListEnvelope:
        project_id = self._authorize_read(principal, resource, project_id)
        if asset_kind is not None and not isinstance(asset_kind, AssetKind):
            raise ValueError("asset_kind must be an AssetKind")
        limit = max(1, min(limit, MAX_LIST_LIMIT))
        if offset < 0:
            raise ValueError("offset must be non-negative")
        project_lister = cast(Callable[..., tuple[list[KnowledgeAsset], bool]] | None,
                              getattr(self._repository, "list_assets_for_project", None))
        scope_lister = cast(Callable[..., tuple[list[KnowledgeAsset], bool]] | None,
                            getattr(self._repository, "list_assets_for_scope", None))
        if project_id is not None and callable(scope_lister):
            items, has_more = scope_lister(
                resource.tenant_id, project_id, version_id=resource.version_id,
                asset_kind=asset_kind, limit=limit, offset=offset,
            )
        elif project_id is not None and resource.version_id is None and callable(project_lister):
            items, has_more = project_lister(resource.tenant_id, project_id,
                                           asset_kind=asset_kind, limit=limit, offset=offset)
        elif project_id is not None:
            items, has_more = self._scan_project_page(
                resource.tenant_id, project_id,
                asset_kind=asset_kind, limit=limit, offset=offset,
                version_id=resource.version_id,
            )
        else:
            items, has_more = self._repository.list_assets(
                resource.tenant_id,
                asset_kind=asset_kind,
                limit=limit,
                offset=offset,
            )
        return AssetListEnvelope(
            as_of=_utc_now(),
            tenant_id=resource.tenant_id,
            asset_kind=asset_kind,
            limit=limit,
            offset=offset,
            has_more=has_more,
            items=items,
        )

    def get_asset(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        asset_id: str,
        project_id: str | None = None,
    ) -> AssetEnvelope:
        project_id = self._authorize_read(principal, resource, project_id)
        if not asset_id or not asset_id.strip():
            raise ValueError("asset_id must not be empty")
        asset_id = asset_id.strip()
        asset = self._repository.get_asset(resource.tenant_id, asset_id)
        if asset is None:
            raise ResourceNotFoundError("asset", asset_id)
        if project_id is not None and not self._version_belongs_to_project(
            resource.tenant_id, project_id,
            self._repository.get_asset_version_ref(resource.tenant_id, asset_id),
            required_version_id=resource.version_id,
        ):
            raise ResourceNotFoundError("asset", asset_id)
        return AssetEnvelope(as_of=_utc_now(), tenant_id=resource.tenant_id, asset=asset)

    def get_metric(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        metric_id: str,
        project_id: str | None = None,
    ) -> MetricEnvelope:
        project_id = self._authorize_read(principal, resource, project_id)
        if not metric_id or not metric_id.strip():
            raise ValueError("metric_id must not be empty")
        metric_id = metric_id.strip()
        project_describer = cast(Callable[..., dict[str, Any]] | None,
                                 getattr(self._repository, "describe_metric_for_project", None))
        scope_describer = cast(Callable[..., dict[str, Any]] | None,
                               getattr(self._repository, "describe_metric_for_scope", None))
        scoped_lineage = callable(scope_describer) or (
            project_id is not None and resource.version_id is None and callable(project_describer)
        )
        try:
            if callable(scope_describer):
                detail = scope_describer(resource.tenant_id, metric_id, project_id=project_id,
                                         version_id=resource.version_id, lineage_limit=MAX_LINEAGE_EDGES + 1)
            elif project_id is not None and resource.version_id is None and callable(project_describer):
                detail = project_describer(resource.tenant_id, metric_id, project_id,
                                           lineage_limit=MAX_LINEAGE_EDGES + 1)
            else:
                detail = self._repository.describe_metric(resource.tenant_id, metric_id)
        except ValueError as exc:
            raise ResourceNotFoundError("metric", metric_id) from exc
        if project_id is not None:
            version_id = detail["metric"].get("canonical_version_id")
            if not isinstance(version_id, str) or not self._version_belongs_to_project(
                resource.tenant_id, project_id, version_id, required_version_id=resource.version_id,
            ):
                raise ResourceNotFoundError("metric", metric_id)
        used_by = detail.get("used_by", [])
        if not scoped_lineage:
            used_by = self._visible_metric_edges(resource.tenant_id, project_id, used_by,
                                                  version_id=resource.version_id)
        truncated = len(used_by) > MAX_LINEAGE_EDGES
        return MetricEnvelope(
            as_of=_utc_now(),
            tenant_id=resource.tenant_id,
            metric=detail["metric"],
            used_by=used_by[:MAX_LINEAGE_EDGES],
            business_rules=detail.get("business_rules", []),
            insights=detail.get("insights", []),
            lineage_depth=LINEAGE_DEPTH_LIMIT,
            lineage_truncated=truncated,
        )

    def _visible_metric_edges(
        self, tenant_id: str, project_id: str | None, edges: list[dict[str, Any]],
        *, version_id: str | None = None,
    ) -> list[dict[str, Any]]:
        matches = []
        asset_visibility: dict[str, bool] = {}
        asset_versions: dict[str, str | None] = {}
        version_projects: dict[str | None, bool] = {None: False, "": False}
        for edge in edges:
            asset_id = edge.get("from_asset_id")
            if not isinstance(asset_id, str):
                continue
            if asset_id not in asset_visibility:
                asset_visibility[asset_id] = self._repository.get_asset(tenant_id, asset_id) is not None
            if not asset_visibility[asset_id]:
                continue
            if project_id is not None:
                if asset_id not in asset_versions:
                    asset_versions[asset_id] = self._repository.get_asset_version_ref(tenant_id, asset_id)
                asset_version = asset_versions[asset_id]
                if asset_version not in version_projects:
                    version_projects[asset_version] = self._version_belongs_to_project(
                        tenant_id, project_id, asset_version, required_version_id=version_id,
                    )
                if not version_projects[asset_version]:
                    continue
            matches.append(edge)
            if len(matches) > MAX_LINEAGE_EDGES:
                break
        return matches
