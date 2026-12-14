from __future__ import annotations

import json
import logging
import math
import os
import re
import subprocess
import threading
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone
from decimal import ROUND_HALF_EVEN, Decimal, DivisionByZero, InvalidOperation, Overflow, getcontext
from pathlib import Path
from typing import Any

from apps.dataviz_service.runtime.errors import DataVizRuntimeError, UnknownFieldError
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, Metric

PROTOCOL_VERSION = 1

MAX_INPUT_BYTES = 64 * 1024 * 1024
MAX_OUTPUT_BYTES = 64 * 1024 * 1024
MAX_ROWS = 250_000
MAX_COLUMNS = 1024
MAX_CELLS = 5_000_000
MAX_CELL_BYTES = 1_048_576
MAX_MEMORY_BYTES = 256 * 1024 * 1024
MAX_AST_DEPTH = 64
MAX_AST_NODES = 4096
MAX_WORK_UNITS = 20_000_000
MAX_TIMEOUT_SECONDS = 30.0
MAX_BIGINT_DIGITS = 1024
MAX_DECIMAL_DIGITS = 128

DEFAULT_MAX_INPUT_BYTES = 32 * 1024 * 1024
DEFAULT_MAX_OUTPUT_BYTES = 32 * 1024 * 1024
DEFAULT_MAX_ROWS = 100_000
DEFAULT_MAX_COLUMNS = 256
DEFAULT_MAX_CELLS = 2_000_000
DEFAULT_MAX_CELL_BYTES = 262_144
DEFAULT_MAX_MEMORY_BYTES = 128 * 1024 * 1024
DEFAULT_MAX_AST_DEPTH = 64
DEFAULT_MAX_AST_NODES = 4096
DEFAULT_MAX_WORK_UNITS = 5_000_000
DEFAULT_TIMEOUT_SECONDS = 5.0

_UNSUPPORTED_KINDS = frozenset({"opaque", "principal"})
_UNSUPPORTED_FUNCS = frozenset({"today", "now", "regexp_extract", "regexp_replace"})
_SUPPORTED_KINDS = frozenset(
    {
        "literal",
        "field_ref",
        "parameter_ref",
        "measure_ref",
        "unary",
        "binary",
        "func",
        "agg",
        "conditional",
        "lod",
        "window",
        "modify",
        "lookup_map",
        "set_membership",
    }
)
_SUPPORTED_FUNCS = frozenset(
    {
        "abs",
        "round",
        "floor",
        "ceil",
        "coalesce",
        "is_blank",
        "lower",
        "upper",
        "substring",
        "length",
        "trim",
        "year",
        "month",
        "day",
        "quarter",
        "date_add",
        "date_diff",
        "cast",
        "contains",
        "split",
        "to_string",
        "to_integer",
    }
)
_SUPPORTED_UNARY_OPS = frozenset({"neg", "not"})
_SUPPORTED_BINARY_OPS = frozenset(
    {"add", "sub", "mul", "div", "concat", "eq", "ne", "lt", "le", "gt", "ge", "and", "or"}
)
MAX_DECIMAL_EXPONENT = 512
MAX_ERROR_MESSAGE_CHARS = 4096
_SUPPORTED_AGG_FUNCS = frozenset(
    {"sum", "avg", "count", "count_distinct", "min", "max", "median"}
)
_INT_RE = re.compile(r"^-?(?:0|[1-9][0-9]*)$")

_logger = logging.getLogger(__name__)


class RustQueryError(DataVizRuntimeError, RuntimeError):
    pass


class RustQueryUnsupported(RustQueryError):
    pass


class RustQueryResourceError(RustQueryError):
    pass


class RustQueryProtocolError(RustQueryError):
    pass


class RustQueryEvaluationError(RustQueryError):
    pass


_ERROR_KINDS: dict[str, tuple[type[DataVizRuntimeError], str]] = {
    "unsupported": (RustQueryUnsupported, "Native query runtime does not support this query."),
    "unknown_field": (UnknownFieldError, "Native query runtime rejected a query reference."),
    "resource_limit": (RustQueryResourceError, "Native query runtime exceeded a resource budget."),
    "evaluation_error": (RustQueryEvaluationError, "Native query evaluation raised an error."),
    "invalid_request": (RustQueryProtocolError, "Native query runtime rejected the request."),
}


