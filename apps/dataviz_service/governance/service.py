
from __future__ import annotations

import json
import logging
from collections import defaultdict, deque
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    RequestContext,
    ResourceNotFoundError,
    SanitizedServiceError,
)
from apps.dataviz_service.governance.models import (
    AssetOwnership,
    AssetType,
    AuditEvent,
    AuditEventAction,
    CatalogItem,
    CertificationStatus,
    CertifiedMetric,
    GlossaryTerm,
    LineageEdge,
    LineageGraph,
    OwnerType,
)
from apps.dataviz_service.rust_ops_engine import boolean, dispatch, result_as

logger = logging.getLogger("dataviz_service.governance")


def _lineage_indices(item_id: str, edges: list[tuple[str, str]]) -> list[list]:
    incoming: dict[str, list[str]] = defaultdict(list)
    outgoing: dict[str, list[str]] = defaultdict(list)
    for source, target in edges:
        incoming[target].append(source)
        outgoing[source].append(target)

    def reachable(adjacency: dict[str, list[str]]) -> list[str]:
        visited = {item_id}
        queue = deque([item_id])
        ordered = []
        while queue:
            for neighbor in adjacency.get(queue.popleft(), ()):
                if neighbor not in visited:
                    visited.add(neighbor)
                    queue.append(neighbor)
                    ordered.append(neighbor)
        return ordered

    upstream = reachable(incoming)
    downstream = reachable(outgoing)
    nodes = dict.fromkeys([item_id, *upstream, *downstream])
    indices = [
        index for index, (source, target) in enumerate(edges)
        if source in nodes and target in nodes
    ]
    return [list(nodes), indices, upstream, downstream]


class G5NotAcceptedError(SanitizedServiceError):

    def __init__(
        self, message: str = "Gate 5 (G5) acceptance is required before governance operations."
    ) -> None:
        super().__init__(message, status_code=412, error_code="G5_NOT_ACCEPTED")


def verify_g5_acceptance(g5_path: str | Path = "Docs/swarm/nightly/g5_acceptance.json") -> bool:
    path = Path(g5_path)
    if not path.is_file():
        return False
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return data.get("status") == "accepted"
    except Exception as err:
        logger.warning(f"Failed to read G5 acceptance file at {g5_path}: {err}")
        return False


