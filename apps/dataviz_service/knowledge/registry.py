
from __future__ import annotations

import hashlib
import json
import sqlite3
import uuid
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import UTC, datetime

from apps.dataviz_service.rust_ops_engine import dispatch, result_as, text
from apps.dataviz_service.storage.knowledge_schema import apply_migrations
from core.contracts.connector import ExecutionMode, FreshnessPolicy
from core.contracts.knowledge import (
    PLACEHOLDER_EVIDENCE_HASHES,
    SCHEMA_VERSION,
    AssetKind,
    AssetState,
    KnowledgeAsset,
    LineageEdge,
    LineageEdgeKind,
    SourceBinding,
    check_asset_identity_coherence,
    check_edge_direction,
    natural_key_connector_id,
    validate_natural_key,
)
from core.contracts.provenance import OriginKind, ProvenanceRecord, sanitize_relative_path
from core.contracts.semantic_ir import SemanticModel
from core.contracts.source_ast import SourceAST

__all__ = [
    "KnowledgeRegistry",
    "RegistrationConflict",
]


class RegistrationConflict(ValueError):
    pass


def _utc_now() -> datetime:

    return datetime.now(UTC)


def _iso(value: datetime) -> str:

    return value.astimezone(UTC).isoformat()


def canonical_semantic_checksum(model: SemanticModel) -> str:
    canonical = model.to_json(indent=None)
    return text("semantic_checksum", lambda: hashlib.sha256(canonical.encode("utf-8")).hexdigest(),
                canonical=canonical)


def _deterministic_uuid(*parts: str) -> str:
    return text(
        "deterministic_uuid", lambda: str(uuid.uuid5(uuid.NAMESPACE_URL, "\x1f".join(parts))),
        parts=parts,
    )


def _predecessor_issue(source: str, target: str, edges: dict[str, list[str]]) -> list[str] | None:
    visited = {source}
    current = target
    while current not in visited:
        visited.add(current)
        predecessors = edges.get(current, [])
        if not predecessors:
            return None
        if len(predecessors) > 1:
            return ["ambiguous", current]
        current = predecessors[0]
    return ["cycle", current]

_ASSET_COLUMNS = (
    "schema_version, asset_id, tenant_id, asset_kind, natural_key, display_name,"
    " description, content_fingerprint, origin_kind, first_seen_at, last_seen_at,"
    " state, created_by"
)
_ASSET_INSERT = (
    "INSERT INTO knowledge_assets (schema_version, asset_id, tenant_id, asset_kind,"
    " natural_key, display_name, description, content_fingerprint, origin_kind,"
    " first_seen_at, last_seen_at, state, created_by)"
    " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
)
_BINDING_COLUMNS = (
    "schema_version, binding_id, tenant_id, dataset_asset_id, connection_asset_id,"
    " connector_id, capability_snapshot, credential_ref, mode, freshness_policy,"
    " created_at, created_by"
)
_EDGE_COLUMNS = (
    "schema_version, edge_id, tenant_id, from_asset_id, to_asset_id, edge_kind,"
    " observed_at, evidence_ref, supersedes_edge_id"
)


