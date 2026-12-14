
from __future__ import annotations

import hashlib
import json
import logging
import math
import os
import secrets
import time
from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import asdict, dataclass, field, replace
from datetime import date, datetime, timedelta
from decimal import Decimal, InvalidOperation
from functools import cache, wraps
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal, Protocol

import psycopg2
from psycopg2.errors import ForeignKeyViolation, UniqueViolation
from psycopg2.extensions import STATUS_READY
from psycopg2.extras import Json, RealDictCursor
from psycopg2.pool import ThreadedConnectionPool

from apps.dataviz_service.agent_tools.proposal import (
    Proposal,
    proposal_identity_payload,
    proposal_sha256,
)
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    Job,
    JobStatus,
    Project,
    ResourceNotFoundError,
    SanitizedServiceError,
    Tenant,
    Version,
)
from apps.dataviz_service.governance.publication import (
    ApprovalRecord,
    PublicationApprovalError,
    PublicationCandidate,
    PublicationConflictError,
    PublicationKind,
    PublicationRecord,
    PublicationSnapshot,
    publication_data_evidence,
    publication_diff_sha256,
    publication_schema_sha256,
    publication_version_checksum,
    publication_version_diff_payload,
    publication_version_payload,
)
from apps.dataviz_service.platform.contracts import QuotaExceededError
from apps.dataviz_service.runtime import relative_dates
from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    QueryDeadlineExceededError,
    QueryResultTooLargeError,
    UnsupportedQueryError,
    window_rows,
    windowed,
)
from apps.dataviz_service.runtime.errors import (
    QueryInputTooLargeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.materializer import (
    DashboardSnapshotReads,
    RuntimeMaterializationChangedError,
    materialize_runtime_results,
    validate_runtime_rls_identity,
)
from apps.dataviz_service.runtime.query_planner import sort_by_outputs
from apps.dataviz_service.runtime.relationship_keys import check_key_schemas
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    ROLE_PERMISSIONS,
    Role,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.pool import WaitingConnectionPool
from core.authoring import rust_engine
from core.authoring.custom_visual_cost import estimate_presentation_operations
from core.authoring.interaction_operations import (
    InteractionOperation,
    _materialize_interactions_python,
)
from core.authoring.operations import Operation, _materialize_python
from core.authoring.presentation_operations import (
    PresentationOperation,
    _materialize_presentation_python,
)
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan, resolve_entity_field
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.permissions import Permission
from core.contracts.presentation_ir import PresentationIR
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import SemanticModel

if TYPE_CHECKING:
    from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
    from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, PreparedSnapshot
    from apps.dataviz_service.tabular.postgres import PostgresSourceDirectory

_MIGRATIONS = Path(__file__).with_name("migrations")
_MIGRATION_HASH_COMPATIBILITY: dict[str, Any] = json.loads(
    (_MIGRATIONS / "source_compatibility.json").read_text(encoding="utf-8")
)
_MIGRATION_LOCK_NAME = "dataviz_schema_migrations"
_lifecycle_logger = logging.getLogger("dataviz_service.storage.lifecycle")
_publication_connection: ContextVar[tuple[object, str, Any] | None] = ContextVar(
    "dataviz_publication_connection", default=None)
_collection_connection: ContextVar[tuple[object, str, Any] | None] = ContextVar(
    "dataviz_collection_connection", default=None)
_shared_lifecycle_connection: ContextVar[tuple[object, str, Any] | None] = ContextVar(
    "dataviz_shared_lifecycle_connection", default=None)
_reuse_transaction_for_import: ContextVar[tuple[object, str] | None] = ContextVar(
    "dataviz_reuse_transaction_for_import", default=None)


@dataclass
class _LifecycleCompletion:
    finished: bool = False


def _lifecycle_seconds(name: str, default: float | None = None) -> float | None:
    raw = os.environ.get(name)
    value = default if raw is None else float(raw)
    if value is not None and (not math.isfinite(value) or value < 1):
        raise ValueError(f"{name} must be finite and >= 1")
    return value


def _lifecycle_operation(method):
    @wraps(method)
    def protected(self, tenant_id, *args, **kwargs):
        publication_version = None
        if method.__name__ != "execute_query":
            publication_version = kwargs.get("version_id") or args[0]
        completion = _LifecycleCompletion()
        with self.lifecycle_lease(tenant_id, publication_version=publication_version,
                                  completion=completion):
            result = method(self, tenant_id, *args, **kwargs)
            completion.finished = method.__name__ in {"materialize_version", "complete_version_job"}
            return result
    return protected


def _job_input_sha256(value: Mapping[str, Any]) -> str:
    def encode(item: Any) -> list[Any]:
        if item is None:
            return ["null"]
        if isinstance(item, str):
            return ["string", item]
        if isinstance(item, (bool, int)):
            return ["number", str(int(item)), "1"]
        if isinstance(item, float):
            if not math.isfinite(item):
                raise ValueError("Job input fingerprint requires finite JSON numbers")
            numerator, denominator = item.as_integer_ratio()
            return ["number", str(numerator), str(denominator)]
        if isinstance(item, list):
            return ["array", [encode(element) for element in item]]
        if isinstance(item, Mapping):
            if any(not isinstance(key, str) for key in item):
                raise TypeError("Job input fingerprint requires string object keys")
            return ["object", [[key, encode(item[key])] for key in sorted(item)]]
        raise TypeError("Job input fingerprint requires JSON values")

    encoded = json.dumps(["dataviz.job-input.v1", encode(value)], ensure_ascii=False,
                         separators=(",", ":"), allow_nan=False).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _retained_proposal_payload(row: Mapping[str, Any]) -> dict[str, Any] | None:
    payload = row["proposal_payload"]
    if not isinstance(payload, Mapping) or not isinstance(payload.get("identity"), Mapping):
        return None
    identity = payload["identity"]
    required = {"proposal_id", "proposal_type", "tenant_id", "project_id", "doc_id",
                "base_version", "base_checksum", "head_checksum", "candidate_checksum",
                "author", "message", "semantic_ops", "presentation_ops", "interaction_ops"}
    if not required <= identity.keys():
        return None
    for key in ("proposal_id", "proposal_type", "tenant_id", "project_id", "doc_id", "author"):
        if not isinstance(identity[key], str) or not identity[key].strip() or identity[key] != row[key]:
            return None
    if (identity["proposal_type"] != "authoring"
            or type(identity["base_version"]) is not int or identity["base_version"] < 1
            or identity["base_version"] != row["base_version"]
            or not isinstance(identity["message"], str)
            or ("origin" in identity and identity["origin"] != "native_agent")):
        return None
    for key in ("base_checksum", "head_checksum", "candidate_checksum"):
        checksum = identity[key]
        if (not isinstance(checksum, str) or len(checksum) != 64
                or any(character not in "0123456789abcdef" for character in checksum)):
            return None
    if (identity["base_checksum"] != row["base_checksum"]
            or identity["head_checksum"] != row["head_checksum"]
            or identity["candidate_checksum"] != payload.get("candidate_checksum")):
        return None
    for key in ("semantic_ops", "presentation_ops", "interaction_ops"):
        if not isinstance(identity[key], list) or any(not isinstance(op, Mapping) for op in identity[key]):
            return None
    try:
        canonical = json.dumps(identity, ensure_ascii=False, sort_keys=True,
                               separators=(",", ":"), allow_nan=False).encode("utf-8")
    except (TypeError, ValueError):
        return None
    if hashlib.sha256(canonical).hexdigest() != row["proposal_sha256"]:
        return None
    return {key: value for key, value in payload.items() if key != "candidate"}


def _migration_manifest() -> dict[int, str]:
    manifest: dict[int, str] = {}
    for path in sorted(_MIGRATIONS.glob("[0-9][0-9][0-9][0-9]_*.sql")):
        version = int(path.name[:4])
        if version in manifest:
            raise RuntimeError(f"duplicate migration version {version:04d}")
        manifest[version] = hashlib.sha256(path.read_text(encoding="utf-8").encode("utf-8")).hexdigest()
    return manifest


def _migration_digest_matches(version: int, digest: str | None, expected: str) -> bool:
    if digest == expected:
        return True
    compatible = _MIGRATION_HASH_COMPATIBILITY.get(str(version))
    return bool(
        compatible
        and compatible["source_sha256"] == expected
        and digest in compatible["legacy_sha256"]
    )


DEFAULT_MAX_QUERY_ROWS = 10_000
QUERY_BATCH_LIMIT = 32


class PrivilegedDatabaseRoleError(RuntimeError):
    pass


def _validate_cross_ir_consistency(
    semantic: SemanticModel,
    presentation: PresentationIR,
    interaction: InteractionIR,
) -> None:
    if presentation.doc_id != interaction.doc_id:
        raise PublicationConflictError(
            "PresentationIR and InteractionIR belong to different documents."
        )
    pres_page_map = {p.page_id: p for p in presentation.pages}
    inter_page_ids = {p.page_id for p in interaction.pages}
    orphan_pages = inter_page_ids - set(pres_page_map.keys())
    if orphan_pages:
        raise ValueError(
            f"InteractionIR references nonexistent presentation page(s): {sorted(orphan_pages)}"
        )
    for inter_page in interaction.pages:
        pres_page = pres_page_map[inter_page.page_id]
        page_visual_ids = {v.visual_id for v in pres_page.visuals}
        for f in inter_page.filters:
            orphan_v = set(f.target_visual_ids) - page_visual_ids
            if orphan_v:
                raise ValueError(
                    f"Filter {f.filter_id!r} references nonexistent visual(s): {sorted(orphan_v)}"
                )
        for cf in inter_page.cross_filters:
            if cf.source_visual_id not in page_visual_ids:
                raise ValueError(
                    f"Cross filter references nonexistent source visual {cf.source_visual_id!r}"
                )
            orphan_cv = set(cf.target_visual_ids) - page_visual_ids
            if orphan_cv:
                raise ValueError(
                    f"Cross filter references nonexistent target visual(s): {sorted(orphan_cv)}"
                )
        for d in inter_page.drills:
            if d.target_visual_id not in page_visual_ids:
                raise ValueError(
                    f"Drill references nonexistent target visual {d.target_visual_id!r}"
                )
            if d.drill_through_page_id and d.drill_through_page_id not in pres_page_map:
                raise ValueError(
                    f"Drill references nonexistent drill_through_page_id {d.drill_through_page_id!r}"
                )
        for t in inter_page.tooltips:
            if t.source_visual_id not in page_visual_ids:
                raise ValueError(
                    f"Tooltip references nonexistent source visual {t.source_visual_id!r}"
                )

    metric_names = {m.name for m in semantic.metrics}
    parameter_names = {p.name for p in semantic.parameters}
    if metric_names or parameter_names or any(e.fields for e in semantic.entities):
        for page in presentation.pages:
            for visual in page.visuals:
                for binding in visual.bindings:
                    if not binding.field_name or binding.field_name in metric_names \
                            or binding.field_name in parameter_names:
                        continue
                    try:
                        resolve_entity_field(semantic, binding.field_name)
                    except ValueError as exc:
                        raise ValueError(
                            f"Visual {visual.visual_id!r} references nonexistent semantic field or metric {binding.field_name!r}"
                        ) from exc


def _materialize_candidate_python(
    semantic: SemanticModel,
    presentation: PresentationIR,
    interaction: InteractionIR,
    semantic_ops: list[Operation],
    presentation_ops: list[PresentationOperation],
    interaction_ops: list[InteractionOperation],
) -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    return (
        _materialize_python(semantic, list(semantic_ops)),
        _materialize_presentation_python(presentation, list(presentation_ops)),
        _materialize_interactions_python(interaction, list(interaction_ops)),
    )


def _candidate_fingerprint(
    result: tuple[SemanticModel, PresentationIR | None, InteractionIR | None],
) -> list[str | None]:
    return [None if doc is None else rust_engine.model_fingerprint(doc) for doc in result]


def _materialize_authoring_candidate(
    semantic: SemanticModel,
    presentation: PresentationIR,
    interaction: InteractionIR,
    semantic_ops: list[Operation],
    presentation_ops: list[PresentationOperation],
    interaction_ops: list[InteractionOperation],
) -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    def native() -> tuple[SemanticModel, PresentationIR, InteractionIR]:
        model, new_presentation, new_interaction = rust_engine.materialize_batch(
            semantic, presentation, interaction,
            list(semantic_ops), list(presentation_ops), list(interaction_ops),
        )
        if new_presentation is None or new_interaction is None:
            raise rust_engine.SemanticAuthoringEngineError("unverified_response")
        return model, new_presentation, new_interaction

    return rust_engine.dispatch(
        "materialize_batch",
        lambda: _materialize_candidate_python(
            semantic, presentation, interaction,
            semantic_ops, presentation_ops, interaction_ops,
        ),
        native,
        _candidate_fingerprint,
        len(semantic_ops) + len(presentation_ops) + len(interaction_ops),
    )


def _publication_ir_payload(
    semantic_raw: Any, presentation_raw: Any, interaction_raw: Any
) -> tuple[dict[str, Any], str]:
    _, payload, checksum = _canonical_ir_snapshot(semantic_raw, presentation_raw, interaction_raw)
    return payload, checksum


def _canonical_ir_snapshot(
    semantic_raw: Any, presentation_raw: Any, interaction_raw: Any,
) -> tuple[SemanticModel, dict[str, Any], str]:
    if not all(isinstance(value, Mapping) for value in (semantic_raw, presentation_raw, interaction_raw)):
        raise PublicationConflictError(
            "The target version does not contain a complete canonical three-IR snapshot."
        )
    try:
        semantic = SemanticModel.from_dict(semantic_raw)
        presentation = PresentationIR.from_dict(presentation_raw)
        interaction = InteractionIR.from_dict(interaction_raw)
    except (KeyError, TypeError, ValueError) as exc:
        raise PublicationConflictError(
            "The target version contains an invalid canonical IR snapshot."
        ) from exc
    try:
        _validate_cross_ir_consistency(semantic, presentation, interaction)
    except (PublicationConflictError, ValueError) as exc:
        raise PublicationConflictError(
            f"Canonical IR cross-references are inconsistent: {exc}"
        ) from exc
    payload = publication_version_payload(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    checksum = publication_version_checksum(
        payload["semantic"], payload["presentation"], payload["interaction"]
    )
    return semantic, payload, checksum


def _publication_data_evidence(
    tenant_id: str,
    dataset_binding_sha256: str | None,
    has_legacy_data: bool,
    rows: list[Mapping[str, Any]],
) -> dict[str, Any]:
    from apps.dataviz_service.storage.snapshots import canonical_json, manifest_from_dict

    if dataset_binding_sha256 is None:
        if rows:
            raise PublicationConflictError("Version data bindings exist without a binding digest.")
        return publication_data_evidence(
            dataset_binding_sha256=None, has_legacy_data=bool(has_legacy_data), sources=()
        )
    ordered = sorted(rows, key=lambda row: row["datasource"])
    identity = [[row["datasource"], row["manifest_sha256"], row["dataset_name"]] for row in ordered]
    if hashlib.sha256(canonical_json(identity)).hexdigest() != dataset_binding_sha256:
        raise PublicationConflictError("Version dataset binding digest mismatch.")
    sources: list[dict[str, Any]] = []
    try:
        for row in ordered:
            if row["manifest"] is None:
                raise ValueError("Bound snapshot manifest is missing")
            manifest = manifest_from_dict(row["manifest"])
            if manifest.tenant_id != tenant_id or manifest.datasource != row["datasource"]:
                raise ValueError("Snapshot binding identity mismatch")
            if hashlib.sha256(canonical_json(asdict(manifest))).hexdigest() != row["manifest_sha256"]:
                raise ValueError("Snapshot manifest digest mismatch")
            if (row["logical_content_sha256"], row["total_rows"]) != (
                    manifest.logical_content_sha256, manifest.total_rows):
                raise ValueError("Snapshot catalog columns disagree with the manifest")
            sources.append({
                "datasource": row["datasource"],
                "dataset_name": row["dataset_name"],
                "manifest_sha256": row["manifest_sha256"],
                "logical_content_sha256": manifest.logical_content_sha256,
                "total_rows": manifest.total_rows,
                "schema_sha256": publication_schema_sha256([asdict(f) for f in manifest.schema]),
            })
        return publication_data_evidence(
            dataset_binding_sha256=dataset_binding_sha256,
            has_legacy_data=bool(has_legacy_data),
            sources=sources,
        )
    except (KeyError, TypeError, ValueError) as exc:
        raise PublicationConflictError(
            "Version dataset binding evidence is invalid or inconsistent."
        ) from exc


def _derived_authoring_runtime(semantic: SemanticModel, presentation: PresentationIR,
                              interaction: InteractionIR, datasets: Any) -> tuple[dict[str, Any], Any]:
    plan_dict = DataVIZRenderPlanCompiler().compile(semantic, presentation, interaction).body
    if not datasets or semantic.rls_intents:
        return plan_dict, None
    try:
        results = materialize_runtime_results(RenderPlan.from_dict(plan_dict), semantic,
                                              _deserialize_datasets(datasets))
    except RuntimeMaterializationError:
        results = None
    return plan_dict, results


def _candidate_identity(candidate: PublicationCandidate) -> tuple[Any, ...]:
    return (
        candidate.tenant_id,
        candidate.organization_id,
        candidate.project_id,
        candidate.target_version,
        candidate.expected_published_version,
        candidate.kind.value,
        candidate.target_checksum,
        candidate.diff_sha256,
        candidate.requested_by,
    )


def _authoring_request_sha256(
    *,
    project_id: str,
    base_version: int,
    base_checksum: str,
    semantic_ops: list[Operation],
    presentation_ops: list[PresentationOperation],
    interaction_ops: list[InteractionOperation],
    message: str,
    applied_proposal_id: str | None = None,
) -> str:
    payload = {
        "project_id": project_id,
        "base_version": base_version,
        "base_checksum": base_checksum,
        "semantic_ops": [operation.to_dict() for operation in semantic_ops],
        "presentation_ops": [operation.to_dict() for operation in presentation_ops],
        "interaction_ops": [operation.to_dict() for operation in interaction_ops],
        "message": message,
    }
    if applied_proposal_id is not None:
        payload["applied_proposal_id"] = applied_proposal_id
    canonical = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def _authoring_rollback_request_sha256(
    *,
    project_id: str,
    base_version: int,
    base_checksum: str,
    target_version: int,
    message: str,
) -> str:
    payload = {
        "action": "rollback",
        "project_id": project_id,
        "base_version": base_version,
        "base_checksum": base_checksum,
        "target_version": target_version,
        "message": message,
    }
    canonical = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def _load_semantic_model_for_analytics(
    row: Mapping[str, Any], principal: Principal | None = None,
) -> SemanticModel | None:
    raw_model = row["semantic_model"]
    if raw_model is None:
        return None
    model = _validate_persisted_canonical_triple(row)
    if model is None:
        if not isinstance(raw_model, Mapping):
            raise RuntimeMaterializationError("Persisted semantic model is invalid.")
        try:
            model = SemanticModel.from_dict(raw_model)
        except (KeyError, TypeError, ValueError) as exc:
            raise RuntimeMaterializationError("Persisted semantic model is invalid.") from exc
    if model.rls_intents and principal is None:
        raise SemanticRLSUnavailableError(
            "Semantic row-level security requires an authenticated principal."
        )
    return model


def _validate_persisted_canonical_triple(row: Mapping[str, Any]) -> SemanticModel | None:
    if row["semantic_model"] is None:
        return None
    if row["presentation_ir"] is None or row["interaction_ir"] is None:
        return None
    model, _, checksum = _canonical_ir_snapshot(
        row["semantic_model"], row["presentation_ir"], row["interaction_ir"]
    )
    if checksum != row["checksum"]:
        raise RuntimeMaterializationError(
            "Persisted canonical version checksum does not match its three-IR content."
        )
    return model


def _dashboard_version_identity(row: Mapping[str, Any]) -> str:
    return json.dumps((row["checksum"], row.get("dataset_binding_sha256"), row["semantic_model"],
                       row["presentation_ir"], row["interaction_ir"]), separators=(",", ":"))


def _viewer_plan(plan: Any, interaction: Any) -> Any:
    if not isinstance(plan, Mapping) or not isinstance(interaction, Mapping):
        return plan
    metadata = plan.get("metadata", {})
    if not isinstance(metadata, Mapping) or "interaction_ir" in metadata:
        return plan
    pages = []
    for page in interaction.get("pages", ()):
        navigations = [
            {key: action.get(key) for key in ("kind", "trigger_source_id", "target_page_id")}
            for action in page.get("navigations", ()) if action.get("kind") in {"back", "page_nav", "bookmark"}
        ]
        drills = [
            {key: drill.get(key) for key in (
                "target_visual_id", "hierarchy_levels", "drill_through_page_id", "allow_drill_down", "allow_drill_up",
            )}
            for drill in page.get("drills", ()) if drill.get("drill_through_page_id")
        ]
        if navigations or drills:
            pages.append({"page_id": page["page_id"], "navigations": navigations, "drills": drills})
    if not pages:
        return plan
    return {**plan, "metadata": {**metadata, "interaction_ir": {"pages": pages}}}


def _execute_local_query(executor: QueryExecutor, query: QuerySpec, dataset: Dataset, max_result_rows: int) -> Dataset:
    result = executor.execute(replace(query, limit=None, offset=None), dataset)
    rows, has_more = window_rows(result.rows[query.offset or 0:], query, max_result_rows)
    return windowed(replace(result, rows=rows), query, has_more)


@dataclass(frozen=True)
class _DashboardQueryContext:

    scope: tuple[str, str, Principal | None]
    version_identity: str
    model: SemanticModel | None
    resolve_roles: Callable[[], frozenset[str]]
    snapshots: DashboardSnapshotReads | None
    runtime_revision: str | None = None
    legacy: dict[str, Dataset] = field(default_factory=dict)
    deadline: float | None = None
    anchor: date | None = None

    def check_version(self, row: Mapping[str, Any]) -> None:
        if self.runtime_revision is not None and row.get("runtime_revision") != self.runtime_revision:
            raise RuntimeMaterializationChangedError("Dashboard materialization changed during the request.")
        if _dashboard_version_identity(row) != self.version_identity:
            raise RuntimeMaterializationChangedError("Dashboard version content or dataset binding changed during the request.")


_RUNTIME_REVISION_SQL = "v.xmin::text || ':' || v.ctid::text"


def _runtime_materialization_token(tenant_id: str, version_id: str, runtime_revision: str) -> str:
    return hashlib.sha256(json.dumps((tenant_id, version_id, runtime_revision)).encode()).hexdigest()


_QUERY_VERSION_SQL = f"""
SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum,
       v.dataset_binding_sha256, {_RUNTIME_REVISION_SQL} AS runtime_revision
FROM versions v
WHERE v.tenant_id = %s AND v.id = %s
"""


_RUNTIME_PAGE_SQL = f"""
WITH target AS (
    SELECT v.render_plan, v.runtime_results, v.credential_scan, v.semantic_model,
           v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
           {_RUNTIME_REVISION_SQL} AS runtime_revision,
           COALESCE(%s, NULLIF(v.render_plan #>> '{{visuals,0,page}}', ''), 'Overview') AS selected_page
    FROM versions v
    WHERE v.tenant_id = %s AND v.id = %s
)
SELECT render_plan, credential_scan, semantic_model, presentation_ir, interaction_ir,
       checksum, dataset_binding_sha256, runtime_revision,
       CASE WHEN runtime_results IS NULL THEN NULL
            WHEN semantic_model -> 'rls_intents' <> '[]'::jsonb THEN '{{}}'::jsonb
            ELSE (runtime_results - ARRAY['visuals', 'forecast_models']) || COALESCE((
                SELECT jsonb_object_agg(section, COALESCE((
                    SELECT jsonb_object_agg(visual ->> 'name', entries -> (visual ->> 'name'))
                    FROM jsonb_array_elements(
                        CASE WHEN jsonb_typeof(render_plan -> 'visuals') = 'array'
                             THEN render_plan -> 'visuals' ELSE '[]'::jsonb END
                    ) AS items(visual)
                    WHERE COALESCE(NULLIF(visual ->> 'page', ''), 'Overview') = selected_page
                      AND entries ? (visual ->> 'name')
                ), '{{}}'::jsonb))
                FROM jsonb_each(runtime_results) AS sections(section, entries)
                WHERE section IN ('visuals', 'forecast_models')
            ), '{{}}'::jsonb)
       END AS runtime_results
FROM target
"""


_QUERY_DATASET_SQL = f"""
SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
       {_RUNTIME_REVISION_SQL} AS runtime_revision,
       c.status,
       CASE WHEN c.status = 'ready' THEN c.dataset END AS dataset
FROM versions v
CROSS JOIN LATERAL (
    SELECT
        CASE
            WHEN NOT (v.datasets ? %s) THEN 'missing'
            WHEN jsonb_typeof(v.datasets -> %s) <> 'object' THEN 'malformed'
            WHEN jsonb_typeof((v.datasets -> %s) -> 'rows') IS DISTINCT FROM 'array'
                THEN 'malformed'
            WHEN jsonb_array_length((v.datasets -> %s) -> 'rows') > %s THEN 'oversized'
            ELSE 'ready'
        END AS status,
        v.datasets -> %s AS dataset
    ) c
WHERE v.tenant_id = %s AND v.id = %s
"""


@dataclass(frozen=True)
class DatasetPhysicalField:

    name: str
    physical_type: Literal["boolean", "int64", "float64", "decimal", "string", "date", "timestamp"]
    nullable: bool
    precision: int | None = None
    scale: int | None = None
    time_unit: Literal["us", "ns"] | None = None
    timezone: Literal["UTC"] | None = None

    def __post_init__(self) -> None:
        if (type(self.name) is not str or not self.name
                or self.physical_type not in {
            "boolean", "int64", "float64", "decimal", "string", "date", "timestamp"
        } or type(self.nullable) is not bool):
            raise ValueError("Invalid physical field")
        if self.physical_type == "decimal":
            if (type(self.precision) is not int or type(self.scale) is not int
                    or not 1 <= self.precision <= 38 or not 0 <= self.scale <= self.precision):
                raise ValueError("Invalid decimal precision/scale")
        elif self.precision is not None or self.scale is not None:
            raise ValueError("Only decimal fields declare precision/scale")
        if self.physical_type == "timestamp":
            if self.time_unit not in {"us", "ns"} or self.timezone not in {None, "UTC"}:
                raise ValueError("Invalid timestamp semantics")
        elif self.time_unit is not None or self.timezone is not None:
            raise ValueError("Only timestamps declare time unit/timezone")


def _validate_sha256(value: str) -> None:
    if len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
        raise ValueError("Expected lowercase SHA-256")


@dataclass(frozen=True)
class DatasetFileReference:

    reference: str
    sha256: str
    bytes: int
    rows: int

    def __post_init__(self) -> None:
        _validate_sha256(self.sha256)
        if (type(self.reference) is not str or not self.reference
                or type(self.bytes) is not int or self.bytes <= 0
                or type(self.rows) is not int or self.rows < 0):
            raise ValueError("Invalid dataset file reference")


@dataclass(frozen=True)
class DatasetManifest:

    tenant_id: str
    datasource: str
    schema: tuple[DatasetPhysicalField, ...]
    logical_content_sha256: str
    files: tuple[DatasetFileReference, ...]
    total_rows: int
    provenance_references: tuple[str, ...]
    format_version: int = 1
    encoding_version: int = 1
    canonicalization_version: int = 1
    format: Literal["parquet"] = "parquet"
    codec: Literal["zstd", "snappy", "uncompressed"] = "zstd"

    def __post_init__(self) -> None:
        object.__setattr__(self, "schema", tuple(self.schema))
        object.__setattr__(self, "files", tuple(self.files))
        object.__setattr__(self, "provenance_references", tuple(self.provenance_references))
        if (not isinstance(self.schema, tuple)
                or any(not isinstance(field, DatasetPhysicalField) for field in self.schema)
                or any(not isinstance(file, DatasetFileReference) for file in self.files)):
            raise ValueError("Invalid dataset manifest schema/files")
        if any(type(ref) is not str or not ref for ref in self.provenance_references):
            raise ValueError("Empty provenance reference")
        _validate_sha256(self.logical_content_sha256)
        if (any(type(v) is not int or v != 1 for v in (
                self.format_version, self.encoding_version, self.canonicalization_version))
                or self.format != "parquet" or self.codec not in {"zstd", "snappy", "uncompressed"}):
            raise ValueError("Unsupported dataset manifest version/encoding")
        if not self.tenant_id or not self.datasource or not self.schema or not self.files:
            raise ValueError("Dataset manifest identity/schema/files required")
        if len({field.name for field in self.schema}) != len(self.schema):
            raise ValueError("Duplicate physical field")
        if (type(self.total_rows) is not int or self.total_rows < 0
                or sum(file.rows for file in self.files) != self.total_rows):
            raise ValueError("Dataset manifest row count mismatch")
        if any(not ref for ref in self.provenance_references):
            raise ValueError("Empty provenance reference")


class DatasetCanonicalizer(Protocol):

    def canonical_frames(
        self, schema: tuple[DatasetPhysicalField, ...], rows: Iterable[Mapping[str, object]]
    ) -> Iterator[bytes]: ...


def _encode_dataset_scalar(value: Any) -> tuple[Any, str | None]:
    if value is None:
        return None, None
    if type(value) in (str, bool, int):
        return value, None
    if type(value) is float:
        if not math.isfinite(value):
            raise ValueError("Non-finite dataset float")
        return value, None
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise ValueError("Non-finite dataset decimal")
        return str(value), "decimal"
    if type(value) is datetime:
        return value.isoformat(), "datetime"
    if type(value) is date:
        return value.isoformat(), "date"

    import pandas as pd

    if value is pd.NA or value is pd.NaT:
        return None, None
    if isinstance(value, pd.Timestamp):
        encoded = value.isoformat()
        try:
            pd.Timestamp(encoded)
        except ValueError:
            raise ValueError("Dataset timestamp outside representable range") from None
        return encoded, "timestamp"
    raise TypeError(f"Unsupported dataset scalar type: {type(value).__name__}")


def _serialize_datasets(datasets: Mapping[str, Dataset] | None) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for name, dataset in (datasets or {}).items():
        rows = []
        scalar_types: dict[str, dict[str, str]] = {}
        for index, row in enumerate(dataset.rows):
            encoded = {}
            types = {}
            for column, value in row.items():
                encoded[column], kind = _encode_dataset_scalar(value)
                if kind is not None:
                    types[column] = kind
            rows.append(encoded)
            if types:
                scalar_types[str(index)] = types
        data = {"name": dataset.name, "columns": list(dataset.columns), "rows": rows}
        if scalar_types:
            data.update(scalar_encoding_version=1, scalar_types=scalar_types)
        result[name] = data
    return result


def _decode_dataset(data: Mapping[str, Any], name: str) -> Dataset:
    rows = [dict(row) for row in data.get("rows", [])]
    if "scalar_encoding_version" in data or "scalar_types" in data:
        if type(data.get("scalar_encoding_version")) is not int or data["scalar_encoding_version"] != 1:
            raise ValueError("Unsupported dataset scalar encoding version")
        import pandas as pd

        decoders = {"date": date.fromisoformat, "datetime": datetime.fromisoformat,
                    "timestamp": pd.Timestamp, "decimal": Decimal}
        scalar_types = data.get("scalar_types")
        if not isinstance(scalar_types, Mapping):
            raise ValueError("Invalid dataset scalar declarations")
        for index, types in scalar_types.items():
            if (not isinstance(index, str) or not index.isdecimal()
                    or str(int(index)) != index or int(index) >= len(rows)):
                raise ValueError("Invalid dataset scalar row index")
            if not isinstance(types, Mapping):
                raise ValueError("Invalid dataset scalar declarations")
            for column, kind in types.items():
                value = rows[int(index)][column]
                if not isinstance(kind, str) or kind not in decoders or not isinstance(value, str):
                    raise ValueError("Unsupported dataset scalar declaration")
                try:
                    decoded = decoders[kind](value)
                except (ValueError, OverflowError, InvalidOperation) as exc:
                    raise ValueError("Invalid dataset scalar encoding") from exc
                encoded, actual_kind = _encode_dataset_scalar(decoded)
                if actual_kind != kind or encoded != value:
                    raise ValueError("Invalid dataset scalar encoding")
                rows[int(index)][column] = decoded
    columns = data.get("columns")
    if columns is None:
        columns = tuple(dict.fromkeys(key for row in rows for key in row))
    return Dataset(name=data.get("name", name), columns=tuple(columns), rows=tuple(rows))


def _deserialize_datasets(raw: Mapping[str, Any] | None) -> dict[str, Dataset]:
    if not raw:
        return {}
    return {
        name: _decode_dataset(data, name)
        for name, data in raw.items()
        if isinstance(data, Mapping)
    }


class PostgresStore:

    def __init__(
        self,
        dsn: str,
        *,
        min_connections: int = 1,
        max_connections: int = 10,
        max_query_rows: int = DEFAULT_MAX_QUERY_ROWS,
        require_restricted_runtime_login: bool = False,
        snapshot_storage: DatasetSnapshotStorage | None = None,
        duckdb_executor: DuckDBQueryExecutor | None = None,
    ) -> None:
        if not dsn.strip():
            raise ValueError("PostgreSQL DSN is required")
        if min_connections < 1 or max_connections < min_connections:
            raise ValueError("Invalid PostgreSQL pool bounds")
        if max_query_rows < 1:
            raise ValueError("max_query_rows must be positive")
        lifecycle_enabled = _lifecycle_seconds("DATAVIZ_MAINTENANCE_GC_SECONDS") is not None
        lifecycle_ttl = _lifecycle_seconds("DATAVIZ_SNAPSHOT_LEASE_SECONDS", 300)
        _lifecycle_seconds("DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS", 3600)
        self._pool = WaitingConnectionPool(ThreadedConnectionPool(min_connections, max_connections, dsn=dsn))
        self._max_query_rows = max_query_rows
        self._snapshot_storage = snapshot_storage
        self._duckdb_executor = duckdb_executor
        self._lifecycle_dsn = dsn
        self._lifecycle_enabled = lifecycle_enabled
        self._lifecycle_ttl = lifecycle_ttl
        if require_restricted_runtime_login:
            try:
                self._assert_restricted_runtime_login()
            except Exception:
                self._pool.closeall()
                raise

    @contextmanager
    def lifecycle_lease(self, tenant_id: str, *, exclusive: bool = False,
                         publication_version: str | None = None,
                         completion: _LifecycleCompletion | None = None) -> Iterator[bool]:
        if not getattr(self, "_lifecycle_enabled", False):
            if exclusive:
                raise RuntimeError("GC requires lifecycle coordination")
            yield True
            return
        from apps.dataviz_service.storage.artifacts import _safe_segment

        tenant_id = _safe_segment(tenant_id, "tenant_id")
        shared = _shared_lifecycle_connection.get()
        if (not exclusive and publication_version is None and shared is not None
                and shared[0] is self and shared[1] == tenant_id and not shared[2].closed):
            yield True
            return
        key = int.from_bytes(hashlib.sha256(f"dataviz:lifecycle:{tenant_id}".encode()).digest()[:8],
                             "big", signed=True)
        connection = psycopg2.connect(self._lifecycle_dsn, connect_timeout=5)
        connection.autocommit = True
        started = time.monotonic()
        token = None
        collection_token = None
        shared_token = None
        try:
            with connection.cursor() as cursor:
                function = "pg_try_advisory_lock" if exclusive else "pg_try_advisory_lock_shared"
                cursor.execute(f"SELECT {function}(%s)", (key,))
                row = cursor.fetchone()
                assert row is not None
                acquired = bool(row[0])
                if not acquired and not exclusive:
                    raise RuntimeMaterializationError("Dataset lifecycle maintenance is active; retry operation.")
                if acquired and not exclusive and publication_version is not None:
                    storage = getattr(self, "_snapshot_storage", None)
                    if storage is not None:
                        storage.assert_publication_unfenced(tenant_id)
                if acquired and exclusive:
                    collection_token = _collection_connection.set((self, tenant_id, connection))
                if acquired and not exclusive:
                    shared_token = _shared_lifecycle_connection.set((self, tenant_id, connection))
                if acquired and publication_version is not None:
                    token = _publication_connection.set((self, tenant_id, connection))
                yield acquired
                if acquired:
                    cursor.execute("SELECT 1")
                    assert self._lifecycle_ttl is not None
                    if not exclusive and time.monotonic() - started > self._lifecycle_ttl:
                        committed = completion is not None and completion.finished
                        if not committed and publication_version is not None:
                            with self.transaction(tenant_id) as binding_cursor:
                                binding_cursor.execute("""SELECT dataset_binding_sha256 FROM versions
                                    WHERE tenant_id=%s AND id=%s""", (tenant_id, publication_version))
                                binding = binding_cursor.fetchone()
                                committed = binding is not None and binding["dataset_binding_sha256"] is not None
                        if not committed:
                            raise RuntimeMaterializationError("Dataset lifecycle lease budget exceeded.")
                        _lifecycle_logger.warning(
                            "snapshot_publication lease_expired=true tenant=%s version=%s",
                            tenant_id, publication_version)
        finally:
            if token is not None:
                _publication_connection.reset(token)
            if collection_token is not None:
                _collection_connection.reset(collection_token)
            if shared_token is not None:
                _shared_lifecycle_connection.reset(shared_token)
            connection.close()

    def _reachable_snapshot_keys(self, tenant_id: str, storage: DatasetSnapshotStorage) -> set[str]:
        from apps.dataviz_service.storage.snapshots import canonical_json, manifest_from_dict

        with self.transaction(tenant_id) as cursor:
            cursor.execute("""SELECT s.manifest_key,s.manifest_sha256,s.manifest FROM dataset_snapshots s
                WHERE s.tenant_id=%s AND EXISTS (SELECT 1 FROM version_dataset_bindings b
                WHERE b.tenant_id=s.tenant_id AND b.manifest_sha256=s.manifest_sha256)""",
                (tenant_id,))
            manifests = cursor.fetchall()
        prefix = storage._prefix(tenant_id)
        reachable: set[str] = set()
        for row in manifests:
            manifest = manifest_from_dict(row["manifest"])
            digest = hashlib.sha256(canonical_json(asdict(manifest))).hexdigest()
            if (manifest.tenant_id != tenant_id or digest != row["manifest_sha256"]
                    or row["manifest_key"] != f"{prefix}/manifests/{digest}.json"):
                raise RuntimeMaterializationError("Invalid retained snapshot identity.")
            reachable.add(row["manifest_key"])
            reachable.update(file.reference for file in manifest.files)
            reachable.add(f"{prefix}/logical/{manifest.logical_content_sha256}.json")
        return reachable

    def collect_snapshot_garbage(self, tenant_id: str, as_of: datetime) -> int:
        storage = getattr(self, "_snapshot_storage", None)
        if storage is None:
            _lifecycle_logger.warning("snapshot_gc_not_configured tenant=%s", tenant_id)
            raise RuntimeError("Snapshot storage is not configured")
        grace_seconds = _lifecycle_seconds("DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS", 3600)
        assert grace_seconds is not None
        grace = timedelta(seconds=grace_seconds)
        reachable = self._reachable_snapshot_keys(tenant_id, storage)
        try:
            scan = storage.scan_unreachable(tenant_id, reachable, as_of=as_of, grace=grace)
        except (ResourceNotFoundError, ValueError):
            scan = None
        with self.lifecycle_lease(tenant_id, exclusive=True) as acquired:
            if not acquired:
                _lifecycle_logger.info("snapshot_gc_busy tenant=%s", tenant_id)
                return 0
            fence = storage.begin_collection(tenant_id)
            deletion_attempted = False

            def before_delete() -> None:
                nonlocal deletion_attempted
                self._confirm_collection_lease(tenant_id)
                duck = getattr(self, "_duckdb_executor", None)
                if duck is not None:
                    duck.evict_tenant(tenant_id)
                deletion_attempted = True

            try:
                self._confirm_collection_lease(tenant_id)
                reachable = self._reachable_snapshot_keys(tenant_id, storage)
                deleted = storage.collect_unreachable(tenant_id, reachable, as_of=as_of,
                                                      grace=grace, fence=fence,
                                                      before_delete=before_delete, scan=scan)
                self._confirm_collection_lease(tenant_id)
                storage.finish_collection(tenant_id, fence)
            except BaseException:
                if not deletion_attempted:
                    storage.abort_collection(tenant_id, fence)
                raise
            return deleted

    def _confirm_collection_lease(self, tenant_id: str) -> None:
        collection = _collection_connection.get()
        if collection is None or collection[0] is not self or collection[1] != tenant_id:
            raise RuntimeMaterializationError("Dataset collection requires its exclusive lease session.")
        with collection[2].cursor() as cursor:
            cursor.execute("SELECT 1")

    def _assert_restricted_runtime_login(self) -> None:
        connection = self._pool.getconn()
        try:
            with connection.cursor() as cursor:
                cursor.execute(
                    """SELECT r.rolname, r.rolcanlogin, r.rolsuper, r.rolbypassrls,
                              r.rolcreaterole, r.rolcreatedb, r.rolreplication,
                              has_schema_privilege(r.rolname, 'public', 'CREATE'),
                              has_database_privilege(r.rolname, current_database(), 'CREATE'),
                              EXISTS (
                                  SELECT 1 FROM pg_namespace n
                                  WHERE n.nspname='public' AND n.nspowner=r.oid
                              ),
                              EXISTS (
                                  SELECT 1
                                  FROM pg_class c
                                  JOIN pg_namespace n ON n.oid=c.relnamespace
                                  WHERE n.nspname='public'
                                    AND c.relkind IN ('r','p','v','m','S','f')
                                    AND c.relowner=r.oid
                              ),
                              EXISTS (
                                  SELECT 1 FROM pg_roles inherited
                                  WHERE inherited.oid <> r.oid
                                    AND (inherited.rolsuper
                                         OR inherited.rolbypassrls
                                         OR inherited.rolcreaterole
                                         OR inherited.rolcreatedb
                                         OR inherited.rolreplication)
                                    AND pg_has_role(r.rolname, inherited.oid, 'MEMBER')
                              )
                       FROM pg_roles r
                       WHERE r.rolname = session_user"""
                )
                row = cursor.fetchone()
        finally:
            self._pool.putconn(connection)
        if row is None:
            raise PrivilegedDatabaseRoleError("PostgreSQL session_user is not a known login role")
        (
            rolname,
            can_login,
            is_super,
            bypass_rls,
            create_role,
            create_db,
            replication,
            schema_create,
            database_create,
            owns_schema,
            owns_objects,
            privileged_membership,
        ) = row
        if (
            not can_login
            or is_super
            or bypass_rls
            or create_role
            or create_db
            or replication
            or schema_create
            or database_create
            or owns_schema
            or owns_objects
            or privileged_membership
        ):
            raise PrivilegedDatabaseRoleError(
                f"PostgreSQL role {rolname!r} is not a restricted runtime login; "
                "requires LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB "
                "NOREPLICATION, no privileged memberships/ownership, and no effective "
                "CREATE privilege. Use a separate admin DSN for migrations."
            )

    def close(self) -> None:
        if self._duckdb_executor is not None:
            self._duckdb_executor.close()
        self._pool.closeall()

    @contextmanager
    def transaction(self, tenant_id: str) -> Iterator[Any]:
        publication = _publication_connection.get()
        if publication is not None and publication[0] is self and publication[1] == tenant_id:
            connection = publication[2]
            if connection.status != STATUS_READY:
                with connection.cursor(cursor_factory=RealDictCursor) as cursor:
                    cursor.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant_id,))
                    yield cursor
                return
            connection.autocommit = False
            try:
                with connection:
                    with connection.cursor(cursor_factory=RealDictCursor) as cursor:
                        cursor.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant_id,))
                        yield cursor
            finally:
                if not connection.closed:
                    connection.autocommit = True
            return
        connection = self._pool.getconn()
        token = None
        try:
            with connection:
                with connection.cursor(cursor_factory=RealDictCursor) as cursor:
                    cursor.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant_id,))
                    if _reuse_transaction_for_import.get() == (self, tenant_id):
                        token = _publication_connection.set((self, tenant_id, connection))
                    yield cursor
        finally:
            if token is not None:
                _publication_connection.reset(token)
            self._pool.putconn(connection)

    def ready(self) -> bool:
        expected = _migration_manifest()
        connection = self._pool.getconn()
        try:
            with connection.cursor() as cursor:
                cursor.execute("SELECT to_regclass('public.schema_migrations')")
                if cursor.fetchone()[0] is None:
                    return False
                cursor.execute(
                    """SELECT EXISTS (
                           SELECT 1 FROM information_schema.columns
                           WHERE table_schema='public'
                             AND table_name='schema_migrations'
                             AND column_name='sha256'
                       )"""
                )
                if not cursor.fetchone()[0]:
                    return False
                cursor.execute("SELECT version, sha256 FROM schema_migrations ORDER BY version")
                actual = {int(version): sha256 for version, sha256 in cursor.fetchall()}
                return actual.keys() == expected.keys() and all(
                    _migration_digest_matches(version, actual[version], digest)
                    for version, digest in expected.items()
                )
        except Exception:
            return False
        finally:
            self._pool.putconn(connection)

    def migrate(self) -> None:
        expected = _migration_manifest()
        paths = {int(path.name[:4]): path for path in sorted(_MIGRATIONS.glob("[0-9][0-9][0-9][0-9]_*.sql"))}
        connection = self._pool.getconn()
        locked = False
        try:
            connection.autocommit = True
            with connection.cursor() as cursor:
                cursor.execute("SELECT pg_advisory_lock(hashtext(%s))", (_MIGRATION_LOCK_NAME,))
                locked = True
                cursor.execute("SELECT to_regclass('public.schema_migrations')")
                schema_exists = cursor.fetchone()[0] is not None
                applied: set[int] = set()
                has_hash_column = False
                if schema_exists:
                    cursor.execute("SELECT version FROM schema_migrations")
                    applied = {int(row[0]) for row in cursor.fetchall()}
                    cursor.execute(
                        """SELECT EXISTS (
                               SELECT 1 FROM information_schema.columns
                               WHERE table_schema='public'
                                 AND table_name='schema_migrations'
                                 AND column_name='sha256'
                           )"""
                    )
                    has_hash_column = bool(cursor.fetchone()[0])
                    if has_hash_column:
                        cursor.execute("SELECT version, sha256 FROM schema_migrations")
                        for version, digest in cursor.fetchall():
                            version = int(version)
                            expected_digest = expected.get(version)
                            if expected_digest is None:
                                raise RuntimeError(f"database contains unknown migration {version:04d}")
                            if digest is not None and not _migration_digest_matches(version, digest, expected_digest):
                                raise RuntimeError(f"migration {version:04d} checksum drift detected")

                for version, path in paths.items():
                    if version in applied:
                        continue
                    cursor.execute(path.read_text(encoding="utf-8"))
                    cursor.execute("SELECT 1 FROM schema_migrations WHERE version=%s", (version,))
                    if cursor.fetchone() is None:
                        raise RuntimeError(f"migration {version:04d} did not record completion")
                    applied.add(version)

                cursor.execute(
                    """SELECT EXISTS (
                           SELECT 1 FROM information_schema.columns
                           WHERE table_schema='public'
                             AND table_name='schema_migrations'
                             AND column_name='sha256'
                       )"""
                )
                has_hash_column = bool(cursor.fetchone()[0])
                if not has_hash_column:
                    raise RuntimeError("schema_migrations.sha256 is required after migration 0012")

                for version, digest in expected.items():
                    cursor.execute(
                        "UPDATE schema_migrations SET sha256=%s WHERE version=%s AND sha256 IS NULL",
                        (digest, version),
                    )
                    cursor.execute("SELECT sha256 FROM schema_migrations WHERE version=%s", (version,))
                    row = cursor.fetchone()
                    if row is None:
                        raise RuntimeError(f"migration {version:04d} is missing after migration run")
                    if not _migration_digest_matches(version, row[0], digest):
                        raise RuntimeError(f"migration {version:04d} checksum drift detected")

                cursor.execute("SELECT version FROM schema_migrations ORDER BY version")
                actual_versions = {int(row[0]) for row in cursor.fetchall()}
                if actual_versions != set(expected):
                    raise RuntimeError("database migration set does not match the application manifest")
        finally:
            if locked:
                try:
                    with connection.cursor() as cursor:
                        cursor.execute("SELECT pg_advisory_unlock(hashtext(%s))", (_MIGRATION_LOCK_NAME,))
                except Exception:
                    pass
            connection.autocommit = False
            self._pool.putconn(connection)

    def get_tenant(self, tenant_id: str) -> Tenant:
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT * FROM tenants WHERE id = %s", (tenant_id,))
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Tenant", tenant_id)
        return Tenant.model_validate(row)

    def create_tenant(self, tenant: Tenant) -> Tenant:
        with self.transaction(tenant.id) as cursor:
            cursor.execute(
                """INSERT INTO tenants(id, name, status, quotas, created_at)
                   VALUES (%s, %s, %s, %s, %s)""",
                (tenant.id, tenant.name, tenant.status, Json(tenant.quotas), tenant.created_at),
            )
        return tenant

    def list_projects(self, tenant_id: str) -> list[Project]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id, tenant_id, name, description, created_at FROM projects "
                "WHERE tenant_id = %s ORDER BY created_at, id",
                (tenant_id,),
            )
            rows = cursor.fetchall()
        return [Project.model_validate(row) for row in rows]

    def get_project(self, tenant_id: str, project_id: str) -> Project:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id, tenant_id, name, description, created_at FROM projects "
                "WHERE tenant_id = %s AND id = %s",
                (tenant_id, project_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Project", project_id)
        return Project.model_validate(row)

    def create_project(self, project: Project) -> Project:
        with self.transaction(project.tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO projects(tenant_id, id, name, description, created_at)
                   VALUES (%s, %s, %s, %s, %s)""",
                (
                    project.tenant_id,
                    project.id,
                    project.name,
                    project.description,
                    project.created_at,
                ),
            )
        return project

    def get_version(self, tenant_id: str, version_id: str) -> Version:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT id, project_id, version_number, checksum, is_active, created_at
                   FROM versions WHERE tenant_id = %s AND id = %s""",
                (tenant_id, version_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        return Version.model_validate(row)

    def create_version(
        self,
        tenant_id: str,
        version: Version,
        *,
        render_plan: Mapping[str, Any] | None = None,
        runtime_results: Mapping[str, Any] | None = None,
    ) -> Version:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       render_plan, runtime_results, created_at
                   ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                (
                    tenant_id,
                    version.project_id,
                    version.id,
                    version.version_number,
                    version.checksum,
                    version.is_active,
                    Json(render_plan) if render_plan is not None else None,
                    Json(runtime_results) if runtime_results is not None else None,
                    version.created_at,
                ),
            )
        return version

    def get_authoring_history_context(
        self, tenant_id: str, project_id: str, *, anchor_id: str | None = None,
        anchor_number: int | None = None,
    ) -> dict[str, Any]:
        from apps.dataviz_service.authoring_read import AuthoringReadError

        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT published_version FROM projects WHERE tenant_id=%s AND id=%s",
                (tenant_id, project_id),
            )
            project = cursor.fetchone()
            if project is None:
                raise ResourceNotFoundError("Project", project_id)
            if anchor_id is None:
                cursor.execute(
                    "SELECT id, version_number FROM versions WHERE tenant_id=%s AND project_id=%s "
                    "ORDER BY version_number DESC LIMIT 1", (tenant_id, project_id),
                )
            else:
                cursor.execute(
                    "SELECT id, version_number FROM versions WHERE tenant_id=%s AND project_id=%s "
                    "AND id=%s AND version_number=%s", (tenant_id, project_id, anchor_id, anchor_number),
                )
            anchor = cursor.fetchone()
            if anchor_id is not None and anchor is None:
                raise AuthoringReadError(
                    "The history anchor is no longer available; restart the traversal.",
                    status_code=409, error_code="AUTHORING_HISTORY_RESTART_REQUIRED",
                )
            published_id = None
            if project["published_version"] is not None:
                cursor.execute(
                    "SELECT id FROM versions WHERE tenant_id=%s AND project_id=%s AND version_number=%s",
                    (tenant_id, project_id, project["published_version"]),
                )
                published = cursor.fetchone()
                if published is None:
                    raise AuthoringReadError(
                        "The publication pointer is not available.",
                        status_code=409, error_code="AUTHORING_PUBLICATION_INVALID",
                    )
                published_id = published["id"]
        return {"anchor": dict(anchor) if anchor is not None else None,
                "published_version": project["published_version"], "published_version_id": published_id}

    def list_authoring_version_metadata(
        self, tenant_id: str, project_id: str, *, anchor_number: int,
        before_number: int | None, limit: int,
    ) -> list[dict[str, Any]]:
        from apps.dataviz_service.authoring_read import validate_history_limit

        validate_history_limit(limit)
        continuation = "" if before_number is None else " AND version_number<%s"
        params = (tenant_id, project_id, anchor_number)
        if before_number is not None:
            params += (before_number,)
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id, version_number, checksum, parent_version_id, created_by, message, created_at "
                "FROM versions WHERE tenant_id=%s AND project_id=%s AND version_number<=%s"
                + continuation + " ORDER BY version_number DESC LIMIT %s", (*params, limit + 1),
            )
            return [dict(row) for row in cursor.fetchall()]

    def get_authoring_version_detail(
        self, tenant_id: str, project_id: str, version_id: str,
    ) -> dict[str, Any]:
        from apps.dataviz_service.authoring_read import VERSION_METADATA_FIELDS

        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id, version_number, checksum, parent_version_id, created_by, message, created_at, "
                "semantic_model, presentation_ir, interaction_ir FROM versions "
                "WHERE tenant_id=%s AND project_id=%s AND id=%s", (tenant_id, project_id, version_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        payload, checksum = _publication_ir_payload(
            row["semantic_model"], row["presentation_ir"], row["interaction_ir"],
        )
        if row["checksum"] != checksum:
            raise IdempotencyConflictError("The requested version checksum does not match its canonical snapshot.")
        return {**{key: row.get(key) for key in VERSION_METADATA_FIELDS}, **payload}

    def get_authoring_head(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT id FROM projects WHERE tenant_id=%s AND id=%s",
                (tenant_id, project_id),
            )
            if cursor.fetchone() is None:
                raise ResourceNotFoundError("Project", project_id)
            cursor.execute(
                """SELECT id, version_number, checksum, semantic_model,
                          presentation_ir, interaction_ir, parent_version_id,
                          created_by, message, created_at
                   FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1""",
                (tenant_id, project_id),
            )
            head = cursor.fetchone()
        if head is None:
            raise ResourceNotFoundError("Project version", project_id)
        payload, checksum = _publication_ir_payload(
            head["semantic_model"], head["presentation_ir"], head["interaction_ir"]
        )
        if head["checksum"] != checksum:
            raise IdempotencyConflictError(
                "The durable authoring head checksum does not match its canonical three-IR content."
            )
        return {
            "id": head["id"],
            "version_number": head["version_number"],
            "checksum": checksum,
            **payload,
            "parent_version_id": head.get("parent_version_id"),
            "created_by": head.get("created_by"),
            "message": head.get("message"),
            "created_at": head["created_at"],
        }

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT published_version FROM projects WHERE tenant_id=%s AND id=%s",
                (tenant_id, project_id),
            )
            project = cursor.fetchone()
            if project is None:
                raise ResourceNotFoundError("Project", project_id)
            cursor.execute(
                """SELECT id, version_number, checksum, semantic_model,
                          presentation_ir, interaction_ir, parent_version_id,
                          created_by, message, created_at
                   FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number""",
                (tenant_id, project_id),
            )
            rows = cursor.fetchall()
        if not rows:
            raise ResourceNotFoundError("Project version", project_id)
        head = rows[-1]
        payload, checksum = _publication_ir_payload(
            head["semantic_model"], head["presentation_ir"], head["interaction_ir"]
        )
        if head["checksum"] != checksum:
            raise IdempotencyConflictError(
                "The durable authoring head checksum does not match its canonical three-IR content."
            )
        history = []
        for row in rows:
            entry = {key: row.get(key) for key in (
                "id", "version_number", "checksum", "parent_version_id",
                "created_by", "message", "created_at")}
            if all(row.get(key) is not None for key in (
                "semantic_model", "presentation_ir", "interaction_ir")):
                canonical = payload if row is head else _publication_ir_payload(
                    row["semantic_model"], row["presentation_ir"], row["interaction_ir"])[0]
                entry.update(canonical)
            history.append(entry)
        return {
            "project_id": project_id,
            "published_version": project["published_version"],
            "head": {
                "id": head["id"],
                "version_number": head["version_number"],
                "checksum": checksum,
                "semantic": payload["semantic"],
                "presentation": payload["presentation"],
                "interaction": payload["interaction"],
                "parent_version_id": head.get("parent_version_id"),
                "created_by": head.get("created_by"),
                "message": head.get("message"),
                "created_at": head["created_at"],
            },
            "history": history,
        }

    def get_authoring_history_summaries(
        self, tenant_id: str, project_id: str, *, anchor: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        from apps.dataviz_service.authoring_read import MAX_HISTORY_LIMIT

        context = self.get_authoring_history_context(
            tenant_id, project_id, anchor_id=anchor["id"] if anchor else None,
            anchor_number=anchor["version_number"] if anchor else None,
        )
        active_anchor = context["anchor"]
        if active_anchor is None:
            raise ResourceNotFoundError("Project version", project_id)
        rows = self.list_authoring_version_metadata(
            tenant_id, project_id, anchor_number=active_anchor["version_number"],
            before_number=None, limit=MAX_HISTORY_LIMIT,
        )
        return {
            "project_id": project_id,
            "published_version": context["published_version"],
            "history": list(reversed(rows[:MAX_HISTORY_LIMIT])),
        }

    def get_authoring_state_summary(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        head = self.get_authoring_head(tenant_id, project_id)
        return {**self.get_authoring_history_summaries(tenant_id, project_id, anchor=head), "head": head}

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
        applied_proposal_id: str | None = None,
    ) -> Version:
        if not principal_id.strip():
            raise IdempotencyConflictError("An authenticated author is required.")
        if not idempotency_key.strip() or len(idempotency_key) > 255:
            raise IdempotencyConflictError("A valid authoring idempotency key is required.")
        if not isinstance(base_version, int) or isinstance(base_version, bool) or base_version < 1:
            raise IdempotencyConflictError("base_version must be a positive integer.")
        if len(base_checksum) != 64 or any(ch not in "0123456789abcdef" for ch in base_checksum):
            raise IdempotencyConflictError("base_checksum must be a lowercase SHA-256 hex string.")
        if len(message) > 500:
            raise IdempotencyConflictError("Authoring message must not exceed 500 characters.")
        if any(operation.target == "rls_intent" for operation in semantic_ops) and not can_manage_rls:
            raise IdempotencyConflictError(
                "General authoring cannot mutate semantic RLS policy without a dedicated security capability."
            )
        request_sha = _authoring_request_sha256(
            project_id=project_id,
            base_version=base_version,
            base_checksum=base_checksum,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
            message=message,
            applied_proposal_id=applied_proposal_id,
        )
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_permission(cursor, tenant_id, principal_id, "project", project_id,
                                               Permission.AUTHOR)
            if any(operation.target == "rls_intent" for operation in semantic_ops):
                self._workspace_require_permission(
                    cursor, tenant_id, principal_id, "project", project_id, Permission.MANAGE_RLS,
                    alternatives=(Permission.MANAGE_SECURITY,),
                )
            if applied_proposal_id is not None:
                self._workspace_require_permission(
                    cursor, tenant_id, principal_id, "project", project_id, APPLY_AUTHORING_PERMISSION,
                )
                cursor.execute(
                    """SELECT status FROM agent_proposals
                       WHERE tenant_id=%s AND project_id=%s AND proposal_id=%s FOR UPDATE""",
                    (tenant_id, project_id, applied_proposal_id),
                )
                proposal = cursor.fetchone()
                if proposal is None:
                    raise ResourceNotFoundError("Agent proposal", applied_proposal_id)
            cursor.execute(
                "SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                (tenant_id, project_id),
            )
            if cursor.fetchone() is None:
                raise ResourceNotFoundError("Project", project_id)

            cursor.execute(
                """SELECT request_sha256, result_version_id
                   FROM authoring_mutations
                   WHERE tenant_id=%s AND project_id=%s AND idempotency_key=%s""",
                (tenant_id, project_id, idempotency_key),
            )
            replay = cursor.fetchone()
            if replay is not None:
                if replay["request_sha256"] != request_sha:
                    raise IdempotencyConflictError(
                        "The authoring idempotency key is already bound to different immutable content."
                    )
                cursor.execute(
                    """SELECT id, project_id, version_number, checksum, is_active, created_at
                       FROM versions WHERE tenant_id=%s AND id=%s""",
                    (tenant_id, replay["result_version_id"]),
                )
                version_row = cursor.fetchone()
                if version_row is None:
                    raise IdempotencyConflictError(
                        "Authoring replay references a missing durable version."
                    )
                return Version.model_validate(version_row)

            if applied_proposal_id is not None and proposal["status"] != "pending":
                raise IdempotencyConflictError("Proposal has already been decided.")
            cursor.execute(
                f"""SELECT {self._authoring_version_projection()} FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1 FOR UPDATE""",
                (tenant_id, project_id),
            )
            head = cursor.fetchone()
            if head is None:
                raise ResourceNotFoundError("Project version", project_id)
            self._assert_authoring_snapshot_reader(head)
            base_payload, authoritative_checksum = _publication_ir_payload(
                head["semantic_model"], head["presentation_ir"], head["interaction_ir"]
            )
            if (
                head["checksum"] != authoritative_checksum
                or head["version_number"] != base_version
                or base_checksum != authoritative_checksum
            ):
                raise IdempotencyConflictError("The authoring base is stale or has been tampered with.")

            semantic, presentation, interaction = _materialize_authoring_candidate(
                SemanticModel.from_dict(base_payload["semantic"]),
                PresentationIR.from_dict(base_payload["presentation"]),
                InteractionIR.from_dict(base_payload["interaction"]),
                semantic_ops,
                presentation_ops,
                interaction_ops,
            )
            _validate_cross_ir_consistency(semantic, presentation, interaction)
            candidate = publication_version_payload(
                semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
            )
            candidate_checksum = publication_version_checksum(
                candidate["semantic"], candidate["presentation"], candidate["interaction"]
            )
            next_number = int(head["version_number"]) + 1
            draft_id = f"author-{hashlib.sha256(f'{project_id}:{idempotency_key}'.encode()).hexdigest()[:32]}"

            inherited_datasets = head.get("datasets")
            inherited_scan = head.get("credential_scan")

            inherited_plan, inherited_results = _derived_authoring_runtime(
                semantic, presentation, interaction, inherited_datasets)

            cursor.execute(
                """INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       semantic_model, presentation_ir, interaction_ir,
                       parent_version_id, created_by, message, created_at,
                       render_plan, runtime_results, datasets, credential_scan
                   ) VALUES (%s,%s,%s,%s,%s,true,%s,%s,%s,%s,%s,%s,now(),%s,%s,%s,%s)
                   RETURNING id, project_id, version_number, checksum, is_active, created_at""",
                (
                    tenant_id,
                    project_id,
                    draft_id,
                    next_number,
                    candidate_checksum,
                    Json(candidate["semantic"]),
                    Json(candidate["presentation"]),
                    Json(candidate["interaction"]),
                    head["id"],
                    principal_id,
                    message or None,
                    Json(inherited_plan) if inherited_plan is not None else None,
                    Json(inherited_results) if inherited_results is not None else None,
                    Json(inherited_datasets) if inherited_datasets is not None else None,
                    Json(inherited_scan) if inherited_scan is not None else None,
                ),
            )
            version_row = cursor.fetchone()
            self._inherit_dataset_bindings(cursor, tenant_id, head["id"], draft_id)
            if applied_proposal_id is not None:
                cursor.execute(
                    """UPDATE agent_proposals
                       SET status='approved', decided_by=%s, decided_at=now(), draft_version_id=%s
                       WHERE tenant_id=%s AND project_id=%s AND proposal_id=%s AND status='pending'""",
                    (principal_id, draft_id, tenant_id, project_id, applied_proposal_id),
                )
                if cursor.rowcount != 1:
                    raise IdempotencyConflictError("Proposal decision raced with another approver.")
            cursor.execute(
                """INSERT INTO authoring_mutations(
                       tenant_id, project_id, idempotency_key, request_sha256,
                       base_version, base_checksum, result_version_id, created_by
                   ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
                (
                    tenant_id,
                    project_id,
                    idempotency_key,
                    request_sha,
                    base_version,
                    base_checksum,
                    draft_id,
                    principal_id,
                ),
            )
            return Version.model_validate(version_row)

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
    ) -> Version:
        if not principal_id.strip():
            raise IdempotencyConflictError("An authenticated author is required.")
        if not idempotency_key.strip() or len(idempotency_key) > 255:
            raise IdempotencyConflictError("A valid authoring idempotency key is required.")
        if not isinstance(base_version, int) or isinstance(base_version, bool) or base_version < 1:
            raise IdempotencyConflictError("base_version must be a positive integer.")
        if not isinstance(target_version, int) or isinstance(target_version, bool) or target_version < 1:
            raise IdempotencyConflictError("target_version must be a positive integer.")
        if target_version >= base_version:
            raise IdempotencyConflictError("Rollback target must precede the current authoring base.")
        if len(base_checksum) != 64 or any(ch not in "0123456789abcdef" for ch in base_checksum):
            raise IdempotencyConflictError("base_checksum must be a lowercase SHA-256 hex string.")
        if len(message) > 500:
            raise IdempotencyConflictError("Authoring message must not exceed 500 characters.")
        request_sha = _authoring_rollback_request_sha256(
            project_id=project_id,
            base_version=base_version,
            base_checksum=base_checksum,
            target_version=target_version,
            message=message,
        )
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_permission(cursor, tenant_id, principal_id, "project", project_id,
                                               Permission.REVERT)
            cursor.execute(
                "SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                (tenant_id, project_id),
            )
            if cursor.fetchone() is None:
                raise ResourceNotFoundError("Project", project_id)

            cursor.execute(
                """SELECT request_sha256, result_version_id
                   FROM authoring_mutations
                   WHERE tenant_id=%s AND project_id=%s AND idempotency_key=%s""",
                (tenant_id, project_id, idempotency_key),
            )
            replay = cursor.fetchone()
            if replay is not None:
                if replay["request_sha256"] != request_sha:
                    raise IdempotencyConflictError(
                        "The authoring idempotency key is already bound to different immutable content."
                    )
                cursor.execute(
                    """SELECT id, project_id, version_number, checksum, is_active, created_at
                       FROM versions WHERE tenant_id=%s AND id=%s""",
                    (tenant_id, replay["result_version_id"]),
                )
                version_row = cursor.fetchone()
                if version_row is None:
                    raise IdempotencyConflictError(
                        "Authoring replay references a missing durable version."
                    )
                return Version.model_validate(version_row)

            cursor.execute(
                f"""SELECT {self._authoring_version_projection()} FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1 FOR UPDATE""",
                (tenant_id, project_id),
            )
            head = cursor.fetchone()
            if head is None:
                raise ResourceNotFoundError("Project version", project_id)
            self._assert_authoring_snapshot_reader(head)
            _, authoritative_checksum = _publication_ir_payload(
                head["semantic_model"], head["presentation_ir"], head["interaction_ir"]
            )
            if (
                head["checksum"] != authoritative_checksum
                or head["version_number"] != base_version
                or base_checksum != authoritative_checksum
            ):
                raise IdempotencyConflictError("The authoring base is stale or has been tampered with.")

            cursor.execute(
                f"""SELECT id, checksum, semantic_model, presentation_ir, interaction_ir,
                          {self._authoring_dataset_projection()}, credential_scan
                   FROM versions
                   WHERE tenant_id=%s AND project_id=%s AND version_number=%s""",
                (tenant_id, project_id, target_version),
            )
            target = cursor.fetchone()
            if target is None:
                raise ResourceNotFoundError("Project version", str(target_version))
            target_payload, target_checksum = _publication_ir_payload(
                target["semantic_model"], target["presentation_ir"], target["interaction_ir"]
            )
            if target["checksum"] != target_checksum:
                raise IdempotencyConflictError(
                    "The rollback target checksum does not match its canonical three-IR content."
                )

            head_semantic = SemanticModel.from_dict(head["semantic_model"])
            target_semantic = SemanticModel.from_dict(target_payload["semantic"])
            head_rls = getattr(head_semantic, "rls_intents", [])
            target_rls = getattr(target_semantic, "rls_intents", [])
            if head_rls != target_rls and not can_manage_rls:
                raise IdempotencyConflictError(
                    "Rollback cannot mutate semantic RLS policy without a dedicated security capability."
                )
            if head_rls != target_rls:
                self._workspace_require_permission(
                    cursor, tenant_id, principal_id, "project", project_id, Permission.MANAGE_RLS,
                    alternatives=(Permission.MANAGE_SECURITY,),
                )

            next_number = int(head["version_number"]) + 1
            draft_id = f"rollback-{hashlib.sha256(f'{project_id}:{idempotency_key}'.encode()).hexdigest()[:32]}"
            rollback_message = message or f"Rollback to version {target_version}"

            rollback_datasets = target["datasets"]
            rollback_plan, rollback_results = _derived_authoring_runtime(target_semantic,
                PresentationIR.from_dict(target_payload["presentation"]),
                InteractionIR.from_dict(target_payload["interaction"]), rollback_datasets)
            rollback_scan = target["credential_scan"]

            cursor.execute(
                """INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       semantic_model, presentation_ir, interaction_ir,
                       parent_version_id, created_by, message, created_at,
                       render_plan, runtime_results, datasets, credential_scan
                   ) VALUES (%s,%s,%s,%s,%s,true,%s,%s,%s,%s,%s,%s,now(),%s,%s,%s,%s)
                   RETURNING id, project_id, version_number, checksum, is_active, created_at""",
                (
                    tenant_id,
                    project_id,
                    draft_id,
                    next_number,
                    target_checksum,
                    Json(target_payload["semantic"]),
                    Json(target_payload["presentation"]),
                    Json(target_payload["interaction"]),
                    head["id"],
                    principal_id,
                    rollback_message,
                    Json(rollback_plan) if rollback_plan is not None else None,
                    Json(rollback_results) if rollback_results is not None else None,
                    Json(rollback_datasets) if rollback_datasets is not None else None,
                    Json(rollback_scan) if rollback_scan is not None else None,
                ),
            )
            version_row = cursor.fetchone()
            self._inherit_dataset_bindings(cursor, tenant_id, target["id"], draft_id)
            cursor.execute(
                """INSERT INTO authoring_mutations(
                       tenant_id, project_id, idempotency_key, request_sha256,
                       base_version, base_checksum, result_version_id, created_by
                   ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
                (
                    tenant_id,
                    project_id,
                    idempotency_key,
                    request_sha,
                    base_version,
                    base_checksum,
                    draft_id,
                    principal_id,
                ),
            )
            return Version.model_validate(version_row)

    def _authoring_version_projection(self) -> str:
        if not getattr(self, "_snapshot_storage", None):
            return "*"
        return ("id, project_id, version_number, checksum, semantic_model, presentation_ir, "
                f"interaction_ir, credential_scan, {self._authoring_dataset_projection()}")

    def tabular_source_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        from apps.dataviz_service.tabular.repository import source_state

        return source_state(self, tenant_id, project_id)

    def reimport_tabular_csv(self, tenant_id: str, project_id: str, *, datasource: str,
                             body: bytes, principal_id: str, base_version: int, base_checksum: str,
                             idempotency_key: str, authorize: Callable[[], None]) -> dict[str, Any]:
        from apps.dataviz_service.tabular.repository import refresh_csv

        draft_id = "import-" + hashlib.sha256(f"{project_id}:{idempotency_key}".encode()).hexdigest()[:32]
        completion = _LifecycleCompletion()
        with self.lifecycle_lease(tenant_id, publication_version=draft_id, completion=completion):
            result = refresh_csv(self, tenant_id, project_id, datasource=datasource, body=body,
                principal_id=principal_id, base_version=base_version, base_checksum=base_checksum,
                idempotency_key=idempotency_key, authorize=authorize)
            completion.finished = True
            return result

    def create_tabular_csv(self, tenant_id: str, project_id: str, *, datasource: str,
                           body: bytes, schema: object, principal_id: str,
                           base_version: int, base_checksum: str, idempotency_key: str,
                           authorize: Callable[[], None]) -> dict[str, Any]:
        from apps.dataviz_service.tabular.csv import validate_schema
        from apps.dataviz_service.tabular.repository import refresh_csv

        fields = validate_schema(schema)
        draft_id = "import-" + hashlib.sha256(f"{project_id}:{idempotency_key}".encode()).hexdigest()[:32]
        completion = _LifecycleCompletion()
        with self.lifecycle_lease(tenant_id, publication_version=draft_id, completion=completion):
            result = refresh_csv(self, tenant_id, project_id, datasource=datasource, body=body,
                principal_id=principal_id, base_version=base_version, base_checksum=base_checksum,
                idempotency_key=idempotency_key, authorize=authorize, create_schema=fields)
            completion.finished = True
            return result

    def import_tabular_postgres(self, tenant_id: str, project_id: str, *, directory: PostgresSourceDirectory,
                                profile_id: str, mode: str, principal_id: str,
                                base_version: int, base_checksum: str, idempotency_key: str,
                                authorize: Callable[[], None], cancel: Callable[[], bool] = lambda: False,
                                finalize: Callable[[Any, Version, int | None], None] | None = None) -> dict[str, Any]:
        from apps.dataviz_service.tabular.repository import import_source

        if mode not in {"import", "refresh"}:
            raise ValueError("Unsupported configured source operation")
        profile = directory.resolve(tenant_id, project_id, principal_id, profile_id)

        def check() -> None:
            authorize()
            if directory.resolve(tenant_id, project_id, principal_id, profile_id) != profile:
                raise AccessDeniedError("Configured source changed during import; retry with current configuration.")
            if cancel():
                from apps.dataviz_service.tabular.csv import TabularBudgetExceeded

                raise TabularBudgetExceeded("Source extraction cancelled.")

        draft_id = "import-" + hashlib.sha256(f"{project_id}:{idempotency_key}".encode()).hexdigest()[:32]
        completion = _LifecycleCompletion()
        with self.lifecycle_lease(tenant_id, publication_version=draft_id, completion=completion):
            token = _reuse_transaction_for_import.set((self, tenant_id)) if mode == "refresh" else None
            try:
                result = import_source(self, tenant_id, project_id, datasource=profile.source_id,
                    principal_id=principal_id, base_version=base_version, base_checksum=base_checksum,
                    idempotency_key=idempotency_key, authorize=check,
                    request_identity={"kind": f"postgres_{mode}_v1", "profile": profile.profile_id},
                    create_schema=profile.projection if mode == "import" else None,
                    finalize=finalize,
                    read=lambda schema, max_rows: directory.read(profile, schema, max_rows, authorize=check, cancel=cancel))
            finally:
                if token is not None:
                    _reuse_transaction_for_import.reset(token)
            completion.finished = True
            return result

    def _authoring_dataset_projection(self) -> str:
        if not getattr(self, "_snapshot_storage", None):
            return "datasets"
        return "CASE WHEN dataset_binding_sha256 IS NULL THEN datasets ELSE NULL END AS datasets"

    def _assert_authoring_snapshot_reader(self, row: Mapping[str, Any]) -> None:
        if row.get("dataset_binding_sha256") is not None and not getattr(self, "_snapshot_storage", None):
            raise RuntimeMaterializationError("Snapshot-backed authoring requires configured snapshot storage.")

    def _inherit_dataset_bindings(self, cursor: Any, tenant_id: str,
                                  source_id: str, destination_id: str) -> None:
        if not getattr(self, "_snapshot_storage", None):
            return
        cursor.execute("""SELECT dataset_binding_sha256,
                   COALESCE(datasets <> '{}'::jsonb, false) AS has_legacy_data
                   FROM versions WHERE tenant_id=%s AND id=%s""", (tenant_id, source_id))
        source = cursor.fetchone()
        if source["dataset_binding_sha256"] is None and source["has_legacy_data"]:
            return
        cursor.execute("""INSERT INTO version_dataset_bindings
                   (tenant_id,version_id,datasource,manifest_sha256,dataset_name)
                   SELECT tenant_id,%s,datasource,manifest_sha256,dataset_name
                   FROM version_dataset_bindings WHERE tenant_id=%s AND version_id=%s""",
                   (destination_id, tenant_id, source_id))
        empty_digest = hashlib.sha256(b"[]").hexdigest()
        cursor.execute("""UPDATE versions SET dataset_binding_sha256=%s
                   WHERE tenant_id=%s AND id=%s""",
                   (source["dataset_binding_sha256"] or empty_digest, tenant_id, destination_id))

    @staticmethod
    def _snapshot_binding_digest(prepared: Mapping[str, PreparedSnapshot]) -> str:
        from apps.dataviz_service.storage.snapshots import canonical_json

        return hashlib.sha256(canonical_json([
            [name, item.manifest_sha256, item.dataset_name]
            for name, item in sorted(prepared.items())])).hexdigest()

    def _bind_prepared_snapshots(self, cursor: Any, tenant_id: str, version_id: str,
                                 prepared: Mapping[str, PreparedSnapshot]) -> None:
        digest = self._snapshot_binding_digest(prepared)
        cursor.execute("SELECT dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id=%s FOR UPDATE",
                       (tenant_id, version_id))
        row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        if row["dataset_binding_sha256"] is not None:
            if row["dataset_binding_sha256"] != digest:
                raise IdempotencyConflictError("Version dataset bindings are write-once.")
            return
        for name, item in sorted(prepared.items()):
            manifest = item.manifest
            if manifest.tenant_id != tenant_id or manifest.datasource != name:
                raise ValueError("Snapshot binding identity mismatch")
            cursor.execute("""INSERT INTO dataset_snapshots
                       (tenant_id,manifest_sha256,manifest_key,manifest,logical_content_sha256,total_rows,physical_bytes)
                       VALUES (%s,%s,%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                       (tenant_id, item.manifest_sha256, item.manifest_key, Json(asdict(manifest)),
                        manifest.logical_content_sha256, manifest.total_rows,
                        sum(file.bytes for file in manifest.files)))
            cursor.execute("""INSERT INTO version_dataset_bindings
                       (tenant_id,version_id,datasource,manifest_sha256,dataset_name)
                       VALUES (%s,%s,%s,%s,%s)""",
                       (tenant_id, version_id, name, item.manifest_sha256, item.dataset_name))
        cursor.execute("UPDATE versions SET dataset_binding_sha256=%s WHERE tenant_id=%s AND id=%s",
                       (digest, tenant_id, version_id))

    @_lifecycle_operation
    def backfill_dataset_snapshots(self, tenant_id: str, version_id: str) -> str:
        from apps.dataviz_service.storage.snapshots import canonical_json

        storage = getattr(self, "_snapshot_storage", None)
        if storage is None:
            raise RuntimeError("Snapshot storage is not configured")
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT datasets, dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id=%s",
                           (tenant_id, version_id))
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        if row["dataset_binding_sha256"] is not None:
            return row["dataset_binding_sha256"]
        raw = row["datasets"]
        if raw is not None and (not isinstance(raw, Mapping) or any(
            not isinstance(name, str) or not isinstance(data, Mapping)
            or not all(key in data for key in ("name", "columns", "rows"))
            for name, data in raw.items()
        )):
            raise RuntimeMaterializationError("Legacy dataset payload is invalid for snapshot backfill.")
        fingerprint = hashlib.sha256(canonical_json(raw)).hexdigest()
        legacy = _deserialize_datasets(raw)
        prepared = {name: storage.prepare(tenant_id, name, data)
                    for name, data in legacy.items()}
        restored = {name: storage.load(tenant_id, item.manifest, dataset_name=item.dataset_name,
                                      manifest_sha256=item.manifest_sha256)
                    for name, item in prepared.items()}
        if canonical_json(_serialize_datasets(legacy)) != canonical_json(_serialize_datasets(restored)):
            raise RuntimeMaterializationError(
                "Snapshot backfill requires exact scalar wire equality; version remains on legacy reads."
            )
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT datasets FROM versions WHERE tenant_id=%s AND id=%s FOR UPDATE",
                           (tenant_id, version_id))
            current = cursor.fetchone()
            if current is None:
                raise ResourceNotFoundError("Version", version_id)
            if hashlib.sha256(canonical_json(current["datasets"])).hexdigest() != fingerprint:
                raise IdempotencyConflictError("Legacy dataset changed during snapshot backfill.")
            self._bind_prepared_snapshots(cursor, tenant_id, version_id, prepared)
        return self._snapshot_binding_digest(prepared)

    @_lifecycle_operation
    def materialize_version(
        self,
        tenant_id: str,
        version_id: str,
        *,
        render_plan: Mapping[str, Any],
        runtime_results: Mapping[str, Any] | None = None,
        datasets: Mapping[str, Dataset] | None = None,
        semantic_model: SemanticModel | None = None,
        presentation_ir: PresentationIR | None = None,
        interaction_ir: InteractionIR | None = None,
        credential_scan: Mapping[str, Any] | None = None,
    ) -> None:
        storage = getattr(self, "_snapshot_storage", None)
        prepared = ({name: storage.prepare(tenant_id, name, dataset)
                     for name, dataset in datasets.items()}
                    if storage is not None and datasets is not None else None)
        serialized_datasets = {} if storage else _serialize_datasets(datasets)
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT v.id, v.version_number, v.checksum,
                          v.semantic_model, v.presentation_ir, v.interaction_ir,
                          v.parent_version_id, v.created_by,
                          p.published_version
                   FROM versions v
                   JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                   WHERE v.tenant_id = %s AND v.id = %s
                   FOR UPDATE""",
                (tenant_id, version_id),
            )
            target_v = cursor.fetchone()
            if target_v is None:
                raise ResourceNotFoundError("Version", version_id)

            has_canonical_ir = (
                target_v["semantic_model"] is not None
                or target_v["presentation_ir"] is not None
                or target_v["interaction_ir"] is not None
            )
            is_authored = (target_v["parent_version_id"] is not None or target_v["created_by"] is not None)
            is_published = (
                target_v["published_version"] is not None
                and target_v["version_number"] == target_v["published_version"]
            )

            if has_canonical_ir or is_authored or is_published:
                if semantic_model is not None or presentation_ir is not None or interaction_ir is not None:
                    raise IdempotencyConflictError(
                        "Canonical content of a durable or published version cannot be overwritten by materialization."
                    )
                cursor.execute(
                    """UPDATE versions SET render_plan=%s, runtime_results=%s, datasets=COALESCE(%s,datasets), credential_scan=%s
                       WHERE tenant_id=%s AND id=%s""",
                    (
                        Json(render_plan),
                        Json(runtime_results) if runtime_results is not None else None,
                        None if storage else Json(serialized_datasets),
                        Json(credential_scan) if credential_scan is not None else None,
                        tenant_id,
                        version_id,
                    ),
                )
            else:
                if semantic_model is not None and presentation_ir is not None and interaction_ir is not None:
                    _validate_cross_ir_consistency(semantic_model, presentation_ir, interaction_ir)
                calculated_checksum = (
                    publication_version_checksum(
                        semantic_model.to_dict(), presentation_ir.to_dict(), interaction_ir.to_dict()
                    )
                    if semantic_model is not None and presentation_ir is not None and interaction_ir is not None
                    else None
                )
                cursor.execute(
                    """UPDATE versions SET render_plan=%s, runtime_results=%s, datasets=COALESCE(%s,datasets),
                           semantic_model=%s, presentation_ir=%s, interaction_ir=%s, credential_scan=%s,
                           checksum=COALESCE(%s, checksum)
                       WHERE tenant_id=%s AND id=%s""",
                    (
                        Json(render_plan),
                        Json(runtime_results) if runtime_results is not None else None,
                        None if storage else Json(serialized_datasets),
                        Json(semantic_model.to_dict()) if semantic_model is not None else None,
                        Json(presentation_ir.to_dict()) if presentation_ir is not None else None,
                        Json(interaction_ir.to_dict()) if interaction_ir is not None else None,
                        Json(credential_scan) if credential_scan is not None else None,
                        calculated_checksum,
                        tenant_id,
                        version_id,
                    ),
                )
            if cursor.rowcount != 1:
                raise ResourceNotFoundError("Version", version_id)
            if prepared is not None:
                self._bind_prepared_snapshots(cursor, tenant_id, version_id, prepared)

    def _snapshot_query_metadata(self, tenant_id: str, version_id: str,
                                 datasource: str) -> dict[str, Any] | None:
        from apps.dataviz_service.storage.snapshots import canonical_json, manifest_from_dict

        if not getattr(self, "_snapshot_storage", None):
            return None
        with self.transaction(tenant_id) as cursor:
            cursor.execute(f"""SELECT v.semantic_model,v.presentation_ir,v.interaction_ir,v.checksum,
                       v.dataset_binding_sha256,b.manifest_sha256,b.dataset_name,s.manifest,
                       {_RUNTIME_REVISION_SQL} AS runtime_revision,
                       COALESCE((SELECT jsonb_agg(jsonb_build_array(x.datasource,x.manifest_sha256,x.dataset_name)
                           ORDER BY x.datasource COLLATE "C") FROM version_dataset_bindings x
                           WHERE x.tenant_id=v.tenant_id AND x.version_id=v.id),'[]'::jsonb) AS binding_identity
                       FROM versions v
                       LEFT JOIN version_dataset_bindings b ON b.tenant_id=v.tenant_id
                           AND b.version_id=v.id AND b.datasource=%s
                       LEFT JOIN dataset_snapshots s ON s.tenant_id=b.tenant_id
                           AND s.manifest_sha256=b.manifest_sha256
                       WHERE v.tenant_id=%s AND v.id=%s""", (datasource, tenant_id, version_id))
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        if row["dataset_binding_sha256"] is None:
            return None
        if hashlib.sha256(canonical_json(row["binding_identity"])).hexdigest() != row["dataset_binding_sha256"]:
            raise RuntimeMaterializationError("Version dataset binding digest mismatch.")
        if row["manifest"] is None:
            return {**row, "status": "missing"}
        try:
            manifest = manifest_from_dict(row["manifest"])
            if manifest.tenant_id != tenant_id or manifest.datasource != datasource:
                raise ValueError("Snapshot binding identity mismatch")
            if hashlib.sha256(canonical_json(asdict(manifest))).hexdigest() != row["manifest_sha256"]:
                raise ValueError("Snapshot manifest digest mismatch")
        except (KeyError, TypeError, ValueError) as exc:
            raise RuntimeMaterializationError("Invalid snapshot manifest.") from exc
        return {**row, "snapshot_manifest": manifest,
                "status": "oversized" if manifest.total_rows > self._max_query_rows else "ready"}

    @_lifecycle_operation
    def execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
        _dashboard: _DashboardQueryContext | None = None,
        materialization_token: str | None = None,
    ) -> Dataset:
        if principal is not None and principal.tenant_id != tenant_id:
            raise SemanticRLSUnavailableError("RLS identity does not belong to the tenant.")
        query_started = time.monotonic()
        query = sort_by_outputs(query)
        if _dashboard is not None and _dashboard.scope != (tenant_id, version_id, principal):
            raise RuntimeMaterializationError("Dashboard reads belong to a different request identity.")
        snapshots = _dashboard.snapshots if _dashboard is not None else None

        def check_runtime_version(row: Mapping[str, Any]) -> None:
            if _dashboard is not None:
                _dashboard.check_version(row)
            if materialization_token is not None and materialization_token != _runtime_materialization_token(
                tenant_id, version_id, row["runtime_revision"],
            ):
                raise RuntimeMaterializationChangedError("Dashboard materialization is no longer current.")

        def metadata(datasource: str) -> dict[str, Any] | None:
            if _dashboard is not None and snapshots is None:
                return None

            def read() -> dict[str, Any] | None:
                row = self._snapshot_query_metadata(tenant_id, version_id, datasource)
                if row is not None:
                    check_runtime_version(row)
                return row

            return read() if snapshots is None else snapshots.metadata(datasource, read)

        def load_snapshot(source: Mapping[str, Any]) -> Dataset:
            storage = self._snapshot_storage
            assert storage is not None

            def load() -> Dataset:
                return storage.load(tenant_id, source["snapshot_manifest"],
                    dataset_name=source["dataset_name"], manifest_sha256=source["manifest_sha256"],
                    cache_files=True)

            if snapshots is None:
                return load()
            return snapshots.dataset(source["manifest_sha256"], source["dataset_name"], load)

        cached = _dashboard.legacy.get(query.from_datasource) if _dashboard is not None else None
        row = {"status": "ready"} if cached is not None else metadata(query.from_datasource)
        if row is None:
            with self.transaction(tenant_id) as cursor:
                cursor.execute(
                    _QUERY_DATASET_SQL,
                    (
                        query.from_datasource,
                        query.from_datasource,
                        query.from_datasource,
                        query.from_datasource,
                        self._max_query_rows,
                        query.from_datasource,
                        tenant_id,
                        version_id,
                    ),
                )
                row = cursor.fetchone()
            if row is not None:
                check_runtime_version(row)
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        model = _dashboard.model if _dashboard is not None else _load_semantic_model_for_analytics(row, principal)
        if model is not None and model.rls_intents:
            require_physical_rls_identity(model, query.from_datasource)
        query = relative_dates.expand_relative_dates(
            query, model, _dashboard.anchor if _dashboard is not None else None,
        )
        from apps.dataviz_service.runtime.relationships import (
            materialize_lookups,
            plan_lookups,
            validate_lookup_rls,
        )

        lookup_plan = plan_lookups(model, query)
        roles = (_dashboard.resolve_roles() if _dashboard is not None
                 else self._query_rls_roles(tenant_id, version_id, model, principal))
        revision = row.get("runtime_revision")

        duck = getattr(self, "_duckdb_executor", None)
        limits = duck.limits if duck is not None else DuckDBLimits()
        deadline = query_started + limits.deadline_seconds
        if _dashboard is not None and _dashboard.deadline is not None:
            deadline = min(deadline, _dashboard.deadline)

        def check_budget() -> None:
            if time.monotonic() >= deadline:
                raise QueryDeadlineExceededError("Query deadline exceeded.")

        def deliver(result: Dataset) -> Dataset:
            check_budget()
            if _dashboard is None:
                self._validate_query_delivery(tenant_id, version_id, principal, model, roles, revision)
                check_budget()
            return result

        check_budget()
        if lookup_plan is not None:
            sources = {query.from_datasource: row}
            for entity in lookup_plan.entities[1:]:
                check_budget()
                related = metadata(entity)
                if related is None:
                    raise RuntimeMaterializationError("Relationships require immutable snapshot bindings.")
                if _dashboard is None:
                    _validate_persisted_canonical_triple(related)
                if (related["checksum"], related["dataset_binding_sha256"]) != (
                        row["checksum"], row.get("dataset_binding_sha256")):
                    raise RuntimeMaterializationError("Relationship version binding changed during query.")
                sources[entity] = related
            storage = self._snapshot_storage
            total_input_rows = 0
            total_input_bytes = 0
            for entity, source in sources.items():
                manifest = source.get("snapshot_manifest")
                if manifest is None or source["status"] not in {"ready", "oversized"}:
                    raise RuntimeMaterializationError("Relationships require valid immutable snapshot bindings.")
                input_bytes = sum(file.bytes for file in manifest.files)
                if input_bytes > storage.max_snapshot_bytes:
                    raise QueryInputTooLargeError("Relationship input exceeds snapshot byte budget.")
                total_input_rows += manifest.total_rows
                total_input_bytes += input_bytes
                for (owner, _), column in lookup_plan.physical.items():
                    if owner == entity and column not in {field.name for field in manifest.schema}:
                        raise RuntimeMaterializationError("Relationship physical source_column is missing.")
            if total_input_bytes > storage.max_snapshot_bytes:
                raise QueryInputTooLargeError("Relationship inputs exceed the combined snapshot byte budget.")
            schemas = {entity: {field.name: field for field in source["snapshot_manifest"].schema}
                       for entity, source in sources.items()}
            check_key_schemas(lookup_plan.relationships, lookup_plan.physical, schemas)
            validate_lookup_rls(lookup_plan, {entity: {name: field.physical_type for name, field in schema.items()}
                                              for entity, schema in schemas.items()}, principal, roles)
            parameters = {parameter.name: parameter.default_value for parameter in model.parameters}
            if duck is not None:
                try:
                    result = duck.execute_relationships(
                        deadline=deadline,
                        tenant_id=tenant_id, plan=lookup_plan, parameters=parameters, principal=principal,
                        rls_roles=roles, storage=storage,
                        sources={entity: (source["snapshot_manifest"], source["manifest_sha256"])
                                 for entity, source in sources.items()})
                except UnsupportedQueryError:
                    check_budget()
                else:
                    return deliver(result)
            for entity, source in sources.items():
                if source["snapshot_manifest"].total_rows > self._max_query_rows:
                    raise QueryInputTooLargeError(
                        f"Relationship input {entity!r} exceeds max_query_rows ({self._max_query_rows}).")
            if total_input_rows > self._max_query_rows:
                raise QueryInputTooLargeError("Relationship inputs exceed the combined max_query_rows budget.")
            try:
                datasets = {}
                for entity, source in sources.items():
                    check_budget()
                    datasets[entity] = load_snapshot(source)
            except (KeyError, TypeError, ValueError) as exc:
                raise RuntimeMaterializationError("Invalid relationship snapshot materialization.") from exc
            joined = materialize_lookups(lookup_plan, datasets, check_budget=check_budget,
                                         principal=principal, rls_roles=roles)
            parameters.update(query.parameters)
            result = _execute_local_query(QueryExecutor(parameters=parameters), lookup_plan.query, joined,
                                          limits.max_result_rows)
            return deliver(result)
        status = row["status"]
        use_duck = duck is not None and row.get("snapshot_manifest") is not None
        if status == "missing":
            raise NotImplementedError("query datasource is not materialized")
        if status == "oversized" and not use_duck:
            raise QueryInputTooLargeError(
                f"Dataset {query.from_datasource!r} exceeds the max_query_rows cap "
                f"({self._max_query_rows})."
            )
        if status != "ready" and not (status == "oversized" and use_duck):
            raise RuntimeMaterializationError(
                f"Dataset {query.from_datasource!r} has an invalid persisted materialization."
            )
        if use_duck and duck is not None:
            try:
                result = duck.execute_snapshot(
                    deadline=deadline,
                    tenant_id=tenant_id, version_id=version_id, query=query, model=model,
                    principal=principal, rls_roles=roles, storage=self._snapshot_storage,
                    manifest=row["snapshot_manifest"], dataset_name=row["dataset_name"],
                    manifest_sha256=row["manifest_sha256"])
            except UnsupportedQueryError as exc:
                if model is not None and model.rls_intents:
                    raise SemanticRLSUnavailableError("Secured query cannot be evaluated safely.") from exc
            else:
                return deliver(result)
        if status == "oversized":
            raise QueryInputTooLargeError(
                f"Dataset {query.from_datasource!r} exceeds the max_query_rows cap "
                f"({self._max_query_rows})."
            )
        try:
            if cached is not None:
                dataset = cached
            elif "snapshot_manifest" in row:
                dataset = load_snapshot(row)
            else:
                raw_dataset = row["dataset"]
                for key in ("name", "columns", "rows"):
                    if key not in raw_dataset:
                        raise ValueError(f"Missing dataset {key}")
                if len(raw_dataset["rows"]) > self._max_query_rows:
                    raise QueryInputTooLargeError("Persisted dataset exceeds the query input budget.")
                dataset = _decode_dataset(raw_dataset, query.from_datasource)
                if _dashboard is not None:
                    _dashboard.legacy.clear()
                    _dashboard.legacy[query.from_datasource] = dataset
        except (KeyError, TypeError, ValueError) as exc:
            raise RuntimeMaterializationError(
                f"Dataset {query.from_datasource!r} has an invalid persisted materialization."
            ) from exc
        executor = QueryExecutor(model, principal=principal, rls_roles=roles)
        return deliver(_execute_local_query(
            executor, query, dataset, duck.limits.max_result_rows if duck is not None else self._max_query_rows,
        ))

    def _dashboard_context(
        self, tenant_id: str, version_id: str, principal: Principal | None,
        row: Mapping[str, Any], model: SemanticModel | None, runtime_revision: str | None,
    ) -> _DashboardQueryContext:
        binding = row.get("dataset_binding_sha256")
        return _DashboardQueryContext(
            scope=(tenant_id, version_id, principal), version_identity=_dashboard_version_identity(row),
            model=model,
            snapshots=(DashboardSnapshotReads(
                tenant_id, version_id, row["checksum"], binding, principal, max_rows=self._max_query_rows,
            ) if binding and getattr(self, "_snapshot_storage", None) is not None else None),
            resolve_roles=cache(lambda: self._query_rls_roles(tenant_id, version_id, model, principal)),
            runtime_revision=runtime_revision,
        )

    def _query_version_row(self, tenant_id: str, version_id: str) -> Mapping[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(_QUERY_VERSION_SQL, (tenant_id, version_id))
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        return row

    @_lifecycle_operation
    def get_query_semantic_model(
        self, tenant_id: str, version_id: str, *, principal: Principal,
    ) -> SemanticModel | None:
        if principal.tenant_id != tenant_id or not self.can_read_version(tenant_id, principal.id, version_id):
            raise AccessDeniedError("Version access denied.")
        return _load_semantic_model_for_analytics(self._query_version_row(tenant_id, version_id), principal)

    def execute_query_batch(
        self, tenant_id: str, version_id: str, queries: Sequence[QuerySpec],
        *, principal: Principal | None = None,
        materialization_token: str | None = None,
    ) -> Iterator[Dataset | Exception]:
        if principal is not None and principal.tenant_id != tenant_id:
            raise SemanticRLSUnavailableError("RLS identity does not belong to the tenant.")
        if not 1 <= len(queries) <= QUERY_BATCH_LIMIT:
            raise ValueError("Invalid query batch size.")
        duck = getattr(self, "_duckdb_executor", None)
        limits = duck.limits if duck is not None else DuckDBLimits()
        deadline = time.monotonic() + limits.deadline_seconds
        with self.lifecycle_lease(tenant_id):
            row = self._query_version_row(tenant_id, version_id)
            revision = row["runtime_revision"]
            if materialization_token is not None and materialization_token != _runtime_materialization_token(
                tenant_id, version_id, revision,
            ):
                raise RuntimeMaterializationChangedError("Dashboard materialization is no longer current.")
            model = _load_semantic_model_for_analytics(row, principal)
            dashboard = replace(
                self._dashboard_context(tenant_id, version_id, principal, row, model, revision), deadline=deadline,
                anchor=relative_dates.utc_today(),
            )
            for query in queries:
                if time.monotonic() >= deadline:
                    raise QueryDeadlineExceededError("Dashboard query batch deadline exceeded.")
                try:
                    result = self.execute_query(
                        tenant_id, version_id, query, principal=principal, _dashboard=dashboard,
                    )
                    if len(result.rows) > limits.max_result_rows:
                        raise QueryResultTooLargeError("Query exceeds the result row budget.")
                except (RuntimeMaterializationChangedError, SanitizedServiceError):
                    raise
                except Exception as exc:
                    yield exc
                else:
                    yield result
            if time.monotonic() >= deadline:
                raise QueryDeadlineExceededError("Dashboard query batch deadline exceeded.")
            self._validate_dashboard_delivery(dashboard)
            if time.monotonic() >= deadline:
                raise QueryDeadlineExceededError("Dashboard query batch deadline exceeded.")

    def _validate_dashboard_delivery(self, dashboard: _DashboardQueryContext) -> None:
        model = dashboard.model
        self._validate_query_delivery(*dashboard.scope, model, dashboard.resolve_roles(), dashboard.runtime_revision)

    def _validate_query_delivery(
        self, tenant_id: str, version_id: str, principal: Principal | None, model: SemanticModel | None,
        roles: frozenset[str], revision: str | None,
    ) -> None:
        if roles != self._query_rls_roles(tenant_id, version_id, model, principal):
            raise SemanticRLSUnavailableError("RLS roles changed during the request.")
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                f"SELECT {_RUNTIME_REVISION_SQL} AS runtime_revision FROM versions v WHERE v.tenant_id=%s AND v.id=%s",
                (tenant_id, version_id),
            )
            current = cursor.fetchone()
        if current is None or current["runtime_revision"] != revision:
            raise RuntimeMaterializationChangedError("Dashboard materialization changed during the request.")

    def _query_rls_roles(
        self, tenant_id: str, version_id: str, model: SemanticModel | None, principal: Principal | None,
    ) -> frozenset[str]:
        if model is None or principal is None or not any(policy.roles for policy in model.rls_intents):
            return frozenset()
        version = self.get_version(tenant_id, version_id)
        grants, _ = self.authorization_grants(
            tenant_id, principal.id, organization_id=tenant_id,
            project_id=version.project_id, version_id=version_id,
        )
        return frozenset(grants)

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
        page_id: str | None = None, first_page: bool = False,
        materialization_token: str | None = None,
    ) -> dict[str, Any]:
        if principal is not None and principal.tenant_id != tenant_id:
            raise SemanticRLSUnavailableError("RLS identity does not belong to the tenant.")
        select_page = first_page or page_id is not None
        with self.transaction(tenant_id) as cursor:
            if select_page:
                cursor.execute(_RUNTIME_PAGE_SQL, (page_id, tenant_id, version_id))
            else:
                cursor.execute(
                    f"""SELECT render_plan, runtime_results, credential_scan, semantic_model,
                              {_RUNTIME_REVISION_SQL} AS runtime_revision,
                              presentation_ir, interaction_ir, checksum, dataset_binding_sha256
                       FROM versions v
                       WHERE tenant_id = %s AND id = %s""",
                    (tenant_id, version_id),
                )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Version", version_id)
        model = _load_semantic_model_for_analytics(row, principal)
        results = row["runtime_results"]
        today = relative_dates.utc_today()
        stale = isinstance(results, Mapping) and results.get("as_of") not in (None, today.isoformat())
        recompute = (results is None or stale) and getattr(self, "_snapshot_storage", None) is not None
        materialization_model = model if model is not None and (model.rls_intents or recompute) else None
        runtime_revision = row["runtime_revision"] if select_page or materialization_model is not None else None
        token = _runtime_materialization_token(tenant_id, version_id, runtime_revision) if select_page and runtime_revision else None
        if materialization_token is not None and materialization_token != token:
            raise RuntimeMaterializationChangedError("Dashboard materialization is no longer current.")
        raw_plan = row["render_plan"]
        plan = None
        if materialization_model is not None or (select_page and raw_plan is not None):
            try:
                if not isinstance(raw_plan, Mapping):
                    raise TypeError("Render plan must be an object.")
                plan = RenderPlan.from_dict(raw_plan)
            except (KeyError, TypeError, ValueError) as exc:
                raise RuntimeMaterializationError("Runtime requires a valid render plan.") from exc
        visual_names = None
        if plan is not None and select_page:
            if model is not None:
                validate_runtime_rls_identity(plan, model, principal)
            if first_page and plan.visuals:
                page_id = plan.visuals[0].page or "Overview"
            if page_id is not None:
                visual_names = frozenset(visual.name for visual in plan.visuals if (visual.page or "Overview") == page_id)
        if page_id is not None and not visual_names:
            raise ResourceNotFoundError("Runtime page", page_id)
        if materialization_model is not None and plan is not None:
            dashboard = self._dashboard_context(tenant_id, version_id, principal, row, materialization_model, runtime_revision)
            with self.lifecycle_lease(tenant_id):
                results = materialize_runtime_results(
                    plan, materialization_model, {},
                    query_runner=lambda query: self.execute_query(
                        tenant_id, version_id, query, principal=principal, _dashboard=dashboard,
                    ),
                    reuse_query_results=True,
                    visual_names=visual_names,
                    anchor=today,
                )
                self._validate_dashboard_delivery(dashboard)
        payload = {
            "plan": _viewer_plan(raw_plan, row["interaction_ir"]),
            "results": results,
            "credential_scan": row["credential_scan"],
        }
        if visual_names is not None:
            payload["page_id"] = page_id
            payload["materialization_token"] = token
        if recompute:
            if results is None:
                raise RuntimeMaterializationError("Runtime results are pending; canonical model is unavailable.")
            payload["runtime_state"] = "recomputed" if materialization_model is not None else "stale"
        elif stale:
            payload["runtime_state"] = "stale"
        return payload

    def _principal_allows(
        self, tenant_id: str, principal_id: str, *, organization_id: str,
        project_id: str | None, version_id: str | None, permission: Permission,
    ) -> bool:
        roles, permissions = self.authorization_grants(
            tenant_id, principal_id, organization_id=organization_id,
            project_id=project_id, version_id=version_id,
        )
        if permission.value in permissions:
            return True
        return any(permission in ROLE_PERMISSIONS[Role(role)] for role in roles)

    def can_run_version_jobs(
        self, tenant_id: str, principal_id: str, project_id: str, version_id: str
    ) -> bool:
        try:
            version = self.get_version(tenant_id, version_id)
        except ResourceNotFoundError:
            return False
        if version.project_id != project_id:
            return False
        return self._principal_allows(
            tenant_id, principal_id, organization_id=tenant_id,
            project_id=version.project_id, version_id=version_id,
            permission=Permission.WRITE,
        )

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        covering = """tenant_id=v.tenant_id AND principal_id=%s AND (
            (scope='organization' AND resource_id=v.tenant_id) OR
            (scope='project' AND resource_id=v.project_id) OR
            (scope='version' AND resource_id=v.id))"""
        roles = [role.value for role, permissions in ROLE_PERMISSIONS.items()
                 if Permission.READ in permissions]
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                f"""SELECT 1 FROM versions v JOIN tenants t ON t.id=v.tenant_id
                    WHERE v.tenant_id=%s AND v.id=%s AND t.status='active'
                      AND (EXISTS (SELECT 1 FROM role_assignments WHERE {covering} AND role=ANY(%s))
                        OR EXISTS (SELECT 1 FROM permission_assignments WHERE {covering} AND permission=%s))""",
                (tenant_id, version_id, principal_id, roles, principal_id, Permission.READ.value),
            )
            return cursor.fetchone() is not None

    def authorization_grants(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> tuple[set[str], set[str]]:
        candidates = [("organization", organization_id)]
        if project_id is not None:
            candidates.append(("project", project_id))
        if version_id is not None:
            candidates.append(("version", version_id))
        roles: set[str] = set()
        permissions: set[str] = set()
        with self.transaction(tenant_id) as cursor:
            for scope, resource_id in candidates:
                cursor.execute(
                    """SELECT role FROM role_assignments
                       WHERE tenant_id=%s AND principal_id=%s AND scope=%s AND resource_id=%s""",
                    (tenant_id, principal_id, scope, resource_id),
                )
                roles.update(row["role"] for row in cursor.fetchall())
                cursor.execute(
                    """SELECT permission FROM permission_assignments
                       WHERE tenant_id=%s AND principal_id=%s AND scope=%s AND resource_id=%s""",
                    (tenant_id, principal_id, scope, resource_id),
                )
                permissions.update(row["permission"] for row in cursor.fetchall())
        return roles, permissions

    def principal_identity_grants(
        self, tenant_id: str, principal_id: str
    ) -> tuple[set[str], set[str]]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT role FROM role_assignments
                   WHERE tenant_id=%s AND principal_id=%s""",
                (tenant_id, principal_id),
            )
            roles = {row["role"] for row in cursor.fetchall()}
            cursor.execute(
                """SELECT permission FROM permission_assignments
                   WHERE tenant_id=%s AND principal_id=%s""",
                (tenant_id, principal_id),
            )
            permissions = {row["permission"] for row in cursor.fetchall()}
        return roles, permissions

    def upsert_role_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, role: str
    ) -> None:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                """INSERT INTO role_assignments(tenant_id,principal_id,scope,resource_id,role)
                   VALUES (%s,%s,%s,%s,%s)
                   ON CONFLICT (tenant_id,principal_id,scope,resource_id)
                   DO UPDATE SET role=EXCLUDED.role""",
                (tenant_id, principal_id, scope, resource_id, role),
            )

    def delete_role_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str
    ) -> None:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                """DELETE FROM role_assignments
                   WHERE tenant_id=%s AND principal_id=%s AND scope=%s AND resource_id=%s""",
                (tenant_id, principal_id, scope, resource_id),
            )

    def upsert_permission_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, permission: str
    ) -> None:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                """INSERT INTO permission_assignments(
                       tenant_id,principal_id,scope,resource_id,permission)
                   VALUES (%s,%s,%s,%s,%s)
                   ON CONFLICT DO NOTHING""",
                (tenant_id, principal_id, scope, resource_id, permission),
            )

    def delete_permission_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, permission: str
    ) -> None:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                """DELETE FROM permission_assignments
                   WHERE tenant_id=%s AND principal_id=%s AND scope=%s
                     AND resource_id=%s AND permission=%s""",
                (tenant_id, principal_id, scope, resource_id, permission),
            )

    def consume_api_request(self, tenant_id: str, units: int = 1) -> None:
        if isinstance(units, bool) or not isinstance(units, int) or units < 1:
            raise ValueError("API request units must be a positive integer")
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT COALESCE(q.requests_per_minute, 120) AS minute_limit,
                          COALESCE(q.requests_per_day, 10000) AS day_limit, t.status
                   FROM tenants t LEFT JOIN api_quotas q ON q.tenant_id = t.id
                   WHERE t.id = %s FOR SHARE OF t""",
                (tenant_id,),
            )
            quota = cursor.fetchone()
            if quota is None:
                raise ResourceNotFoundError("Tenant", tenant_id)
            if quota["status"] != "active":
                raise AccessDeniedError("Access denied. Tenant is suspended.")
            for kind, truncation, limit in (
                ("minute", "minute", quota["minute_limit"]),
                ("day", "day", quota["day_limit"]),
            ):
                if limit != 0 and units > limit:
                    raise QuotaExceededError(f"The {kind} request quota was exceeded.")
                cursor.execute(
                    """INSERT INTO api_usage(tenant_id,bucket_kind,bucket_start,request_count)
                       VALUES (%s,%s,date_trunc(%s,now()),%s)
                       ON CONFLICT (tenant_id,bucket_kind,bucket_start)
                       DO UPDATE SET request_count=api_usage.request_count+EXCLUDED.request_count
                       WHERE %s = 0 OR api_usage.request_count + EXCLUDED.request_count <= %s
                       RETURNING request_count""",
                    (tenant_id, kind, truncation, units, limit, limit),
                )
                if cursor.fetchone() is None:
                    raise QuotaExceededError(f"The {kind} request quota was exceeded.")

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
        max_attempts: int = 3,
    ) -> tuple[Job, bool]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT status FROM tenants WHERE id = %s FOR UPDATE", (tenant_id,))
            tenant = cursor.fetchone()
            if tenant is None:
                raise ResourceNotFoundError("Tenant", tenant_id)
            if tenant["status"] != "active":
                raise AccessDeniedError("Access denied. Tenant is suspended.")

            cursor.execute(
                "SELECT * FROM jobs WHERE tenant_id = %s AND idempotency_key = %s",
                (tenant_id, idempotency_key),
            )
            existing = cursor.fetchone()
            if existing is not None:
                equivalent = (
                    existing["project_id"] == project_id
                    and existing["version_id"] == version_id
                    and existing["job_type"] == job_type
                    and (
                        dict(existing["input"] or {}) == dict(input_payload)
                        if existing.get("input_sha256") is None
                        else existing["input_sha256"] == _job_input_sha256(dict(input_payload))
                    )
                    and int(existing["max_attempts"]) == int(max_attempts)
                )
                if not equivalent:
                    raise IdempotencyConflictError(
                        "The idempotency key was already used for a different job request."
                    )
                return self._job(existing), False

            cursor.execute(
                """SELECT COALESCE(q.concurrent_jobs, 3) AS job_limit,
                          count(j.id) AS active_jobs
                    FROM tenants t
                    LEFT JOIN api_quotas q ON q.tenant_id=t.id
                    LEFT JOIN jobs j ON j.tenant_id=t.id AND j.status='RUNNING'
                    WHERE t.id=%s GROUP BY q.concurrent_jobs""",
                (tenant_id,),
            )
            quota = cursor.fetchone()
            if quota is None:
                raise ResourceNotFoundError("Tenant", tenant_id)
            job_limit = int(quota["job_limit"])
            if int(quota["active_jobs"]) >= job_limit:
                raise QuotaExceededError(f"Concurrent job quota reached ({job_limit}).")

            if job_type in ("TABLEAU_IMPORT", "TABLEAU_TO_PBIP", "POWER_BI_IMPORT"):
                cursor.execute(
                    """SELECT v.id, v.version_number, v.semantic_model, v.presentation_ir, v.interaction_ir,
                              v.parent_version_id, v.created_by, p.published_version
                       FROM versions v
                       JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                       WHERE v.tenant_id = %s AND v.project_id = %s AND v.id = %s""",
                    (tenant_id, project_id, version_id),
                )
                v_target = cursor.fetchone()
                if v_target is not None:
                    has_canonical_ir = (
                        v_target["semantic_model"] is not None
                        or v_target["presentation_ir"] is not None
                        or v_target["interaction_ir"] is not None
                    )
                    is_authored = (
                        v_target["parent_version_id"] is not None or v_target["created_by"] is not None
                    )
                    is_published = (
                        v_target["published_version"] is not None
                        and v_target["version_number"] == v_target["published_version"]
                    )
                    if has_canonical_ir or is_authored or is_published:
                        raise IdempotencyConflictError(
                            "Cannot enqueue import job for an already populated or authored version."
                        )

            cursor.execute(
                """INSERT INTO jobs(
                       tenant_id,id,project_id,version_id,job_type,input,status,
                       idempotency_key,max_attempts
                   ) VALUES (%s,%s,%s,%s,%s,%s,'PENDING',%s,%s)
                   RETURNING *""",
                (
                    tenant_id,
                    job_id,
                    project_id,
                    version_id,
                    job_type,
                    Json(input_payload),
                    idempotency_key,
                    max_attempts,
                ),
            )
            row = cursor.fetchone()
        return self._job(row), True

    def get_job(self, tenant_id: str, job_id: str) -> Job:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT * FROM jobs WHERE tenant_id = %s AND id = %s",
                (tenant_id, job_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Job", job_id)
        return self._job(row)

    def get_job_input(self, tenant_id: str, job_id: str) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT input FROM jobs WHERE tenant_id = %s AND id = %s",
                (tenant_id, job_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Job", job_id)
        return dict(row["input"])

    def get_job_checkpoint(self, tenant_id: str, job_id: str) -> Mapping[str, Any] | None:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT checkpoint FROM jobs WHERE tenant_id = %s AND id = %s",
                (tenant_id, job_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Job", job_id)
        checkpoint = row["checkpoint"]
        return dict(checkpoint) if checkpoint is not None else None

    def count_jobs_by_status(self, tenant_id: str, status: str) -> int:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM jobs WHERE tenant_id = %s AND status = %s",
                (tenant_id, status),
            )
            row = cursor.fetchone()
        return int(row["n"]) if row else 0

    def claim_job(self, tenant_id: str, *, lease_seconds: int = 300) -> tuple[Job, str] | None:
        if lease_seconds <= 0:
            raise ValueError("lease_seconds must be positive")
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT status FROM tenants WHERE id = %s FOR UPDATE", (tenant_id,))
            tenant = cursor.fetchone()
            if tenant is None:
                raise ResourceNotFoundError("Tenant", tenant_id)
            if tenant["status"] != "active":
                return None
            cursor.execute(
                """SELECT COALESCE(q.concurrent_jobs, 3) AS job_limit,
                          count(j.id) AS active_jobs
                    FROM tenants t
                    LEFT JOIN api_quotas q ON q.tenant_id=t.id
                    LEFT JOIN jobs j ON j.tenant_id=t.id AND j.status='RUNNING'
                    WHERE t.id=%s GROUP BY q.concurrent_jobs""",
                (tenant_id,),
            )
            quota = cursor.fetchone()
            if quota is None:
                raise ResourceNotFoundError("Tenant", tenant_id)
            if int(quota["active_jobs"]) >= int(quota["job_limit"]):
                return None

            cursor.execute(
                """SELECT * FROM jobs
                   WHERE tenant_id = %s AND status = 'PENDING' AND attempt < max_attempts
                   ORDER BY created_at, id
                   FOR UPDATE SKIP LOCKED LIMIT 1""",
                (tenant_id,),
            )
            row = cursor.fetchone()
            if row is None:
                return None
            token = secrets.token_urlsafe(32)
            cursor.execute(
                """UPDATE jobs SET status='RUNNING', lease_token=%s,
                   lease_expires_at=clock_timestamp() + %s * interval '1 second', attempt=attempt+1,
                   error_code=NULL, error_message=NULL,
                   started_at=COALESCE(started_at, now())
                   WHERE tenant_id=%s AND id=%s RETURNING *""",
                (token, lease_seconds, tenant_id, row["id"]),
            )
            claimed = cursor.fetchone()
        return self._job(claimed), token

    @staticmethod
    def _lock_running_job(cursor: Any, tenant_id: str, job_id: str) -> bool:
        cursor.execute(
            "SELECT id FROM jobs WHERE tenant_id=%s AND id=%s AND status='RUNNING' FOR UPDATE",
            (tenant_id, job_id),
        )
        return cursor.fetchone() is not None

    def heartbeat_job(
        self, tenant_id: str, job_id: str, lease_token: str, *, lease_seconds: int = 300
    ) -> bool:
        if lease_seconds <= 0:
            raise ValueError("lease_seconds must be positive")
        with self.transaction(tenant_id) as cursor:
            if not self._lock_running_job(cursor, tenant_id, job_id):
                return False
            cursor.execute(
                """UPDATE jobs SET lease_expires_at = clock_timestamp() + %s * interval '1 second'
                   WHERE tenant_id = %s AND id = %s AND status = 'RUNNING'
                     AND lease_token = %s AND lease_expires_at > clock_timestamp()""",
                (lease_seconds, tenant_id, job_id, lease_token),
            )
            return cursor.rowcount == 1

    def checkpoint_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        checkpoint: Mapping[str, Any],
    ) -> bool:
        with self.transaction(tenant_id) as cursor:
            if not self._lock_running_job(cursor, tenant_id, job_id):
                return False
            cursor.execute(
                """UPDATE jobs SET checkpoint = %s
                   WHERE tenant_id = %s AND id = %s AND status = 'RUNNING'
                     AND lease_token = %s AND lease_expires_at > clock_timestamp()""",
                (Json(checkpoint), tenant_id, job_id, lease_token),
            )
            return cursor.rowcount == 1

    def complete_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        result: Mapping[str, Any],
    ) -> bool:
        with self.transaction(tenant_id) as cursor:
            if not self._lock_running_job(cursor, tenant_id, job_id):
                return False
            cursor.execute(
                """UPDATE jobs SET status='COMPLETED', result=%s, completed_at=clock_timestamp(),
                       error_code=NULL, error_message=NULL,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND id=%s AND status='RUNNING'
                     AND lease_token=%s AND lease_expires_at > clock_timestamp()""",
                (Json(result), tenant_id, job_id, lease_token),
            )
            return cursor.rowcount == 1

    @_lifecycle_operation
    def complete_version_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        *,
        project_id: str,
        version_id: str,
        result: Mapping[str, Any],
        materialization: Mapping[str, Any],
    ) -> bool:
        storage = getattr(self, "_snapshot_storage", None)
        prepared = None
        if storage is not None:
            with self.transaction(tenant_id) as cursor:
                cursor.execute("""SELECT id FROM jobs
                           WHERE tenant_id=%s AND id=%s AND status='RUNNING'
                             AND lease_token=%s AND lease_expires_at > clock_timestamp()
                             AND project_id=%s AND version_id=%s""",
                           (tenant_id, job_id, lease_token, project_id, version_id))
                if cursor.fetchone() is None:
                    return False
            datasets = materialization.get("datasets")
            if datasets is not None and not isinstance(datasets, Mapping):
                raise ValueError("datasets materialization is invalid")
            typed: dict[str, Dataset] = {}
            for name, dataset in (datasets or {}).items():
                if not isinstance(dataset, Dataset):
                    raise ValueError("datasets materialization contains a non-Dataset value")
                typed[str(name)] = dataset
            prepared = {name: storage.prepare(tenant_id, name, dataset)
                        for name, dataset in typed.items()}
        with self.transaction(tenant_id) as cursor:
            if not self._lock_running_job(cursor, tenant_id, job_id):
                return False
            cursor.execute(
                """UPDATE jobs
                   SET status='COMPLETED', result=%s, completed_at=clock_timestamp(),
                       error_code=NULL, error_message=NULL,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND id=%s AND status='RUNNING'
                     AND lease_token=%s AND lease_expires_at > clock_timestamp()
                     AND project_id=%s AND version_id=%s
                   RETURNING id""",
                (Json(result), tenant_id, job_id, lease_token, project_id, version_id),
            )
            if cursor.fetchone() is None:
                return False

            render_plan = materialization.get("render_plan")
            runtime_results = materialization.get("runtime_results")
            datasets = materialization.get("datasets")
            semantic_model = materialization.get("semantic_model")
            presentation_ir = materialization.get("presentation_ir")
            interaction_ir = materialization.get("interaction_ir")
            credential_scan = materialization.get("credential_scan")
            if not isinstance(render_plan, Mapping):
                raise ValueError("render_plan materialization is required")
            if runtime_results is not None and not isinstance(runtime_results, Mapping):
                raise ValueError("runtime_results materialization is invalid")
            if datasets is not None and not isinstance(datasets, Mapping):
                raise ValueError("datasets materialization is invalid")
            if semantic_model is not None and not isinstance(semantic_model, SemanticModel):
                raise ValueError("semantic_model materialization is invalid")
            if presentation_ir is not None and not isinstance(presentation_ir, PresentationIR):
                raise ValueError("presentation_ir materialization is invalid")
            if interaction_ir is not None and not isinstance(interaction_ir, InteractionIR):
                raise ValueError("interaction_ir materialization is invalid")
            if (semantic_model is None) != (presentation_ir is None) or (
                semantic_model is None
            ) != (interaction_ir is None):
                raise ValueError("canonical version materialization requires all three IRs together")
            if credential_scan is not None and not isinstance(credential_scan, Mapping):
                raise ValueError("credential_scan materialization is invalid")
            typed_datasets: dict[str, Dataset] = {}
            for name, dataset in (datasets or {}).items():
                if not isinstance(dataset, Dataset):
                    raise ValueError("datasets materialization contains a non-Dataset value")
                typed_datasets[str(name)] = dataset
            serialized_datasets = {} if storage else _serialize_datasets(typed_datasets)

            cursor.execute(
                """SELECT v.id, v.version_number, v.checksum,
                          v.semantic_model, v.presentation_ir, v.interaction_ir,
                          v.parent_version_id, v.created_by,
                          p.published_version
                   FROM versions v
                   JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                   WHERE v.tenant_id = %s AND v.project_id = %s AND v.id = %s
                   FOR UPDATE""",
                (tenant_id, project_id, version_id),
            )
            target_v = cursor.fetchone()
            if target_v is None:
                raise ResourceNotFoundError("Version", version_id)

            has_canonical_ir = (
                target_v["semantic_model"] is not None
                or target_v["presentation_ir"] is not None
                or target_v["interaction_ir"] is not None
            )
            is_authored = (target_v["parent_version_id"] is not None or target_v["created_by"] is not None)
            is_published = (
                target_v["published_version"] is not None
                and target_v["version_number"] == target_v["published_version"]
            )

            if has_canonical_ir or is_authored or is_published:
                if semantic_model is not None or presentation_ir is not None or interaction_ir is not None:
                    raise IdempotencyConflictError(
                        "Canonical content of a durable or published version cannot be overwritten by job completion."
                    )
                cursor.execute(
                    f"""UPDATE versions
                       SET render_plan=%s, runtime_results=%s, datasets={"COALESCE(%s,datasets)" if storage else "%s"}, credential_scan=%s
                       WHERE tenant_id=%s AND project_id=%s AND id=%s""",
                    (
                        Json(render_plan),
                        Json(runtime_results) if runtime_results is not None else None,
                        None if storage else Json(serialized_datasets),
                        Json(credential_scan) if credential_scan is not None else None,
                        tenant_id,
                        project_id,
                        version_id,
                    ),
                )
            else:
                if semantic_model is not None and presentation_ir is not None and interaction_ir is not None:
                    _validate_cross_ir_consistency(semantic_model, presentation_ir, interaction_ir)
                calculated_checksum = (
                    publication_version_checksum(
                        semantic_model.to_dict(), presentation_ir.to_dict(), interaction_ir.to_dict()
                    )
                    if semantic_model is not None and presentation_ir is not None and interaction_ir is not None
                    else None
                )
                cursor.execute(
                    f"""UPDATE versions
                       SET render_plan=%s, runtime_results=%s, datasets={"COALESCE(%s,datasets)" if storage else "%s"},
                           semantic_model=%s, presentation_ir=%s, interaction_ir=%s,
                           credential_scan=%s, checksum=COALESCE(%s, checksum)
                       WHERE tenant_id=%s AND project_id=%s AND id=%s""",
                    (
                        Json(render_plan),
                        Json(runtime_results) if runtime_results is not None else None,
                        None if storage else Json(serialized_datasets),
                        Json(semantic_model.to_dict()) if semantic_model is not None else None,
                        Json(presentation_ir.to_dict()) if presentation_ir is not None else None,
                        Json(interaction_ir.to_dict()) if interaction_ir is not None else None,
                        Json(credential_scan) if credential_scan is not None else None,
                        calculated_checksum,
                        tenant_id,
                        project_id,
                        version_id,
                    ),
                )
            if cursor.rowcount != 1:
                raise ResourceNotFoundError("Version", version_id)
            if prepared is not None:
                self._bind_prepared_snapshots(cursor, tenant_id, version_id, prepared)
        return True

    def fail_job(
        self,
        tenant_id: str,
        job_id: str,
        lease_token: str,
        *,
        error_code: str,
        error_message: str,
        retryable: bool,
    ) -> bool:
        with self.transaction(tenant_id) as cursor:
            if not self._lock_running_job(cursor, tenant_id, job_id):
                return False
            cursor.execute(
                """UPDATE jobs
                   SET status = CASE WHEN %s AND attempt < max_attempts THEN 'PENDING'
                                     ELSE 'FAILED' END,
                       error_code=%s, error_message=%s,
                       completed_at=CASE WHEN %s AND attempt < max_attempts
                                         THEN NULL ELSE clock_timestamp() END,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND id=%s AND status='RUNNING'
                     AND lease_token=%s AND lease_expires_at > clock_timestamp()""",
                (
                    retryable,
                    error_code,
                    error_message,
                    retryable,
                    tenant_id,
                    job_id,
                    lease_token,
                ),
            )
            return cursor.rowcount == 1

    def cancel_job(self, tenant_id: str, job_id: str) -> bool:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE jobs SET status='CANCELLED', completed_at=now(),
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND id=%s AND status IN ('PENDING','RUNNING')""",
                (tenant_id, job_id),
            )
            return cursor.rowcount == 1

    def recover_expired_jobs(self, tenant_id: str) -> tuple[int, int]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute("SELECT id FROM tenants WHERE id=%s AND status='active' FOR SHARE", (tenant_id,))
            if cursor.fetchone() is None:
                return 0, 0
            cursor.execute(
                """UPDATE jobs SET status='PENDING', lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND status='RUNNING' AND lease_expires_at <= now()
                     AND attempt < max_attempts""",
                (tenant_id,),
            )
            requeued = cursor.rowcount
            cursor.execute(
                """UPDATE jobs SET status='FAILED', completed_at=now(),
                       error_code='ATTEMPTS_EXHAUSTED',
                       error_message='The execution retry budget was exhausted.',
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=%s AND status='RUNNING' AND lease_expires_at <= now()
                     AND attempt >= max_attempts""",
                (tenant_id,),
            )
            failed = cursor.rowcount
        return requeued, failed

    @staticmethod
    def _job(row: Mapping[str, Any] | None) -> Job:
        if row is None:
            raise RuntimeError("PostgreSQL did not return a job row")
        return Job.model_validate(
            {
                "id": row["id"],
                "tenant_id": row["tenant_id"],
                "project_id": row["project_id"],
                "version_id": row["version_id"],
                "job_type": row["job_type"],
                "status": JobStatus(row["status"]),
                "idempotency_key": row["idempotency_key"],
                "created_at": row["created_at"],
                "started_at": row.get("started_at"),
                "completed_at": row.get("completed_at"),
                "error_code": row.get("error_code"),
                "error_message": row.get("error_message"),
            }
        )

    def prune_terminal_jobs(self, tenant_id: str, older_than: timedelta, now: datetime) -> int:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT id, job_type, input FROM jobs
                    WHERE tenant_id=%s AND status IN ('COMPLETED','FAILED','CANCELLED')
                      AND completed_at IS NOT NULL AND completed_at <= %s
                      AND input_sha256 IS NULL
                      AND jsonb_typeof(input) = 'object'
                    ORDER BY completed_at, id LIMIT 100 FOR UPDATE SKIP LOCKED""",
                (tenant_id, now - older_than),
            )
            rows = cursor.fetchall()
            for row in rows:
                original = row["input"]
                digest = _job_input_sha256(original)
                retained = ({"schedule_id": original["schedule_id"]}
                            if row["job_type"] == "ENTERPRISE_REFRESH" and "schedule_id" in original
                            else {})
                cursor.execute(
                    """UPDATE jobs SET input_sha256=%s, input=%s, checkpoint=NULL
                       WHERE tenant_id=%s AND id=%s""",
                    (digest, Json(retained), tenant_id, row["id"]),
                )
            return len(rows)

    def prune_settled_proposals(self, tenant_id: str, older_than: timedelta, now: datetime) -> int:
        after: tuple[Any, str] | None = None
        compacted = 0
        while compacted < 100:
            with self.transaction(tenant_id) as cursor:
                continuation = " AND (decided_at, proposal_id) > (%s,%s)" if after else ""
                params = (tenant_id, now - older_than, *after) if after else (tenant_id, now - older_than)
                cursor.execute(
                    """SELECT * FROM agent_proposals
                        WHERE tenant_id=%s AND status IN ('approved','rejected')
                          AND decided_at IS NOT NULL AND decided_at <= %s
                          AND proposal_payload ? 'candidate'""" + continuation + """
                        ORDER BY decided_at, proposal_id LIMIT 100 FOR UPDATE SKIP LOCKED""",
                    params,
                )
                rows = cursor.fetchall()
                for row in rows:
                    retained = _retained_proposal_payload(row)
                    if retained is None:
                        continue
                    cursor.execute(
                        """UPDATE agent_proposals SET proposal_payload=%s
                           WHERE tenant_id=%s AND proposal_id=%s""",
                        (Json(retained), tenant_id, row["proposal_id"]),
                    )
                    compacted += 1
                    if compacted == 100:
                        break
                if len(rows) < 100:
                    break
                after = (rows[-1]["decided_at"], rows[-1]["proposal_id"])
        return compacted

    def prune_api_usage(self, tenant_id: str, older_than: timedelta, now: datetime) -> int:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "DELETE FROM api_usage WHERE tenant_id=%s AND bucket_start <= %s",
                (tenant_id, now - older_than),
            )
            return cursor.rowcount

    def resolve_publication_snapshot(
        self,
        resource: Any,
        target_version: int,
        *,
        base_version: int | None,
    ) -> PublicationSnapshot:
        project_id = getattr(resource, "project_id", None)
        if not project_id:
            raise ValueError("publication resource must identify a project")
        tenant_id = resource.tenant_id
        with self.transaction(tenant_id) as cursor:
            target_checksum, diff_payload = self._publication_review(
                cursor, tenant_id, project_id, target_version, base_version
            )
        return PublicationSnapshot(
            tenant_id=tenant_id,
            organization_id=resource.organization_id,
            project_id=project_id,
            target_version=target_version,
            checksum=target_checksum,
            diff_payload=diff_payload,
        )

    def _publication_review(
        self,
        cursor: Any,
        tenant_id: str,
        project_id: str,
        target_version: int,
        base_version: int | None,
    ) -> tuple[str, dict[str, Any]]:
        target_payload, target_checksum, target_data = self._publication_version_side(
            cursor, tenant_id, project_id, target_version, label="target"
        )
        base_payload: dict[str, Any] | None = None
        base_data: dict[str, Any] | None = None
        if base_version is not None:
            base_payload, _, base_data = self._publication_version_side(
                cursor, tenant_id, project_id, base_version, label="base"
            )
        diff_payload = publication_version_diff_payload(
            base_payload,
            target_payload,
            base_version=base_version,
            target_version=target_version,
            base_data=base_data,
            target_data=target_data,
        )
        return target_checksum, diff_payload

    @staticmethod
    def _publication_version_side(
        cursor: Any,
        tenant_id: str,
        project_id: str,
        version_number: int,
        *,
        label: str,
    ) -> tuple[dict[str, Any], str, dict[str, Any]]:
        cursor.execute(
            """SELECT id, checksum, semantic_model, presentation_ir, interaction_ir,
                      dataset_binding_sha256,
                      COALESCE(datasets NOT IN ('{}'::jsonb, 'null'::jsonb), false)
                          AS has_legacy_data
               FROM versions
               WHERE tenant_id=%s AND project_id=%s AND version_number=%s
               FOR SHARE""",
            (tenant_id, project_id, version_number),
        )
        row = cursor.fetchone()
        if row is None:
            raise PublicationConflictError(f"Authoritative {label} version does not exist.")
        payload, checksum = _publication_ir_payload(
            row["semantic_model"], row["presentation_ir"], row["interaction_ir"]
        )
        if row["checksum"] != checksum:
            raise PublicationConflictError(
                f"The durable {label} checksum does not match its canonical three-IR content."
            )
        cursor.execute(
            """SELECT b.datasource, b.manifest_sha256, b.dataset_name,
                      s.manifest, s.logical_content_sha256, s.total_rows
               FROM version_dataset_bindings b
               LEFT JOIN dataset_snapshots s
                 ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256
               WHERE b.tenant_id=%s AND b.version_id=%s
               ORDER BY b.datasource COLLATE "C"
            """,
            (tenant_id, row["id"]),
        )
        evidence = _publication_data_evidence(
            tenant_id,
            row["dataset_binding_sha256"],
            row["has_legacy_data"],
            list(cursor.fetchall()),
        )
        return payload, checksum, evidence

    def save_publication_candidate(
        self, candidate: PublicationCandidate
    ) -> PublicationCandidate:
        try:
            with self.transaction(candidate.tenant_id) as cursor:
                cursor.execute(
                    """INSERT INTO publication_candidates(
                           id, tenant_id, organization_id, project_id, target_version,
                           expected_published_version, kind, target_checksum, diff_sha256,
                           requested_by, requested_at
                       ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                       ON CONFLICT (tenant_id,id) DO NOTHING
                       RETURNING *""",
                    (
                        candidate.id,
                        candidate.tenant_id,
                        candidate.organization_id,
                        candidate.project_id,
                        candidate.target_version,
                        candidate.expected_published_version,
                        candidate.kind.value,
                        candidate.target_checksum,
                        candidate.diff_sha256,
                        candidate.requested_by,
                        candidate.requested_at,
                    ),
                )
                row = cursor.fetchone()
                if row is None:
                    cursor.execute(
                        "SELECT * FROM publication_candidates WHERE tenant_id=%s AND id=%s",
                        (candidate.tenant_id, candidate.id),
                    )
                    row = cursor.fetchone()
                    if row is None:
                        raise RuntimeError("PostgreSQL did not return a publication candidate")
                    existing = self._publication_candidate(row)
                    if _candidate_identity(existing) != _candidate_identity(candidate):
                        raise IdempotencyConflictError(
                            "Publication candidate id already exists with a different immutable identity."
                        )
                    return existing
        except ForeignKeyViolation as exc:
            raise PublicationConflictError(
                "Publication target does not reference an existing durable project/version."
            ) from exc
        return self._publication_candidate(row)

    def get_publication_candidate(
        self, tenant_id: str, candidate_id: str
    ) -> PublicationCandidate:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT * FROM publication_candidates WHERE tenant_id=%s AND id=%s",
                (tenant_id, candidate_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("publication_candidate", candidate_id)
        return self._publication_candidate(row)

    def save_publication_approval(self, approval: ApprovalRecord) -> ApprovalRecord:
        with self.transaction(approval.tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO publication_approvals(
                       id, candidate_id, tenant_id, organization_id, project_id,
                       target_version, kind, target_checksum, diff_sha256,
                       approved_by, approved_at
                   )
                   SELECT %s, c.id, c.tenant_id, c.organization_id, c.project_id,
                          c.target_version, c.kind, c.target_checksum, c.diff_sha256,
                          %s, %s
                   FROM publication_candidates c
                   WHERE c.tenant_id=%s AND c.id=%s AND c.requested_by <> %s
                   ON CONFLICT DO NOTHING
                   RETURNING *""",
                (
                    approval.id,
                    approval.approved_by,
                    approval.approved_at,
                    approval.tenant_id,
                    approval.candidate_id,
                    approval.approved_by,
                ),
            )
            row = cursor.fetchone()
            if row is None:
                cursor.execute(
                    """SELECT a.* FROM publication_approvals a
                       WHERE a.tenant_id=%s AND a.candidate_id=%s""",
                    (approval.tenant_id, approval.candidate_id),
                )
                row = cursor.fetchone()
                if row is not None:
                    return self._publication_approval(row)
                cursor.execute(
                    "SELECT requested_by FROM publication_candidates WHERE tenant_id=%s AND id=%s",
                    (approval.tenant_id, approval.candidate_id),
                )
                candidate = cursor.fetchone()
                if candidate is None:
                    raise ResourceNotFoundError("publication_candidate", approval.candidate_id)
                if candidate["requested_by"] == approval.approved_by:
                    raise PublicationApprovalError(
                        "The publication requester cannot approve the same candidate."
                    )
                raise IdempotencyConflictError(
                    "Publication approval identity conflicts with an existing approval."
                )
        return self._publication_approval(row)

    def get_publication_approval(self, tenant_id: str, approval_id: str) -> ApprovalRecord:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT * FROM publication_approvals WHERE tenant_id=%s AND id=%s",
                (tenant_id, approval_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("publication_approval", approval_id)
        return self._publication_approval(row)

    def activate_publication(
        self,
        tenant_id: str,
        *,
        candidate_id: str,
        approval_id: str,
        published_by: str,
    ) -> PublicationRecord:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                "SELECT * FROM publication_candidates WHERE tenant_id=%s AND id=%s",
                (tenant_id, candidate_id),
            )
            candidate_row = cursor.fetchone()
            if candidate_row is None:
                raise ResourceNotFoundError("publication_candidate", candidate_id)
            candidate = self._publication_candidate(candidate_row)
            self._workspace_require_permission(
                cursor, tenant_id, published_by, "project", candidate.project_id,
                Permission.REVERT if candidate.kind is PublicationKind.ROLLBACK else Permission.PUBLISH,
                organization_id=candidate.organization_id,
            )

            cursor.execute(
                "SELECT * FROM publication_approvals WHERE tenant_id=%s AND id=%s",
                (tenant_id, approval_id),
            )
            approval_row = cursor.fetchone()
            if approval_row is None:
                raise ResourceNotFoundError("publication_approval", approval_id)
            approval = self._publication_approval(approval_row)
            if approval.candidate_id != candidate.id:
                raise PublicationApprovalError(
                    "Approval belongs to a different publication candidate."
                )
            if (
                approval.target_checksum != candidate.target_checksum
                or approval.diff_sha256 != candidate.diff_sha256
                or approval.target_version != candidate.target_version
                or approval.kind is not candidate.kind
            ):
                raise PublicationApprovalError(
                    "Approval immutable identity does not match the publication candidate."
                )

            cursor.execute(
                """SELECT published_version, published_record_id FROM projects
                   WHERE tenant_id=%s AND id=%s FOR UPDATE""",
                (tenant_id, candidate.project_id),
            )
            project = cursor.fetchone()
            if project is None:
                raise ResourceNotFoundError("Project", candidate.project_id)

            cursor.execute(
                "SELECT * FROM publication_records WHERE tenant_id=%s AND approval_id=%s",
                (tenant_id, approval_id),
            )
            replay = cursor.fetchone()
            if replay is not None:
                record = self._publication_record(replay)
                if record.candidate_id != candidate_id or record.published_by != published_by:
                    raise IdempotencyConflictError(
                        "Publication approval was already consumed by a different activation."
                    )
                return record

            current = project["published_version"]
            if current != candidate.expected_published_version:
                raise PublicationConflictError(
                    "Publication candidate is stale because the published version changed after review."
                )

            target_checksum, diff_payload = self._publication_review(
                cursor, tenant_id, candidate.project_id, candidate.target_version, current
            )
            if candidate.target_checksum != target_checksum:
                raise PublicationConflictError(
                    "The authoritative target version changed after the candidate was reviewed."
                )
            if publication_diff_sha256(diff_payload) != candidate.diff_sha256:
                raise PublicationConflictError(
                    "The authoritative reviewed diff (three-IR or data evidence) changed after "
                    "candidate creation; recreate the publication candidate."
                )
            if candidate.kind is PublicationKind.ROLLBACK:
                cursor.execute(
                    """SELECT 1 FROM publication_records
                       WHERE tenant_id=%s AND project_id=%s AND target_version=%s
                       LIMIT 1""",
                    (tenant_id, candidate.project_id, candidate.target_version),
                )
                if cursor.fetchone() is None:
                    raise PublicationConflictError(
                        "Rollback target was never published by this authority."
                    )

            record_id = str(__import__("uuid").uuid4())
            try:
                cursor.execute(
                    """INSERT INTO publication_records(
                           id, candidate_id, approval_id, tenant_id, organization_id,
                           project_id, previous_version, target_version, kind,
                           target_checksum, diff_sha256, approved_by, approved_at,
                           published_by, published_at
                       ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,now())
                       RETURNING *""",
                    (
                        record_id,
                        candidate.id,
                        approval.id,
                        tenant_id,
                        candidate.organization_id,
                        candidate.project_id,
                        current,
                        candidate.target_version,
                        candidate.kind.value,
                        candidate.target_checksum,
                        candidate.diff_sha256,
                        approval.approved_by,
                        approval.approved_at,
                        published_by,
                    ),
                )
            except UniqueViolation as exc:
                raise IdempotencyConflictError(
                    "Publication approval has already been consumed."
                ) from exc
            record_row = cursor.fetchone()
            cursor.execute(
                """UPDATE projects SET published_version=%s, published_record_id=%s
                   WHERE tenant_id=%s AND id=%s
                     AND published_version IS NOT DISTINCT FROM %s""",
                (
                    candidate.target_version,
                    record_id,
                    tenant_id,
                    candidate.project_id,
                    current,
                ),
            )
            if cursor.rowcount != 1:
                raise PublicationConflictError(
                    "Project publication pointer changed during activation."
                )
            return self._publication_record(record_row)

    def get_published_version(self, tenant_id: str, project_id: str) -> int | None:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT published_version FROM projects WHERE tenant_id=%s AND id=%s",
                (tenant_id, project_id),
            )
            row = cursor.fetchone()
        if row is None:
            raise ResourceNotFoundError("Project", project_id)
        return row["published_version"]

    def get_publication_history(
        self, tenant_id: str, project_id: str
    ) -> tuple[PublicationRecord, ...]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT * FROM publication_records
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY published_at, id""",
                (tenant_id, project_id),
            )
            rows = cursor.fetchall()
        return tuple(self._publication_record(row) for row in rows)

    def save_agent_proposal(self, proposal: Proposal) -> Proposal:
        if proposal.status != "pending":
            raise IdempotencyConflictError("Only pending agent proposals can be persisted.")
        if not proposal.author.strip():
            raise IdempotencyConflictError("A durable proposal requires an authenticated author.")
        if any(operation.target == "rls_intent" for operation in proposal.ops):
            raise IdempotencyConflictError(
                "Agent proposals cannot mutate semantic RLS policy without a dedicated security capability."
            )
        if not all(
            value is not None
            for value in (
                proposal.candidate_semantic,
                proposal.candidate_presentation,
                proposal.candidate_interaction,
            )
        ):
            raise IdempotencyConflictError("A durable proposal requires a complete three-IR candidate.")
        assert proposal.candidate_semantic is not None
        assert proposal.candidate_presentation is not None
        assert proposal.candidate_interaction is not None
        if (
            proposal.candidate_presentation.doc_id != proposal.doc_id
            or proposal.candidate_interaction.doc_id != proposal.doc_id
        ):
            raise IdempotencyConflictError("Proposal document identity does not match its candidate IRs.")

        identity = proposal_identity_payload(proposal)
        digest = proposal_sha256(proposal)
        candidate = publication_version_payload(
            proposal.candidate_semantic.to_dict(),
            proposal.candidate_presentation.to_dict(),
            proposal.candidate_interaction.to_dict(),
        )
        candidate_checksum = publication_version_checksum(
            candidate["semantic"], candidate["presentation"], candidate["interaction"]
        )
        if identity.get("candidate_checksum") != candidate_checksum:
            raise IdempotencyConflictError("Proposal candidate checksum is inconsistent with its identity.")
        payload = {
            "identity": identity,
            "candidate": candidate,
            "candidate_checksum": candidate_checksum,
        }
        with self.transaction(proposal.tenant_id) as cursor:
            cursor.execute(
                """SELECT status, proposal_sha256, proposal_payload FROM agent_proposals
                   WHERE tenant_id=%s AND proposal_id=%s FOR SHARE""",
                (proposal.tenant_id, proposal.proposal_id),
            )
            existing = cursor.fetchone()
            if existing is not None:
                stored = existing["proposal_payload"]
                compacted_replay = (
                    existing["status"] in ("approved", "rejected")
                    and stored == {"identity": identity, "candidate_checksum": candidate_checksum}
                )
                if existing["proposal_sha256"] == digest and (stored == payload or compacted_replay):
                    return proposal
                raise IdempotencyConflictError(
                    "The proposal_id is already bound to different immutable content."
                )
            cursor.execute(
                """SELECT id, checksum, semantic_model, presentation_ir, interaction_ir
                   FROM versions
                   WHERE tenant_id=%s AND project_id=%s AND version_number=%s
                   FOR SHARE""",
                (proposal.tenant_id, proposal.project_id, proposal.base_version),
            )
            base = cursor.fetchone()
            if base is None:
                raise ResourceNotFoundError("Version", str(proposal.base_version))
            _, authoritative_checksum = _publication_ir_payload(
                base["semantic_model"], base["presentation_ir"], base["interaction_ir"]
            )
            if base["checksum"] != authoritative_checksum:
                raise IdempotencyConflictError("The proposal base version has an invalid canonical checksum.")
            if proposal.base_checksum != authoritative_checksum or proposal.head_checksum != authoritative_checksum:
                raise IdempotencyConflictError("The proposal is not bound to the authoritative base checksum.")
            base_semantic = SemanticModel.from_dict(base["semantic_model"])
            base_presentation = PresentationIR.from_dict(base["presentation_ir"])
            base_interaction = InteractionIR.from_dict(base["interaction_ir"])
            expected_semantic, expected_presentation, expected_interaction = (
                _materialize_authoring_candidate(
                    base_semantic,
                    base_presentation,
                    base_interaction,
                    list(proposal.ops),
                    list(proposal.presentation_ops),
                    list(proposal.interaction_ops),
                )
            )
            expected_checksum = publication_version_checksum(
                expected_semantic.to_dict(),
                expected_presentation.to_dict(),
                expected_interaction.to_dict(),
            )
            if expected_checksum != candidate_checksum:
                raise IdempotencyConflictError(
                    "The proposal candidate does not match its typed operations."
                )
            cursor.execute(
                """SELECT version_number, checksum FROM versions
                   WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1 FOR SHARE""",
                (proposal.tenant_id, proposal.project_id),
            )
            head = cursor.fetchone()
            if head is None or head["version_number"] != proposal.base_version or head["checksum"] != proposal.head_checksum:
                raise IdempotencyConflictError("The proposal was created against a stale project head.")

            cursor.execute(
                """INSERT INTO agent_proposals(
                       tenant_id, proposal_id, doc_id, project_id, proposal_type,
                       base_version, base_checksum, head_checksum, proposal_payload,
                       proposal_sha256, status, author, created_at
                   ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,'pending',%s,%s)""",
                (
                    proposal.tenant_id,
                    proposal.proposal_id,
                    proposal.doc_id,
                    proposal.project_id,
                    proposal.proposal_type,
                    proposal.base_version,
                    proposal.base_checksum,
                    proposal.head_checksum,
                    Json(payload),
                    digest,
                    proposal.author,
                    proposal.created_at,
                ),
            )
        return proposal

    def review_agent_proposal(self, tenant_id: str, project_id: str, proposal_id: str) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT project_id, author, status, proposal_sha256, base_checksum "
                "FROM agent_proposals WHERE tenant_id=%s AND project_id=%s AND proposal_id=%s",
                (tenant_id, project_id, proposal_id),
            )
            row = cursor.fetchone()
            if row is None:
                raise ResourceNotFoundError("Agent proposal", proposal_id)
            return dict(row)

    def reject_agent_proposal(self, tenant_id: str, project_id: str, proposal_id: str,
                              *, principal_id: str, expected_sha256: str) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                "SELECT status, decided_by, proposal_sha256 FROM agent_proposals "
                "WHERE tenant_id=%s AND project_id=%s AND proposal_id=%s FOR UPDATE",
                (tenant_id, project_id, proposal_id),
            )
            row = cursor.fetchone()
            if row is None:
                raise ResourceNotFoundError("Agent proposal", proposal_id)
            self._workspace_require_permission(cursor, tenant_id, principal_id, "project", project_id, Permission.AUTHOR)
            if row["proposal_sha256"] != expected_sha256:
                raise IdempotencyConflictError("La propuesta cambió después de la revisión.")
            if row["status"] == "rejected" and row["decided_by"] == principal_id:
                return {"proposal_id": proposal_id, "status": "rejected"}
            if row["status"] != "pending":
                raise IdempotencyConflictError("La propuesta ya fue decidida.")
            cursor.execute(
                "UPDATE agent_proposals SET status='rejected', decided_by=%s, decided_at=now() "
                "WHERE tenant_id=%s AND project_id=%s AND proposal_id=%s",
                (principal_id, tenant_id, project_id, proposal_id),
            )
            return {"proposal_id": proposal_id, "status": "rejected"}

    def approve_agent_proposal_to_draft(
        self,
        tenant_id: str,
        proposal_id: str,
        *,
        approver_id: str,
        confirm_destructive: bool = False,
        confirm_high_cost: bool = False,
    ) -> Version:
        if not approver_id.strip():
            raise IdempotencyConflictError("An authenticated approver is required.")
        if not isinstance(confirm_destructive, bool):
            raise TypeError("confirm_destructive must be a bool")
        if not isinstance(confirm_high_cost, bool):
            raise TypeError("confirm_high_cost must be a bool")
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                "SELECT * FROM agent_proposals WHERE tenant_id=%s AND proposal_id=%s FOR UPDATE",
                (tenant_id, proposal_id),
            )
            row = cursor.fetchone()
            if row is None:
                raise ResourceNotFoundError("Agent proposal", proposal_id)
            if row["project_id"] is None or row["proposal_type"] != "authoring":
                raise IdempotencyConflictError("Legacy proposal lacks durable authoring identity.")
            self._workspace_require_permission(
                cursor, tenant_id, approver_id, "project", row["project_id"], Permission.AUTHOR,
            )
            payload = row["proposal_payload"]
            if not isinstance(payload, Mapping) or not isinstance(payload.get("identity"), Mapping):
                raise IdempotencyConflictError("Stored proposal payload is invalid.")
            canonical_identity = json.dumps(payload["identity"], ensure_ascii=False,
                sort_keys=True, separators=(",", ":"), allow_nan=False).encode("utf-8")
            if hashlib.sha256(canonical_identity).hexdigest() != row["proposal_sha256"]:
                raise IdempotencyConflictError("Stored proposal immutable identity was tampered with.")
            if row["author"] == approver_id and payload["identity"].get("origin") != "native_agent":
                raise IdempotencyConflictError("A proposal author cannot approve their own proposal.")
            if row["status"] == "approved":
                if row["decided_by"] != approver_id or not row["draft_version_id"]:
                    raise IdempotencyConflictError("The proposal was already decided by another principal.")
                cursor.execute(
                    """SELECT id, project_id, version_number, checksum, is_active, created_at
                       FROM versions WHERE tenant_id=%s AND id=%s""",
                    (tenant_id, row["draft_version_id"]),
                )
                replay = cursor.fetchone()
                if replay is None:
                    raise IdempotencyConflictError("Approved proposal is missing its durable draft.")
                return Version.model_validate(replay)
            if row["status"] != "pending":
                raise IdempotencyConflictError("The proposal is no longer pending.")
            identity = payload["identity"]
            op_groups = (
                identity.get("semantic_ops", []),
                identity.get("presentation_ops", []),
                identity.get("interaction_ops", []),
            )
            destructive = any(
                isinstance(op, Mapping) and op.get("kind") == "remove"
                for operations in op_groups
                for op in operations
            )
            if destructive and not confirm_destructive:
                raise IdempotencyConflictError(
                    "Destructive proposal requires explicit human confirmation."
                )

            raw_presentation_ops = identity.get("presentation_ops", [])
            if not isinstance(raw_presentation_ops, list):
                raise IdempotencyConflictError("Stored proposal operations are invalid.")
            try:
                stored_presentation_ops = [
                    PresentationOperation.from_dict(op) for op in raw_presentation_ops
                ]
                high_cost = estimate_presentation_operations(
                    stored_presentation_ops
                ).requires_user_confirmation
            except (TypeError, ValueError) as exc:
                raise IdempotencyConflictError("Stored proposal operations are invalid.") from exc
            if high_cost and not confirm_high_cost:
                raise IdempotencyConflictError(
                    "High-cost custom visual proposal requires explicit human "
                    "confirmation (confirm_high_cost)."
                )

            cursor.execute(
                "SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE",
                (tenant_id, row["project_id"]),
            )
            if cursor.fetchone() is None:
                raise ResourceNotFoundError("Project", row["project_id"])
            cursor.execute(
                f"""SELECT {self._authoring_version_projection()} FROM versions WHERE tenant_id=%s AND project_id=%s
                   ORDER BY version_number DESC LIMIT 1 FOR UPDATE""",
                (tenant_id, row["project_id"]),
            )
            head = cursor.fetchone()
            if head is None or head["version_number"] != row["base_version"]:
                raise IdempotencyConflictError("The proposal base version is stale.")
            self._assert_authoring_snapshot_reader(head)
            _, head_checksum = _publication_ir_payload(
                head["semantic_model"], head["presentation_ir"], head["interaction_ir"]
            )
            if (
                head["checksum"] != head_checksum
                or row["base_checksum"] != head_checksum
                or row["head_checksum"] != head_checksum
            ):
                raise IdempotencyConflictError("The authoritative proposal base changed after review.")

            candidate = payload.get("candidate")
            if not isinstance(candidate, Mapping):
                raise IdempotencyConflictError("Stored proposal candidate is invalid.")
            candidate_payload, candidate_checksum = _publication_ir_payload(
                candidate.get("semantic"), candidate.get("presentation"), candidate.get("interaction")
            )
            if (
                candidate_checksum != payload.get("candidate_checksum")
                or candidate_checksum != identity.get("candidate_checksum")
            ):
                raise IdempotencyConflictError("Stored proposal candidate was tampered with.")
            draft_id = f"agent-{proposal_id}"
            next_number = int(head["version_number"]) + 1
            inherited_datasets = head.get("datasets")
            plan, results = _derived_authoring_runtime(
                SemanticModel.from_dict(candidate_payload["semantic"]),
                PresentationIR.from_dict(candidate_payload["presentation"]),
                InteractionIR.from_dict(candidate_payload["interaction"]), inherited_datasets)
            cursor.execute(
                """INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       semantic_model, presentation_ir, interaction_ir, created_at,
                       parent_version_id, created_by, message, render_plan, runtime_results, datasets, credential_scan
                   ) VALUES (%s,%s,%s,%s,%s,true,%s,%s,%s,now(),%s,%s,%s,%s,%s,%s,%s)
                   RETURNING id, project_id, version_number, checksum, is_active, created_at""",
                (
                    tenant_id,
                    row["project_id"],
                    draft_id,
                    next_number,
                    candidate_checksum,
                    Json(candidate_payload["semantic"]),
                    Json(candidate_payload["presentation"]),
                    Json(candidate_payload["interaction"]),
                    head["id"], approver_id, identity.get("message") or None,
                    Json(plan), Json(results) if results is not None else None,
                    Json(inherited_datasets) if inherited_datasets is not None else None,
                    Json(head["credential_scan"]) if head.get("credential_scan") is not None else None,
                ),
            )
            version_row = cursor.fetchone()
            self._inherit_dataset_bindings(cursor, tenant_id, head["id"], draft_id)
            cursor.execute(
                """UPDATE agent_proposals
                   SET status='approved', decided_by=%s, decided_at=now(), draft_version_id=%s
                   WHERE tenant_id=%s AND proposal_id=%s AND status='pending'""",
                (approver_id, draft_id, tenant_id, proposal_id),
            )
            if cursor.rowcount != 1:
                raise IdempotencyConflictError("Proposal decision raced with another approver.")
            return Version.model_validate(version_row)

    @staticmethod
    def _publication_candidate(row: Mapping[str, Any]) -> PublicationCandidate:
        return PublicationCandidate(
            id=row["id"],
            tenant_id=row["tenant_id"],
            organization_id=row["organization_id"],
            project_id=row["project_id"],
            target_version=row["target_version"],
            expected_published_version=row["expected_published_version"],
            kind=row["kind"],
            target_checksum=row["target_checksum"],
            diff_sha256=row["diff_sha256"],
            requested_by=row["requested_by"],
            requested_at=row["requested_at"],
        )

    @staticmethod
    def _publication_approval(row: Mapping[str, Any]) -> ApprovalRecord:
        return ApprovalRecord(
            id=row["id"],
            candidate_id=row["candidate_id"],
            tenant_id=row["tenant_id"],
            organization_id=row["organization_id"],
            project_id=row["project_id"],
            target_version=row["target_version"],
            kind=row["kind"],
            target_checksum=row["target_checksum"],
            diff_sha256=row["diff_sha256"],
            approved_by=row["approved_by"],
            approved_at=row["approved_at"],
        )

    @staticmethod
    def _publication_record(row: Mapping[str, Any]) -> PublicationRecord:
        return PublicationRecord(
            id=row["id"],
            candidate_id=row["candidate_id"],
            approval_id=row["approval_id"],
            tenant_id=row["tenant_id"],
            organization_id=row["organization_id"],
            project_id=row["project_id"],
            previous_version=row["previous_version"],
            target_version=row["target_version"],
            kind=row["kind"],
            target_checksum=row["target_checksum"],
            diff_sha256=row["diff_sha256"],
            approved_by=row["approved_by"],
            approved_at=row["approved_at"],
            published_by=row["published_by"],
            published_at=row["published_at"],
        )

    def put_connector_credential(
        self, tenant_id: str, project_id: str, source_id: str, *, key_id: str,
        ciphertext: bytes, created_by: str,
    ) -> dict[str, Any]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO connector_credentials
                       (tenant_id,project_id,source_id,key_id,ciphertext,created_by)
                   VALUES (%s,%s,%s,%s,%s,%s)
                   ON CONFLICT (tenant_id,project_id,source_id) DO UPDATE SET
                       key_id=EXCLUDED.key_id, ciphertext=EXCLUDED.ciphertext,
                       created_by=EXCLUDED.created_by, updated_at=now()
                   RETURNING tenant_id,project_id,source_id,key_id,created_by,created_at,updated_at""",
                (tenant_id, project_id, source_id, key_id, ciphertext, created_by),
            )
            return dict(cursor.fetchone())

    def get_connector_credential(
        self, tenant_id: str, project_id: str, source_id: str, *,
        include_ciphertext: bool = False,
    ) -> dict[str, Any] | None:
        columns = "tenant_id,project_id,source_id,key_id,created_by,created_at,updated_at"
        if include_ciphertext:
            columns += ",ciphertext"
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                f"""SELECT {columns} FROM connector_credentials
                    WHERE tenant_id=%s AND project_id=%s AND source_id=%s""",
                (tenant_id, project_id, source_id),
            )
            row = cursor.fetchone()
        if row is None:
            return None
        record = dict(row)
        if include_ciphertext and record["ciphertext"] is not None:
            record["ciphertext"] = bytes(record["ciphertext"])
        return record

    def list_connector_credentials(
        self, tenant_id: str, project_id: str,
    ) -> tuple[dict[str, Any], ...]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT tenant_id,project_id,source_id,key_id,created_by,created_at,updated_at
                   FROM connector_credentials
                   WHERE tenant_id=%s AND project_id=%s ORDER BY source_id""",
                (tenant_id, project_id),
            )
            return tuple(dict(row) for row in cursor.fetchall())

    def delete_connector_credential(
        self, tenant_id: str, project_id: str, source_id: str,
    ) -> bool:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """DELETE FROM connector_credentials
                   WHERE tenant_id=%s AND project_id=%s AND source_id=%s
                   RETURNING source_id""",
                (tenant_id, project_id, source_id),
            )
            return cursor.fetchone() is not None

    def schema_version(self) -> int | None:
        connection = self._pool.getconn()
        try:
            with connection.cursor() as cursor:
                cursor.execute("SELECT max(version) FROM schema_migrations")
                row = cursor.fetchone()
                return row[0] if row else None
        finally:
            self._pool.putconn(connection)

    @staticmethod
    def _workspace_lock(cursor: Any, tenant_id: str) -> None:
        key = int.from_bytes(
            hashlib.sha256(f"dataviz:workspace-membership:{tenant_id}".encode()).digest()[:8],
            "big", signed=True)
        cursor.execute("SELECT pg_advisory_xact_lock(%s)", (key,))

    @staticmethod
    def _workspace_require_resource(cursor: Any, tenant_id: str, scope: str, resource_id: str) -> None:
        if scope == "organization":
            if resource_id != tenant_id:
                raise ResourceNotFoundError("Workspace", resource_id)
            return
        cursor.execute("SELECT 1 FROM projects WHERE tenant_id=%s AND id=%s", (tenant_id, resource_id))
        if cursor.fetchone() is None:
            raise ResourceNotFoundError("Project", resource_id)

    @staticmethod
    def _workspace_require_permission(cursor: Any, tenant_id: str, actor_id: str, scope: str,
                                      resource_id: str, permission: Permission | str, *,
                                      alternatives: tuple[Permission, ...] = (),
                                      organization_id: str | None = None) -> None:
        permitted = {permission, *alternatives}
        covering = """tenant_id=%(t)s AND principal_id=%(a)s
            AND ((scope='organization' AND resource_id=%(o)s)
                 OR (%(s)s='project' AND scope='project' AND resource_id=%(r)s))"""
        cursor.execute(
            "SELECT (EXISTS (SELECT 1 FROM role_assignments WHERE role=ANY(%(roles)s) AND " + covering + ")"
            " OR EXISTS (SELECT 1 FROM permission_assignments WHERE permission=ANY(%(permissions)s) AND "
            + covering + ")) AS allowed",
            {"t": tenant_id, "a": actor_id, "s": scope, "r": resource_id,
             "o": organization_id or tenant_id,
             "roles": [role.value for role, grants in ROLE_PERMISSIONS.items() if permitted & grants],
             "permissions": sorted(str(value) for value in permitted)},
        )
        row = cursor.fetchone()
        if row is None or not row["allowed"]:
            raise AccessDeniedError(f"Access denied: workspace operation requires {permission}.")

    @classmethod
    def _workspace_require_manager(cls, cursor: Any, tenant_id: str, actor_id: str, scope: str,
                                   resource_id: str) -> None:
        cls._workspace_require_permission(cursor, tenant_id, actor_id, scope, resource_id, Permission.MANAGE)

    def workspace_overview(self, tenant_id: str, principal_id: str) -> dict[str, Any] | None:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT t.id, t.name,
                          ARRAY(SELECT role FROM role_assignments
                                WHERE tenant_id=t.id AND principal_id=%(p)s
                                  AND scope='organization' AND resource_id=t.id) AS roles,
                          ARRAY(SELECT permission FROM permission_assignments
                                WHERE tenant_id=t.id AND principal_id=%(p)s
                                  AND scope='organization' AND resource_id=t.id
                                ORDER BY permission) AS permissions,
                          (EXISTS (SELECT 1 FROM role_assignments
                                   WHERE tenant_id=t.id AND principal_id=%(p)s)
                           OR EXISTS (SELECT 1 FROM permission_assignments
                                      WHERE tenant_id=t.id AND principal_id=%(p)s)) AS has_grant
                   FROM tenants t WHERE t.id=%(t)s""",
                {"t": tenant_id, "p": principal_id},
            )
            row = cursor.fetchone()
        return None if row is None else dict(row)

    def workspace_list_projects(
        self, tenant_id: str, principal_id: str, *, limit: int, after: tuple[str, str] | None,
        project_id: str | None = None,
    ) -> list[dict[str, Any]]:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT p.id, p.name, p.description, p.created_at, p.published_version,
                          pv.id AS published_version_id, pr.published_at,
                          ARRAY(SELECT ra.role FROM role_assignments ra
                                WHERE ra.tenant_id=p.tenant_id AND ra.principal_id=%(p)s
                                  AND ra.scope='project' AND ra.resource_id=p.id) AS project_roles,
                          ARRAY(SELECT pa.permission FROM permission_assignments pa
                                WHERE pa.tenant_id=p.tenant_id AND pa.principal_id=%(p)s
                                  AND pa.scope='project' AND pa.resource_id=p.id
                                ORDER BY pa.permission) AS project_permissions,
                          head.id AS head_version_id, head.version_number AS head_version_number,
                          head.created_at AS head_created_at
                   FROM projects p
                   LEFT JOIN publication_records pr
                          ON pr.tenant_id=p.tenant_id AND pr.id=p.published_record_id
                   LEFT JOIN versions pv
                          ON pv.tenant_id=p.tenant_id AND pv.project_id=p.id
                         AND pv.version_number=p.published_version
                   LEFT JOIN LATERAL (
                          SELECT v.id, v.version_number, v.created_at FROM versions v
                          WHERE v.tenant_id=p.tenant_id AND v.project_id=p.id
                          ORDER BY v.version_number DESC LIMIT 1) head ON true
                   WHERE p.tenant_id=%(t)s
                     AND (%(only)s::text IS NULL OR p.id=%(only)s)
                     AND (%(after_name)s::text IS NULL
                          OR (p.name, p.id) > (%(after_name)s::text, %(after_id)s::text))
                     AND (EXISTS (SELECT 1 FROM role_assignments ra
                                  WHERE ra.tenant_id=p.tenant_id AND ra.principal_id=%(p)s
                                    AND ((ra.scope='organization' AND ra.resource_id=p.tenant_id)
                                         OR (ra.scope='project' AND ra.resource_id=p.id)))
                          OR EXISTS (SELECT 1 FROM permission_assignments pa
                                     WHERE pa.tenant_id=p.tenant_id AND pa.principal_id=%(p)s
                                       AND pa.permission='read'
                                       AND ((pa.scope='organization' AND pa.resource_id=p.tenant_id)
                                            OR (pa.scope='project' AND pa.resource_id=p.id))))
                     AND (p.published_version IS NOT NULL
                          OR EXISTS (SELECT 1 FROM role_assignments ra
                                     WHERE ra.tenant_id=p.tenant_id AND ra.principal_id=%(p)s
                                       AND ra.role IN ('editor', 'owner')
                                       AND ((ra.scope='organization' AND ra.resource_id=p.tenant_id)
                                            OR (ra.scope='project' AND ra.resource_id=p.id)))
                          OR EXISTS (SELECT 1 FROM permission_assignments pa
                                     WHERE pa.tenant_id=p.tenant_id AND pa.principal_id=%(p)s
                                       AND pa.permission='author'
                                       AND ((pa.scope='organization' AND pa.resource_id=p.tenant_id)
                                            OR (pa.scope='project' AND pa.resource_id=p.id))))
                   ORDER BY p.name, p.id
                   LIMIT %(limit)s""",
                {"t": tenant_id, "p": principal_id, "only": project_id,
                 "after_name": after[0] if after else None, "after_id": after[1] if after else None,
                 "limit": limit},
            )
            return [dict(row) for row in cursor.fetchall()]

    def workspace_create_project(
        self, tenant_id: str, principal_id: str, *, project_id: str, name: str,
        description: str | None, version_id: str, semantic: Mapping[str, Any],
        presentation: Mapping[str, Any], interaction: Mapping[str, Any], checksum: str,
        now: datetime,
    ) -> dict[str, Any]:
        payload, verified = _publication_ir_payload(semantic, presentation, interaction)
        if verified != checksum:
            raise ValueError("Blank project snapshot checksum mismatch")
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_permission(
                cursor, tenant_id, principal_id, "organization", tenant_id, Permission.WRITE)
            cursor.execute(
                """INSERT INTO projects(tenant_id, id, name, description, created_at)
                   VALUES (%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, id) DO NOTHING RETURNING id""",
                (tenant_id, project_id, name, description, now),
            )
            if cursor.fetchone() is None:
                cursor.execute(
                    "SELECT id, name, description, created_at FROM projects WHERE tenant_id=%s AND id=%s",
                    (tenant_id, project_id),
                )
                return {**dict(cursor.fetchone()), "created": False}
            cursor.execute(
                """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active,
                       semantic_model, presentation_ir, interaction_ir, created_by, message, created_at)
                   VALUES (%s,%s,%s,1,%s,true,%s,%s,%s,%s,%s,%s)""",
                (tenant_id, project_id, version_id, checksum, Json(payload["semantic"]),
                 Json(payload["presentation"]), Json(payload["interaction"]), principal_id,
                 "Project created", now),
            )
            cursor.execute(
                """INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                   VALUES (%s,%s,'project',%s,'owner')
                   ON CONFLICT (tenant_id, principal_id, scope, resource_id) DO NOTHING""",
                (tenant_id, principal_id, project_id),
            )
        return {"id": project_id, "name": name, "description": description, "created_at": now,
                "created": True}

    def workspace_list_members(
        self, tenant_id: str, *, scope: str, resource_id: str, limit: int, after: str | None
    ) -> list[dict[str, Any]]:
        with self.transaction(tenant_id) as cursor:
            self._workspace_require_resource(cursor, tenant_id, scope, resource_id)
            cursor.execute(
                """SELECT principal_id, r.role, COALESCE(r.created_at, pa.granted_at) AS granted_at,
                          COALESCE(pa.permissions, ARRAY[]::text[]) AS permissions
                   FROM (SELECT principal_id, role, created_at FROM role_assignments
                         WHERE tenant_id=%(t)s AND scope=%(s)s AND resource_id=%(r)s) r
                   FULL JOIN (SELECT principal_id, array_agg(permission ORDER BY permission) AS permissions,
                                     min(created_at) AS granted_at
                              FROM permission_assignments
                              WHERE tenant_id=%(t)s AND scope=%(s)s AND resource_id=%(r)s
                              GROUP BY principal_id) pa USING (principal_id)
                   WHERE (%(after)s::text IS NULL OR principal_id > %(after)s::text)
                   ORDER BY principal_id LIMIT %(limit)s""",
                {"t": tenant_id, "s": scope, "r": resource_id, "after": after, "limit": limit},
            )
            return [dict(row) for row in cursor.fetchall()]

    @staticmethod
    def _workspace_current_role(cursor: Any, tenant_id: str, principal_id: str, scope: str,
                                resource_id: str) -> str | None:
        cursor.execute(
            """SELECT role FROM role_assignments
               WHERE tenant_id=%s AND principal_id=%s AND scope=%s AND resource_id=%s""",
            (tenant_id, principal_id, scope, resource_id),
        )
        row = cursor.fetchone()
        return None if row is None else row["role"]

    @staticmethod
    def _workspace_owner_count(cursor: Any, tenant_id: str) -> int:
        cursor.execute(
            """SELECT count(*) AS owners FROM role_assignments
               WHERE tenant_id=%s AND scope='organization' AND resource_id=%s AND role='owner'""",
            (tenant_id, tenant_id),
        )
        return int(cursor.fetchone()["owners"])

    def workspace_set_member_role(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str, role: str,
        expected_role: str | None, actor_id: str,
    ) -> dict[str, Any]:
        from apps.dataviz_service.workspaces.models import (
            MemberNotFoundError,
            MembershipConflictError,
        )
        from apps.dataviz_service.workspaces.repository import check_owner_transition

        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_resource(cursor, tenant_id, scope, resource_id)
            self._workspace_require_manager(cursor, tenant_id, actor_id, scope, resource_id)
            cursor.execute(
                """SELECT (EXISTS (SELECT 1 FROM role_assignments WHERE tenant_id=%(t)s AND principal_id=%(p)s)
                           OR EXISTS (SELECT 1 FROM permission_assignments
                                      WHERE tenant_id=%(t)s AND principal_id=%(p)s)) AS known""",
                {"t": tenant_id, "p": principal_id},
            )
            if not cursor.fetchone()["known"]:
                raise MemberNotFoundError()
            current = self._workspace_current_role(cursor, tenant_id, principal_id, scope, resource_id)
            if current != expected_role:
                raise MembershipConflictError()
            if scope == "organization":
                check_owner_transition(self._workspace_owner_count(cursor, tenant_id), current, role)
            cursor.execute(
                """INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                   VALUES (%s,%s,%s,%s,%s)
                   ON CONFLICT (tenant_id, principal_id, scope, resource_id) DO UPDATE SET role=EXCLUDED.role""",
                (tenant_id, principal_id, scope, resource_id, role),
            )
        return {"previous_role": current, "role": role}

    def workspace_remove_member(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str,
        expected_role: str | None, actor_id: str, now: datetime,
    ) -> dict[str, Any]:
        from apps.dataviz_service.workspaces.models import (
            MemberNotFoundError,
            MembershipConflictError,
        )
        from apps.dataviz_service.workspaces.repository import check_owner_transition

        params = {"t": tenant_id, "p": principal_id, "r": resource_id, "s": scope,
                  "actor": actor_id, "now": now}
        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_resource(cursor, tenant_id, scope, resource_id)
            self._workspace_require_manager(cursor, tenant_id, actor_id, scope, resource_id)
            current = self._workspace_current_role(cursor, tenant_id, principal_id, scope, resource_id)
            cursor.execute(
                """SELECT EXISTS (SELECT 1 FROM permission_assignments
                                  WHERE tenant_id=%(t)s AND principal_id=%(p)s
                                    AND scope=%(s)s AND resource_id=%(r)s) AS has_permissions""",
                params,
            )
            if current is None and not cursor.fetchone()["has_permissions"]:
                raise MemberNotFoundError()
            if current != expected_role:
                raise MembershipConflictError()
            if scope == "organization":
                check_owner_transition(self._workspace_owner_count(cursor, tenant_id), current, None)
                cursor.execute(
                    "DELETE FROM role_assignments WHERE tenant_id=%(t)s AND principal_id=%(p)s", params)
                cursor.execute(
                    "DELETE FROM permission_assignments WHERE tenant_id=%(t)s AND principal_id=%(p)s",
                    params)
                cursor.execute(
                    """UPDATE workspace_invitations SET revoked_by=%(actor)s, revoked_at=%(now)s
                       WHERE tenant_id=%(t)s AND created_by=%(p)s
                         AND accepted_at IS NULL AND revoked_at IS NULL""",
                    params)
            else:
                covered = """tenant_id=%(t)s AND principal_id=%(p)s
                    AND ((scope='project' AND resource_id=%(r)s)
                         OR (scope='version' AND resource_id IN (
                             SELECT id FROM versions WHERE tenant_id=%(t)s AND project_id=%(r)s)))"""
                cursor.execute("DELETE FROM role_assignments WHERE " + covered, params)
                cursor.execute("DELETE FROM permission_assignments WHERE " + covered, params)
                cursor.execute(
                    """UPDATE workspace_invitations SET revoked_by=%(actor)s, revoked_at=%(now)s
                       WHERE tenant_id=%(t)s AND created_by=%(p)s AND scope='project'
                         AND resource_id=%(r)s AND accepted_at IS NULL AND revoked_at IS NULL""",
                    params)
            cursor.execute(
                """SELECT (EXISTS (SELECT 1 FROM role_assignments
                                   WHERE tenant_id=%(t)s AND principal_id=%(p)s
                                     AND scope='organization' AND resource_id=%(t)s)
                           OR EXISTS (SELECT 1 FROM permission_assignments
                                      WHERE tenant_id=%(t)s AND principal_id=%(p)s AND permission='read'
                                        AND scope='organization' AND resource_id=%(t)s)) AS retains""",
                params,
            )
            retains = bool(cursor.fetchone()["retains"])
        return {"previous_role": current, "retains_workspace_access": retains}

    def workspace_create_invitation(
        self, tenant_id: str, *, invitation: Mapping[str, Any], max_pending: int, now: datetime
    ) -> None:
        from apps.dataviz_service.workspaces.models import InvitationLimitError

        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_resource(cursor, tenant_id, invitation["scope"], invitation["resource_id"])
            self._workspace_require_manager(cursor, tenant_id, invitation["created_by"],
                                            invitation["scope"], invitation["resource_id"])
            cursor.execute(
                """SELECT count(*) AS pending FROM workspace_invitations
                   WHERE tenant_id=%s AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > %s""",
                (tenant_id, now),
            )
            if int(cursor.fetchone()["pending"]) >= max_pending:
                raise InvitationLimitError()
            cursor.execute(
                """INSERT INTO workspace_invitations(tenant_id, id, scope, resource_id, role, token_sha256,
                       invitee_principal_id, label, created_by, created_at, expires_at)
                   VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                (tenant_id, invitation["id"], invitation["scope"], invitation["resource_id"],
                 invitation["role"], invitation["token_sha256"], invitation["invitee_principal_id"],
                 invitation["label"], invitation["created_by"], invitation["created_at"],
                 invitation["expires_at"]),
            )

    def workspace_list_invitations(
        self, tenant_id: str, *, scope: str, resource_id: str, now: datetime, limit: int
    ) -> list[dict[str, Any]]:
        with self.transaction(tenant_id) as cursor:
            self._workspace_require_resource(cursor, tenant_id, scope, resource_id)
            cursor.execute(
                """SELECT id, scope, resource_id, role, label, invitee_principal_id, created_by,
                          created_at, expires_at
                   FROM workspace_invitations
                   WHERE tenant_id=%s AND scope=%s AND resource_id=%s
                     AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > %s
                   ORDER BY created_at DESC, id DESC LIMIT %s""",
                (tenant_id, scope, resource_id, now, limit),
            )
            return [dict(row) for row in cursor.fetchall()]

    def workspace_revoke_invitation(
        self, tenant_id: str, *, scope: str, resource_id: str, invitation_id: str,
        actor_id: str, now: datetime,
    ) -> None:
        from apps.dataviz_service.workspaces.models import InvitationInvalidError

        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            self._workspace_require_manager(cursor, tenant_id, actor_id, scope, resource_id)
            cursor.execute(
                """UPDATE workspace_invitations SET revoked_by=%s, revoked_at=%s
                   WHERE tenant_id=%s AND id=%s AND scope=%s AND resource_id=%s
                     AND accepted_at IS NULL AND revoked_at IS NULL
                   RETURNING id""",
                (actor_id, now, tenant_id, invitation_id, scope, resource_id),
            )
            if cursor.fetchone() is None:
                raise InvitationInvalidError()

    def workspace_accept_invitation(
        self, tenant_id: str, *, token_sha256: str, principal_id: str, now: datetime
    ) -> dict[str, Any]:
        from apps.dataviz_service.workspaces.models import (
            ROLE_RANK,
            InvitationExpiredError,
            InvitationInvalidError,
            InvitationUsedError,
        )

        with self.transaction(tenant_id) as cursor:
            self._workspace_lock(cursor, tenant_id)
            cursor.execute(
                """SELECT id, scope, resource_id, role, invitee_principal_id, expires_at,
                          accepted_at, revoked_at
                   FROM workspace_invitations WHERE tenant_id=%s AND token_sha256=%s FOR UPDATE""",
                (tenant_id, token_sha256),
            )
            item = cursor.fetchone()
            if item is None or item["invitee_principal_id"] not in (None, principal_id):
                raise InvitationInvalidError()
            if item["accepted_at"] is not None or item["revoked_at"] is not None:
                raise InvitationUsedError()
            if item["expires_at"] <= now:
                raise InvitationExpiredError()
            self._workspace_require_resource(cursor, tenant_id, item["scope"], item["resource_id"])
            current = self._workspace_current_role(
                cursor, tenant_id, principal_id, item["scope"], item["resource_id"])
            role = item["role"]
            if current is not None and ROLE_RANK[current] >= ROLE_RANK[role]:
                role = current
            else:
                cursor.execute(
                    """INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                       VALUES (%s,%s,%s,%s,%s)
                       ON CONFLICT (tenant_id, principal_id, scope, resource_id)
                       DO UPDATE SET role=EXCLUDED.role""",
                    (tenant_id, principal_id, item["scope"], item["resource_id"], role),
                )
            cursor.execute(
                """UPDATE workspace_invitations SET accepted_by=%s, accepted_at=%s
                   WHERE tenant_id=%s AND id=%s""",
                (principal_id, now, tenant_id, item["id"]),
            )
        return {"scope": item["scope"], "resource_id": item["resource_id"], "role": role}

    _BOOKMARK_UNSET = object()

    @staticmethod
    def _bookmark_record(row: Mapping[str, Any]) -> Any:
        from apps.dataviz_service.bookmarks.models import BookmarkRecord

        return BookmarkRecord(
            id=row["id"],
            tenant_id=row["tenant_id"],
            project_id=row["project_id"],
            version_id=row["version_id"],
            owner_principal_id=row["owner_principal_id"],
            name=row["name"],
            description=row["description"],
            visibility=row["visibility"],
            shared_with=tuple(row["shared_with"] or ()),
            state=dict(row["state"]) if isinstance(row["state"], Mapping) else {},
            created_at=row["created_at"],
            updated_at=row["updated_at"],
        )

    @staticmethod
    def _bookmark_owner_lock(
        cursor: Any, tenant_id: str, version_id: str, owner_principal_id: str
    ) -> None:
        payload = (
            f"dataviz:bookmarks:{len(tenant_id)}:{tenant_id}:"
            f"{len(version_id)}:{version_id}:"
            f"{len(owner_principal_id)}:{owner_principal_id}"
        )
        key = int.from_bytes(hashlib.sha256(payload.encode("utf-8")).digest()[:8], "big", signed=True)
        cursor.execute("SELECT pg_advisory_xact_lock(%s)", (key,))

    @staticmethod
    def _bookmark_readable_project_id(
        cursor: Any, tenant_id: str, principal_id: str, version_id: str
    ) -> str | None:
        covering = """tenant_id=v.tenant_id AND principal_id=%s AND (
            (scope='organization' AND resource_id=v.tenant_id) OR
            (scope='project' AND resource_id=v.project_id) OR
            (scope='version' AND resource_id=v.id))"""
        roles = [
            role.value
            for role, permissions in ROLE_PERMISSIONS.items()
            if Permission.READ in permissions
        ]
        cursor.execute(
            f"""SELECT v.project_id
                FROM versions v
                JOIN tenants t ON t.id=v.tenant_id
                WHERE v.tenant_id=%s AND v.id=%s AND t.status='active'
                  AND (EXISTS (SELECT 1 FROM role_assignments WHERE {covering} AND role=ANY(%s))
                    OR EXISTS (SELECT 1 FROM permission_assignments WHERE {covering} AND permission=%s))""",
            (tenant_id, version_id, principal_id, roles, principal_id, Permission.READ.value),
        )
        row = cursor.fetchone()
        return str(row["project_id"]) if row is not None else None

    @staticmethod
    def _bookmark_require_readable_recipients(
        cursor: Any,
        tenant_id: str,
        project_id: str,
        version_id: str,
        recipients: Sequence[str],
    ) -> None:
        from apps.dataviz_service.bookmarks.models import BookmarkValidationError

        if not recipients:
            return
        recipient_list = list(recipients)
        roles = [
            role.value
            for role, permissions in ROLE_PERMISSIONS.items()
            if Permission.READ in permissions
        ]
        cursor.execute(
            """SELECT r.principal_id
               FROM unnest(%s::text[]) AS r(principal_id)
               WHERE EXISTS (
                   SELECT 1 FROM role_assignments ra
                   WHERE ra.tenant_id=%s AND ra.principal_id=r.principal_id
                     AND (
                         (ra.scope='organization' AND ra.resource_id=%s)
                         OR (ra.scope='project' AND ra.resource_id=%s)
                         OR (ra.scope='version' AND ra.resource_id=%s)
                     )
                     AND ra.role=ANY(%s)
               )
               OR EXISTS (
                   SELECT 1 FROM permission_assignments pa
                   WHERE pa.tenant_id=%s AND pa.principal_id=r.principal_id
                     AND (
                         (pa.scope='organization' AND pa.resource_id=%s)
                         OR (pa.scope='project' AND pa.resource_id=%s)
                         OR (pa.scope='version' AND pa.resource_id=%s)
                     )
                     AND pa.permission=%s
               )""",
            (
                recipient_list,
                tenant_id,
                tenant_id,
                project_id,
                version_id,
                roles,
                tenant_id,
                tenant_id,
                project_id,
                version_id,
                Permission.READ.value,
            ),
        )
        authorized = {row["principal_id"] for row in cursor.fetchall()}
        if len(authorized) != len(set(recipient_list)):
            raise BookmarkValidationError("Invalid shared_with recipient.")

    def bookmark_version_project_id(self, tenant_id: str, version_id: str) -> str | None:
        with self.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT v.project_id
                   FROM versions v
                   JOIN tenants t ON t.id=v.tenant_id
                   WHERE v.tenant_id=%s AND v.id=%s AND t.status='active'""",
                (tenant_id, version_id),
            )
            row = cursor.fetchone()
            return str(row["project_id"]) if row is not None else None

    def bookmark_list(
        self,
        tenant_id: str,
        version_id: str,
        principal_id: str,
        *,
        include_shared: bool,
        limit: int,
    ) -> list[Any]:
        from apps.dataviz_service.bookmarks.models import validate_bookmark_limit

        clean_limit = validate_bookmark_limit(limit)
        with self.transaction(tenant_id) as cursor:
            project_id = self._bookmark_readable_project_id(
                cursor, tenant_id, principal_id, version_id
            )
            if project_id is None:
                raise AccessDeniedError()
            if include_shared:
                cursor.execute(
                    """SELECT id, tenant_id, project_id, version_id, owner_principal_id,
                              name, description, visibility, shared_with, state,
                              created_at, updated_at
                       FROM version_bookmarks
                       WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                         AND (
                             owner_principal_id=%s
                             OR visibility='version'
                             OR (visibility='shared' AND shared_with @> ARRAY[%s]::text[])
                         )
                       ORDER BY updated_at DESC, id DESC
                       LIMIT %s""",
                    (tenant_id, project_id, version_id, principal_id, principal_id, clean_limit),
                )
            else:
                cursor.execute(
                    """SELECT id, tenant_id, project_id, version_id, owner_principal_id,
                              name, description, visibility, shared_with, state,
                              created_at, updated_at
                       FROM version_bookmarks
                       WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                         AND owner_principal_id=%s
                       ORDER BY updated_at DESC, id DESC
                       LIMIT %s""",
                    (tenant_id, project_id, version_id, principal_id, clean_limit),
                )
            return [self._bookmark_record(row) for row in cursor.fetchall()]

    def bookmark_get(
        self,
        tenant_id: str,
        version_id: str,
        bookmark_id: str,
        principal_id: str,
    ) -> Any:
        with self.transaction(tenant_id) as cursor:
            project_id = self._bookmark_readable_project_id(
                cursor, tenant_id, principal_id, version_id
            )
            if project_id is None:
                raise AccessDeniedError()
            cursor.execute(
                """SELECT id, tenant_id, project_id, version_id, owner_principal_id,
                          name, description, visibility, shared_with, state,
                          created_at, updated_at
                   FROM version_bookmarks
                   WHERE tenant_id=%s AND project_id=%s AND version_id=%s AND id=%s
                     AND (
                         owner_principal_id=%s
                         OR visibility='version'
                         OR (visibility='shared' AND shared_with @> ARRAY[%s]::text[])
                     )""",
                (tenant_id, project_id, version_id, bookmark_id, principal_id, principal_id),
            )
            row = cursor.fetchone()
            return self._bookmark_record(row) if row is not None else None

    def bookmark_create(
        self,
        tenant_id: str,
        *,
        bookmark_id: str,
        version_id: str,
        owner_principal_id: str,
        name: str,
        description: str | None,
        visibility: str,
        shared_with: Sequence[str],
        state: Mapping[str, Any],
        now: datetime,
        project_id: str | None = None,
        max_per_owner: int = 100,
    ) -> Any:
        from datetime import UTC

        from apps.dataviz_service.bookmarks.models import (
            BookmarkLimitError,
            BookmarkValidationError,
            validate_visibility_and_recipients,
        )

        if isinstance(max_per_owner, bool) or not isinstance(max_per_owner, int) or max_per_owner < 1:
            raise BookmarkLimitError()
        clean_visibility, clean_recipients = validate_visibility_and_recipients(
            visibility, shared_with, owner_principal_id
        )
        timestamp = now if now.tzinfo else now.replace(tzinfo=UTC)

        with self.transaction(tenant_id) as cursor:
            resolved_project_id = self._bookmark_readable_project_id(
                cursor, tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None or (
                project_id is not None and project_id != resolved_project_id
            ):
                raise AccessDeniedError()
            if clean_visibility == "shared":
                self._bookmark_require_readable_recipients(
                    cursor, tenant_id, resolved_project_id, version_id, clean_recipients
                )
            self._bookmark_owner_lock(cursor, tenant_id, version_id, owner_principal_id)
            cursor.execute(
                """SELECT count(*) AS total FROM version_bookmarks
                   WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                     AND owner_principal_id=%s""",
                (tenant_id, resolved_project_id, version_id, owner_principal_id),
            )
            if int(cursor.fetchone()["total"]) >= max_per_owner:
                raise BookmarkLimitError()
            try:
                cursor.execute(
                    """INSERT INTO version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, description, visibility, shared_with, state, created_at, updated_at
                       )
                       VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                       RETURNING id, tenant_id, project_id, version_id, owner_principal_id,
                                 name, description, visibility, shared_with, state,
                                 created_at, updated_at""",
                    (
                        tenant_id,
                        bookmark_id,
                        resolved_project_id,
                        version_id,
                        owner_principal_id,
                        name,
                        description,
                        clean_visibility,
                        list(clean_recipients),
                        Json(dict(state)),
                        timestamp,
                        timestamp,
                    ),
                )
            except UniqueViolation as exc:
                raise BookmarkValidationError("Duplicate bookmark identifier.") from exc
            return self._bookmark_record(cursor.fetchone())

    def bookmark_update(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
        name: Any = _BOOKMARK_UNSET,
        description: Any = _BOOKMARK_UNSET,
        visibility: Any = _BOOKMARK_UNSET,
        shared_with: Any = _BOOKMARK_UNSET,
        state: Any = _BOOKMARK_UNSET,
        now: datetime,
    ) -> Any:
        from datetime import UTC

        from apps.dataviz_service.bookmarks.models import (
            _UnsetType,
            validate_visibility_and_recipients,
        )

        def is_unset(value: Any) -> bool:
            return value is self._BOOKMARK_UNSET or isinstance(value, _UnsetType)

        timestamp = now if now.tzinfo else now.replace(tzinfo=UTC)
        with self.transaction(tenant_id) as cursor:
            resolved_project_id = self._bookmark_readable_project_id(
                cursor, tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None:
                raise AccessDeniedError()
            cursor.execute(
                """SELECT id, tenant_id, project_id, version_id, owner_principal_id,
                          name, description, visibility, shared_with, state,
                          created_at, updated_at
                   FROM version_bookmarks
                   WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                     AND id=%s AND owner_principal_id=%s
                   FOR UPDATE""",
                (tenant_id, resolved_project_id, version_id, bookmark_id, owner_principal_id),
            )
            existing_row = cursor.fetchone()
            if existing_row is None:
                return None
            existing = self._bookmark_record(existing_row)

            next_name = existing.name if is_unset(name) else name
            next_description = existing.description if is_unset(description) else description
            next_state = existing.state if is_unset(state) else dict(state)
            visibility_changed = not is_unset(visibility)
            shared_changed = not is_unset(shared_with)
            next_visibility_raw = visibility if visibility_changed else existing.visibility
            if shared_changed:
                next_shared_raw: Sequence[str] = shared_with
            elif visibility_changed and visibility != "shared":
                next_shared_raw = ()
            else:
                next_shared_raw = existing.shared_with
            next_visibility, next_recipients = validate_visibility_and_recipients(
                next_visibility_raw, next_shared_raw, owner_principal_id
            )
            if (visibility_changed or shared_changed) and next_visibility == "shared":
                self._bookmark_require_readable_recipients(
                    cursor, tenant_id, resolved_project_id, version_id, next_recipients
                )
            existing_created = (
                existing.created_at
                if existing.created_at.tzinfo
                else existing.created_at.replace(tzinfo=UTC)
            )
            existing_updated = (
                existing.updated_at
                if existing.updated_at.tzinfo
                else existing.updated_at.replace(tzinfo=UTC)
            )
            effective_now = max(timestamp, existing_created, existing_updated)
            cursor.execute(
                """UPDATE version_bookmarks
                   SET name=%s, description=%s, visibility=%s, shared_with=%s,
                       state=%s, updated_at=%s
                   WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                     AND id=%s AND owner_principal_id=%s
                   RETURNING id, tenant_id, project_id, version_id, owner_principal_id,
                             name, description, visibility, shared_with, state,
                             created_at, updated_at""",
                (
                    next_name,
                    next_description,
                    next_visibility,
                    list(next_recipients),
                    Json(next_state),
                    effective_now,
                    tenant_id,
                    resolved_project_id,
                    version_id,
                    bookmark_id,
                    owner_principal_id,
                ),
            )
            row = cursor.fetchone()
            return self._bookmark_record(row) if row is not None else None

    def bookmark_delete(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
    ) -> bool:
        with self.transaction(tenant_id) as cursor:
            resolved_project_id = self._bookmark_readable_project_id(
                cursor, tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None:
                raise AccessDeniedError()
            cursor.execute(
                """DELETE FROM version_bookmarks
                   WHERE tenant_id=%s AND project_id=%s AND version_id=%s
                     AND id=%s AND owner_principal_id=%s
                   RETURNING id""",
                (tenant_id, resolved_project_id, version_id, bookmark_id, owner_principal_id),
            )
            return cursor.fetchone() is not None
