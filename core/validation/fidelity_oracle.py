
from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

from core.contracts.capabilities import (
    SCHEMA_VERSION,
    CapabilityVerdict,
    DestinationProfile,
    EvidenceRef,
    ReasonCode,
    SourceElementRef,
    SupportLevel,
)
from core.contracts.fidelity import FidelityReport
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel

if TYPE_CHECKING:
    from core.compilers.pbip.adapter import PBIPProject

NATIVE_FILTER_OPS: frozenset[str] = frozenset(
    {
        "eq", "ne", "gt", "gte", "lt", "lte", "in", "not_in",
        "between", "is_null", "is_not_null", "contains", "not_contains",
        "starts_with", "equals", "not_equals", "greater_than", "less_than",
        "not_starts_with",
    }
)

DEFAULT_DESTINATION: str = "power_bi_pbip"


@dataclass(frozen=True)
class Tolerances:

    value_abs: float = 1e-9
    value_rel: float = 1e-6
    geometry_abs: float = 1.0
    confidence_native: float = 0.99
    confidence_extended: float = 0.85
    confidence_approximate: float = 0.6

    def __post_init__(self) -> None:
        for label, value in (
            ("value_abs", self.value_abs),
            ("value_rel", self.value_rel),
            ("geometry_abs", self.geometry_abs),
        ):
            if value < 0.0:
                raise ValueError(f"Tolerances.{label} must be non-negative")
        for label, value in (
            ("confidence_native", self.confidence_native),
            ("confidence_extended", self.confidence_extended),
            ("confidence_approximate", self.confidence_approximate),
        ):
            if not (0.0 <= float(value) <= 1.0):
                raise ValueError(f"Tolerances.{label} must be in [0.0, 1.0]")

    def value_within(self, expected: float, actual: float) -> bool:
        delta = abs(float(expected) - float(actual))
        return delta <= max(self.value_abs, self.value_rel * abs(float(expected)))

    def geometry_within(self, expected: float, actual: float) -> bool:
        return abs(float(expected) - float(actual)) <= self.geometry_abs


@dataclass(frozen=True)
class ValueCheck:

    name: str
    expected: float
    actual: float
    source_id: str = ""
    element_kind: str = "calculation"
    description: str = ""

    def __post_init__(self) -> None:
        if not self.name:
            raise ValueError("ValueCheck.name is required")
        if not self.source_id:
            object.__setattr__(self, "source_id", f"value:{self.name}")

_FORECAST_SPEC_REQUIRED_KEYS: frozenset[str] = frozenset(
    {"time_field", "value_field", "period", "horizon"}
)


@dataclass(frozen=True)
class ForecastAssessment:

    name: str
    spec: Mapping[str, Any]
    metadata: Mapping[str, Any]
    source_id: str = ""
    trace_path: str = ""

    def __post_init__(self) -> None:
        if not isinstance(self.spec, Mapping):
            raise TypeError("ForecastAssessment.spec must be a mapping (serialized ForecastSpec)")
        if not isinstance(self.metadata, Mapping):
            raise TypeError("ForecastAssessment.metadata must be a mapping")
        if not str(self.name).strip():
            raise ValueError("ForecastAssessment.name is required")
        missing = _FORECAST_SPEC_REQUIRED_KEYS - set(self.spec.keys())
        if missing:
            raise ValueError(
                f"ForecastAssessment.spec is missing forecast-contract keys: {sorted(missing)}"
            )
        fidelity = str(self.metadata.get("fidelity", "")).strip().lower()
        if fidelity != "approximate":
            raise ValueError(
                "ForecastAssessment.metadata['fidelity'] must be 'approximate'; "
                "the oracle refuses to invent or promote a forecast fidelity "
                f"(got {fidelity!r})"
            )
        if not self.source_id:
            object.__setattr__(self, "source_id", f"forecast:{self.name}")


@dataclass(frozen=True)
class _TableIndex:

    name: str
    columns: frozenset[str]
    file_path: str


@dataclass(frozen=True)
class _ArtifactIndex:

    tables: tuple[_TableIndex, ...] = ()
    measures: frozenset[str] = frozenset()
    measure_file: str = ""
    relationships: tuple[tuple[str, str], ...] = ()
    model_file: str = ""
    relationship_file: str = ""
    pages: dict[str, dict[str, Any]] = field(default_factory=dict)
    visuals: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    report_filters: list[dict[str, Any]] = field(default_factory=list)
    page_filters: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    visual_filters: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    page_visual_interactions: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    report_file: str = ""

    def table(self, name: str) -> _TableIndex | None:
        for table in self.tables:
            if table.name == name:
                return table
        return None

    def page_by_display(self, display_name: str) -> dict[str, Any] | None:
        for page in self.pages.values():
            if str(page.get("displayName", "")) == display_name:
                return page
        return None

_TABLE_HEADER_RE = re.compile(r"^table\s+(.+)$", re.MULTILINE)
_COLUMN_RE = re.compile(r"^\tcolumn\s+(.+?)\s*$", re.MULTILINE)
_MEASURE_RE = re.compile(r"^\tmeasure\s+'([^']+)'", re.MULTILINE)
_RELATIONSHIP_RE = re.compile(
    r"^\trelationship\s+(?:'([^']+)'|\[([^\]]+)\])\s*\[([^\]]+)\]\s+to\s+"
    r"(?:'([^']+)'|\[([^\]]+)\])\s*\[([^\]]+)\]",
    re.MULTILINE,
)


