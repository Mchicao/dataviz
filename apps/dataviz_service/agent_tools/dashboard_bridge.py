
from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from typing import Any, Protocol
from uuid import uuid4

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.runtime.query_planner import QueryPlanner
from apps.dataviz_service.security.identity import Principal
from core.authoring.interaction_operations import add_page_interactions
from core.authoring.presentation_operations import add_page
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.analysis import AnalysisSnapshot, analysis_checksum
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.query_ast import QueryPolicy, QuerySpec
from core.contracts.semantic_ir import Expression, SemanticModel, walk_expression

_FILTER_OPERATORS = {
    "eq": FilterOperator.EQUALS, "ne": FilterOperator.NOT_EQUALS, "in": FilterOperator.IN,
    "not_in": FilterOperator.NOT_IN, "gt": FilterOperator.GREATER_THAN,
    "lt": FilterOperator.LESS_THAN, "between": FilterOperator.BETWEEN,
}

_ROUND_TRIP_PLANNER = QueryPlanner(QueryPolicy(
    default_limit=1000, max_limit=1000, require_non_empty_select=True,
))


def _raw_expression(expression: Expression) -> dict[str, Any]:
    return {
        "kind": expression.kind,
        "name": expression.name,
        "entity": expression.entity,
        "op": expression.op,
        "value": expression.value,
        "children": [_raw_expression(child) for child in expression.children],
    }


def _py_canonical_expression(expression: Expression) -> dict[str, Any]:
    return {
        "kind": expression.kind,
        "name": expression.name,
        "entity": expression.entity,
        "op": expression.op,
        "value": expression.value if expression.kind == "literal" else None,
        "children": [_py_canonical_expression(child) for child in expression.children],
    }


def _canonical_expression(expression: Expression) -> dict[str, Any]:
    return rust_domain_core.dispatch(
        "dashboard_canonical_expression",
        lambda: {"expression": _raw_expression(expression)},
        lambda: _py_canonical_expression(expression),
        rust_domain_core.mapping_result,
    )


def _py_query_fingerprint(query: QuerySpec) -> str:
    return analysis_checksum({
        "from_datasource": query.from_datasource,
        "select": [_py_canonical_expression(item.expression) for item in query.select],
        "group_by": [_py_canonical_expression(item) for item in query.group_by],
        "filters": [
            {
                "op": item.op,
                "expression": _py_canonical_expression(item.expression),
                "values": item.values,
            }
            for item in query.filters
        ],
        "limit": query.limit,
    })


def _query_fingerprint(query: QuerySpec) -> str:
    return rust_domain_core.dispatch(
        "dashboard_query_fingerprint",
        lambda: {
            "from_datasource": query.from_datasource,
            "select": rust_domain_core.CanonicalPayload(
                [_raw_expression(item.expression) for item in query.select]
            ),
            "group_by": rust_domain_core.CanonicalPayload(
                [_raw_expression(item) for item in query.group_by]
            ),
            "filters": rust_domain_core.CanonicalPayload([
                {
                    "op": item.op,
                    "expression": _raw_expression(item.expression),
                    "values": list(item.values),
                }
                for item in query.filters
            ]),
            "limit": query.limit,
        },
        lambda: _py_query_fingerprint(query),
        rust_domain_core.text_result,
    )


def _head_context(
    adapter: AuthoringAdapter, project_id: str,
) -> tuple[SemanticModel, InteractionIR]:
    reader = getattr(adapter, "authoring_head_context", None)
    head = reader(project_id=project_id) if callable(reader) else None
    semantic = head.get("semantic") if isinstance(head, Mapping) else None
    interaction = head.get("interaction") if isinstance(head, Mapping) else None
    if not isinstance(semantic, Mapping) or not isinstance(interaction, Mapping):
        raise ValueError("La propuesta requiere el modelo y la interacción del head canónico completo.")
    return SemanticModel.from_dict(semantic), InteractionIR.from_dict(interaction)


class AuthoringAdapter(Protocol):

    def inspect_project(self, *, project_id: str) -> dict[str, Any]: ...
    def authoring_head_context(self, *, project_id: str) -> dict[str, Any]: ...
    def preview_operations(
        self, *, project_id: str, semantic_ops: list[dict[str, Any]] | None = None,
        presentation_ops: list[dict[str, Any]] | None = None,
        interaction_ops: list[dict[str, Any]] | None = None,
        expected_base_version_id: str | None = None, expected_base_version: int | None = None,
        expected_base_checksum: str | None = None,
    ) -> dict[str, Any]: ...
    def request_authoring_proposal(
        self, *, project_id: str, message: str = "",
        semantic_ops: list[dict[str, Any]] | None = None,
        presentation_ops: list[dict[str, Any]] | None = None,
        interaction_ops: list[dict[str, Any]] | None = None,
        expected_base_checksum: str | None = None,
        expected_base_version_id: str | None = None, expected_base_version: int | None = None,
        analysis_snapshot: AnalysisSnapshot | None = None,
    ) -> dict[str, Any]: ...