class KnowledgeRegistry:

    def __init__(self, connection: sqlite3.Connection) -> None:
        if connection.in_transaction:
            raise ValueError(
                "cannot construct KnowledgeRegistry over a connection with an"
                " open transaction: schema migrations commit internally and"
                " would clobber the caller's transaction; migrations must run"
                " outside a caller-owned transaction (commit or roll back"
                " first)"
            )
        self._conn = connection
        self._conn.execute("PRAGMA foreign_keys = ON")
        self._tx_depth = 0
        apply_migrations(self._conn)

    @contextmanager
    def _tx(self) -> Iterator[sqlite3.Connection]:
        outermost = self._tx_depth == 0
        pre_existing = outermost and self._conn.in_transaction
        self._conn.execute("SAVEPOINT kp_registry_tx")
        self._tx_depth += 1
        try:
            yield self._conn
        except Exception:
            self._tx_depth -= 1
            self._conn.execute("ROLLBACK TO kp_registry_tx")
            self._conn.execute("RELEASE kp_registry_tx")
            raise
        else:
            self._tx_depth -= 1
            self._conn.execute("RELEASE kp_registry_tx")
            if outermost and not pre_existing and self._conn.in_transaction:
                self._conn.commit()

    def register_asset(
        self,
        asset: KnowledgeAsset,
        *,
        actor: str,
    ) -> KnowledgeAsset:
        del actor
        validate_natural_key(asset.asset_kind, asset.natural_key)
        with self._tx():
            row = self._conn.execute(
                f"SELECT {_ASSET_COLUMNS} FROM knowledge_assets"
                " WHERE tenant_id = ? AND asset_kind = ? AND natural_key = ?",
                (asset.tenant_id, asset.asset_kind.value, asset.natural_key),
            ).fetchone()
            if row is not None:
                stored = _row_to_asset(row)
                self._assert_asset_replay_compatible(stored, asset)
                return stored
            check_asset_identity_coherence(
                asset_kind=asset.asset_kind,
                natural_key=asset.natural_key,
                origin_kind=asset.origin_kind,
                content_fingerprint=asset.content_fingerprint,
                first_seen_at=asset.first_seen_at,
                last_seen_at=asset.last_seen_at,
            )
            self._conn.execute(
                _ASSET_INSERT,
                (
                    SCHEMA_VERSION,
                    asset.asset_id,
                    asset.tenant_id,
                    asset.asset_kind.value,
                    asset.natural_key,
                    asset.display_name,
                    asset.description,
                    asset.content_fingerprint,
                    asset.origin_kind.value,
                    _iso(asset.first_seen_at),
                    _iso(asset.last_seen_at),
                    asset.state.value,
                    asset.created_by,
                ),
            )
            stored = self._row_by_asset_id(asset.tenant_id, asset.asset_id)
        assert stored is not None
        return stored

    @staticmethod
    def _assert_asset_replay_compatible(stored: KnowledgeAsset, incoming: KnowledgeAsset) -> None:
        if stored.content_fingerprint != incoming.content_fingerprint:
            raise RegistrationConflict(
                f"asset {incoming.natural_key!r} already registered with a"
                " different content_fingerprint"
                f" ({stored.content_fingerprint}); history is append-only"
            )
        if (
            stored.origin_kind != incoming.origin_kind
            and stored.asset_kind is not AssetKind.SEMANTIC_MODEL
        ):
            raise RegistrationConflict(
                f"asset {incoming.natural_key!r} already registered with"
                f" origin {stored.origin_kind.value!r}, got"
                f" {incoming.origin_kind.value!r}"
            )
        if stored.display_name != incoming.display_name:
            raise RegistrationConflict(
                f"asset {incoming.natural_key!r} already registered with"
                f" display_name {stored.display_name!r}, got"
                f" {incoming.display_name!r}"
            )
        if stored.description != incoming.description:
            raise RegistrationConflict(
                f"asset {incoming.natural_key!r} already registered with"
                f" description {stored.description!r}, got"
                f" {incoming.description!r}"
            )

    def _row_by_asset_id(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None:
        row = self._conn.execute(
            f"SELECT {_ASSET_COLUMNS} FROM knowledge_assets WHERE tenant_id = ? AND asset_id = ?",
            (tenant_id, asset_id),
        ).fetchone()
        return None if row is None else _row_to_asset(row)

    def get_asset(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None:
        return self._row_by_asset_id(tenant_id, asset_id)

    def register_source_artifact(
        self,
        *,
        provenance: ProvenanceRecord,
        tenant_id: str,
        display_name: str,
        asset_id: str | None = None,
        created_by: str,
        predecessor_asset_id: str | None = None,
    ) -> KnowledgeAsset:
        sanitize_relative_path(provenance.artifact_path)
        origin = OriginKind(provenance.origin)
        natural_key = f"{origin.value}:{provenance.artifact_hash}"
        surrogate = asset_id or _deterministic_uuid(tenant_id, "source_artifact", natural_key)
        now = _utc_now()
        asset = KnowledgeAsset(
            asset_id=surrogate,
            tenant_id=tenant_id,
            asset_kind=AssetKind.SOURCE_ARTIFACT,
            natural_key=natural_key,
            display_name=display_name,
            description=None,
            content_fingerprint=provenance.artifact_hash,
            origin_kind=origin,
            first_seen_at=now,
            last_seen_at=now,
            created_by=created_by,
        )
        if predecessor_asset_id is None:
            return self.register_asset(asset, actor=created_by)
        stored = self.register_assets_and_edges(
            assets=[asset],
            edges=[
                self.build_origin_of_edge(
                    tenant_id=tenant_id,
                    successor_asset_id=surrogate,
                    predecessor_asset_id=predecessor_asset_id,
                    observed_at=now,
                    evidence=asset.content_fingerprint,
                )
            ],
        )
        return stored[0]

    def register_semantic_model(
        self,
        *,
        model: SemanticModel,
        tenant_id: str,
        origin_kind: OriginKind,
        created_by: str,
        derived_from_asset_id: str | None = None,
        predecessor_asset_id: str | None = None,
        ir_checksum: str | None = None,
    ) -> KnowledgeAsset | tuple[KnowledgeAsset, LineageEdge | None]:
        computed = canonical_semantic_checksum(model)
        if ir_checksum is not None and ir_checksum != computed:
            raise ValueError(
                "ir_checksum does not match the canonical serialization of the"
                " supplied SemanticModel; refusing to trust a caller-provided"
                f" hash (computed {computed})"
            )
        natural_key = f"semantic:{computed}"
        surrogate = _deterministic_uuid(tenant_id, "semantic_model", natural_key)
        now = _utc_now()
        asset = KnowledgeAsset(
            asset_id=surrogate,
            tenant_id=tenant_id,
            asset_kind=AssetKind.SEMANTIC_MODEL,
            natural_key=natural_key,
            display_name=model.name,
            description=model.description or None,
            content_fingerprint=computed,
            origin_kind=origin_kind,
            first_seen_at=now,
            last_seen_at=now,
            created_by=created_by,
        )
        with self._tx():
            stored_asset = self.register_asset(asset, actor=created_by)
            edge: LineageEdge | None = None
            if derived_from_asset_id is not None:
                target = self.get_asset(tenant_id, derived_from_asset_id)
                if target is None or target.asset_kind is not AssetKind.SOURCE_ARTIFACT:
                    got = "missing asset" if target is None else target.asset_kind.value
                    raise ValueError(
                        "derived_from target must be a registered"
                        f" source_artifact asset in tenant {tenant_id!r}, got"
                        f" {got!r}"
                    )
                edge = self.register_lineage_edge(
                    self._derived_from_edge(
                        tenant_id=tenant_id,
                        from_asset_id=stored_asset.asset_id,
                        to_asset_id=derived_from_asset_id,
                        observed_at=now,
                        evidence=f"ir:{stored_asset.content_fingerprint}",
                    )
                )
            if predecessor_asset_id is not None:
                edge = self.register_lineage_edge(
                    self.build_origin_of_edge(
                        tenant_id=tenant_id,
                        successor_asset_id=stored_asset.asset_id,
                        predecessor_asset_id=predecessor_asset_id,
                        observed_at=now,
                        evidence=f"ir:{stored_asset.content_fingerprint}",
                    )
                )
        return (stored_asset, edge) if edge is not None else stored_asset

    def register_source_ast(
        self,
        ast: SourceAST,
        *,
        tenant_id: str,
        created_by: str,
        display_name: str | None = None,
    ) -> KnowledgeAsset:
        if ast.provenance is None:
            raise ValueError(
                "SourceAST.provenance is required to register a source artifact"
                " (sanitized path + SHA-256 + origin)"
            )
        return self.register_source_artifact(
            provenance=ast.provenance,
            tenant_id=tenant_id,
            display_name=display_name or ast.provenance.artifact_path,
            created_by=created_by,
        )

    @staticmethod
    def _binding_logical_key(
        tenant_id: str, dataset_asset_id: str, connection_asset_id: str
    ) -> str:
        return "\x1f".join(("binding", tenant_id, dataset_asset_id, connection_asset_id))

    @staticmethod
    def _assert_binding_connector_consistency(
        *,
        dataset_asset: KnowledgeAsset,
        connection_asset: KnowledgeAsset,
        binding: SourceBinding,
    ) -> None:
        for label, endpoint in (("connection", connection_asset), ("dataset", dataset_asset)):
            expected = natural_key_connector_id(endpoint.asset_kind, endpoint.natural_key)
            if expected is not None and binding.connector_id != expected:
                raise ValueError(
                    f"SourceBinding connector_id {binding.connector_id!r} does"
                    f" not match the {label} endpoint natural key connector"
                    f" prefix {expected!r}"
                )

    def register_source_binding(self, binding: SourceBinding) -> SourceBinding:
        dataset_asset = self.get_asset(binding.tenant_id, binding.dataset_asset_id)
        connection_asset = self.get_asset(binding.tenant_id, binding.connection_asset_id)
        for label, asset in (("dataset", dataset_asset), ("connection", connection_asset)):
            if asset is None:
                raise ValueError(
                    f"binding {binding.binding_id!r} references unknown {label} asset"
                    f" in tenant {binding.tenant_id!r}"
                )
        assert dataset_asset is not None and connection_asset is not None
        if dataset_asset.asset_kind not in (AssetKind.DATASET, AssetKind.SEMANTIC_MODEL):
            raise ValueError(
                "SourceBinding dataset endpoint must be a dataset or"
                f" semantic_model asset, got {dataset_asset.asset_kind.value!r}"
            )
        if connection_asset.asset_kind is not AssetKind.CONNECTION:
            raise ValueError(
                "SourceBinding connection endpoint must be a connection asset,"
                f" got {connection_asset.asset_kind.value!r}"
            )
        self._assert_binding_connector_consistency(
            dataset_asset=dataset_asset,
            connection_asset=connection_asset,
            binding=binding,
        )
        logical_id = _deterministic_uuid(
            self._binding_logical_key(
                binding.tenant_id, binding.dataset_asset_id, binding.connection_asset_id
            )
        )
        with self._tx():
            row = self._conn.execute(
                f"SELECT {_BINDING_COLUMNS} FROM knowledge_source_bindings"
                " WHERE tenant_id = ? AND binding_id = ?",
                (binding.tenant_id, logical_id),
            ).fetchone()
            if row is not None:
                stored = _row_to_binding(row)
                _assert_replay_equal(
                    _binding_payload(stored),
                    _binding_payload(binding),
                    f"source binding {binding.binding_id!r}",
                )
                return stored
            self._conn.execute(
                "INSERT INTO knowledge_source_bindings (schema_version, binding_id,"
                " tenant_id, dataset_asset_id, connection_asset_id, connector_id,"
                " capability_snapshot, credential_ref, mode, freshness_policy,"
                " created_at, created_by)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    SCHEMA_VERSION,
                    logical_id,
                    binding.tenant_id,
                    binding.dataset_asset_id,
                    binding.connection_asset_id,
                    binding.connector_id,
                    json.dumps(binding.capability_snapshot, sort_keys=True),
                    binding.credential_ref,
                    binding.mode.value,
                    (
                        None
                        if binding.freshness_policy is None
                        else json.dumps(
                            {"ttl_seconds": binding.freshness_policy.ttl_seconds},
                            sort_keys=True,
                        )
                    ),
                    _iso(binding.created_at),
                    binding.created_by,
                ),
            )
            stored = self._read_binding(binding.tenant_id, logical_id)
        assert stored is not None
        return stored

    def _read_binding(self, tenant_id: str, binding_id: str) -> SourceBinding | None:
        row = self._conn.execute(
            f"SELECT {_BINDING_COLUMNS} FROM knowledge_source_bindings"
            " WHERE tenant_id = ? AND binding_id = ?",
            (tenant_id, binding_id),
        ).fetchone()
        return None if row is None else _row_to_binding(row)

    def register_lineage_edge(self, edge: LineageEdge) -> LineageEdge:
        with self._tx():
            from_asset = self._assert_endpoints(edge)
            to_asset = self._assert_to_endpoint(edge)
            assert from_asset is not None and to_asset is not None
            check_edge_direction(edge.edge_kind, from_asset.asset_kind, to_asset.asset_kind)
            logical_id = self._edge_logical_id(edge)
            row = self._conn.execute(
                f"SELECT {_EDGE_COLUMNS} FROM knowledge_lineage_edges"
                " WHERE tenant_id = ? AND edge_id = ?",
                (edge.tenant_id, logical_id),
            ).fetchone()
            if row is not None:
                stored = _row_to_edge(row)
                if stored.evidence_ref != edge.evidence_ref:
                    raise RegistrationConflict(
                        f"lineage edge {logical_id!r} already registered with a"
                        " different evidence_ref; history is append-only"
                    )
                return stored
            self._validate_new_edge(edge, logical_id)
            self._conn.execute(
                "INSERT INTO knowledge_lineage_edges (schema_version, edge_id,"
                " tenant_id, from_asset_id, to_asset_id, edge_kind, observed_at,"
                " evidence_ref, supersedes_edge_id)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    SCHEMA_VERSION,
                    logical_id,
                    edge.tenant_id,
                    edge.from_asset_id,
                    edge.to_asset_id,
                    edge.edge_kind.value,
                    _iso(edge.observed_at),
                    edge.evidence_ref,
                    edge.supersedes_edge_id,
                ),
            )
            stored = self._read_edge(edge.tenant_id, logical_id)
        assert stored is not None
        return stored

    def _validate_new_edge(self, edge: LineageEdge, logical_id: str) -> None:
        self._assert_evidence_resolves(edge)
        if edge.supersedes_edge_id is not None:
            self._assert_supersedes_target(edge, logical_id)
        if edge.edge_kind is LineageEdgeKind.ORIGIN_OF:
            self._assert_single_current_predecessor(edge)
            self._assert_acyclic_current_predecessors(edge)

    def _assert_supersedes_target(self, edge: LineageEdge, logical_id: str) -> None:
        superseded = self._read_edge(edge.tenant_id, edge.supersedes_edge_id)
        if superseded is None:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} supersedes unknown edge"
                f" {edge.supersedes_edge_id!r} in tenant {edge.tenant_id!r}"
                " (cross-tenant supersedes targets are rejected)"
            )
        if superseded.edge_kind is not edge.edge_kind:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} supersedes an edge of a"
                f" different kind ({superseded.edge_kind.value!r}); corrections"
                " must stay within the same edge kind"
            )
        if superseded.from_asset_id != edge.from_asset_id:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} supersedes an edge with a"
                f" different from endpoint ({superseded.from_asset_id!r});"
                " corrections must advance the same successor asset"
            )
        fork = self._conn.execute(
            "SELECT 1 FROM knowledge_lineage_edges"
            " WHERE tenant_id = ? AND supersedes_edge_id = ? AND edge_id != ?"
            " LIMIT 1",
            (edge.tenant_id, edge.supersedes_edge_id, logical_id),
        ).fetchone()
        if fork is not None:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} forks history: superseded edge"
                f" {edge.supersedes_edge_id!r} is already superseded; only the"
                " current edge may be superseded"
            )

    def _assert_single_current_predecessor(self, edge: LineageEdge) -> None:
        rows = self._conn.execute(
            f"SELECT {_EDGE_COLUMNS} FROM knowledge_lineage_edges"
            " WHERE tenant_id = ? AND edge_kind = 'origin_of' AND from_asset_id = ?"
            " AND edge_id NOT IN (SELECT supersedes_edge_id FROM"
            " knowledge_lineage_edges WHERE tenant_id = ? AND"
            " supersedes_edge_id IS NOT NULL)",
            (edge.tenant_id, edge.from_asset_id, edge.tenant_id),
        ).fetchall()
        for row in rows:
            current = _row_to_edge(row)
            if (
                current.to_asset_id != edge.to_asset_id
                and edge.supersedes_edge_id != current.edge_id
            ):
                raise ValueError(
                    f"lineage edge {edge.edge_id!r}: asset"
                    f" {edge.from_asset_id!r} already has a current origin_of"
                    f" predecessor {current.to_asset_id!r} (edge"
                    f" {current.edge_id!r}); advancing to"
                    f" {edge.to_asset_id!r} requires supersedes_edge_id"
                    " targeting that current edge"
                )

    def _assert_acyclic_current_predecessors(self, edge: LineageEdge) -> None:
        rows = self._conn.execute(
            "WITH RECURSIVE current_edges(from_id, to_id) AS ("
            " SELECT from_asset_id, to_asset_id FROM knowledge_lineage_edges"
            " WHERE tenant_id = ? AND edge_kind = 'origin_of'"
            " AND edge_id NOT IN (SELECT supersedes_edge_id FROM knowledge_lineage_edges"
            " WHERE tenant_id = ? AND supersedes_edge_id IS NOT NULL)"
            "), successors(from_id, to_id) AS ("
            " SELECT from_id, min(to_id) FROM current_edges GROUP BY from_id HAVING count(*) = 1"
            "), reachable(id) AS ("
            " SELECT ? UNION SELECT to_id FROM successors JOIN reachable ON from_id = id"
            " WHERE id != ?"
            ") SELECT from_id, to_id FROM current_edges JOIN reachable ON from_id = id",
            (edge.tenant_id, edge.tenant_id, edge.to_asset_id, edge.from_asset_id),
        )
        edges: dict[str, list[str]] = {}
        for source, target in rows:
            edges.setdefault(source, []).append(target)
        issue = dispatch(
            "predecessor_issue",
            lambda: {"source": edge.from_asset_id, "target": edge.to_asset_id, "edges": edges},
            lambda: _predecessor_issue(edge.from_asset_id, edge.to_asset_id, edges),
            lambda value: result_as(value, list) if value is not None else None,
        )
        if issue is None:
            return
        kind, current_id = issue
        if kind == "cycle":
            raise ValueError(
                f"lineage edge {edge.edge_id!r} would create a cycle in"
                " the origin_of version graph"
            )
        raise ValueError(
            f"lineage edge {edge.edge_id!r}: asset {current_id!r} has"
            " an ambiguous current origin_of predecessor set;"
            " refusing to guess a version chain"
        )

    def _assert_evidence_resolves(self, edge: LineageEdge) -> None:
        evidence = edge.evidence_ref
        checksum = evidence[3:] if evidence.startswith("ir:") else evidence
        if checksum in PLACEHOLDER_EVIDENCE_HASHES:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} carries placeholder evidence"
                f" {evidence!r}; evidence must cite a real artifact or IR"
                " checksum"
            )
        if evidence.startswith("ir:"):
            row = self._conn.execute(
                "SELECT 1 FROM knowledge_assets WHERE tenant_id = ?"
                " AND asset_kind = 'semantic_model'"
                " AND (content_fingerprint = ? OR natural_key = ?) LIMIT 1",
                (edge.tenant_id, checksum, f"semantic:{checksum}"),
            ).fetchone()
            if row is None:
                raise ValueError(
                    f"lineage edge {edge.edge_id!r} carries ir evidence"
                    f" {evidence!r} that does not resolve to a"
                    " registered semantic_model in the same tenant; the registry"
                    " cannot reference an unknown IR"
                )
            return
        row = self._conn.execute(
            "SELECT 1 FROM knowledge_assets WHERE tenant_id = ?"
            " AND content_fingerprint = ? LIMIT 1",
            (edge.tenant_id, checksum),
        ).fetchone()
        if row is None:
            raise ValueError(
                f"lineage edge {edge.edge_id!r} carries evidence"
                f" {evidence!r} that does not resolve to a registered asset"
                " in the same tenant; lineage evidence must be grounded in a"
                " known artifact"
            )

    @staticmethod
    def _edge_logical_id(edge: LineageEdge) -> str:
        return _deterministic_uuid(
            "edge",
            edge.tenant_id,
            edge.edge_kind.value,
            edge.from_asset_id,
            edge.to_asset_id,
            edge.supersedes_edge_id or "",
        )

    def _read_edge(self, tenant_id: str, edge_id: str) -> LineageEdge | None:
        row = self._conn.execute(
            f"SELECT {_EDGE_COLUMNS} FROM knowledge_lineage_edges"
            " WHERE tenant_id = ? AND edge_id = ?",
            (tenant_id, edge_id),
        ).fetchone()
        return None if row is None else _row_to_edge(row)

    def _assert_endpoints(self, edge: LineageEdge) -> KnowledgeAsset | None:
        asset = self.get_asset(edge.tenant_id, edge.from_asset_id)
        if asset is None:
            raise ValueError(
                f"lineage edge {edge.edge_id!r}: from endpoint {edge.from_asset_id!r}"
                f" does not exist in tenant {edge.tenant_id!r} (cross-tenant"
                " or missing endpoints are rejected)"
            )
        return asset

    def _assert_to_endpoint(self, edge: LineageEdge) -> KnowledgeAsset | None:
        asset = self.get_asset(edge.tenant_id, edge.to_asset_id)
        if asset is None:
            raise ValueError(
                f"lineage edge {edge.edge_id!r}: to endpoint {edge.to_asset_id!r}"
                f" does not exist in tenant {edge.tenant_id!r} (cross-tenant"
                " or missing endpoints are rejected)"
            )
        return asset

    def _derived_from_edge(
        self,
        *,
        tenant_id: str,
        from_asset_id: str,
        to_asset_id: str,
        observed_at: datetime,
        evidence: str,
    ) -> LineageEdge:
        return LineageEdge(
            edge_id=_deterministic_uuid(
                "edge",
                tenant_id,
                LineageEdgeKind.DERIVED_FROM.value,
                from_asset_id,
                to_asset_id,
                "",
            ),
            tenant_id=tenant_id,
            from_asset_id=from_asset_id,
            to_asset_id=to_asset_id,
            edge_kind=LineageEdgeKind.DERIVED_FROM,
            observed_at=observed_at,
            evidence_ref=evidence,
        )

    def build_origin_of_edge(
        self,
        *,
        tenant_id: str,
        successor_asset_id: str,
        predecessor_asset_id: str,
        observed_at: datetime,
        evidence: str,
    ) -> LineageEdge:
        return LineageEdge(
            edge_id=_deterministic_uuid(
                "edge",
                tenant_id,
                LineageEdgeKind.ORIGIN_OF.value,
                successor_asset_id,
                predecessor_asset_id,
                "",
            ),
            tenant_id=tenant_id,
            from_asset_id=successor_asset_id,
            to_asset_id=predecessor_asset_id,
            edge_kind=LineageEdgeKind.ORIGIN_OF,
            observed_at=observed_at,
            evidence_ref=evidence,
        )

    def register_assets_and_edges(
        self,
        *,
        assets: list[KnowledgeAsset],
        edges: list[LineageEdge] | None = None,
    ) -> list[KnowledgeAsset]:
        edges = edges or []
        tenants = {asset.tenant_id for asset in assets} | {e.tenant_id for e in edges}
        if len(tenants) > 1:
            raise ValueError("cross-tenant registration is not allowed in one call")
        with self._tx():
            resolved_ids = self._resolve_input_asset_ids(assets)
            stored: list[KnowledgeAsset] = []
            for asset in assets:
                stored.append(self.register_asset(asset, actor=asset.created_by))
            edge_id_remap: dict[str, str] = {}
            for edge in edges:
                remapped = edge.model_copy(
                    update={
                        "from_asset_id": resolved_ids.get(edge.from_asset_id, edge.from_asset_id),
                        "to_asset_id": resolved_ids.get(edge.to_asset_id, edge.to_asset_id),
                    }
                )
                if (
                    remapped.supersedes_edge_id is not None
                    and remapped.supersedes_edge_id in edge_id_remap
                ):
                    remapped = remapped.model_copy(
                        update={"supersedes_edge_id": edge_id_remap[remapped.supersedes_edge_id]}
                    )
                canonical = self._edge_logical_id(remapped)
                prior = edge_id_remap.get(edge.edge_id)
                if prior is not None and prior != canonical:
                    raise ValueError(
                        "ambiguous supersedes remap: input edges share caller"
                        f" edge_id {edge.edge_id!r} but resolve to different"
                        " canonical edges; refusing to guess which one is"
                        " superseded"
                    )
                edge_id_remap[edge.edge_id] = canonical
                self.register_lineage_edge(remapped)
        return stored

    def _resolve_input_asset_ids(self, assets: list[KnowledgeAsset]) -> dict[str, str]:
        resolved: dict[str, str] = {}
        batch_natural: dict[tuple[str, str, str], str] = {}
        claimed_identity: dict[str, tuple[str, str, str]] = {}
        for asset in assets:
            identity = (asset.tenant_id, asset.asset_kind.value, asset.natural_key)
            canonical = batch_natural.get(identity)
            if canonical is None:
                row = self._conn.execute(
                    "SELECT asset_id FROM knowledge_assets"
                    " WHERE tenant_id = ? AND asset_kind = ? AND natural_key = ?",
                    (asset.tenant_id, asset.asset_kind.value, asset.natural_key),
                ).fetchone()
                canonical = row[0] if row is not None else asset.asset_id
                batch_natural[identity] = canonical
            prior = claimed_identity.get(asset.asset_id)
            if prior is not None and prior != identity:
                raise ValueError(
                    "ambiguous duplicate registration: input assets"
                    f" {prior[2]!r} and {asset.natural_key!r} both resolve to"
                    f" stored asset {asset.asset_id!r} with conflicting logical"
                    " identity (tenant/kind/natural key)"
                )
            claimed_identity[asset.asset_id] = identity
            resolved[asset.asset_id] = canonical
        return resolved