@dataclass(frozen=True)
class RustQueryConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES
    max_rows: int = DEFAULT_MAX_ROWS
    max_columns: int = DEFAULT_MAX_COLUMNS
    max_cells: int = DEFAULT_MAX_CELLS
    max_cell_bytes: int = DEFAULT_MAX_CELL_BYTES
    max_memory_bytes: int = DEFAULT_MAX_MEMORY_BYTES
    max_ast_depth: int = DEFAULT_MAX_AST_DEPTH
    max_ast_nodes: int = DEFAULT_MAX_AST_NODES
    max_work_units: int = DEFAULT_MAX_WORK_UNITS

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Query runtime mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= MAX_TIMEOUT_SECONDS:
            raise ValueError("Query runtime timeout must be within (0, 30] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Query runtime binary must be an absolute server-owned path.")
        if type(self.max_input_bytes) is not int or not 256 <= self.max_input_bytes <= MAX_INPUT_BYTES:
            raise ValueError("Query runtime max_input_bytes is out of bounds.")
        if type(self.max_output_bytes) is not int or not 256 <= self.max_output_bytes <= MAX_OUTPUT_BYTES:
            raise ValueError("Query runtime max_output_bytes is out of bounds.")
        if type(self.max_rows) is not int or not 1 <= self.max_rows <= MAX_ROWS:
            raise ValueError("Query runtime max_rows is out of bounds.")
        if type(self.max_columns) is not int or not 1 <= self.max_columns <= MAX_COLUMNS:
            raise ValueError("Query runtime max_columns is out of bounds.")
        if type(self.max_cells) is not int or not 1 <= self.max_cells <= MAX_CELLS:
            raise ValueError("Query runtime max_cells is out of bounds.")
        if type(self.max_cell_bytes) is not int or not 1 <= self.max_cell_bytes <= MAX_CELL_BYTES:
            raise ValueError("Query runtime max_cell_bytes is out of bounds.")
        if type(self.max_memory_bytes) is not int or not 1024 <= self.max_memory_bytes <= MAX_MEMORY_BYTES:
            raise ValueError("Query runtime max_memory_bytes is out of bounds.")
        if type(self.max_ast_depth) is not int or not 1 <= self.max_ast_depth <= MAX_AST_DEPTH:
            raise ValueError("Query runtime max_ast_depth is out of bounds.")
        if type(self.max_ast_nodes) is not int or not 1 <= self.max_ast_nodes <= MAX_AST_NODES:
            raise ValueError("Query runtime max_ast_nodes is out of bounds.")
        if type(self.max_work_units) is not int or not 1 <= self.max_work_units <= MAX_WORK_UNITS:
            raise ValueError("Query runtime max_work_units is out of bounds.")

    @classmethod
    def from_environment(cls) -> RustQueryConfig:
        binary = os.environ.get("DATAVIZ_QUERY_RUNTIME_BINARY")
        return cls(
            mode=os.environ.get("DATAVIZ_QUERY_RUNTIME_MODE", "python"),
            binary=Path(binary) if binary else None,
        )


def _expression_name(expression: Expression) -> str:
    return expression.name if expression.kind in {"field_ref", "measure_ref"} else ""


def _output_name(item: SelectItem) -> str:
    name = item.alias or _expression_name(item.expression)
    if not name:
        raise UnknownFieldError("cada proyección calculada requiere alias")
    return name


def expected_output_columns(query: QuerySpec, dataset: Dataset) -> tuple[str, ...]:
    if query.select:
        select = query.select
    else:
        select = [
            SelectItem(Expression(kind="field_ref", name=column), alias=column)
            for column in dataset.columns
        ]
    counts: dict[str, int] = {}
    output: list[str] = []
    for item in select:
        base = _output_name(item)
        index = counts.get(base, 0)
        output.append(base if index == 0 else f"{base}_{index}")
        counts[base] = index + 1
    return tuple(output)