class GovernanceService:

    def __init__(
        self,
        g5_acceptance_path: str | Path = "Docs/swarm/nightly/g5_acceptance.json",
        require_g5: bool = True,
    ) -> None:
        if require_g5 and not verify_g5_acceptance(g5_acceptance_path):
            raise G5NotAcceptedError(
                f"G5 acceptance artifact at '{g5_acceptance_path}' not found or not accepted."
            )

        self._catalog: dict[str, dict[str, CatalogItem]] = {}
        self._lineage_edges: dict[str, dict[str, LineageEdge]] = {}
        self._glossary: dict[str, dict[str, GlossaryTerm]] = {}
        self._certified_metrics: dict[str, dict[str, CertifiedMetric]] = {}
        self._audit_log: dict[str, list[AuditEvent]] = {}

    def _validate_context_tenant(self, ctx: RequestContext, target_tenant_id: str) -> None:
        if ctx.tenant_id != target_tenant_id:
            raise AccessDeniedError("Cross-tenant access or operation is prohibited.")

    def _record_audit(
        self,
        tenant_id: str,
        actor_id: str,
        action: AuditEventAction,
        target_id: str,
        target_type: str,
        details: dict[str, Any],
    ) -> AuditEvent:
        event = AuditEvent(
            tenant_id=tenant_id,
            actor_id=actor_id,
            action=action,
            target_id=target_id,
            target_type=target_type,
            details=details,
        )
        if tenant_id not in self._audit_log:
            self._audit_log[tenant_id] = []
        self._audit_log[tenant_id].append(event)
        return event

    def register_catalog_item(
        self, ctx: RequestContext, item: CatalogItem, actor_id: str = "system"
    ) -> CatalogItem:
        self._validate_context_tenant(ctx, item.tenant_id)
        if ctx.tenant_id not in self._catalog:
            self._catalog[ctx.tenant_id] = {}

        self._catalog[ctx.tenant_id][item.id] = item
        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.ASSET_CREATED,
            target_id=item.id,
            target_type="catalog_item",
            details={"name": item.name, "asset_type": item.asset_type.value},
        )
        return item

    def get_catalog_item(self, ctx: RequestContext, item_id: str) -> CatalogItem:
        tenant_catalog = self._catalog.get(ctx.tenant_id, {})
        item = tenant_catalog.get(item_id)
        if not item:
            raise ResourceNotFoundError("catalog_item", item_id)
        return item

    def search_catalog(
        self, ctx: RequestContext, query: str, asset_type: AssetType | None = None
    ) -> list[CatalogItem]:
        tenant_catalog = self._catalog.get(ctx.tenant_id, {})
        q = query.strip().lower()
        results: list[CatalogItem] = []

        for item in tenant_catalog.values():
            if asset_type and item.asset_type != asset_type:
                continue
            if not q or (
                q in item.name.lower()
                or q in item.description.lower()
                or any(q in t.lower() for t in item.tags)
            ):
                results.append(item)

        return results

    def add_lineage_edge(
        self, ctx: RequestContext, edge: LineageEdge, actor_id: str = "system"
    ) -> LineageEdge:
        self._validate_context_tenant(ctx, edge.tenant_id)

        tenant_catalog = self._catalog.get(ctx.tenant_id, {})
        if edge.source_id not in tenant_catalog:
            raise ResourceNotFoundError("catalog_item (source)", edge.source_id)
        if edge.target_id not in tenant_catalog:
            raise ResourceNotFoundError("catalog_item (target)", edge.target_id)

        if ctx.tenant_id not in self._lineage_edges:
            self._lineage_edges[ctx.tenant_id] = {}

        self._lineage_edges[ctx.tenant_id][edge.id] = edge
        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.LINEAGE_LINKED,
            target_id=edge.id,
            target_type="lineage_edge",
            details={
                "source_id": edge.source_id,
                "target_id": edge.target_id,
                "relationship_type": edge.relationship_type,
            },
        )
        return edge

    def get_lineage(self, ctx: RequestContext, item_id: str) -> LineageGraph:
        root_item = self.get_catalog_item(ctx, item_id)
        tenant_catalog = self._catalog.get(ctx.tenant_id, {})
        edges = list(self._lineage_edges.get(ctx.tenant_id, {}).values())

        pairs = [(edge.source_id, edge.target_id) for edge in edges]
        node_ids, edge_indices, upstream_ids, downstream_ids = dispatch(
            "lineage",
            lambda: {"root": item_id, "edges": pairs},
            lambda: _lineage_indices(item_id, pairs),
            lambda value: result_as(value, list),
        )

        return LineageGraph(
            tenant_id=ctx.tenant_id,
            root_id=root_item.id,
            nodes=[tenant_catalog[nid] for nid in node_ids if nid in tenant_catalog],
            edges=[edges[result_as(index, int)] for index in edge_indices],
            upstream_ids=upstream_ids,
            downstream_ids=downstream_ids,
        )

    def create_glossary_term(
        self, ctx: RequestContext, term: GlossaryTerm, actor_id: str = "system"
    ) -> GlossaryTerm:
        self._validate_context_tenant(ctx, term.tenant_id)
        tenant_catalog = self._catalog.get(ctx.tenant_id, {})

        for asset_id in term.linked_asset_ids:
            if asset_id not in tenant_catalog:
                raise ResourceNotFoundError("catalog_item", asset_id)

        if ctx.tenant_id not in self._glossary:
            self._glossary[ctx.tenant_id] = {}

        self._glossary[ctx.tenant_id][term.id] = term
        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.GLOSSARY_TERM_CREATED,
            target_id=term.id,
            target_type="glossary_term",
            details={"name": term.name},
        )
        return term

    def search_glossary(self, ctx: RequestContext, query: str) -> list[GlossaryTerm]:
        tenant_glossary = self._glossary.get(ctx.tenant_id, {})
        q = query.strip().lower()
        results: list[GlossaryTerm] = []

        for term in tenant_glossary.values():
            if not q or (
                q in term.name.lower()
                or q in term.definition.lower()
                or any(q in syn.lower() for syn in term.synonyms)
            ):
                results.append(term)

        return results

    def assign_ownership(
        self,
        ctx: RequestContext,
        asset_id: str,
        owner_id: str,
        owner_type: OwnerType = OwnerType.USER,
        actor_id: str = "system",
    ) -> AssetOwnership:
        item = self.get_catalog_item(ctx, asset_id)

        updated_item = CatalogItem(
            id=item.id,
            tenant_id=item.tenant_id,
            name=item.name,
            asset_type=item.asset_type,
            description=item.description,
            owner_id=owner_id,
            tags=item.tags,
            metadata=item.metadata,
            created_at=item.created_at,
            updated_at=datetime.now(UTC),
        )
        self._catalog[ctx.tenant_id][asset_id] = updated_item

        ownership = AssetOwnership(
            asset_id=asset_id,
            tenant_id=ctx.tenant_id,
            owner_id=owner_id,
            owner_type=owner_type,
            assigned_by=actor_id,
            assigned_at=datetime.now(UTC),
        )

        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.OWNERSHIP_ASSIGNED,
            target_id=asset_id,
            target_type="catalog_item",
            details={"owner_id": owner_id, "owner_type": owner_type.value},
        )
        return ownership

    def register_certified_metric(
        self, ctx: RequestContext, metric: CertifiedMetric, actor_id: str = "system"
    ) -> CertifiedMetric:
        self._validate_context_tenant(ctx, metric.tenant_id)
        if metric.catalog_item_id:
            self.get_catalog_item(ctx, metric.catalog_item_id)

        if ctx.tenant_id not in self._certified_metrics:
            self._certified_metrics[ctx.tenant_id] = {}

        self._certified_metrics[ctx.tenant_id][metric.id] = metric
        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.ASSET_CREATED,
            target_id=metric.id,
            target_type="certified_metric",
            details={"metric_name": metric.metric_name, "status": metric.status.value},
        )
        return metric

    def certify_metric(
        self,
        ctx: RequestContext,
        metric_id: str,
        status: CertificationStatus,
        actor_id: str,
        reason: str | None = None,
    ) -> CertifiedMetric:
        tenant_metrics = self._certified_metrics.get(ctx.tenant_id, {})
        metric = tenant_metrics.get(metric_id)
        if not metric:
            raise ResourceNotFoundError("certified_metric", metric_id)

        certified = boolean(
            "certification", lambda: status == CertificationStatus.CERTIFIED, status=status,
        )
        updated_metric = CertifiedMetric(
            id=metric.id,
            tenant_id=metric.tenant_id,
            metric_name=metric.metric_name,
            expression=metric.expression,
            status=status,
            certified_by=actor_id
            if certified
            else metric.certified_by,
            certified_at=datetime.now(UTC)
            if certified
            else metric.certified_at,
            reason=reason or metric.reason,
            catalog_item_id=metric.catalog_item_id,
            created_at=metric.created_at,
            updated_at=datetime.now(UTC),
        )
        self._certified_metrics[ctx.tenant_id][metric_id] = updated_metric

        self._record_audit(
            tenant_id=ctx.tenant_id,
            actor_id=actor_id,
            action=AuditEventAction.METRIC_CERTIFIED,
            target_id=metric_id,
            target_type="certified_metric",
            details={"status": status.value, "certified_by": actor_id, "reason": reason},
        )
        return updated_metric

    def search_certified_metrics(self, ctx: RequestContext, query: str) -> list[CertifiedMetric]:
        tenant_metrics = self._certified_metrics.get(ctx.tenant_id, {})
        q = query.strip().lower()
        results: list[CertifiedMetric] = []

        for metric in tenant_metrics.values():
            if not q or (
                q in metric.metric_name.lower()
                or q in metric.expression.lower()
                or (metric.reason and q in metric.reason.lower())
            ):
                results.append(metric)

        return results

    def get_audit_events(
        self, ctx: RequestContext, target_id: str | None = None
    ) -> list[AuditEvent]:
        tenant_logs = self._audit_log.get(ctx.tenant_id, [])
        if target_id:
            return [e for e in tenant_logs if e.target_id == target_id]
        return list(tenant_logs)
