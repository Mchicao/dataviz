
from __future__ import annotations

import json
from collections import Counter
from collections.abc import Callable, Mapping
from datetime import date
from typing import Any

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.runtime import relative_dates
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.security.identity import Principal
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import SemanticModel, walk_expression

_REUSED_RESULTS_MAX = 8
_REUSED_ROWS_MAX = 10_000


class RuntimeMaterializationChangedError(RuntimeMaterializationError):
    pass


def validate_runtime_rls_identity(plan: RenderPlan, model: SemanticModel, principal: Principal | None) -> None:
    if not model.rls_intents:
        return
    from apps.dataviz_service.runtime.relationships import _filter_sources

    datasources = {visual.query.from_datasource for visual in plan.visuals if visual.query is not None}
    if not datasources <= {entity.name for entity in model.entities}:
        raise SemanticRLSUnavailableError("RLS datasource has no canonical entity.")
    affected_entities = datasources.union(*(_filter_sources(model, entity) for entity in datasources))
    for entity in affected_entities:
        require_physical_rls_identity(model, entity)
    executor = QueryExecutor(principal=principal)
    for policy in model.rls_intents:
        if policy.entity in affected_entities:
            for node in walk_expression(policy.expression):
                if node.kind == "principal":
                    executor._principal_value(node)


class DashboardSnapshotReads:

    def __init__(self, tenant_id: str, version_id: str, checksum: str, binding: str,
                 principal: Principal | None, *, max_rows: int) -> None:
        self.scope = (tenant_id, version_id, principal)
        self.checksum = checksum
        self.binding = binding
        self._max_rows = max_rows
        self._rows = 0
        self._metadata: dict[str, dict[str, Any]] = {}
        self._datasets: dict[tuple[str, str], Dataset] = {}

    def metadata(self, datasource: str, read: Callable[[], dict[str, Any] | None]) -> dict[str, Any]:
        existing = self._metadata.get(datasource)
        if existing is not None:
            return existing
        row = read()
        if row is None or (row["checksum"], row["dataset_binding_sha256"]) != (self.checksum, self.binding):
            raise RuntimeMaterializationError("Dashboard dataset binding changed during the request.")
        if len(self._metadata) < 32:
            self._metadata[datasource] = row
        return row

    def dataset(self, manifest_sha256: str, name: str, load: Callable[[], Dataset]) -> Dataset:
        key = (manifest_sha256, name)
        existing = self._datasets.get(key)
        if existing is not None:
            return existing
        dataset = load()
        if len(self._datasets) < 8 and self._rows + len(dataset.rows) <= self._max_rows:
            self._datasets[key] = dataset
            self._rows += len(dataset.rows)
        return dataset


def materialize_runtime_results(
    plan: RenderPlan,
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    *,
    parameters: Mapping[str, object] | None = None,
    query_runner: Callable[[QuerySpec], Dataset] | None = None,
    reuse_query_results: bool = False,
    visual_names: frozenset[str] | None = None,
    anchor: date | None = None,
) -> dict[str, Any]:
    if model.rls_intents and query_runner is None:
        raise SemanticRLSUnavailableError("RLS materialization requires an authorized query runner.")
    executor = QueryExecutor(model, parameters)
    visual_results: dict[str, dict[str, object]] = {}
    forecast_models: dict[str, dict[str, object]] = {}
    visuals = plan.visuals if visual_names is None else [
        visual for visual in plan.visuals if visual.name in visual_names
    ]
    executable = [visual.query for visual in visuals if visual.query is not None]
    today = None
    if any(relative_dates.has_relative_dates(query) for query in executable):
        today = relative_dates.utc_today() if anchor is None else anchor
        executable = relative_dates.expand_relative_date_queries(executable, model, today)
    resolved = iter(executable)
    queries = [next(resolved) if visual.query is not None else None for visual in visuals]
    keys = [json.dumps(query.to_dict(), separators=(",", ":"))
            if reuse_query_results and query is not None else None for query in queries]
    remaining = Counter(key for key in keys if key is not None)
    query_results: dict[str, Dataset] = {}
    retained_rows = 0
    for visual, query, key in zip(visuals, queries, keys, strict=True):
        result = query_results.get(key) if key is not None else None
        if query is not None and result is None:
            result = _execute_visual_query(query, executor, datasets, query_runner, model)
        if key is not None and result is not None:
            remaining[key] -= 1
            retained = query_results.pop(key, None)
            if retained is not None:
                retained_rows -= len(retained.rows)
            if (remaining[key] and len(query_results) < _REUSED_RESULTS_MAX
                    and retained_rows + len(result.rows) <= _REUSED_ROWS_MAX):
                query_results[key] = result
                retained_rows += len(result.rows)
        visual_results[visual.name], model_metadata = _materialize_visual(visual, executor, result)
        if model_metadata is not None:
            forecast_models[visual.name] = model_metadata
    results: dict[str, Any] = {
        "schema_version": "2.0.0",
        "visuals": visual_results,
        "forecast_models": forecast_models,
    }
    if today is not None:
        results["as_of"] = today.isoformat()
    return results