def _encode_tagged_scalar(
    value: Any,
    *,
    max_cell_bytes: int,
    allow_seq: bool = False,
) -> dict[str, Any]:
    if value is None:
        return {"type": "null"}
    if type(value) is bool:
        return {"type": "bool", "value": value}
    if type(value) is int:
        raw = str(value)
        if len(raw.lstrip("-")) > MAX_BIGINT_DIGITS:
            raise RustQueryResourceError("Integer exceeds digit limit.")
        return {"type": "int", "value": raw}
    if type(value) is float:
        if not math.isfinite(value):
            raise RustQueryUnsupported("Non-finite float is unsupported.")
        return {"type": "float", "value": repr(value)}
    if type(value) is Decimal:
        if not value.is_finite():
            raise RustQueryUnsupported("Non-finite Decimal is unsupported.")
        decimal_parts = value.as_tuple()
        if len(decimal_parts.digits) > MAX_DECIMAL_DIGITS:
            raise RustQueryResourceError("Decimal exceeds digit limit.")
        if abs(int(decimal_parts.exponent)) > MAX_DECIMAL_EXPONENT:
            raise RustQueryUnsupported("Decimal exponent is outside the native range.")
        return {"type": "decimal", "value": str(value)}
    if type(value) is str:
        if len(value.encode("utf-8")) > max_cell_bytes:
            raise RustQueryResourceError("String scalar exceeds max_cell_bytes.")
        return {"type": "string", "value": value}
    if type(value) is datetime:
        zone, offset = value.tzinfo, value.utcoffset()
        if zone is not None and (
            type(zone) is not timezone
            or offset is None
            or offset % timedelta(minutes=1)
            or zone.tzname(None) != timezone(offset).tzname(None)
        ):
            raise RustQueryUnsupported("Only unnamed whole-minute UTC offsets are supported.")
        return {"type": "datetime", "value": value.isoformat()}
    if type(value) is date:
        return {"type": "date", "value": value.isoformat()}
    if type(value) is time:
        if value.tzinfo is not None:
            raise RustQueryUnsupported("Timezone-aware time scalar is unsupported.")
        return {"type": "time", "value": value.isoformat()}
    if allow_seq and type(value) in {list, tuple}:
        if len(value) > 4096:
            raise RustQueryResourceError("Sequence parameter exceeds bounds.")
        return {
            "type": "list" if type(value) is list else "tuple",
            "value": [
                _encode_tagged_scalar(item, max_cell_bytes=max_cell_bytes, allow_seq=False)
                for item in value
            ],
        }
    raise RustQueryUnsupported(f"Unsupported scalar type: {type(value).__name__}")


def _decode_tagged_scalar(cell: Any, *, max_cell_bytes: int) -> Any:
    if not isinstance(cell, dict):
        raise RustQueryProtocolError("Invalid tagged scalar container.")
    kind = cell.get("type")
    if kind == "null":
        if set(cell) != {"type"}:
            raise RustQueryProtocolError("Invalid null scalar fields.")
        return None
    if set(cell) != {"type", "value"}:
        raise RustQueryProtocolError("Invalid tagged scalar fields.")
    raw = cell["value"]
    if kind == "bool":
        if type(raw) is not bool:
            raise RustQueryProtocolError("Invalid bool scalar.")
        return raw
    if type(raw) is not str:
        raise RustQueryProtocolError("Tagged scalar value must be a string.")
    if len(raw.encode("utf-8")) > max_cell_bytes:
        raise RustQueryResourceError("Output scalar exceeds max_cell_bytes.")
    if kind == "int":
        if not _INT_RE.fullmatch(raw) or len(raw.lstrip("-")) > MAX_BIGINT_DIGITS:
            raise RustQueryProtocolError("Invalid int scalar.")
        return int(raw)
    if kind == "float":
        try:
            parsed = float(raw)
        except ValueError as exc:
            raise RustQueryProtocolError("Invalid float scalar.") from exc
        if not math.isfinite(parsed):
            raise RustQueryProtocolError("Non-finite float scalar.")
        return parsed
    if kind == "decimal":
        try:
            parsed_dec = Decimal(raw)
        except InvalidOperation as exc:
            raise RustQueryProtocolError("Invalid decimal scalar.") from exc
        if not parsed_dec.is_finite() or len(parsed_dec.as_tuple().digits) > MAX_DECIMAL_DIGITS:
            raise RustQueryProtocolError("Out-of-bounds decimal scalar.")
        return parsed_dec
    if kind == "string":
        return raw
    if kind == "date":
        try:
            return date.fromisoformat(raw)
        except ValueError as exc:
            raise RustQueryProtocolError("Invalid date scalar.") from exc
    if kind == "datetime":
        try:
            return datetime.fromisoformat(raw)
        except ValueError as exc:
            raise RustQueryProtocolError("Invalid datetime scalar.") from exc
    if kind == "time":
        try:
            parsed_time = time.fromisoformat(raw)
        except ValueError as exc:
            raise RustQueryProtocolError("Invalid time scalar.") from exc
        if parsed_time.tzinfo is not None:
            raise RustQueryProtocolError("Invalid timezone-aware time scalar.")
        return parsed_time
    raise RustQueryProtocolError(f"Unexpected scalar type tag: {kind!r}")