def _strip_quotes(value: str) -> str:
    trimmed = value.strip()
    if len(trimmed) >= 2 and trimmed[0] in "\"'" and trimmed[-1] == trimmed[0]:
        return trimmed[1:-1]
    return trimmed


def build_index(project: PBIPProject) -> _ArtifactIndex:
    tables: list[_TableIndex] = []
    measures: set[str] = set()
    measure_file = ""
    relationships: list[tuple[str, str]] = []
    model_file = ""
    relationship_file = ""
    pages: dict[str, dict[str, Any]] = {}
    visuals: dict[str, list[dict[str, Any]]] = {}
    report_filters: list[dict[str, Any]] = []
    page_filters: dict[str, list[dict[str, Any]]] = {}
    visual_filters: dict[str, list[dict[str, Any]]] = {}
    page_visual_interactions: dict[str, list[dict[str, Any]]] = {}
    report_file = ""

    for file in project.files:
        path = file.relative_path
        kind = file.kind
        if kind == "tmdl":
            if path.endswith("/model.tmdl") or path.endswith("model.tmdl"):
                model_file = path
                relationships.extend(_parse_relationships(file.content))
            elif path.endswith("/relationships.tmdl") or path.endswith("relationships.tmdl"):
                relationship_file = path
                relationships.extend(_parse_relationships_current(file.content))
            elif "/tables/" in path or path.endswith(".tmdl"):
                table = _parse_table_file(path, file.content)
                if table is not None:
                    tables.append(table)
                    file_measures = _parse_measures(file.content)
                    if file_measures:
                        measures.update(file_measures)
                        measure_file = path
        elif kind == "pbir_json":
            data = _safe_json(path, file.content)
            if data is None:
                continue
            if path.endswith("/report.json") or path.endswith("report.json"):
                report_file = path
                config = data.get("filterConfig", {})
                filters = config.get("filters", []) if isinstance(config, dict) else []
                if isinstance(filters, list):
                    report_filters = [f for f in filters if isinstance(f, dict)]
            elif path.endswith("/page.json") or path.endswith("page.json"):
                page_name = data.get("name", "")
                if isinstance(page_name, str) and page_name:
                    pages[page_name] = data
                    config = data.get("filterConfig", {})
                    filters = config.get("filters", []) if isinstance(config, dict) else []
                    if isinstance(filters, list):
                        page_filters[page_name] = [f for f in filters if isinstance(f, dict)]
                    interactions = data.get("visualInteractions", [])
                    if isinstance(interactions, list):
                        page_visual_interactions[page_name] = [
                            item for item in interactions if isinstance(item, dict)
                        ]
            elif path.endswith("/visual.json") or path.endswith("visual.json"):
                page_name = _parent_page_name(path)
                if page_name is not None:
                    visuals.setdefault(page_name, []).append(data)
                    config = data.get("filterConfig", {})
                    filters = config.get("filters", []) if isinstance(config, dict) else []
                    if isinstance(filters, list):
                        visual_filters.setdefault(page_name, []).extend(
                            item for item in filters if isinstance(item, dict)
                        )

    return _ArtifactIndex(
        tables=tuple(tables),
        measures=frozenset(measures),
        measure_file=measure_file,
        relationships=tuple(relationships),
        model_file=model_file,
        relationship_file=relationship_file,
        pages=pages,
        visuals=visuals,
        report_filters=report_filters,
        page_filters=page_filters,
        visual_filters=visual_filters,
        page_visual_interactions=page_visual_interactions,
        report_file=report_file,
    )


def _parent_page_name(visual_path: str) -> str | None:
    parts = visual_path.split("/")
    if len(parts) < 4:
        return None
    return parts[-4]