def _execute_visual_query(
    query: QuerySpec,
    executor: QueryExecutor,
    datasets: Mapping[str, Dataset],
    query_runner: Callable[[QuerySpec], Dataset] | None,
    model: SemanticModel,
) -> Dataset:
    if query_runner is not None:
        return query_runner(query)
    dataset = datasets.get(query.from_datasource)
    if dataset is None:
        raise RuntimeMaterializationError(f"Datasource {query.from_datasource!r} is not materialized")
    if model.relationships:
        from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups

        lookup = plan_lookups(model, query)
        if lookup is not None:
            if any(owner not in datasets for owner, _ in lookup.physical):
                raise RuntimeMaterializationError("Relationship datasource is not materialized")
            joined = materialize_lookups(lookup, datasets)
            return QueryExecutor(parameters=executor.parameters).execute(lookup.query, joined)
    return executor.execute(query, dataset)


def _materialize_visual(
    visual: VisualSpec,
    executor: QueryExecutor,
    query_result: Dataset | None,
) -> tuple[dict[str, object], dict[str, object] | None]:
    forecast_metadata: dict[str, object] | None = None
    if visual.forecast is not None:
        from core.forecast import execute_forecast

        if query_result is None:
            raise RuntimeMaterializationError(
                f"Visual {visual.name!r} has a forecast without an executable query"
            )
        query_result, forecast_metadata = execute_forecast(query_result, visual.forecast)
    references = list(visual.data_roles.values())
    columns = query_result.columns if query_result is not None else ()
    rows = query_result.rows if query_result is not None else ()

    def python() -> list[list[str]]:
        selections = []
        single = visual.kind in {"card", "kpi", "text_box"} and len(rows) == 1
        for reference in references:
            kind, separator, name = reference.partition(":")
            if not separator or not name:
                source = "invalid"
            elif kind == "parameter":
                source = "parameter" if name in executor.parameters else "missing_parameter"
            elif name not in columns:
                source = "missing_result"
            else:
                source = "scalar" if single else "column"
            selections.append([source, name])
        return selections

    selections = runtime_bridge.dispatch(
        "visual_selections", lambda: {
            "references": references, "columns": columns, "parameters": list(executor.parameters),
            "visual_kind": visual.kind, "row_count": len(rows),
        }, python, lambda value: runtime_bridge.str_pair_list_result(value, exact_len=len(references)),
    )
    resolved: dict[str, object] = {}
    for reference, (source, name) in zip(references, selections, strict=True):
        if source == "invalid":
            raise RuntimeMaterializationError(f"Invalid neutral reference: {reference!r}")
        if source == "missing_parameter":
            raise RuntimeMaterializationError(f"Parameter {name!r} is unavailable")
        if source == "parameter":
            resolved[reference] = executor.parameters[name]
        elif source == "scalar":
            resolved[reference] = rows[0][name]
        elif source == "column":
            resolved[reference] = [row[name] for row in rows]
        else:
            raise RuntimeMaterializationError(
                f"Visual {visual.name!r} has no executable result for {reference!r}"
            )
    return resolved, forecast_metadata

__all__ = ["RuntimeMaterializationError", "materialize_runtime_results"]