def _serialize_expression(
    expr: Expression,
    *,
    config: RustQueryConfig,
    node_budget: list[int],
    depth: int = 1,
) -> dict[str, Any]:
    if depth > config.max_ast_depth:
        raise RustQueryResourceError("Expression AST exceeds depth budget.")
    node_budget[0] += 1
    if node_budget[0] > config.max_ast_nodes:
        raise RustQueryResourceError("Expression AST exceeds node budget.")

    kind = expr.kind
    if kind in _UNSUPPORTED_KINDS or kind not in _SUPPORTED_KINDS:
        raise RustQueryUnsupported(f"Expression kind {kind!r} is not supported by Rust runtime.")
    if kind == "func" and (expr.name in _UNSUPPORTED_FUNCS or expr.name not in _SUPPORTED_FUNCS):
        raise RustQueryUnsupported(f"Scalar function {expr.name!r} is not supported by Rust runtime.")
    if kind == "unary" and expr.op not in _SUPPORTED_UNARY_OPS:
        raise RustQueryUnsupported(f"Unary op {expr.op!r} is not supported by Rust runtime.")
    if kind == "binary" and expr.op not in _SUPPORTED_BINARY_OPS:
        raise RustQueryUnsupported(f"Binary op {expr.op!r} is not supported by Rust runtime.")
    if kind == "agg" and expr.name not in _SUPPORTED_AGG_FUNCS:
        raise RustQueryUnsupported(f"Aggregate {expr.name!r} is not supported by Rust runtime.")

    payload: dict[str, Any] = {
        "kind": kind,
        "name": expr.name,
        "entity": expr.entity,
        "op": expr.op,
        "distinct": bool(expr.distinct),
        "children": [
            _serialize_expression(
                child, config=config, node_budget=node_budget, depth=depth + 1
            )
            for child in expr.children
        ],
    }
    if kind == "literal" and expr.value is not None:
        payload["value"] = _encode_tagged_scalar(
            expr.value, max_cell_bytes=config.max_cell_bytes, allow_seq=False
        )
    elif kind == "lookup_map":
        if not isinstance(expr.value, Mapping):
            raise RustQueryUnsupported("lookup_map requires a mapping value.")
        payload["lookup_entries"] = [
            [
                _encode_tagged_scalar(k, max_cell_bytes=config.max_cell_bytes),
                _encode_tagged_scalar(v, max_cell_bytes=config.max_cell_bytes),
            ]
            for k, v in expr.value.items()
        ]
    return payload


def _collect_reachable_refs(
    roots: Sequence[Expression],
    calculated_fields: Mapping[str, Expression],
    metrics: Mapping[str, Metric],
) -> tuple[dict[str, Expression], dict[str, Metric], set[str]]:
    calc_out: dict[str, Expression] = {}
    metric_out: dict[str, Metric] = {}
    parameter_names: set[str] = set()
    stack = list(roots)
    while stack:
        node = stack.pop()
        if node.kind in {"parameter_ref", "set_membership"}:
            parameter_names.add(node.name)
        field_name = node.entity if node.kind == "set_membership" else node.name
        if (
            node.kind in {"field_ref", "lookup_map", "set_membership"}
            and field_name in calculated_fields
            and field_name not in calc_out
        ):
            calc_out[field_name] = calculated_fields[field_name]
            stack.append(calc_out[field_name])
        elif node.kind == "measure_ref" and node.name in metrics and node.name not in metric_out:
            metric_out[node.name] = metrics[node.name]
            stack.append(metric_out[node.name].expression)
        stack.extend(node.children)
    return calc_out, metric_out, parameter_names