@dataclass(frozen=True)
class PreparedDashboard:

    adapter: AuthoringAdapter
    project_id: str
    version_id: str
    version_number: int
    checksum: str
    query: QuerySpec
    page: PagePresentation
    filters: tuple[FilterCondition, ...]


def _binding(expression: Expression, binding_id: str, alias: str, role: FieldRole) -> DataBinding:
    aggregation = None
    if expression.kind == "agg" and expression.name in {"sum", "avg", "count", "min", "max"} and len(expression.children) == 1:
        aggregation = expression.name
        expression = expression.children[0]
        if expression.kind != "field_ref":
            raise ValueError("La agregación del dashboard requiere un campo explícito.")
    if expression.kind not in {"field_ref", "measure_ref"}:
        raise ValueError("El dashboard requiere campos, métricas gobernadas o agregaciones simples.")
    if expression.kind == "field_ref" and not expression.entity:
        raise ValueError("El dashboard requiere una entidad explícita para cada campo.")
    name = f"{expression.entity}.{expression.name}" if expression.kind == "field_ref" and expression.entity else expression.name
    return DataBinding(binding_id=binding_id, field_name=name, role=role,
                       aggregation=aggregation, display_name=alias)


def _reject_foreign_entity(query: QuerySpec, expression: Expression) -> None:
    if any(node.kind == "field_ref" and node.entity != query.from_datasource
           for node in walk_expression(expression)):
        raise ValueError("La propuesta no puede mezclar campos de otra entidad con el datasource de la consulta.")