def _row_to_asset(row: tuple) -> KnowledgeAsset:
    return KnowledgeAsset(
        schema_version=row[0],
        asset_id=row[1],
        tenant_id=row[2],
        asset_kind=AssetKind(row[3]),
        natural_key=row[4],
        display_name=row[5],
        description=row[6],
        content_fingerprint=row[7],
        origin_kind=OriginKind(row[8]),
        first_seen_at=datetime.fromisoformat(row[9]),
        last_seen_at=datetime.fromisoformat(row[10]),
        state=AssetState(row[11]),
        created_by=row[12],
    )


def _row_to_binding(row: tuple) -> SourceBinding:
    freshness_raw = row[9]
    return SourceBinding(
        schema_version=row[0],
        binding_id=row[1],
        tenant_id=row[2],
        dataset_asset_id=row[3],
        connection_asset_id=row[4],
        connector_id=row[5],
        capability_snapshot=json.loads(row[6]),
        credential_ref=row[7],
        mode=ExecutionMode(row[8]),
        freshness_policy=(
            None if freshness_raw is None else FreshnessPolicy(**json.loads(freshness_raw))
        ),
        created_at=datetime.fromisoformat(row[10]),
        created_by=row[11],
    )


def _row_to_edge(row: tuple) -> LineageEdge:
    return LineageEdge(
        schema_version=row[0],
        edge_id=row[1],
        tenant_id=row[2],
        from_asset_id=row[3],
        to_asset_id=row[4],
        edge_kind=LineageEdgeKind(row[5]),
        observed_at=datetime.fromisoformat(row[6]),
        evidence_ref=row[7],
        supersedes_edge_id=row[8],
    )


def _binding_payload(binding: SourceBinding) -> dict:
    return binding.model_dump(exclude={"schema_version", "binding_id", "created_at", "created_by"})


def _assert_replay_equal(stored: dict, incoming: dict, label: str) -> None:
    differing = sorted(key for key in stored if stored[key] != incoming.get(key))
    if differing:
        raise RegistrationConflict(
            f"{label} already registered with a different payload"
            f" (differing fields: {differing}); history is append-only"
        )