class _RequestBuffer:
    def __init__(self, limit: int) -> None:
        self._limit = limit
        self._buffer = bytearray()

    def append(self, chunk: str) -> None:
        raw = chunk.encode("utf-8")
        if len(self._buffer) + len(raw) > self._limit:
            raise RustQueryResourceError("Request exceeds max_input_bytes budget.")
        self._buffer.extend(raw)

    def to_bytes(self) -> bytes:
        return bytes(self._buffer)


def build_execute_request(
    *,
    query: QuerySpec,
    dataset: Dataset,
    rows: Sequence[Mapping[str, Any]],
    calculated_fields: Mapping[str, Expression],
    metrics: Mapping[str, Metric],
    parameters: Mapping[str, Any],
    config: RustQueryConfig,
) -> bytes:
    context = getcontext()
    if (
        (context.prec, context.rounding, context.Emin, context.Emax, context.capitals, context.clamp)
        != (28, ROUND_HALF_EVEN, -999_999, 999_999, 1, 0)
        or {signal for signal, trapped in context.traps.items() if trapped}
        != {InvalidOperation, DivisionByZero, Overflow}
    ):
        raise RustQueryUnsupported("Native query runtime requires the default Decimal context.")
    if len(rows) > config.max_rows:
        raise RustQueryResourceError("Row count exceeds Rust query budget.")
    if len(dataset.columns) > config.max_columns:
        raise RustQueryResourceError("Column count exceeds Rust query budget.")
    if len(rows) * len(dataset.columns) > config.max_cells:
        raise RustQueryResourceError("Cell count exceeds Rust query budget.")
    if len(query.select) > config.max_columns or len(query.group_by) > config.max_columns:
        raise RustQueryResourceError("Query clause exceeds max_columns budget.")

    root_expressions: list[Expression] = [item.expression for item in query.select]
    root_expressions.extend(pred.expression for pred in query.filters)
    root_expressions.extend(query.group_by)
    root_expressions.extend(key.expression for key in query.sort_by)
    reachable_calc, reachable_metrics, parameter_names = _collect_reachable_refs(
        root_expressions, calculated_fields, metrics
    )
    node_budget = [0]

    def serialize(expression: Expression) -> dict[str, Any]:
        return _serialize_expression(expression, config=config, node_budget=node_budget)

    def encode(value: Any, *, allow_seq: bool = False) -> dict[str, Any]:
        return _encode_tagged_scalar(value, max_cell_bytes=config.max_cell_bytes, allow_seq=allow_seq)

    header: dict[str, Any] = {
        "protocol": PROTOCOL_VERSION,
        "op": "execute_query",
        "dataset_name": dataset.name,
        "columns": list(dataset.columns),
        "query": {
            "from_datasource": query.from_datasource,
            "select": [
                {"expression": serialize(item.expression), "alias": item.alias}
                for item in query.select
            ],
            "filters": [
                {
                    "op": pred.op,
                    "expression": serialize(pred.expression),
                    "values": [encode(val) for val in pred.values],
                }
                for pred in query.filters
            ],
            "group_by": [serialize(expr) for expr in query.group_by],
            "sort_by": [
                {"expression": serialize(key.expression), "direction": key.direction}
                for key in query.sort_by
            ],
            "limit": query.limit,
        },
        "calculated_fields": {name: serialize(expr) for name, expr in reachable_calc.items()},
        "metrics": {
            name: {"expression": serialize(metric.expression), "entity": metric.entity}
            for name, metric in reachable_metrics.items()
        },
        "parameters": {
            name: encode(parameters[name], allow_seq=True)
            for name in sorted(parameter_names)
            if name in parameters
        },
        "limits": {
            "max_rows": config.max_rows,
            "max_columns": config.max_columns,
            "max_cells": config.max_cells,
            "max_cell_bytes": config.max_cell_bytes,
            "max_memory_bytes": config.max_memory_bytes,
            "max_output_bytes": config.max_output_bytes,
            "max_ast_depth": config.max_ast_depth,
            "max_ast_nodes": config.max_ast_nodes,
            "max_work_units": config.max_work_units,
            "timeout_ms": max(1, min(30_000, int(config.timeout_seconds * 1000))),
        },
    }

    encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    request = _RequestBuffer(config.max_input_bytes)
    columns = dataset.columns
    try:
        request.append(encoder.encode(header)[:-1])
        request.append(',"rows":[')
        for index, row in enumerate(rows):
            request.append(("," if index else "") + encoder.encode([encode(row.get(col)) for col in columns]))
        request.append("]}")
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustQueryProtocolError("Failed to encode Rust query request.") from exc
    return request.to_bytes()


