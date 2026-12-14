from __future__ import annotations

import json
import logging
import math
import os
import subprocess
import threading
import time
from collections.abc import Mapping
from dataclasses import fields, is_dataclass
from enum import Enum
from pathlib import Path
from typing import Any

from core.compilers.base import DestinationPlan
from core.compilers.render_plan import (
    _FIELD_ROLE_TO_ROLE,
    _INTENT_TO_KIND,
    ANALYSIS_KINDS,
    SCHEMA_VERSION,
    DataVIZRenderPlanCompiler,
    RenderPlan,
    VisualSpec,
    _add_data_role,
    _analysis_plan,
    _custom_query,
    _derived_interactions,
    _geometry_dict,
    _neutral_binding_ref,
    _semantic_filter_scopes,
    _snapshot_visual_query,
    _unsupported_diagnostic,
    _visual_format_string,
    direct_lookups,
)
from core.contracts.custom_visual import spec_from_properties
from core.contracts.interaction_ir import InteractionIR, _scan_property_value
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel

PROTOCOL = "dataviz.render_plan.v1"
MAX_BYTES = 4 * 1024 * 1024
MAX_NODES = 100_000
MAX_DEPTH = 64
MAX_STRING = 16_384
MAX_WORK = 2_000_000
TIMEOUT_SECONDS = 5.0
_logger = logging.getLogger(__name__)


class RustRenderPlanError(ValueError):
    pass


def dispatch(
    compiler: DataVIZRenderPlanCompiler,
    model: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
) -> DestinationPlan:
    mode = os.environ.get("DATAVIZ_RENDER_PLAN_MODE", "python")
    if mode == "python":
        return compiler._compile_python(model, presentation, interaction)
    if mode not in {"shadow", "rust"}:
        raise RustRenderPlanError("Render-plan mode must be python, shadow or rust.")
    if mode == "shadow":
        try:
            original = compiler._compile_python(model, presentation, interaction)
        except Exception:
            _logger.info("rust_render_plan status=python_error")
            raise
        try:
            native = compile_native(compiler, model, presentation, interaction)
            status = "match" if _equal(native.to_dict(), original.to_dict()) else "mismatch"
        except Exception:
            status = "rejected"
        _logger.info("rust_render_plan status=%s", status)
        return original
    return compile_native(compiler, model, presentation, interaction)


def _bounded(value: Any) -> None:
    count = 0
    size = 0

    def visit(node: Any, depth: int) -> None:
        nonlocal count, size
        count += 1
        if count > MAX_NODES or depth > MAX_DEPTH:
            raise RustRenderPlanError("Render-plan structural budget exceeded.")
        if isinstance(node, Enum):
            visit(node.value, depth + 1)
        elif node is None or type(node) is bool:
            size += 8
        elif type(node) is int:
            if node.bit_length() > 3398:
                raise RustRenderPlanError("Render-plan integer budget exceeded.")
            size += len(str(node)) + 1
        elif type(node) is float:
            if not math.isfinite(node):
                raise RustRenderPlanError("Render-plan scalar must be finite.")
            size += 32
        elif isinstance(node, str):
            if len(node) > MAX_STRING:
                raise RustRenderPlanError("Render-plan string budget exceeded.")
            try:
                encoded = node.encode("utf-8")
            except UnicodeError:
                raise RustRenderPlanError("Render-plan string encoding is unsupported.") from None
            if len(encoded) > MAX_STRING:
                raise RustRenderPlanError("Render-plan string budget exceeded.")
            size += len(encoded) + 2
        elif is_dataclass(node) and not isinstance(node, type):
            for item in fields(node):
                visit(getattr(node, item.name), depth + 1)
        elif isinstance(node, Mapping):
            if len(node) > MAX_NODES - count:
                raise RustRenderPlanError("Render-plan mapping budget exceeded.")
            for key, item in node.items():
                if not isinstance(key, str) and type(key) not in {int, float, bool}:
                    raise RustRenderPlanError("Render-plan keys must be scalar identifiers.")
                visit(key, depth + 1)
                visit(item, depth + 1)
        elif isinstance(node, (list, tuple)):
            if len(node) > MAX_NODES - count:
                raise RustRenderPlanError("Render-plan collection budget exceeded.")
            for item in node:
                visit(item, depth + 1)
        else:
            raise RustRenderPlanError("Render-plan value type is unsupported.")
        if size > MAX_BYTES or count * 256 + size * 8 > 64 * 1024 * 1024:
            raise RustRenderPlanError("Render-plan memory budget exceeded.")

    visit(value, 0)