class DashboardProposalBridge:

    def __init__(self, adapter_factory: Callable[[Principal], AuthoringAdapter]) -> None:
        self._adapter_factory = adapter_factory

    @staticmethod
    def validate_query(query: QuerySpec) -> None:
        if query.parameters or query.selections or query.sort_by:
            raise ValueError("La propuesta no puede omitir parámetros, selecciones u orden explícitos.")
        if not query.select or len(query.select) > 8 or len(query.group_by) > 1:
            raise ValueError("La propuesta admite hasta ocho columnas y una dimensión de agrupación.")
        selected: list[Expression] = []
        for item in query.select:
            _reject_foreign_entity(query, item.expression)
            _binding(item.expression, "validation", item.alias or item.expression.name, FieldRole.VALUE)
            selected.append(item.expression)
        if len(set(selected)) != len(selected):
            raise ValueError("La propuesta no puede repetir una misma expresión seleccionada: el compilador colapsaría las columnas.")
        if not any(item.expression.kind in {"agg", "measure_ref"} for item in query.select):
            raise ValueError("El dashboard requiere una agregación o métrica gobernada para conservar la agrupación.")
        if not query.group_by and not all(item.expression.kind in {"agg", "measure_ref"} for item in query.select):
            raise ValueError("El dashboard requiere agregaciones; no convierte filas limitadas en una métrica total.")
        if query.group_by and (
            query.group_by[0].kind != "field_ref" or query.group_by[0] not in selected
        ):
            raise ValueError("La dimensión de agrupación debe ser el campo simple seleccionado, nunca una agregación.")
        for predicate in query.filters:
            if predicate.op not in _FILTER_OPERATORS or predicate.expression.kind != "field_ref":
                raise ValueError("El filtro analítico no tiene una traducción exacta al IR de interacción.")
            _reject_foreign_entity(query, predicate.expression)
            _binding(predicate.expression, "validation", "", FieldRole.FILTER_TARGET)

    def prepare(
        self, principal: Principal, project_id: str, query: QuerySpec, title: str,
        *, version_id: str | None = None,
    ) -> PreparedDashboard:
        self.validate_query(query)
        adapter = self._adapter_factory(principal)
        head = adapter.inspect_project(project_id=project_id)["head"]
        if version_id is not None and head["id"] != version_id:
            raise IdempotencyConflictError("El análisis requiere la versión vigente para proponer cambios.")
        semantic, interaction = _head_context(adapter, project_id)
        if adapter.inspect_project(project_id=project_id)["head"] != head:
            raise IdempotencyConflictError("La versión cambió durante el preflight.")
        page_id = f"analysis-{uuid4().hex}"
        dimensions = query.group_by
        bindings = tuple(_binding(item.expression, f"{page_id}-{index}", item.alias or item.expression.name,
                                  FieldRole.X_AXIS if dimensions and item.expression == dimensions[0] else FieldRole.VALUE)
                         for index, item in enumerate(query.select))
        scalar = not dimensions
        intent = VisualIntentKind.KPI_CARD if scalar and len(bindings) == 1 else VisualIntentKind.TABLE
        visual = VisualPresentation(
            visual_id=f"{page_id}-visual", title=title, intent=intent, bindings=bindings,
            geometry=VisualGeometry(x=32, y=32, width=800, height=400),
            properties={"query_limit": query.limit},
        )
        filters = []
        for index, predicate in enumerate(query.filters):
            binding = _binding(predicate.expression, str(index), "", FieldRole.FILTER_TARGET)
            filters.append(FilterCondition(filter_id=f"{page_id}-filter-{index}", name=f"Filtro {index + 1}",
                                           target_field=binding.field_name, operator=_FILTER_OPERATORS[predicate.op],
                                           values=tuple(predicate.values)))
        page = PagePresentation(page_id=page_id, name=title, display_name=title, visuals=(visual,))
        self._verify_round_trip(semantic, interaction, project_id, query, page, visual, filters)
        return PreparedDashboard(
            adapter=adapter, project_id=project_id, version_id=head["id"],
            version_number=head["version_number"], checksum=head["checksum"],
            query=query, page=page, filters=tuple(filters),
        )

    def __call__(
        self, principal: Principal, project_id: str, snapshot: AnalysisSnapshot,
        query: QuerySpec, title: str, *, prepared: PreparedDashboard | None = None,
    ) -> dict[str, Any]:
        if snapshot.tenant_id != principal.tenant_id or snapshot.project_id != project_id:
            raise ValueError("El snapshot no pertenece a este proyecto.")
        self.validate_query(query)
        if analysis_checksum(query.to_dict()) != snapshot.query_hash:
            query = _ROUND_TRIP_PLANNER.plan(query).query
        if analysis_checksum(query.to_dict()) != snapshot.query_hash:
            raise ValueError("La consulta no corresponde a la evidencia del snapshot.")
        prepared = prepared or self.prepare(principal, project_id, query, title, version_id=snapshot.version_ref)
        if (prepared.project_id != project_id or prepared.version_id != snapshot.version_ref
                or prepared.query.to_dict() != query.to_dict()):
            raise IdempotencyConflictError("El candidato no corresponde al análisis observado.")
        if not snapshot.rows:
            raise ValueError("La propuesta requiere resultados observados.")
        if not query.group_by and len(snapshot.rows) != 1:
            raise ValueError("El dashboard requiere agregaciones; no convierte filas limitadas en una métrica total.")
        visual = prepared.page.visuals[0]
        visual = replace(visual, properties={
            **visual.properties, "analysis_snapshot_id": snapshot.snapshot_id,
            "analysis_query_hash": snapshot.query_hash, "source_version_ref": snapshot.version_ref,
            "analysis_freshness": snapshot.freshness,
            "evidence_refs": [item.evidence_id for item in snapshot.evidence],
        })
        page = replace(prepared.page, visuals=(visual,))
        operations = {
            "project_id": project_id,
            "presentation_ops": [add_page(page).to_dict()],
            "interaction_ops": [add_page_interactions(PageInteractionSpec(page_id=page.page_id, filters=prepared.filters)).to_dict()],
        }
        preview = prepared.adapter.preview_operations(
            **operations, expected_base_version_id=prepared.version_id,
            expected_base_version=prepared.version_number, expected_base_checksum=prepared.checksum,
        )
        if (preview["base_checksum"] != prepared.checksum
                or preview["base_version"] != prepared.version_number):
            raise IdempotencyConflictError("La versión cambió después del preflight.")
        proposal = prepared.adapter.request_authoring_proposal(
            **operations, message=f"Dashboard desde análisis: {title}"[:500],
            analysis_snapshot=snapshot,
            expected_base_version_id=prepared.version_id,
            expected_base_version=prepared.version_number, expected_base_checksum=prepared.checksum,
        )
        if proposal["base_checksum"] != preview["base_checksum"]:
            raise IdempotencyConflictError("La versión cambió entre preview y propuesta.")
        return {"preview": preview, "proposal": proposal}

    def _verify_round_trip(
        self, semantic: SemanticModel, inherited: InteractionIR, project_id: str, query: QuerySpec,
        page: PagePresentation, visual: VisualPresentation, filters: list[FilterCondition],
    ) -> None:
        interaction = InteractionIR(
            doc_id=project_id,
            global_filters=inherited.global_filters,
            pages=(*inherited.pages,
                   PageInteractionSpec(page_id=page.page_id, filters=tuple(filters))),
        )
        envelope = DataVIZRenderPlanCompiler(origin="unknown").compile(
            semantic, PresentationIR(doc_id=project_id, pages=(page,)), interaction,
        )
        compiled = next(
            (spec.query for spec in RenderPlan.from_dict(envelope.body).visuals
             if spec.name == visual.visual_id),
            None,
        )
        if compiled is None:
            raise ValueError("El visual propuesto no compila a una consulta ejecutable equivalente al análisis observado.")
        if (_query_fingerprint(_ROUND_TRIP_PLANNER.plan(query).query)
                != _query_fingerprint(_ROUND_TRIP_PLANNER.plan(compiled).query)):
            raise ValueError("La consulta que ejecutaría el visual difiere de la consulta del análisis observado; propuesta rechazada.")
