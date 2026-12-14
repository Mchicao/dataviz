
from __future__ import annotations

import math
import os
from collections.abc import Iterable, Iterator, Mapping
from dataclasses import dataclass, fields, is_dataclass
from itertools import islice
from pathlib import Path
from typing import Any

from core.authoring import rust_engine
from core.authoring.presentation_operations import PresentationOperation
from core.authoring.rust_engine import SemanticAuthoringEngineError
from core.contracts.custom_visual import (
    DEFAULT_QUERY_CELL_BUDGET,
    DEFAULT_RENDER_UNIT_BUDGET,
    CustomVisualSpec,
    layer_render_units,
    referenced_roles,
    spec_from_properties,
)
from core.contracts.presentation_ir import (
    DataBinding,
    PagePresentation,
    VisualIntentKind,
    VisualPresentation,
)

COST_BASIS: str = "declared_output_cardinality"

SOURCE_SCAN_COST_WARNING: str = (
    "Estimated from declared output cardinality only; the source scan/connector "
    "cost can be higher and depends on the connector."
)

COST_MODE_ENV = "DATAVIZ_AUTHORING_COST_MODE"
COST_BINARY_ENV = "DATAVIZ_AUTHORING_COST_BINARY"
COST_MODES = frozenset({"python", "shadow", "rust"})

_ESTIMATE_KEYS = frozenset(
    {
        "page_id",
        "visual_id",
        "operation",
        "max_data_points",
        "layer_count",
        "referenced_roles",
        "estimated_query_cells",
        "estimated_render_units",
        "render_unit_budget",
        "query_cell_budget",
        "level",
        "requires_user_confirmation",
    }
)
_REPORT_KEYS = frozenset(
    {
        "basis",
        "level",
        "requires_user_confirmation",
        "budgets",
        "totals",
        "visuals",
        "warnings",
    }
)
_INT_ESTIMATE_KEYS = (
    "max_data_points",
    "layer_count",
    "estimated_query_cells",
    "estimated_render_units",
    "render_unit_budget",
    "query_cell_budget",
)
_MAX_COST_OPERATIONS = 4096
_MAX_COST_GRAPH_DEPTH = 256
_MAX_COST_NODES = 2_000_000
_MAX_COST_SCALAR_BYTES = 32 * 1024 * 1024
_MIN_I64 = -(2**63)
_MAX_I64 = 2**63 - 1
_MAX_COST_VISUALS = 65536
_MAX_COST_BINDINGS = 65536
_MAX_COST_CONTAINERS = (Mapping, list, tuple)


@dataclass(frozen=True)
class CustomVisualCostEstimate:

    page_id: str
    visual_id: str
    operation: str
    max_data_points: int
    layer_count: int
    referenced_roles: tuple[str, ...]
    estimated_query_cells: int
    estimated_render_units: int
    render_unit_budget: int
    query_cell_budget: int

    @property
    def level(self) -> str:
        if (
            self.estimated_render_units > self.render_unit_budget
            or self.estimated_query_cells > self.query_cell_budget
        ):
            return "high"
        return "normal"

    @property
    def requires_user_confirmation(self) -> bool:
        return self.level == "high"

    def to_dict(self) -> dict[str, object]:
        return {
            "page_id": self.page_id,
            "visual_id": self.visual_id,
            "operation": self.operation,
            "max_data_points": self.max_data_points,
            "layer_count": self.layer_count,
            "referenced_roles": list(self.referenced_roles),
            "estimated_query_cells": self.estimated_query_cells,
            "estimated_render_units": self.estimated_render_units,
            "render_unit_budget": self.render_unit_budget,
            "query_cell_budget": self.query_cell_budget,
            "level": self.level,
            "requires_user_confirmation": self.requires_user_confirmation,
        }