def _expression(value: Any, depth: int = 0) -> dict[str, Any] | None:
    if value is None:
        return None
    if depth > 32:
        raise RustRenderPlanError("Render-plan expression depth exceeded.")
    return {
        "kind": value.kind,
        "name": value.name,
        "entity": value.entity,
        "value": None,
        "data_type": value.data_type.value,
        "op": value.op,
        "distinct": value.distinct,
        "children": [_expression(child, depth + 1) for child in value.children],
    }


def _condition(value: Any) -> dict[str, Any]:
    raw = value.to_dict()
    return {
        key: raw[key]
        for key in (
            "filter_id",
            "scope",
            "target_visual_ids",
            "target_field",
            "operator",
            "values",
        )
    }


def _source_work(model: SemanticModel, presentation: PresentationIR) -> None:
    metrics = {item.name: item for item in model.metrics}
    identities: dict[str, list[tuple[str, Any]]] = {}
    for entity in model.entities:
        for item in entity.fields:
            for name in {item.name, f"{entity.name}.{item.name}"}:
                identities.setdefault(name, []).append((entity.name, item))
    memo: dict[tuple[int, str], int] = {}

    def cost(expression: Any, context: str, active: frozenset[tuple[int, str]]) -> int:
        identity = (id(expression), context)
        if identity in active:
            return 1
        if len(active) > 32:
            raise RustRenderPlanError("Render-plan dependency depth exceeded.")
        if identity in memo:
            return memo[identity]
        nested = active | {identity}
        result = 1
        if expression.kind == "measure_ref" and expression.name in metrics:
            metric = metrics[expression.name]
            result += cost(metric.expression, metric.entity, nested)
        elif expression.kind == "field_ref":
            entity = expression.entity or context
            name = f"{entity}.{expression.name}" if entity else expression.name
            matches = identities.get(name, [])
            if len(matches) == 1 and matches[0][1].expression is not None:
                result += cost(matches[0][1].expression, matches[0][0], nested)
        for child in expression.children:
            result += cost(child, context, nested)
            if result > MAX_WORK:
                raise RustRenderPlanError("Render-plan dependency work exceeded.")
        memo[identity] = result
        return result

    roots = [(item.expression, item.entity) for item in model.metrics]
    roots.extend(
        (item.expression, entity.name)
        for entity in model.entities
        for item in entity.fields
        if item.expression is not None
    )
    total = sum(cost(expression, context, frozenset()) for expression, context in roots)
    bindings = sum(len(visual.bindings) for page in presentation.pages for visual in page.visuals)
    filters = len(model.filters)
    visuals = sum(len(page.visuals) for page in presentation.pages)
    fields_count = sum(len(entity.fields) for entity in model.entities)
    if (total + 1) * (bindings + filters * visuals + 1) * max(1, fields_count) * 4 > MAX_WORK:
        raise RustRenderPlanError("Render-plan source verification work exceeded.")