def _safe_json(path: str, content: str) -> dict[str, Any] | None:
    try:
        data = json.loads(content)
    except (json.JSONDecodeError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def _parse_table_file(path: str, content: str) -> _TableIndex | None:
    header = _TABLE_HEADER_RE.search(content)
    if header is None:
        return None
    name = _strip_quotes(header.group(1))
    columns: set[str] = set()
    for match in _COLUMN_RE.finditer(content):
        columns.add(_strip_quotes(match.group(1).strip()))
    return _TableIndex(name=name, columns=frozenset(columns), file_path=path)


def _parse_measures(content: str) -> set[str]:
    return {match.group(1) for match in _MEASURE_RE.finditer(content)}


def _parse_relationships(content: str) -> list[tuple[str, str]]:
    pairs: list[tuple[str, str]] = []
    for match in _RELATIONSHIP_RE.finditer(content):
        from_entity = match.group(1) or _strip_quotes(match.group(2) or "")
        to_entity = match.group(4) or _strip_quotes(match.group(5) or "")
        if from_entity and to_entity:
            pairs.append((from_entity, to_entity))
    return pairs


def _parse_tmdl_column_ref(value: str) -> tuple[str, str]:
    text = value.strip()
    if not text or "." not in text:
        return "", ""
    table, column = text.rsplit(".", 1)
    return _strip_quotes(table), _strip_quotes(column)


def _parse_relationships_current(content: str) -> list[tuple[str, str]]:
    pairs: list[tuple[str, str]] = []
    from_ref = ""
    to_ref = ""
    for raw in content.splitlines():
        line = raw.strip()
        if line.startswith("relationship "):
            if from_ref and to_ref:
                from_table, _ = _parse_tmdl_column_ref(from_ref)
                to_table, _ = _parse_tmdl_column_ref(to_ref)
                if from_table and to_table:
                    pairs.append((from_table, to_table))
            from_ref = to_ref = ""
        elif line.startswith("fromColumn:"):
            from_ref = line.partition(":")[2].strip()
        elif line.startswith("toColumn:"):
            to_ref = line.partition(":")[2].strip()
    if from_ref and to_ref:
        from_table, _ = _parse_tmdl_column_ref(from_ref)
        to_table, _ = _parse_tmdl_column_ref(to_ref)
        if from_table and to_table:
            pairs.append((from_table, to_table))
    return pairs


def _evidence(path: str, description: str) -> EvidenceRef:
    return EvidenceRef(kind="structural_audit", locator=path, description=description)


def _native_verdict(
    *,
    element_kind: str,
    name: str,
    source_id: str,
    destination: str,
    confidence: float,
    evidence: tuple[EvidenceRef, ...],
    manual_review: bool = False,
) -> CapabilityVerdict:
    return CapabilityVerdict(
        element=SourceElementRef(element_kind=element_kind, name=name, source_id=source_id),
        destination=destination,
        support_level=SupportLevel.NATIVE,
        confidence=confidence,
        evidence=evidence,
        manual_review=manual_review,
    )


def _non_native_verdict(
    *,
    element_kind: str,
    name: str,
    source_id: str,
    destination: str,
    level: SupportLevel,
    reason_code: ReasonCode,
    reason: str,
    confidence: float,
    evidence: tuple[EvidenceRef, ...] = (),
    manual_review: bool = False,
) -> CapabilityVerdict:
    if level is SupportLevel.NATIVE:
        raise ValueError("use _native_verdict for NATIVE verdicts")
    return CapabilityVerdict(
        element=SourceElementRef(element_kind=element_kind, name=name, source_id=source_id),
        destination=destination,
        support_level=level,
        reason_code=reason_code,
        reason=reason,
        confidence=confidence,
        evidence=evidence,
        manual_review=manual_review,
    )


def assess_structure(
    model: SemanticModel,
    index: _ArtifactIndex,
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []

    for entity in model.entities:
        table = index.table(entity.name)
        ev = (
            (_evidence(table.file_path, f"table '{entity.name}' structural audit"),)
            if table
            else ()
        )
        if table is None:
            verdicts.append(
                _non_native_verdict(
                    element_kind="datasource",
                    name=entity.name,
                    source_id=f"entity:{entity.name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.NO_NATIVE_EQUIVALENT,
                    reason=f"entity {entity.name!r} has no table in the generated model",
                    confidence=0.2,
                    manual_review=True,
                )
            )
            continue
        missing = [f.name for f in entity.fields if f.name not in table.columns]
        if missing:
            verdicts.append(
                _non_native_verdict(
                    element_kind="datasource",
                    name=entity.name,
                    source_id=f"entity:{entity.name}",
                    destination=destination,
                    level=SupportLevel.EXTENDED,
                    reason_code=ReasonCode.PARTIAL_SUPPORT,
                    reason=(
                        f"entity {entity.name!r} present but {len(missing)} field(s) missing: "
                        f"{missing}"
                    ),
                    confidence=tol.confidence_extended,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _native_verdict(
                    element_kind="datasource",
                    name=entity.name,
                    source_id=f"entity:{entity.name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        for fld in entity.fields:
            field_ev = (_evidence(table.file_path, f"column '{entity.name}.{fld.name}' present"),)
            if fld.name in table.columns:
                verdicts.append(
                    _native_verdict(
                        element_kind="layout",
                        name=f"{entity.name}.{fld.name}",
                        source_id=f"field:{entity.name}:{fld.name}",
                        destination=destination,
                        confidence=tol.confidence_native,
                        evidence=field_ev,
                    )
                )
            else:
                verdicts.append(
                    _non_native_verdict(
                        element_kind="layout",
                        name=f"{entity.name}.{fld.name}",
                        source_id=f"field:{entity.name}:{fld.name}",
                        destination=destination,
                        level=SupportLevel.UNSUPPORTED,
                        reason_code=ReasonCode.SEMANTIC_MISMATCH,
                        reason=f"column {entity.name}.{fld.name!r} not found in table",
                        confidence=0.2,
                        evidence=field_ev,
                        manual_review=True,
                    )
                )

    for metric in model.metrics:
        ev_file = index.measure_file or index.model_file
        ev = (_evidence(ev_file, f"measure '{metric.name}' structural audit"),) if ev_file else ()
        if metric.name in index.measures:
            verdicts.append(
                _native_verdict(
                    element_kind="calculated_field",
                    name=metric.name,
                    source_id=f"measure:{metric.name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind="calculated_field",
                    name=metric.name,
                    source_id=f"measure:{metric.name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.NO_NATIVE_EQUIVALENT,
                    reason=f"measure {metric.name!r} not declared in the generated model",
                    confidence=0.2,
                    evidence=ev,
                    manual_review=True,
                )
            )

    for rel in model.relationships:
        ev_file = index.relationship_file or index.model_file
        ev = (_evidence(ev_file, f"relationship '{rel.name}' audit"),) if ev_file else ()
        pair = (rel.from_entity, rel.to_entity)
        if pair in index.relationships:
            verdicts.append(
                _native_verdict(
                    element_kind="relationship",
                    name=rel.name,
                    source_id=f"relationship:{rel.name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind="relationship",
                    name=rel.name,
                    source_id=f"relationship:{rel.name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.SEMANTIC_MISMATCH,
                    reason=(
                        f"relationship {rel.name!r} ({rel.from_entity}->{rel.to_entity}) "
                        "not declared in relationships.tmdl/model.tmdl"
                    ),
                    confidence=0.2,
                    evidence=ev,
                    manual_review=True,
                )
            )

    for param in model.parameters:
        verdicts.append(
            _non_native_verdict(
                element_kind="parameter",
                name=param.name,
                source_id=f"parameter:{param.name}",
                destination=destination,
                level=SupportLevel.APPROXIMATE,
                reason_code=ReasonCode.TARGET_LIMITATION,
                reason=(
                    f"parameter {param.name!r} has no native PBIP slot emitted; "
                    "requires manual authoring"
                ),
                confidence=tol.confidence_approximate,
                manual_review=True,
            )
        )

    return verdicts


def assess_filters(
    model: SemanticModel,
    index: _ArtifactIndex,
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    all_filters = list(index.report_filters)
    all_filters.extend(item for values in index.page_filters.values() for item in values)
    all_filters.extend(item for values in index.visual_filters.values() for item in values)
    preserved = {
        str(f.get("displayName") or f.get("name") or ""): f
        for f in all_filters
        if f.get("displayName") or f.get("name")
    }
    ev_file = index.report_file

    for flt in model.filters:
        name = flt.name
        record = preserved.get(name)
        ev = (_evidence(ev_file, f"filter '{name}' preservation audit"),) if ev_file else ()
        is_native_op = flt.operator in NATIVE_FILTER_OPS
        if record is None:
            verdicts.append(
                _non_native_verdict(
                    element_kind="filter",
                    name=name,
                    source_id=f"filter:{name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.SEMANTIC_MISMATCH,
                    reason=f"filter {name!r} not emitted in PBIR filterConfig",
                    confidence=0.2,
                    evidence=ev,
                    manual_review=True,
                )
            )
        elif is_native_op:
            verdicts.append(
                _native_verdict(
                    element_kind="filter",
                    name=name,
                    source_id=f"filter:{name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind="filter",
                    name=name,
                    source_id=f"filter:{name}",
                    destination=destination,
                    level=SupportLevel.APPROXIMATE,
                    reason_code=ReasonCode.TARGET_LIMITATION,
                    reason=(
                        f"filter {name!r} preserved but operator {flt.operator!r} has no "
                        "direct PBIR equivalent"
                    ),
                    confidence=tol.confidence_approximate,
                    evidence=ev,
                )
            )
    return verdicts


def assess_presentation(
    presentation: PresentationIR | None,
    index: _ArtifactIndex,
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    if presentation is None:
        return verdicts

    for page in presentation.pages:
        display = page.display_name or page.name
        pbir_page = index.page_by_display(display)
        if pbir_page is None:
            verdicts.append(
                _non_native_verdict(
                    element_kind="worksheet",
                    name=page.name,
                    source_id=f"page:{page.name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.NO_NATIVE_EQUIVALENT,
                    reason=f"page {display!r} has no PBIR page.json",
                    confidence=0.2,
                    manual_review=True,
                )
            )
            continue
        ev = (
            _evidence(
                str(pbir_page.get("name", "")),
                f"page '{display}' layout audit (displayName lookup)",
            ),
        )
        width_ok = tol.geometry_within(float(page.width), float(pbir_page.get("width", 0)))
        height_ok = tol.geometry_within(float(page.height), float(pbir_page.get("height", 0)))
        if width_ok and height_ok:
            verdicts.append(
                _native_verdict(
                    element_kind="worksheet",
                    name=page.name,
                    source_id=f"page:{page.name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind="worksheet",
                    name=page.name,
                    source_id=f"page:{page.name}",
                    destination=destination,
                    level=SupportLevel.APPROXIMATE,
                    reason_code=ReasonCode.KNOWN_FIDELITY_GAP,
                    reason=(
                        f"page {display!r} present but dimensions differ "
                        f"(source {page.width}x{page.height} vs PBIR "
                        f"{pbir_page.get('width')}x{pbir_page.get('height')})"
                    ),
                    confidence=tol.confidence_approximate,
                    evidence=ev,
                )
            )
        verdicts.extend(_assess_visuals(page, index, destination=destination, tol=tol))
    return verdicts

_INTENT_TO_PBIR: dict[str, tuple[str, bool]] = {
    "bar": ("clusteredBarChart", True),
    "column": ("clusteredColumnChart", True),
    "line": ("lineChart", True),
    "area": ("areaChart", True),
    "scatter": ("scatterChart", True),
    "pie": ("pieChart", True),
    "donut": ("doughnutChart", True),
    "treemap": ("treemap", True),
    "map": ("azureMap", True),
    "table": ("tableEx", True),
    "pivot_matrix": ("pivotTable", True),
    "waterfall": ("waterfallChart", True),
    "slicer_filter": ("slicer", True),
    "text_box": ("textbox", True),
    "image": ("image", True),
    "kpi_card": ("card", False),
    "heatmap": ("tableEx", False),
    "gauge": ("card", False),
    "container": ("group", False),
    "custom_visual": ("textbox", False),
}


def _native_visual_fields(visual_json: dict[str, Any]) -> tuple[str, ...]:
    query = visual_json.get("visual", {}).get("query", {})
    query_state = query.get("queryState", {}) if isinstance(query, dict) else {}
    fields: list[str] = []
    for role in query_state.values() if isinstance(query_state, dict) else []:
        projections = role.get("projections", []) if isinstance(role, dict) else []
        for projection in projections if isinstance(projections, list) else []:
            field = projection.get("field", {}) if isinstance(projection, dict) else {}
            expression = field.get("Measure") or field.get("Column") or {}
            name = expression.get("Property") if isinstance(expression, dict) else None
            if name:
                fields.append(str(name))
    return tuple(sorted(fields))


def _native_visual_title(visual_json: dict[str, Any]) -> str:
    try:
        value = visual_json["visual"]["visualContainerObjects"]["title"][0]["properties"][
            "text"
        ]["expr"]["Literal"]["Value"]
    except (KeyError, IndexError, TypeError):
        return ""
    return str(value).strip("'")


def _visual_signature(visual_json: dict[str, Any]) -> tuple[str, tuple[str, ...], str]:
    visual_type = str(visual_json.get("visual", {}).get("visualType", ""))
    return (visual_type, _native_visual_fields(visual_json), _native_visual_title(visual_json))


def _source_visual_signature(visual: Any) -> tuple[str, tuple[str, ...], str]:
    intent = str(visual.intent.value) if hasattr(visual.intent, "value") else str(visual.intent)
    visual_type = _INTENT_TO_PBIR.get(intent, ("textbox", False))[0]
    fields = tuple(sorted(b.field_name for b in visual.bindings))
    return (visual_type, fields, visual.title)


def _assess_visuals(
    page: Any,
    index: _ArtifactIndex,
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    pbir_visuals = index.visuals.get(_find_pbir_page_name(index, page), [])
    by_title: dict[str, dict[str, Any]] = {}
    by_signature: dict[tuple[str, tuple[str, ...], str], dict[str, Any]] = {}
    for vj in pbir_visuals:
        title = _native_visual_title(vj)
        if title:
            by_title.setdefault(title, vj)
        sig = _visual_signature(vj)
        by_signature.setdefault(sig, vj)

    for visual in page.visuals:
        vev: tuple[EvidenceRef, ...] = ()
        correlated = by_title.get(visual.title) if visual.title else None
        if correlated is None:
            correlated = by_signature.get(_source_visual_signature(visual))
        if correlated is None:
            verdicts.append(
                _non_native_verdict(
                    element_kind="visual",
                    name=visual.visual_id,
                    source_id=f"visual:{page.page_id}:{visual.visual_id}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.NO_NATIVE_EQUIVALENT,
                    reason=(
                        f"visual {visual.visual_id!r} on page {page.name!r} has no "
                        "correlated PBIR visual.json"
                    ),
                    confidence=0.2,
                    manual_review=True,
                )
            )
            continue
        name = str(correlated.get("name", visual.visual_id))
        vev = (_evidence(name, f"visual '{visual.visual_id}' layout audit"),)
        intent = str(visual.intent.value) if hasattr(visual.intent, "value") else str(visual.intent)
        expected_type, is_native_intent = _INTENT_TO_PBIR.get(intent, ("textbox", False))
        actual_type = str(correlated.get("visual", {}).get("visualType", ""))
        is_native_intent = is_native_intent and actual_type == expected_type
        geometry_ok = _geometry_ok(correlated, visual, tol)
        bindings_ok, binding_reason = _bindings_ok(correlated, visual)
        if is_native_intent and geometry_ok and bindings_ok:
            verdicts.append(
                _native_verdict(
                    element_kind="visual",
                    name=visual.visual_id,
                    source_id=f"visual:{page.page_id}:{visual.visual_id}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=vev,
                )
            )
            continue
        if not bindings_ok:
            level = SupportLevel.UNSUPPORTED
            reason_code = ReasonCode.SEMANTIC_MISMATCH
            reason = binding_reason
            confidence = 0.2
            manual = True
        elif not is_native_intent:
            level = SupportLevel.APPROXIMATE
            reason_code = ReasonCode.PARTIAL_SUPPORT
            reason = f"visual intent {intent!r} mapped to a non-native PBIR visualType"
            confidence = tol.confidence_approximate
            manual = False
        else:
            level = SupportLevel.APPROXIMATE
            reason_code = ReasonCode.KNOWN_FIDELITY_GAP
            reason = "visual present but layout geometry outside tolerance"
            confidence = tol.confidence_approximate
            manual = False
        verdicts.append(
            _non_native_verdict(
                element_kind="visual",
                name=visual.visual_id,
                source_id=f"visual:{page.page_id}:{visual.visual_id}",
                destination=destination,
                level=level,
                reason_code=reason_code,
                reason=reason,
                confidence=confidence,
                evidence=vev,
                manual_review=manual,
            )
        )
    return verdicts


def _find_pbir_page_name(index: _ArtifactIndex, page: Any) -> str:
    display = page.display_name or page.name
    pbir_page = index.page_by_display(display)
    if pbir_page is not None:
        return str(pbir_page.get("name", ""))
    return ""


def _geometry_ok(correlated: dict[str, Any], visual: Any, tol: Tolerances) -> bool:
    position = correlated.get("position", {})
    if not isinstance(position, dict) or not position:
        return False
    geom = visual.geometry
    checks = (
        tol.geometry_within(float(geom.x), float(position.get("x", 0.0))),
        tol.geometry_within(float(geom.y), float(position.get("y", 0.0))),
        tol.geometry_within(float(geom.width), float(position.get("width", 0.0))),
        tol.geometry_within(float(geom.height), float(position.get("height", 0.0))),
    )
    return all(checks)


def _bindings_ok(visual_json: dict[str, Any], visual: Any) -> tuple[bool, str]:
    source = tuple(sorted(binding.field_name for binding in visual.bindings))
    emitted = _native_visual_fields(visual_json)
    if source != emitted:
        return False, f"native binding mismatch (source {source!r} vs PBIR {emitted!r})"
    return True, ""


def assess_context(
    interaction: InteractionIR | None,
    index: _ArtifactIndex,
    *,
    destination: str,
    tol: Tolerances,
    presentation: PresentationIR | None = None,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    if interaction is None:
        return verdicts

    page_display: dict[str, str] = {}
    if presentation is not None:
        for p in presentation.pages:
            page_display[p.page_id] = p.display_name or p.name

    preserved_global = {
        str(f.get("displayName") or f.get("name") or ""): f
        for f in index.report_filters
        if f.get("displayName") or f.get("name")
    }
    ev_file = index.report_file
    for gf in interaction.global_filters:
        op_value = gf.operator.value if hasattr(gf.operator, "value") else str(gf.operator)
        record = preserved_global.get(gf.name)
        ev = (_evidence(ev_file, f"global filter '{gf.name}' audit"),) if ev_file else ()
        is_native_op = op_value in NATIVE_FILTER_OPS
        if record is None:
            verdicts.append(
                _non_native_verdict(
                    element_kind="filter",
                    name=gf.name,
                    source_id=f"global_filter:{gf.name}",
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.SEMANTIC_MISMATCH,
                    reason=f"global filter {gf.name!r} not emitted in report filterConfig",
                    confidence=0.2,
                    evidence=ev,
                    manual_review=True,
                )
            )
        elif is_native_op:
            verdicts.append(
                _native_verdict(
                    element_kind="filter",
                    name=gf.name,
                    source_id=f"global_filter:{gf.name}",
                    destination=destination,
                    confidence=tol.confidence_native,
                    evidence=ev,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind="filter",
                    name=gf.name,
                    source_id=f"global_filter:{gf.name}",
                    destination=destination,
                    level=SupportLevel.APPROXIMATE,
                    reason_code=ReasonCode.TARGET_LIMITATION,
                    reason=(
                        f"global filter {gf.name!r} preserved but operator {op_value!r} "
                        "has no direct PBIR equivalent"
                    ),
                    confidence=tol.confidence_approximate,
                    evidence=ev,
                )
            )

    for page in interaction.pages:
        display = page_display.get(page.page_id, page.page_id)
        page_filters = _page_filters_for(index, display) + _visual_filters_for(index, display)
        preserved = {
            str(f.get("displayName") or f.get("name") or ""): f
            for f in page_filters
            if f.get("displayName") or f.get("name")
        }
        for flt in page.filters:
            op_value = flt.operator.value if hasattr(flt.operator, "value") else str(flt.operator)
            record = preserved.get(flt.name)
            is_native_op = op_value in NATIVE_FILTER_OPS
            if record is None:
                level = SupportLevel.UNSUPPORTED
                reason_code = ReasonCode.SEMANTIC_MISMATCH
                reason = f"page filter {flt.name!r} on {page.page_id!r} not preserved in page.json"
                confidence = 0.2
                manual = True
                level_final = level
            elif is_native_op:
                verdicts.append(
                    _native_verdict(
                        element_kind="filter",
                        name=flt.name,
                        source_id=f"page_filter:{page.page_id}:{flt.name}",
                        destination=destination,
                        confidence=tol.confidence_native,
                        evidence=(),
                    )
                )
                continue
            else:
                level_final = SupportLevel.APPROXIMATE
                reason_code = ReasonCode.TARGET_LIMITATION
                reason = (
                    f"page filter {flt.name!r} preserved but operator {op_value!r} has no "
                    "direct PBIR equivalent"
                )
                confidence = tol.confidence_approximate
                manual = False
            verdicts.append(
                _non_native_verdict(
                    element_kind="filter",
                    name=flt.name,
                    source_id=f"page_filter:{page.page_id}:{flt.name}",
                    destination=destination,
                    level=level_final,
                    reason_code=reason_code,
                    reason=reason,
                    confidence=confidence,
                    manual_review=manual,
                )
            )
        page_json = _page_for_display(index, display)
        emitted_edges = page_json.get("visualInteractions", []) if page_json is not None else []
        emitted = {
            (str(edge.get("source", "")), str(edge.get("target", "")), str(edge.get("type", "")))
            for edge in emitted_edges
            if isinstance(edge, dict)
        }
        presentation_page = None
        if presentation is not None:
            presentation_page = next((p for p in presentation.pages if p.page_id == page.page_id), None)
        for cf in page.cross_filters:
            behavior = cf.behavior.value if hasattr(cf.behavior, "value") else str(cf.behavior)
            pbir_type = {"filter": "DataFilter", "highlight": "HighlightFilter", "none": "NoFilter"}.get(
                behavior
            )
            if presentation_page is None or pbir_type is None or not cf.target_visual_ids:
                verdicts.append(
                    _non_native_verdict(
                        element_kind="layout",
                        name=cf.rule_id,
                        source_id=f"cross_filter:{page.page_id}:{cf.rule_id}",
                        destination=destination,
                        level=SupportLevel.APPROXIMATE,
                        reason_code=ReasonCode.NEEDS_MANUAL_VERIFICATION,
                        reason=(
                            f"cross-filter rule {cf.rule_id!r} lacks an explicit PBIR edge "
                            "(page/targets/behavior incomplete); default interaction requires review"
                        ),
                        confidence=tol.confidence_approximate,
                        manual_review=True,
                    )
                )
                continue
            source = _pbir_visual_name(presentation_page.name, cf.source_visual_id)
            expected = {
                (source, _pbir_visual_name(presentation_page.name, target), pbir_type)
                for target in cf.target_visual_ids
            }
            if cf.bidirectional:
                expected |= {(target, source, pbir_type) for _, target, _ in tuple(expected)}
            if expected.issubset(emitted):
                verdicts.append(
                    _native_verdict(
                        element_kind="layout",
                        name=cf.rule_id,
                        source_id=f"cross_filter:{page.page_id}:{cf.rule_id}",
                        destination=destination,
                        confidence=tol.confidence_native,
                        evidence=(),
                    )
                )
            else:
                verdicts.append(
                    _non_native_verdict(
                        element_kind="layout",
                        name=cf.rule_id,
                        source_id=f"cross_filter:{page.page_id}:{cf.rule_id}",
                        destination=destination,
                        level=SupportLevel.UNSUPPORTED,
                        reason_code=ReasonCode.SEMANTIC_MISMATCH,
                        reason=f"cross-filter rule {cf.rule_id!r} missing native PBIR visualInteractions edge",
                        confidence=0.2,
                        manual_review=True,
                    )
                )
    return verdicts


def _page_for_display(index: _ArtifactIndex, display_name: str) -> dict[str, Any] | None:
    return index.page_by_display(display_name)


def _page_filters_for(index: _ArtifactIndex, display_name: str) -> list[dict[str, Any]]:
    for pname, filters in index.page_filters.items():
        page_json = index.pages.get(pname, {})
        if str(page_json.get("displayName", "")) == display_name:
            return filters
    return []


def _visual_filters_for(index: _ArtifactIndex, display_name: str) -> list[dict[str, Any]]:
    for pname, filters in index.visual_filters.items():
        page_json = index.pages.get(pname, {})
        if str(page_json.get("displayName", "")) == display_name:
            return filters
    return []


def _pbir_visual_name(page_name: str, visual_id: str) -> str:
    return hashlib.sha256(f"visual\x1f{page_name}\x1f{visual_id}".encode()).hexdigest()[:20]


def assess_values(
    checks: tuple[ValueCheck, ...],
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    for check in checks:
        within = tol.value_within(check.expected, check.actual)
        if within:
            verdicts.append(
                _non_native_verdict(
                    element_kind=check.element_kind,
                    name=check.name,
                    source_id=check.source_id,
                    destination=destination,
                    level=SupportLevel.APPROXIMATE,
                    reason_code=ReasonCode.NEEDS_MANUAL_VERIFICATION,
                    reason=(
                        f"value within tolerance but validated in Python, not via DAX "
                        f"execution (expected={check.expected!r}, actual={check.actual!r})"
                    ),
                    confidence=tol.confidence_approximate,
                    manual_review=True,
                )
            )
        else:
            verdicts.append(
                _non_native_verdict(
                    element_kind=check.element_kind,
                    name=check.name,
                    source_id=check.source_id,
                    destination=destination,
                    level=SupportLevel.UNSUPPORTED,
                    reason_code=ReasonCode.SEMANTIC_MISMATCH,
                    reason=(
                        f"value outside tolerance (expected={check.expected!r}, "
                        f"actual={check.actual!r})"
                    ),
                    confidence=0.1,
                    manual_review=True,
                )
            )
    return verdicts


def assess_forecasts(
    forecasts: tuple[ForecastAssessment, ...],
    *,
    destination: str,
    tol: Tolerances,
) -> list[CapabilityVerdict]:
    verdicts: list[CapabilityVerdict] = []
    for fc in forecasts:
        algorithm = str(fc.metadata.get("algorithm", "unknown"))
        raw_limits = fc.metadata.get("limitations") or []
        limitations = [str(line).strip() for line in raw_limits if str(line).strip()]
        reason = "; ".join(
            [
                f"forecast {fc.name!r} backed by {algorithm}",
                "fidelity preserved as 'approximate'",
                "no destination forecast oracle exists; source model values not read",
            ]
            + [f"limitation: {line}" for line in limitations]
        )
        if fc.trace_path.strip():
            evidence: tuple[EvidenceRef, ...] = (
                EvidenceRef(
                    kind="calculation_trace",
                    locator=fc.trace_path,
                    description=f"forecast {fc.name!r} execution metadata trace",
                ),
            )
        else:
            evidence = (
                EvidenceRef(
                    kind="other",
                    locator=f"forecast_metadata:{fc.name}",
                    description=f"forecast {fc.name!r} execution metadata ({algorithm})",
                ),
            )
        verdicts.append(
            _non_native_verdict(
                element_kind="calculation",
                name=fc.name,
                source_id=fc.source_id,
                destination=destination,
                level=SupportLevel.APPROXIMATE,
                reason_code=ReasonCode.NEEDS_MANUAL_VERIFICATION,
                reason=reason,
                confidence=tol.confidence_approximate,
                evidence=evidence,
                manual_review=True,
            )
        )
    return verdicts


class FidelityOracle:

    def __init__(
        self,
        *,
        destination: str = DEFAULT_DESTINATION,
        origin: str = "unknown",
        tolerances: Tolerances | None = None,
    ) -> None:
        if not destination or not isinstance(destination, str):
            raise ValueError("destination is required")
        self.destination = destination
        self.origin = origin
        self.tolerances = tolerances or Tolerances()

    def assess(
        self,
        model: SemanticModel,
        project: PBIPProject,
        *,
        presentation: PresentationIR | None = None,
        interaction: InteractionIR | None = None,
        value_checks: tuple[ValueCheck, ...] = (),
        forecasts: tuple[ForecastAssessment, ...] = (),
        accepted: bool = False,
        evidence: tuple[EvidenceRef, ...] = (),
        reviewed_by: str = "",
        notes: str = "",
    ) -> FidelityReport:
        from core.validation.rust_fidelity_oracle import dispatch

        return dispatch(
            self,
            model,
            project,
            presentation=presentation,
            interaction=interaction,
            value_checks=value_checks,
            forecasts=forecasts,
            accepted=accepted,
            evidence=evidence,
            reviewed_by=reviewed_by,
            notes=notes,
        )

    def _assess_python(
        self,
        model: SemanticModel,
        project: PBIPProject,
        *,
        presentation: PresentationIR | None = None,
        interaction: InteractionIR | None = None,
        value_checks: tuple[ValueCheck, ...] = (),
        forecasts: tuple[ForecastAssessment, ...] = (),
        accepted: bool = False,
        evidence: tuple[EvidenceRef, ...] = (),
        reviewed_by: str = "",
        notes: str = "",
    ) -> FidelityReport:
        index = build_index(project)
        verdicts: list[CapabilityVerdict] = []
        verdicts.extend(
            assess_structure(model, index, destination=self.destination, tol=self.tolerances)
        )
        verdicts.extend(
            assess_filters(model, index, destination=self.destination, tol=self.tolerances)
        )
        verdicts.extend(
            assess_presentation(
                presentation, index, destination=self.destination, tol=self.tolerances
            )
        )
        verdicts.extend(
            assess_context(
                interaction,
                index,
                destination=self.destination,
                tol=self.tolerances,
                presentation=presentation,
            )
        )
        verdicts.extend(
            assess_values(value_checks, destination=self.destination, tol=self.tolerances)
        )
        verdicts.extend(
            assess_forecasts(forecasts, destination=self.destination, tol=self.tolerances)
        )

        profile = DestinationProfile(
            schema_version=SCHEMA_VERSION,
            destination=self.destination,
            origin=self.origin,
            verdicts=tuple(verdicts),
            description=(
                f"Fidelity oracle assessment of {model.name!r} against destination "
                f"{self.destination!r}"
            ),
        )
        return FidelityReport.from_profile(
            profile,
            accepted=accepted,
            evidence=evidence,
            reviewed_by=reviewed_by,
            notes=notes,
        )

__all__ = [
    "DEFAULT_DESTINATION",
    "NATIVE_FILTER_OPS",
    "FidelityOracle",
    "ForecastAssessment",
    "Tolerances",
    "ValueCheck",
    "assess_context",
    "assess_filters",
    "assess_forecasts",
    "assess_presentation",
    "assess_structure",
    "assess_values",
    "build_index",
]
