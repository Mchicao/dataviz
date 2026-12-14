from __future__ import annotations

import json
import logging
import math
import re
import time
from collections.abc import Mapping
from dataclasses import dataclass, replace
from enum import Enum
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.compilers.base import SCHEMA_VERSION as PLAN_SCHEMA_VERSION
from core.compilers.base import DestinationPlan
from core.compilers.powerbi.compiler import (
    PowerBIRenderPlanCompilation,
    _load_visual_config,
    _page_height,
    _page_id,
    _page_width,
    _pbir_level_targets,
    _source_metadata,
    _visual_type,
    column_sort_by,
)
from core.compilers.render_plan import RenderPlan, direct_lookups
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import Expression, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler

PROTOCOL = "dataviz.powerbi_compiler.v1"
MODE_ENV = "DATAVIZ_POWERBI_COMPILER_MODE"
BINARY_ENV = "DATAVIZ_POWERBI_COMPILER_BINARY"
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 24 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_NODES = 100_000
MAX_JSON_NODES = 1_500_000
MAX_DEPTH = 64
MAX_RESPONSE_DEPTH = 80
MAX_EXPRESSION_NODES = 400_000
TIMEOUT_SECONDS = 12.0
_ORACLE_ERRORS: dict[str, type[Exception]] = {
    "ValueError": ValueError,
    "KeyError": KeyError,
    "TypeError": TypeError,
    "OverflowError": OverflowError,
}
_REBUILD_ORACLE = re.compile(
    r"^(width|height) must be non-negative, got |"
    r" property value embeds |"
    r" properties contains forbidden carrier key "
)
_logger = logging.getLogger(__name__)


class RustPowerBICompilerError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        None,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_powerbi_compiler",
    "PowerBI compiler",
    RustPowerBICompilerError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def dispatch(
    compiler: PowerBIRenderPlanCompiler, source_ast: SourceAST
) -> PowerBIRenderPlanCompilation:
    mode = _BRIDGE.mode(MODE_ENV)
    prepared: tuple[SemanticModel, list[str]] | None = None

    def oracle() -> PowerBIRenderPlanCompilation:
        nonlocal prepared
        prepared = compiler._prepare(source_ast)
        model, notes = prepared
        return compiler._python_compile(source_ast, model, list(notes) if mode == "shadow" else notes)

    def native() -> PowerBIRenderPlanCompilation:
        model, notes = prepared if prepared is not None else compiler._prepare(source_ast)
        return compile_native(compiler, source_ast, model, notes)

    return _BRIDGE.dispatch(mode, oracle, native, equivalent=_equivalent)


def _equivalent(
    native: PowerBIRenderPlanCompilation, original: PowerBIRenderPlanCompilation
) -> bool:
    return (
        _same(native.presentation_ir.to_dict(), original.presentation_ir.to_dict())
        and _same(native.interaction_ir.to_dict(), original.interaction_ir.to_dict())
        and _same(native.render_plan.to_dict(), original.render_plan.to_dict())
        and _same(list(native.notes), list(original.notes))
    )


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if isinstance(a, Enum):
            a = a.value
        if isinstance(b, Enum):
            b = b.value
        if type(a) is float and type(b) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping) and isinstance(b, Mapping):
            if a.keys() != b.keys():
                return False
            pending.extend((a[key], b[key]) for key in a)
        elif isinstance(a, (tuple, list)) and isinstance(b, (tuple, list)):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif type(a) is not type(b) or a != b:
            return False
    return True


@dataclass
class _Text:
    fold: dict[str, str]
    lower: dict[str, str]
    escapes: dict[str, str]
    size: int = 0

    def __call__(self, value: str) -> str:
        if not isinstance(value, str) or len(value) > MAX_STRING:
            raise RustPowerBICompilerError("PowerBI compiler text budget exceeded.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustPowerBICompilerError(
                "PowerBI compiler text encoding is unsupported."
            ) from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustPowerBICompilerError("PowerBI compiler request budget exceeded.")
        if value.isascii() and value.isprintable():
            return value
        for character in set(value):
            if not character.isascii():
                self.fold[character] = character.casefold()
                self.lower[character] = character.lower()
            if not character.isprintable():
                self.escapes[character] = repr(character)[1:-1]
        return value