@dataclass(frozen=True)
class CustomVisualCostReport:

    estimates: tuple[CustomVisualCostEstimate, ...]
    render_unit_budget: int = DEFAULT_RENDER_UNIT_BUDGET
    query_cell_budget: int = DEFAULT_QUERY_CELL_BUDGET

    @property
    def level(self) -> str:
        if any(estimate.level == "high" for estimate in self.estimates):
            return "high"
        return "normal"

    @property
    def requires_user_confirmation(self) -> bool:
        return self.level == "high"

    def to_dict(self) -> dict[str, object]:
        return {
            "basis": COST_BASIS,
            "level": self.level,
            "requires_user_confirmation": self.requires_user_confirmation,
            "budgets": {
                "render_units": self.render_unit_budget,
                "query_cells": self.query_cell_budget,
            },
            "totals": {
                "custom_visual_count": len(self.estimates),
                "estimated_query_cells": sum(
                    estimate.estimated_query_cells for estimate in self.estimates
                ),
                "estimated_render_units": sum(
                    estimate.estimated_render_units for estimate in self.estimates
                ),
            },
            "visuals": [estimate.to_dict() for estimate in self.estimates],
            "warnings": [SOURCE_SCAN_COST_WARNING] if self.estimates else [],
        }


def configured_cost_mode() -> str:
    mode = os.environ.get(COST_MODE_ENV, "").strip().lower() or "python"
    if mode not in COST_MODES:
        raise SemanticAuthoringEngineError("invalid_cost_mode")
    return mode