def _request(
    model: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
) -> bytes:
    if not isinstance(model, SemanticModel):
        raise TypeError("model must be a SemanticModel")
    if presentation is None and interaction is not None:
        raise TypeError("compile requires presentation when interaction is provided")
    if presentation is not None and not isinstance(presentation, PresentationIR):
        raise TypeError("presentation must be a PresentationIR or None")
    if interaction is not None and not isinstance(interaction, InteractionIR):
        raise TypeError("interaction must be an InteractionIR or None")
    _bounded((model, presentation, interaction))
    if (
        len(model.entities) > 256
        or len(model.metrics) > 2048
        or len(model.parameters) > 256
        or len(model.filters) > 256
    ):
        raise RustRenderPlanError("Render-plan model budget exceeded.")
    field_count = sum(len(entity.fields) for entity in model.entities)
    if field_count > 8192:
        raise RustRenderPlanError("Render-plan field budget exceeded.")
    semantic = {
        "schema_version": model.schema_version,
        "name": model.name,
        "lookups": direct_lookups(model),
        "entities": [
            {
                "name": entity.name,
                "hidden": entity.hidden,
                "fields": [
                    {
                        "name": item.name,
                        "hidden": item.hidden,
                        "expression": _expression(item.expression),
                    }
                    for item in entity.fields
                ],
            }
            for entity in model.entities
        ],
        "metrics": [
            {
                "name": item.name,
                "entity": item.entity,
                "hidden": item.hidden,
                "format_string": item.format_string,
                "expression": _expression(item.expression),
            }
            for item in model.metrics
        ],
        "parameters": [{"name": item.name} for item in model.parameters],
        "filters": [
            {
                "name": item.name,
                "target": _expression(item.target),
                "operator": item.operator,
                "values": item.values,
                "applies_to": item.applies_to,
            }
            for item in model.filters
        ],
    }
    pages = None
    folds: dict[str, str] = {}
    for item in model.filters:
        for token in item.applies_to:
            folds[token.strip()] = token.strip().casefold()
    visual_count = 0
    binding_count = 0
    if presentation is not None:
        if len(presentation.pages) > 64:
            raise RustRenderPlanError("Render-plan page budget exceeded.")
        pages = []
        for index, page in enumerate(presentation.pages, 1):
            for alias in (page.page_id, page.name, page.display_name, str(index)):
                folds[alias] = alias.casefold()
            visuals = []
            for visual in page.visuals:
                visual_count += 1
                binding_count += len(visual.bindings)
                if visual_count > 1024 or len(visual.bindings) > 128 or binding_count > 8192:
                    raise RustRenderPlanError("Render-plan visual/binding budget exceeded.")
                folds[visual.visual_id] = visual.visual_id.casefold()
                properties = {
                    key: visual.properties[key]
                    for key in ("query_limit", "data_reduction", "custom_visual_spec", "sort_by_columns", "pbir_visual_type")
                    if key in visual.properties
                }
                if "query_unavailable_reason" in visual.properties:
                    properties["query_unavailable_reason"] = True
                if (
                    visual.is_visible
                    and _INTENT_TO_KIND.get(visual.intent, "custom_visual") == "custom_visual"
                ):
                    spec_from_properties(visual.properties)
                visuals.append(
                    {
                        "visual_id": visual.visual_id,
                        "intent": visual.intent,
                        "title": visual.title,
                        "is_visible": visual.is_visible,
                        "geometry": _geometry_dict(visual.geometry),
                        "properties": properties,
                        "bindings": [
                            {
                                key: binding.to_dict()[key]
                                for key in (
                                    "binding_id",
                                    "field_name",
                                    "role",
                                    "aggregation",
                                    "sort_order",
                                    "format_string",
                                )
                            }
                            for binding in visual.bindings
                        ],
                    }
                )
            pages.append(
                {
                    "page_id": page.page_id,
                    "name": page.name,
                    "display_name": page.display_name,
                    "visuals": visuals,
                }
            )
    if visual_count * (field_count + len(model.metrics) + len(model.filters)) > MAX_WORK:
        raise RustRenderPlanError("Render-plan compilation work budget exceeded.")
    if presentation is not None:
        _source_work(model, presentation)
    interactions = None
    if interaction is not None:
        interactions = {
            "global_filters": [_condition(item) for item in interaction.global_filters],
            "pages": [],
        }
        for page in interaction.pages:
            interactions["pages"].append(
                {
                    "page_id": page.page_id,
                    "filters": [_condition(item) for item in page.filters],
                    "cross_filters": [
                        {
                            key: item.to_dict()[key]
                            for key in (
                                "rule_id",
                                "source_visual_id",
                                "target_visual_ids",
                                "behavior",
                            )
                        }
                        for item in page.cross_filters
                    ],
                    "drills": [
                        {"drill_id": item.drill_id, "target_visual_id": item.target_visual_id}
                        for item in page.drills
                    ],
                    "navigations": [
                        {
                            key: item.to_dict()[key]
                            for key in (
                                "action_id",
                                "trigger_source_id",
                                "target_page_id",
                                "kind",
                            )
                        }
                        for item in page.navigations
                    ],
                    "selections": [{"selection_id": item.selection_id} for item in page.selections],
                    "tooltips": [{"tooltip_id": item.tooltip_id} for item in page.tooltips],
                }
            )
    request = {
        "protocol": PROTOCOL,
        "model": semantic,
        "presentation": {"pages": pages} if pages is not None else None,
        "interaction": interactions,
        "casefold": folds,
    }
    escapes: dict[str, str] = {}

    def safe_strings(value: Any) -> None:
        if isinstance(value, str):
            _scan_property_value(value, "render-plan")
            for character in value:
                if not character.isprintable():
                    escapes[character] = repr(character)[1:-1]
        elif isinstance(value, dict):
            for key, item in value.items():
                safe_strings(key)
                safe_strings(item)
        elif isinstance(value, (list, tuple)):
            for item in value:
                safe_strings(item)

    try:
        safe_strings(request)
    except (ValueError, TypeError):
        raise RustRenderPlanError("Render-plan request contains an unsafe carrier.") from None
    request["repr_escapes"] = escapes
    _bounded(request)
    encoded = bytearray()
    for part in json.JSONEncoder(
        ensure_ascii=False, allow_nan=False, separators=(",", ":")
    ).iterencode(request):
        chunk = part.encode("utf-8")
        if len(encoded) + len(chunk) > MAX_BYTES:
            raise RustRenderPlanError("Render-plan serialized input budget exceeded.")
        encoded.extend(chunk)
    return bytes(encoded)