def _invoke(payload: bytes, config: RustQueryConfig) -> bytes:
    binary = config.binary
    if binary is None or not binary.is_file() or (os.name == "nt" and binary.suffix.lower() != ".exe"):
        raise RustQueryError("Query runtime server binary is unavailable.")
    if len(payload) > config.max_input_bytes:
        raise RustQueryResourceError("Query runtime request byte budget exceeded.")
    environment = {
        key: os.environ[key]
        for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
        if key in os.environ
    }
    output: list[bytes] = []
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            shell=False,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise RustQueryError("Query runtime could not start.") from exc
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout

    def write_input() -> None:
        try:
            remaining = memoryview(payload)
            while remaining:
                written = stdin.write(remaining)
                if written is None or written <= 0:
                    break
                remaining = remaining[written:]
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except OSError:
                pass

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, config.max_output_bytes + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > config.max_output_bytes:
                    process.kill()
                    break
        except (OSError, ValueError):
            pass
        finally:
            output.append(bytes(buffer))

    writer = threading.Thread(target=write_input, daemon=True)
    reader = threading.Thread(target=read_output, daemon=True)
    writer.start()
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=config.timeout_seconds)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        try:
            stdin.close()
        except OSError:
            pass
        try:
            stdout.close()
        except OSError:
            pass
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustQueryResourceError("Query runtime deadline exceeded.")
    if not output or len(output[0]) > config.max_output_bytes:
        raise RustQueryResourceError("Query runtime output byte budget exceeded.")
    if process.returncode != 0:
        raise RustQueryError("Query runtime exited abnormally.")
    return output[0]


def _reject_constant(token: str) -> Any:
    raise ValueError(f"Unexpected JSON constant: {token}")


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"Duplicate JSON key: {key}")
        obj[key] = value
    return obj


def _parse_response(raw: bytes) -> dict[str, Any]:
    try:
        result = json.loads(
            raw,
            parse_constant=_reject_constant,
            object_pairs_hook=_reject_duplicate_keys,
        )
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustQueryProtocolError("Query runtime returned invalid JSON.") from exc
    if (
        not isinstance(result, dict)
        or type(result.get("protocol")) is not int
        or result["protocol"] != PROTOCOL_VERSION
    ):
        raise RustQueryProtocolError("Query runtime returned invalid protocol envelope.")
    status = result.get("status")
    if status == "error":
        if set(result) != {"protocol", "status", "error_kind", "message"}:
            raise RustQueryProtocolError("Query runtime returned invalid error envelope.")
        error_kind = result["error_kind"]
        message = result["message"]
        if (
            type(error_kind) is not str
            or error_kind not in _ERROR_KINDS
            or type(message) is not str
            or len(message) > MAX_ERROR_MESSAGE_CHARS
        ):
            raise RustQueryProtocolError("Query runtime returned invalid error envelope.")
        error_class, public_message = _ERROR_KINDS[error_kind]
        raise error_class(public_message)
    if status != "ok" or set(result) != {"protocol", "status", "columns", "rows"}:
        raise RustQueryProtocolError("Query runtime returned invalid response status.")
    return result


def _is_grouped_query(
    query: QuerySpec,
    metrics: Mapping[str, Metric],
) -> bool:
    if query.group_by:
        return True

    def metric_has_agg(name: str, seen: set[str]) -> bool:
        if name in seen or name not in metrics:
            return False
        seen.add(name)
        stack = [metrics[name].expression]
        while stack:
            node = stack.pop()
            if node.kind == "agg":
                return True
            if node.kind == "measure_ref" and node.name not in seen:
                seen.add(node.name)
                stack.append(metrics[node.name].expression)
            stack.extend(node.children)
        return False

    for item in query.select:
        stack = [item.expression]
        while stack:
            node = stack.pop()
            if node.kind == "agg":
                return True
            if node.kind == "measure_ref" and metric_has_agg(node.name, set()):
                return True
            stack.extend(node.children)
    return False