def configured_cost_binary() -> Path:
    raw = os.environ.get(COST_BINARY_ENV, "").strip()
    if not raw:
        raise SemanticAuthoringEngineError("cost_binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise SemanticAuthoringEngineError("cost_binary_path_not_absolute")
    if os.name == "nt" and path.suffix.lower() != ".exe":
        raise SemanticAuthoringEngineError("cost_binary_not_executable")
    if not path.is_file():
        raise SemanticAuthoringEngineError("cost_binary_missing")
    return path


def _cost_call(request: dict[str, Any], keys: frozenset[str]) -> dict[str, Any]:
    return rust_engine._call(request, keys, binary=configured_cost_binary())


def _exact_int(value: object) -> int:
    if type(value) is not int:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    return value


def _preflight_children(value: object) -> Iterator[object]:
    if is_dataclass(value) and not isinstance(value, type):
        for field in fields(value):
            yield getattr(value, field.name)
    elif isinstance(value, Mapping):
        for key, child in value.items():
            if not isinstance(key, str):
                raise SemanticAuthoringEngineError("unsupported_input")
            yield key
            yield child
    elif isinstance(value, (list, tuple)):
        yield from value
    else:
        raise SemanticAuthoringEngineError("unsupported_input")


def _preflight_cost_operations(operations: Iterable[PresentationOperation]) -> None:
    nodes = 0
    scalar_bytes = 0
    visuals = 0
    bindings = 0
    for ordinal, operation in enumerate(operations):
        if ordinal >= _MAX_COST_OPERATIONS:
            raise SemanticAuthoringEngineError("operations")
        if not isinstance(operation, PresentationOperation):
            raise SemanticAuthoringEngineError("unsupported_input")
        stack: list[tuple[Iterator[object], int, int | None]] = [(iter((operation,)), 0, None)]
        on_path: set[int] = set()
        while stack:
            children, depth, identity = stack[-1]
            try:
                value = next(children)
            except StopIteration:
                stack.pop()
                if identity is not None:
                    on_path.remove(identity)
                continue
            nodes += 1
            if nodes > _MAX_COST_NODES:
                raise SemanticAuthoringEngineError("nodes")
            if isinstance(value, VisualPresentation) or isinstance(value, PagePresentation):
                if isinstance(value, VisualPresentation):
                    visuals += 1
                    if visuals > _MAX_COST_VISUALS:
                        raise SemanticAuthoringEngineError("visuals")
            elif isinstance(value, DataBinding):
                bindings += 1
                if bindings > _MAX_COST_BINDINGS:
                    raise SemanticAuthoringEngineError("bindings")
            if isinstance(value, float):
                if not math.isfinite(value):
                    raise SemanticAuthoringEngineError("unsupported_input")
                continue
            if value is None or isinstance(value, bool):
                continue
            if isinstance(value, str):
                scalar_bytes += len(value) * 4
                if scalar_bytes > _MAX_COST_SCALAR_BYTES:
                    raise SemanticAuthoringEngineError("scalar_bytes")
                continue
            if isinstance(value, int):
                if not _MIN_I64 <= value <= _MAX_I64:
                    raise SemanticAuthoringEngineError("int_bits")
                continue
            if not isinstance(value, _MAX_COST_CONTAINERS) and not (
                is_dataclass(value) and not isinstance(value, type)
            ):
                raise SemanticAuthoringEngineError("unsupported_input")
            if id(value) in on_path:
                raise SemanticAuthoringEngineError("cycle")
            on_path.add(id(value))
            if depth >= _MAX_COST_GRAPH_DEPTH:
                raise SemanticAuthoringEngineError("depth")
            stack.append((_preflight_children(value), depth + 1, id(value)))


def _validate_native_budgets(*budgets: int) -> None:
    for budget in budgets:
        if type(budget) is not int:
            raise SemanticAuthoringEngineError("unsupported_input")
        if not -(2**63) <= budget < 2**63:
            raise SemanticAuthoringEngineError("budget_out_of_range")


def _verified_estimate(
    native: object,
    expected: CustomVisualCostEstimate,
) -> CustomVisualCostEstimate:
    if not isinstance(native, dict) or set(native) != _ESTIMATE_KEYS:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if (
        native["page_id"] != expected.page_id
        or native["visual_id"] != expected.visual_id
        or native["operation"] != expected.operation
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    for key in _INT_ESTIMATE_KEYS:
        if _exact_int(native[key]) != getattr(expected, key):
            raise SemanticAuthoringEngineError("unverified_cost_response")
    roles = native["referenced_roles"]
    if (
        not isinstance(roles, list)
        or not all(isinstance(role, str) for role in roles)
        or roles != sorted(roles)
        or len(roles) != len(set(roles))
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if tuple(roles) != expected.referenced_roles:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if native["level"] not in ("normal", "high") or not isinstance(
        native["requires_user_confirmation"], bool
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if native["level"] != expected.level or (
        native["requires_user_confirmation"] != expected.requires_user_confirmation
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    return expected


def _candidate_visuals(
    operations: Iterable[PresentationOperation],
) -> list[tuple[str, str, str, CustomVisualSpec]]:
    candidates: list[tuple[str, str, str, CustomVisualSpec]] = []
    for operation in operations:
        if operation.kind == "remove":
            continue
        payload = operation.payload
        pairs: tuple[tuple[str, VisualPresentation], ...]
        if operation.target == "visual" and isinstance(payload, VisualPresentation):
            pairs = ((operation.page_id or "", payload),)
        elif operation.target == "page" and isinstance(payload, PagePresentation):
            pairs = tuple((payload.page_id, visual) for visual in payload.visuals)
        else:
            continue
        for page_id, visual in pairs:
            if visual.intent != VisualIntentKind.CUSTOM_VISUAL:
                continue
            spec = spec_from_properties(visual.properties)
            if spec is None:
                continue
            candidates.append((page_id, visual.visual_id, operation.kind, spec))
    return candidates


def _encoded_cost_operations(
    operations: Iterable[PresentationOperation],
) -> list[dict[str, object]]:
    encoded: list[dict[str, object]] = []
    for operation in operations:
        if not isinstance(operation, PresentationOperation):
            raise SemanticAuthoringEngineError("unsupported_input")
        encoded.append(operation.to_dict())
        if len(encoded) > _MAX_COST_OPERATIONS:
            raise SemanticAuthoringEngineError("operations")
    return encoded


def _native_estimate_custom_visual(
    spec: CustomVisualSpec,
    *,
    page_id: str,
    visual_id: str,
    operation: str,
    render_unit_budget: int,
    query_cell_budget: int,
) -> CustomVisualCostEstimate:
    _validate_native_budgets(render_unit_budget, query_cell_budget)
    if any(type(value) is not str for value in (page_id, visual_id, operation)):
        raise SemanticAuthoringEngineError("unsupported_input")
    if sum(len(value) * 4 for value in (page_id, visual_id, operation)) > _MAX_COST_SCALAR_BYTES:
        raise SemanticAuthoringEngineError("scalar_bytes")
    expected = _estimate_from_spec(
        spec,
        page_id=page_id,
        visual_id=visual_id,
        operation=operation,
        render_unit_budget=render_unit_budget,
        query_cell_budget=query_cell_budget,
    )
    result = _cost_call(
        {
            "operation": "estimate_custom_visual",
            "spec": spec.to_dict(),
            "page_id": page_id,
            "visual_id": visual_id,
            "operation_kind": operation,
            "render_unit_budget": render_unit_budget,
            "query_cell_budget": query_cell_budget,
        },
        frozenset({"estimate"}),
    )
    return _verified_estimate(result["estimate"], expected)


def _native_estimate_presentation_operations(
    operations: Iterable[PresentationOperation],
    *,
    render_unit_budget: int,
    query_cell_budget: int,
) -> CustomVisualCostReport:
    _validate_native_budgets(render_unit_budget, query_cell_budget)
    _preflight_cost_operations(operations)
    candidates = _candidate_visuals(operations)
    expected = tuple(
        _estimate_from_spec(
            spec,
            page_id=page_id,
            visual_id=visual_id,
            operation=operation_kind,
            render_unit_budget=render_unit_budget,
            query_cell_budget=query_cell_budget,
        )
        for page_id, visual_id, operation_kind, spec in candidates
    )
    encoded = _encoded_cost_operations(operations)
    result = _cost_call(
        {
            "operation": "estimate_presentation_operations",
            "ops": encoded,
            "render_unit_budget": render_unit_budget,
            "query_cell_budget": query_cell_budget,
        },
        frozenset({"report"}),
    )
    native = result["report"]
    if not isinstance(native, dict) or set(native) != _REPORT_KEYS:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if native["basis"] != COST_BASIS:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    budgets = native["budgets"]
    if (
        not isinstance(budgets, dict)
        or set(budgets) != {"render_units", "query_cells"}
        or any(type(value) is not int for value in budgets.values())
        or budgets["render_units"] != render_unit_budget
        or budgets["query_cells"] != query_cell_budget
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    _preflight_cost_operations(operations)
    candidates = _candidate_visuals(operations)
    if tuple(
        _estimate_from_spec(spec, page_id=page_id, visual_id=visual_id, operation=operation_kind,
                            render_unit_budget=render_unit_budget, query_cell_budget=query_cell_budget)
        for page_id, visual_id, operation_kind, spec in candidates
    ) != expected:
        raise SemanticAuthoringEngineError("unverified_cost_response")
    visuals = native["visuals"]
    if not isinstance(visuals, list) or len(visuals) != len(expected):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    estimates = tuple(
        _verified_estimate(visual, estimate)
        for visual, estimate in zip(visuals, expected, strict=True)
    )
    totals = native["totals"]
    report = CustomVisualCostReport(
        estimates,
        render_unit_budget=render_unit_budget,
        query_cell_budget=query_cell_budget,
    )
    if (
        not isinstance(totals, dict)
        or set(totals)
        != {"custom_visual_count", "estimated_query_cells", "estimated_render_units"}
        or any(type(value) is not int for value in totals.values())
        or totals["custom_visual_count"] != len(estimates)
        or totals["estimated_query_cells"]
        != sum(estimate.estimated_query_cells for estimate in estimates)
        or totals["estimated_render_units"]
        != sum(estimate.estimated_render_units for estimate in estimates)
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    if type(native["requires_user_confirmation"]) is not bool or native["level"] != report.level or (
        native["requires_user_confirmation"] != report.requires_user_confirmation
    ):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    warnings = native["warnings"]
    if warnings != ([SOURCE_SCAN_COST_WARNING] if estimates else []):
        raise SemanticAuthoringEngineError("unverified_cost_response")
    return report


def _estimate_from_spec(
    spec: CustomVisualSpec,
    *,
    page_id: str,
    visual_id: str,
    operation: str,
    render_unit_budget: int,
    query_cell_budget: int,
) -> CustomVisualCostEstimate:
    roles = referenced_roles(spec)
    units = (layer_render_units(layer) for layer in spec.layers)
    return CustomVisualCostEstimate(
        page_id=page_id,
        visual_id=visual_id,
        operation=operation,
        max_data_points=spec.max_data_points,
        layer_count=len(spec.layers),
        referenced_roles=tuple(sorted(roles)),
        estimated_query_cells=spec.max_data_points * len(roles),
        estimated_render_units=sum(spec.max_data_points * per_row if per_row else 1 for per_row in units),
        render_unit_budget=render_unit_budget,
        query_cell_budget=query_cell_budget,
    )


def _python_estimate_custom_visual(
    spec: CustomVisualSpec,
    *,
    page_id: str,
    visual_id: str,
    operation: str,
    render_unit_budget: int,
    query_cell_budget: int,
) -> CustomVisualCostEstimate:
    return _estimate_from_spec(
        spec,
        page_id=page_id,
        visual_id=visual_id,
        operation=operation,
        render_unit_budget=render_unit_budget,
        query_cell_budget=query_cell_budget,
    )


def _python_estimate_presentation_operations(
    operations: Iterable[PresentationOperation],
    *,
    render_unit_budget: int,
    query_cell_budget: int,
) -> CustomVisualCostReport:
    estimates: list[CustomVisualCostEstimate] = []
    for operation in operations:
        if operation.kind == "remove":
            continue
        payload = operation.payload
        candidates: tuple[tuple[str, VisualPresentation], ...]
        if operation.target == "visual" and isinstance(payload, VisualPresentation):
            candidates = ((operation.page_id or "", payload),)
        elif operation.target == "page" and isinstance(payload, PagePresentation):
            candidates = tuple((payload.page_id, visual) for visual in payload.visuals)
        else:
            continue
        for page_id, visual in candidates:
            if visual.intent != VisualIntentKind.CUSTOM_VISUAL:
                continue
            spec = spec_from_properties(visual.properties)
            if spec is None:
                continue
            estimates.append(
                _python_estimate_custom_visual(
                    spec,
                    page_id=page_id,
                    visual_id=visual.visual_id,
                    operation=operation.kind,
                    render_unit_budget=render_unit_budget,
                    query_cell_budget=query_cell_budget,
                )
            )
    return CustomVisualCostReport(
        tuple(estimates),
        render_unit_budget=render_unit_budget,
        query_cell_budget=query_cell_budget,
    )


def estimate_custom_visual(
    spec: CustomVisualSpec,
    *,
    page_id: str,
    visual_id: str,
    operation: str,
    render_unit_budget: int = DEFAULT_RENDER_UNIT_BUDGET,
    query_cell_budget: int = DEFAULT_QUERY_CELL_BUDGET,
) -> CustomVisualCostEstimate:
    def native() -> CustomVisualCostEstimate:
        return _native_estimate_custom_visual(
            spec,
            page_id=page_id,
            visual_id=visual_id,
            operation=operation,
            render_unit_budget=render_unit_budget,
            query_cell_budget=query_cell_budget,
        )

    def oracle() -> CustomVisualCostEstimate:
        return _python_estimate_custom_visual(
            spec,
            page_id=page_id,
            visual_id=visual_id,
            operation=operation,
            render_unit_budget=render_unit_budget,
            query_cell_budget=query_cell_budget,
        )

    mode = configured_cost_mode()
    if mode == "rust":
        return native()
    if mode == "shadow":
        return rust_engine.shadowed(
            "cost_estimate_custom_visual", oracle, native, _cost_fingerprint, 1
        )
    return oracle()


def _cost_fingerprint(value: Any) -> Any:
    return value.to_dict()


def estimate_presentation_operations(
    operations: Iterable[PresentationOperation],
    *,
    render_unit_budget: int = DEFAULT_RENDER_UNIT_BUDGET,
    query_cell_budget: int = DEFAULT_QUERY_CELL_BUDGET,
) -> CustomVisualCostReport:
    mode = configured_cost_mode()
    if mode == "python":
        return _python_estimate_presentation_operations(
            operations, render_unit_budget=render_unit_budget, query_cell_budget=query_cell_budget,
        )
    items: list[PresentationOperation] = []

    def capture() -> Iterable[PresentationOperation]:
        for item in operations:
            if len(items) <= _MAX_COST_OPERATIONS:
                items.append(item)
            yield item

    def native() -> CustomVisualCostReport:
        return _native_estimate_presentation_operations(
            items,
            render_unit_budget=render_unit_budget,
            query_cell_budget=query_cell_budget,
        )

    def oracle() -> CustomVisualCostReport:
        return _python_estimate_presentation_operations(
            capture(),
            render_unit_budget=render_unit_budget,
            query_cell_budget=query_cell_budget,
        )

    if mode == "rust":
        items.extend(islice(operations, _MAX_COST_OPERATIONS + 1))
        return native()
    if mode == "shadow":
        return rust_engine.shadowed(
            "cost_estimate_presentation_operations",
            oracle,
            native,
            _cost_fingerprint,
            rust_engine.item_count(items),
        )
    return oracle()


__all__ = [
    "COST_BASIS",
    "COST_BINARY_ENV",
    "COST_MODE_ENV",
    "COST_MODES",
    "SOURCE_SCAN_COST_WARNING",
    "CustomVisualCostEstimate",
    "CustomVisualCostReport",
    "configured_cost_binary",
    "configured_cost_mode",
    "estimate_custom_visual",
    "estimate_presentation_operations",
]