def _json_value(value: Any, text: _Text, counter: list[int]) -> None:
    pending: list[tuple[Any, int]] = [(value, 0)]
    while pending:
        node, depth = pending.pop()
        counter[0] += 1
        if counter[0] > MAX_JSON_NODES or depth > MAX_DEPTH:
            raise RustPowerBICompilerError("PowerBI compiler structural budget exceeded.")
        if node is None or type(node) is bool:
            continue
        if type(node) is int:
            if node.bit_length() > 3398:
                raise RustPowerBICompilerError("PowerBI compiler integer budget exceeded.")
        elif type(node) is float:
            if not math.isfinite(node):
                raise RustPowerBICompilerError("PowerBI compiler nonfinite number is unsupported.")
        elif type(node) is str:
            text(node)
        elif type(node) is list:
            pending.extend((item, depth + 1) for item in node)
        elif type(node) is dict:
            for key, item in node.items():
                if type(key) is not str:
                    raise RustPowerBICompilerError("PowerBI compiler keys must be strings.")
                text(key)
                pending.append((item, depth + 1))
        else:
            raise RustPowerBICompilerError("PowerBI compiler value type is unsupported.")


def _payload(raw: Any, text: _Text, counter: list[int]) -> Any:
    if not isinstance(raw, Mapping):
        return None
    if type(raw) is not dict:
        raise RustPowerBICompilerError("PowerBI compiler raw payload must be an object.")
    _json_value(raw, text, counter)
    return raw


def _walk_nodes(root: SourceNode) -> list[SourceNode]:
    nodes: list[SourceNode] = []
    pending = [root]
    while pending:
        node = pending.pop()
        nodes.append(node)
        if len(nodes) > MAX_NODES:
            raise RustPowerBICompilerError("PowerBI compiler node budget exceeded.")
        pending.extend(reversed(node.children))
    return nodes


def _flatten(expression: Expression, arena: list[list[Any]], text: _Text) -> int:
    root = len(arena)
    arena.append([expression.kind, text(expression.name), text(expression.entity), []])
    pending = [(expression, root)]
    while pending:
        node, index = pending.pop()
        for child in node.children:
            position = len(arena)
            if position > MAX_EXPRESSION_NODES:
                raise RustPowerBICompilerError("PowerBI compiler expression budget exceeded.")
            arena.append([child.kind, text(child.name), text(child.entity), []])
            arena[index][3].append(position)
            pending.append((child, position))
    return root


def _model(model: SemanticModel, text: _Text) -> dict[str, Any]:
    if model.filters:
        raise RustPowerBICompilerError("PowerBI compiler semantic filters are unsupported.")
    arena: list[list[Any]] = []
    entities = [
        {
            "name": text(entity.name),
            "fields": [
                {
                    "name": text(item.name),
                    "expr": None
                    if item.expression is None
                    else _flatten(item.expression, arena, text),
                }
                for item in entity.fields
            ],
        }
        for entity in model.entities
    ]
    metrics = [
        {
            "name": text(metric.name),
            "entity": text(metric.entity),
            "format_string": text(metric.format_string),
            "expr": _flatten(metric.expression, arena, text),
        }
        for metric in model.metrics
    ]
    return {
        "name": text(model.name),
        "schema_version": text(model.schema_version),
        "relationships": len(model.relationships),
        "lookups": direct_lookups(model),
        "entities": entities,
        "metrics": metrics,
        "parameters": [text(parameter.name) for parameter in model.parameters],
        "nodes": arena,
    }


def _legacy_projections(raw: Any) -> Any:
    config = _load_visual_config(raw)
    single = config.get("singleVisual")
    if not isinstance(single, dict):
        return None
    projections = single.get("projections")
    return projections if isinstance(projections, dict) else None


def _column_format(column: SourceNode) -> str | None:
    value = column.attributes.get("format_string")
    if not value and isinstance(column.raw_payload, Mapping):
        properties = column.raw_payload.get("properties")
        if isinstance(properties, Mapping):
            value = properties.get("formatString")
    return value if isinstance(value, str) and value else None