def _invoke(payload: bytes) -> bytes:
    raw = os.environ.get("DATAVIZ_RENDER_PLAN_BINARY", "")
    binary = Path(raw)
    if (
        not raw
        or not binary.is_absolute()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustRenderPlanError(
            "Render-plan binary requires an absolute server-owned executable path."
        )
    if len(payload) > MAX_BYTES:
        raise RustRenderPlanError("Render-plan serialized input budget exceeded.")
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            shell=False,
            env=environment,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError:
        raise RustRenderPlanError("Render-plan native process could not start.") from None
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout
    output = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            pending = memoryview(payload)
            while pending:
                count = stdin.write(pending)
                if count is None or count <= 0:
                    break
                pending = pending[count:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read() -> None:
        try:
            while chunk := stdout.read(min(65_536, MAX_BYTES + 1 - len(output))):
                output.extend(chunk)
                if len(output) > MAX_BYTES:
                    flooded.set()
                    break
        except (OSError, ValueError):
            pass

    writer = threading.Thread(target=write, daemon=True)
    reader = threading.Thread(target=read, daemon=True)
    deadline = time.monotonic() + TIMEOUT_SECONDS
    writer.start()
    reader.start()
    try:
        while process.poll() is None:
            if flooded.is_set() or time.monotonic() >= deadline:
                raise RustRenderPlanError("Render-plan native process exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise RustRenderPlanError("Render-plan native process failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise RustRenderPlanError("Render-plan native response exceeded its budget.")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustRenderPlanError("Render-plan response has duplicate keys.")
        result[key] = value
    return result


def _response_preflight(raw: bytes) -> None:
    depth = 0
    nodes = 1
    quoted = False
    escaped = False
    for byte in raw:
        if quoted:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                quoted = False
        elif byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
            nodes += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            nodes += 1
        if depth < 0 or depth > MAX_DEPTH or nodes > MAX_NODES:
            raise RustRenderPlanError("Render-plan response structural budget exceeded.")
    if quoted or depth:
        raise RustRenderPlanError("Render-plan response is malformed.")


def _equal(left: Any, right: Any) -> bool:
    left = left.value if isinstance(left, Enum) else left
    right = right.value if isinstance(right, Enum) else right
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return list(left) == list(right) and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, (list, tuple)) and isinstance(right, (list, tuple)):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _same(left: Any, right: Any) -> bool:
    left = left.value if isinstance(left, Enum) else left
    right = right.value if isinstance(right, Enum) else right
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return left.keys() == right.keys() and all(_same(left[key], right[key]) for key in left)
    if isinstance(left, (list, tuple)) and isinstance(right, (list, tuple)):
        return len(left) == len(right) and all(
            _same(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _verify(
    body: dict[str, Any],
    model: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
) -> RenderPlan:
    plan = RenderPlan.from_dict(body)
    if not _same(body, plan.to_dict()):
        raise RustRenderPlanError("Render-plan response has noncanonical shapes.")
    diagnostics: list[dict[str, str]] = []
    cursor = 0

    def consume(name: str, kind: str) -> VisualSpec:
        nonlocal cursor
        if cursor >= len(plan.visuals):
            raise RustRenderPlanError("Render-plan response is missing a source visual.")
        actual = plan.visuals[cursor]
        cursor += 1
        if (
            actual.name != name
            or actual.kind != kind
            or actual.forecast is not None
            or actual.liveness_policy
        ):
            raise RustRenderPlanError("Render-plan visual identity does not match its source.")
        return actual

    def check_roles(actual: VisualSpec, roles: Mapping[str, str]) -> None:
        if not _same(list(actual.data_roles.items()), list(roles.items())):
            raise RustRenderPlanError("Render-plan roles do not match source bindings.")

    if presentation is None:
        for metric in model.metrics:
            if not metric.hidden:
                actual = consume(f"card_{metric.name}", "card")
                check_roles(actual, {"value": f"measure:{metric.name}"})
                if actual.format_string != (metric.format_string or None):
                    raise RustRenderPlanError(
                        "Render-plan metric format does not match its source."
                    )
        for entity in model.entities:
            if not entity.hidden:
                actual = consume(f"table_{entity.name}", "table")
                check_roles(
                    actual,
                    {
                        item.name: f"entity:{entity.name}.{item.name}"
                        for item in entity.fields
                        if not item.hidden
                    },
                )
                if actual.format_string is not None:
                    raise RustRenderPlanError("Render-plan entity table has an unexpected format.")
        if any(
            actual.page
            or actual.title
            or actual.geometry
            or actual.query is not None
            or actual.custom_spec is not None
            for actual in plan.visuals
        ):
            raise RustRenderPlanError(
                "Render-plan semantic fallback contains snapshot-only properties."
            )
        metadata: dict[str, Any] = {}
        description = ""
    else:
        scopes = _semantic_filter_scopes(presentation)
        metrics = {item.name for item in model.metrics}
        parameters = {item.name for item in model.parameters}
        for page in presentation.pages:
            for visual in page.visuals:
                if not visual.is_visible:
                    diagnostics.append(
                        _unsupported_diagnostic(
                            "visual",
                            visual.visual_id,
                            page.page_id,
                            "visual is authored hidden and cannot be represented as a rendered visual",
                        )
                    )
                    continue
                roles: dict[str, str] = {}
                for binding in visual.bindings:
                    if str(binding.role) in _FIELD_ROLE_TO_ROLE:
                        _add_data_role(
                            roles,
                            str(binding.role),
                            _neutral_binding_ref(binding.field_name, metrics, parameters),
                        )
                query = None
                try:
                    roles, query = _snapshot_visual_query(
                        model, visual, page.page_id, interaction, scopes
                    )
                except ValueError as exc:
                    diagnostics.append(
                        _unsupported_diagnostic(
                            "query",
                            visual.visual_id,
                            page.page_id,
                            f"Executable query unavailable: {exc}",
                        )
                    )
                kind = _INTENT_TO_KIND.get(visual.intent, "custom_visual")
                if kind == "custom_visual":
                    kind = ANALYSIS_KINDS.get(str(visual.properties.get("pbir_visual_type")), kind)
                actual = consume(visual.visual_id, kind)
                custom = (
                    spec_from_properties(visual.properties) if kind == "custom_visual" else None
                )
                expected = _analysis_plan(
                    VisualSpec(visual.visual_id, kind, roles, query=_custom_query(query, custom))
                )
                check_roles(actual, expected.data_roles)
                expected_query = expected.query.to_dict() if expected.query is not None else None
                actual_query = actual.query.to_dict() if actual.query is not None else None
                formatting = _visual_format_string(visual, kind, metrics)
                if (
                    actual.page != page.page_id
                    or actual.explain_by != expected.explain_by
                    or actual.title != visual.title
                    or not _same(actual.geometry, _geometry_dict(visual.geometry))
                    or not _same(actual_query, expected_query)
                    or not _same(
                        actual.custom_spec.to_dict() if actual.custom_spec is not None else None,
                        custom.to_dict() if custom is not None else None,
                    )
                    or actual.format_string != formatting
                ):
                    raise RustRenderPlanError("Render-plan visual does not match source contracts.")
        metadata = {
            "derivation": "semantic+presentation+interaction"
            if interaction is not None
            else "semantic+presentation"
        }
        description = "DataVIZ render plan derived from the durable three-IR snapshot"
    interactions = _derived_interactions(interaction, diagnostics)
    if diagnostics:
        metadata["diagnostics"] = diagnostics
    if (
        plan.schema_version != SCHEMA_VERSION
        or cursor != len(plan.visuals)
        or plan.description != description
        or not _same(plan.metadata, metadata)
        or not _same(
            [item.to_dict() for item in plan.interactions],
            [item.to_dict() for item in interactions],
        )
    ):
        raise RustRenderPlanError("Render-plan response does not match source contracts.")
    return plan


def compile_native(
    compiler: DataVIZRenderPlanCompiler,
    model: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
) -> DestinationPlan:
    payload = _request(model, presentation, interaction)
    try:
        raw = _invoke(payload)
        if len(raw) > MAX_BYTES:
            raise RustRenderPlanError("Render-plan output byte budget exceeded.")
        _response_preflight(raw)
        response = json.loads(
            raw,
            object_pairs_hook=_pairs,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
        _bounded(response)
        if (
            not isinstance(response, dict)
            or set(response) != {"protocol", "status", "body"}
            or response["protocol"] != PROTOCOL
            or response["status"] != "ok"
            or not isinstance(response["body"], dict)
        ):
            raise RustRenderPlanError("Render-plan native worker rejected the request.")
        plan = _verify(response["body"], model, presentation, interaction)
    except RustRenderPlanError:
        raise
    except (ValueError, TypeError, KeyError, RecursionError, UnicodeError):
        raise RustRenderPlanError("Render-plan native response is invalid.") from None
    return compiler._envelope(model, plan.to_dict())