def execute_rust_query(
    *,
    query: QuerySpec,
    dataset: Dataset,
    rows: Sequence[Mapping[str, Any]],
    calculated_fields: Mapping[str, Expression],
    metrics: Mapping[str, Metric],
    parameters: Mapping[str, Any],
    config: RustQueryConfig,
) -> Dataset:
    expected_columns = expected_output_columns(query, dataset)
    request_bytes = build_execute_request(
        query=query,
        dataset=dataset,
        rows=rows,
        calculated_fields=calculated_fields,
        metrics=metrics,
        parameters=parameters,
        config=config,
    )
    raw_response = _invoke(request_bytes, config)
    response = _parse_response(raw_response)

    cols = response["columns"]
    if not isinstance(cols, list) or any(type(c) is not str for c in cols):
        raise RustQueryProtocolError("Query runtime returned invalid columns.")
    if tuple(cols) != expected_columns:
        raise RustQueryProtocolError("Query runtime returned mismatched output columns.")

    raw_rows = response["rows"]
    if not isinstance(raw_rows, list):
        raise RustQueryProtocolError("Query runtime returned invalid rows list.")

    row_count = len(raw_rows)
    if query.limit is not None and row_count > query.limit:
        raise RustQueryProtocolError("Query runtime exceeded requested limit.")
    if query.limit == 0 and row_count != 0:
        raise RustQueryProtocolError("Query runtime returned rows when limit is 0.")

    grouped = _is_grouped_query(query, metrics)
    if grouped:
        if not query.group_by and query.limit != 0 and row_count != 1:
            raise RustQueryProtocolError("Ungrouped aggregate must return exactly one row.")
        if query.group_by and row_count > len(rows):
            raise RustQueryProtocolError("Grouped query returned more groups than input rows.")
    else:
        max_expected = len(rows) if query.limit is None else min(len(rows), query.limit)
        if row_count > max_expected:
            raise RustQueryProtocolError("Query runtime returned more rows than input.")
        if not query.filters and row_count != max_expected:
            raise RustQueryProtocolError("Unfiltered projection returned wrong row count.")

    col_count = len(expected_columns)
    decoded_rows: list[dict[str, Any]] = []
    for raw_row in raw_rows:
        if not isinstance(raw_row, list) or len(raw_row) != col_count:
            raise RustQueryProtocolError("Query runtime returned ragged output row.")
        decoded_rows.append(
            {
                col_name: _decode_tagged_scalar(cell, max_cell_bytes=config.max_cell_bytes)
                for col_name, cell in zip(expected_columns, raw_row, strict=True)
            }
        )

    return Dataset(
        name=f"{dataset.name}__result",
        columns=expected_columns,
        rows=tuple(decoded_rows),
    )


def _scalar_values_match(left: Any, right: Any) -> bool:
    if type(left) is not type(right):
        return False
    if type(left) is float:
        return left == right and math.copysign(1.0, left) == math.copysign(1.0, right)
    if type(left) is Decimal:
        return left == right and left.as_tuple() == right.as_tuple()
    if type(left) is datetime:
        return left == right and (left.utcoffset() == right.utcoffset())
    return left == right


def datasets_match(expected: Dataset, actual: Dataset) -> bool:
    if expected.name != actual.name or expected.columns != actual.columns:
        return False
    if len(expected.rows) != len(actual.rows):
        return False
    for exp_row, act_row in zip(expected.rows, actual.rows, strict=True):
        if set(exp_row) != set(act_row):
            return False
        for col in expected.columns:
            if not _scalar_values_match(exp_row[col], act_row[col]):
                return False
    return True


def shadow_status(error: BaseException | None, matched: bool = False) -> str:
    if error is None:
        return "match" if matched else "mismatch"
    if isinstance(error, RustQueryUnsupported):
        return "unsupported"
    if isinstance(error, RustQueryResourceError):
        return "resource"
    if isinstance(error, (RustQueryEvaluationError, UnknownFieldError)):
        return "mismatch"
    return "error"


def log_shadow_status(status: str) -> None:
    _logger.warning("dataviz_query_runtime_shadow status=%s", status)