def _nodes(nodes: list[SourceNode], text: _Text, counter: list[int]) -> list[dict[str, Any]]:
    position = {id(node): index for index, node in enumerate(nodes)}
    page_visuals: set[int] = set()
    table_columns: set[int] = set()
    for node in nodes:
        if node.kind is NodeKind.PAGE and node.origin_tag == "page":
            page_visuals.update(
                id(child) for child in node.children if child.kind is NodeKind.VISUAL
            )
        if node.origin_tag == "table":
            table_columns.update(id(child) for child in node.children)
    result: list[dict[str, Any]] = []
    for node in nodes:
        attributes: dict[str, Any] = {}
        raw: Any = None
        if node.kind is NodeKind.PAGE and node.origin_tag == "page":
            attributes = {
                "page_id": text(_page_id(node)),
                "width": _page_width(node),
                "height": _page_height(node),
            }
            raw = _payload(node.raw_payload, text, counter)
        elif node.kind is NodeKind.VISUAL and id(node) in page_visuals:
            attributes = {
                "visual_type": text(_visual_type(node)),
                "visual_id": text(str(node.attributes.get("visual_id", node.name))),
                "projections": _legacy_projections(node.raw_payload),
            }
            _json_value(attributes["projections"], text, counter)
            if isinstance(node.raw_payload, Mapping):
                if type(node.raw_payload) is not dict:
                    raise RustPowerBICompilerError(
                        "PowerBI compiler raw payload must be an object."
                    )
                raw = _payload(
                    {key: item for key, item in node.raw_payload.items() if key != "config"},
                    text,
                    counter,
                )
        elif node.kind is NodeKind.FILTER:
            raw = _payload(node.raw_payload, text, counter)
        elif node.origin_tag == "hierarchy" and id(node) in table_columns:
            levels = node.attributes.get("levels")
            columns = node.attributes.get("level_columns")
            if (
                isinstance(levels, list)
                and isinstance(columns, list)
                and len(levels) == len(columns)
            ):
                attributes = {
                    "level_columns": [
                        [text(level), text(column) if isinstance(column, str) and column else None]
                        for level, column in zip(levels, columns, strict=True)
                        if isinstance(level, str)
                    ]
                }
        elif node.origin_tag in {"column", "calculated_column"} and id(node) in table_columns:
            attributes = {"format": _column_format(node), "sort_by": column_sort_by(node)}
            for value in attributes.values():
                if value is not None:
                    text(value)
        result.append(
            {
                "k": node.kind.value,
                "t": text(node.origin_tag),
                "n": text(node.name),
                "i": text(node.node_id),
                "a": attributes,
                "r": raw,
                "c": [position[id(child)] for child in node.children],
            }
        )
    return result


def _request(
    compiler: PowerBIRenderPlanCompiler,
    source_ast: SourceAST,
    model: SemanticModel,
    semantic_notes: list[str],
    nodes: list[SourceNode],
) -> bytes:
    text = _Text({}, {}, {})
    counter = [0]
    source = _source_metadata(source_ast)
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "destination": text(compiler.destination),
        "origin": OriginKind.POWER_BI.value,
        "doc_name": text(source_ast.root.name),
        "source": {key: text(value) for key, value in source.items()},
        "model": _model(model, text),
        "semantic_notes": [text(note) for note in semantic_notes],
        "nodes": _nodes(nodes, text, counter),
        "variation_levels": [
            [text(part) for part in (*key, *target)]
            for key, target in sorted(_pbir_level_targets(source_ast, model)[0].items())
            if len(key) == 5 and target is not None
        ],
    }
    request["fold"] = text.fold
    request["lower"] = text.lower
    request["escapes"] = text.escapes
    try:
        payload = json.dumps(
            request, ensure_ascii=True, allow_nan=False, separators=(",", ":")
        ).encode("ascii")
    except (TypeError, ValueError, RecursionError):
        raise RustPowerBICompilerError("PowerBI compiler request is not encodable.") from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustPowerBICompilerError("PowerBI compiler request budget exceeded.")
    return payload


def _binary() -> Path:
    return configured_rust_binary(
        "dataviz-powerbi-compiler",
        BINARY_ENV,
        RustPowerBICompilerError,
        "PowerBI compiler",
        check_override_parents=False,
        empty_override_uses_default=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = _binary()
    limits = replace(_limits(), max_request_bytes=max(MAX_REQUEST_BYTES, len(payload)))
    return _BRIDGE.invoke(payload, deadline, binary=binary, limits=limits)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustPowerBICompilerError("PowerBI compiler duplicate JSON key.")
        result[key] = value
    return result


def _reject_constant(value: str) -> Any:
    raise RustPowerBICompilerError("PowerBI compiler nonfinite JSON number.")


def _response(raw: bytes) -> dict[str, Any]:
    if len(raw) > MAX_RESPONSE_BYTES:
        raise RustPowerBICompilerError("PowerBI compiler response budget exceeded.")
    depth = 0
    quoted = escaped = False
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
        elif byte in (125, 93):
            depth -= 1
        if depth < 0 or depth > MAX_RESPONSE_DEPTH:
            raise RustPowerBICompilerError("PowerBI compiler response structural budget exceeded.")
    if depth or quoted:
        raise RustPowerBICompilerError("PowerBI compiler malformed response.")
    try:
        result = json.loads(raw, object_pairs_hook=_pairs, parse_constant=_reject_constant)
    except RustPowerBICompilerError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustPowerBICompilerError("PowerBI compiler invalid JSON response.") from None
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise RustPowerBICompilerError("PowerBI compiler response protocol mismatch.")
    return result


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        error = (
            _ORACLE_ERRORS.get(response["class"]) if isinstance(response["class"], str) else None
        )
        if error is not None and isinstance(response["message"], str):
            raise error(response["message"])
    _BRIDGE.rejected(response)


def _splice(body: Any, nodes: list[SourceNode]) -> None:
    metadata = body.get("metadata") if isinstance(body, dict) else None
    entries = metadata.get("raw_filters_preserved") if isinstance(metadata, dict) else None
    if not isinstance(metadata, dict) or not isinstance(entries, list):
        raise RustPowerBICompilerError("PowerBI compiler preserved-filter section is malformed.")
    spliced: list[dict[str, Any]] = []
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) - {"page_id", "visual_id", "raw_node"}:
            raise RustPowerBICompilerError("PowerBI compiler preserved-filter entry is malformed.")
        index = entry.get("raw_node")
        if type(index) is not int or not 0 <= index < len(nodes):
            raise RustPowerBICompilerError("PowerBI compiler preserved-filter index is invalid.")
        node = nodes[index]
        if node.kind is not NodeKind.FILTER or not isinstance(node.raw_payload, dict):
            raise RustPowerBICompilerError("PowerBI compiler preserved-filter target is invalid.")
        item = {key: value for key, value in entry.items() if key != "raw_node"}
        item["raw"] = node.raw_payload
        spliced.append(item)
    metadata["raw_filters_preserved"] = spliced


def _reconstruct(
    compiler: PowerBIRenderPlanCompiler,
    model: SemanticModel,
    semantic_notes: list[str],
    nodes: list[SourceNode],
    response: dict[str, Any],
) -> PowerBIRenderPlanCompilation:
    expected = {"protocol", "status", "presentation", "interaction", "body", "notes", "destination"}
    if set(response) != expected:
        raise RustPowerBICompilerError("PowerBI compiler response shape is invalid.")
    notes = response["notes"]
    if (
        not isinstance(notes, list)
        or not all(isinstance(note, str) for note in notes)
        or notes[: len(semantic_notes)] != semantic_notes
    ):
        raise RustPowerBICompilerError("PowerBI compiler notes disagree with the semantic notes.")
    envelope = response["destination"]
    if envelope != {
        "schema_version": PLAN_SCHEMA_VERSION,
        "destination": compiler.destination,
        "origin": OriginKind.POWER_BI.value,
        "source_model": model.name,
        "source_schema_version": model.schema_version,
    }:
        raise RustPowerBICompilerError("PowerBI compiler destination envelope disagrees.")
    body = response["body"]
    _splice(body, nodes)
    if body["metadata"].get("diagnostics") != notes:
        raise RustPowerBICompilerError("PowerBI compiler diagnostics disagree with the notes.")
    try:
        presentation = PresentationIR.from_dict(response["presentation"])
        interaction = InteractionIR.from_dict(response["interaction"])
        render_plan = RenderPlan.from_dict(body)
        presentation.validate()
        interaction.validate()
    except (KeyError, AttributeError, TypeError) as exc:
        raise RustPowerBICompilerError(
            "PowerBI compiler response does not satisfy the IR contracts."
        ) from exc
    except ValueError as exc:
        if _REBUILD_ORACLE.search(str(exc)):
            raise
        raise RustPowerBICompilerError(
            "PowerBI compiler response does not satisfy the IR contracts."
        ) from exc
    destination = DestinationPlan(
        schema_version=PLAN_SCHEMA_VERSION,
        destination=compiler.destination,
        origin=OriginKind.POWER_BI.value,
        source_model=model.name,
        source_schema_version=model.schema_version,
        body=render_plan.to_dict(),
    )
    announced = [
        (visual.visual_id, page.page_id, visual.title)
        for page in presentation.pages
        for visual in page.visuals
    ]
    declared = [(visual.name, visual.page, visual.title) for visual in render_plan.visuals]
    if announced != declared:
        raise RustPowerBICompilerError(
            "PowerBI compiler render plan disagrees with the presentation."
        )
    if not (
        _same(presentation.to_dict(), response["presentation"])
        and _same(interaction.to_dict(), response["interaction"])
        and _same(destination.body, body)
    ):
        raise RustPowerBICompilerError("PowerBI compiler output disagrees with the IR contracts.")
    return PowerBIRenderPlanCompilation(
        semantic_model=model,
        presentation_ir=presentation,
        interaction_ir=interaction,
        render_plan=destination,
        notes=tuple(notes),
    )


def compile_native(
    compiler: PowerBIRenderPlanCompiler,
    source_ast: SourceAST,
    model: SemanticModel,
    semantic_notes: list[str],
) -> PowerBIRenderPlanCompilation:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    nodes = _walk_nodes(source_ast.root)
    payload = _request(compiler, source_ast, model, list(semantic_notes), nodes)
    response = _response(_invoke(payload, deadline))
    if response.get("status") != "ok":
        _fail(response)
    return _reconstruct(compiler, model, list(semantic_notes), nodes, response)
