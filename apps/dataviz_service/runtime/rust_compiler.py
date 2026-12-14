from __future__ import annotations

import json
import math
import os
import subprocess
import threading
from collections.abc import Mapping
from dataclasses import dataclass
from datetime import date, datetime, time
from decimal import Decimal
from pathlib import Path
from typing import Any

from apps.dataviz_service.runtime.query_planner import has_calculated_query_fields
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import SemanticModel

MAX_INPUT_BYTES = 1_048_576
MAX_OUTPUT_BYTES = 1_048_576
MAX_SCALAR_BYTES = 16_384
MAX_VISITS = 4096
MAX_DEPTH = 32


class RustCompilerError(RuntimeError):
    pass


class RustCompilerUnsupported(RustCompilerError):
    pass


@dataclass(frozen=True)
class RustCompilerConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = 2.0

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Query compiler mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 30:
            raise ValueError("Query compiler timeout must be within (0, 30] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Query compiler binary must be an absolute server-owned path.")

    @classmethod
    def from_environment(cls) -> RustCompilerConfig:
        binary = os.environ.get("DATAVIZ_QUERY_COMPILER_BINARY")
        return cls(mode=os.environ.get("DATAVIZ_QUERY_COMPILER_MODE", "python"),
                   binary=Path(binary) if binary else None)


@dataclass(frozen=True)
class QueryCompilation:
    projections: tuple[str, ...]
    output_names: tuple[str, ...]
    group_sql: str
    aggregates: bool
    filter_sql: str
    projection_params: tuple[Any, ...]
    filter_params: tuple[Any, ...]
    order_sql: str

    def parity_key(self) -> tuple[Any, ...]:
        return (self.projections, self.output_names, self.group_sql, self.aggregates,
                self.filter_sql, tuple(encode_scalar(value) for value in self.projection_params),
                tuple(encode_scalar(value) for value in self.filter_params), self.order_sql)


def _text(value: Any) -> str:
    if (not isinstance(value, str) or len(value) > MAX_SCALAR_BYTES
            or len(value.encode("utf-8")) > MAX_SCALAR_BYTES):
        raise RustCompilerUnsupported("Query compiler scalar budget or type is unsupported.")
    return value


def _response_text(value: Any, limit: int = MAX_OUTPUT_BYTES) -> str:
    if (not isinstance(value, str) or len(value) > limit
            or len(value.encode("utf-8")) > limit):
        raise RustCompilerError("Query compiler returned an invalid text value.")
    return value


def encode_scalar(value: Any) -> dict[str, Any]:
    if value is None:
        return {"type": "null"}
    if type(value) is bool:
        return {"type": "bool", "value": value}
    if type(value) is int:
        if not -(2**127) <= value < 2**127:
            raise RustCompilerUnsupported("Query compiler integer budget exceeded.")
        kind, raw = "int", str(value)
    elif type(value) is float:
        if not math.isfinite(value):
            raise RustCompilerUnsupported("Query compiler requires finite scalars.")
        kind, raw = "float", repr(value)
    elif isinstance(value, Decimal):
        exponent = value.as_tuple().exponent
        if (not value.is_finite() or len(value.as_tuple().digits) > 128
                or not isinstance(exponent, int) or abs(exponent) > 128):
            raise RustCompilerUnsupported("Query compiler decimal budget exceeded.")
        kind, raw = "decimal", str(value)
    elif type(value) is str:
        kind, raw = "string", value
    elif type(value) in {date, datetime, time}:
        kind, raw = type(value).__name__, value.isoformat()
    else:
        raise RustCompilerUnsupported("Query compiler scalar type is unsupported.")
    return {"type": kind, "value": _text(raw)}


def decode_scalar(value: Any) -> Any:
    if not isinstance(value, dict):
        raise RustCompilerError("Query compiler returned an invalid scalar.")
    kind = value.get("type")
    if kind == "null" and set(value) == {"type"}:
        return None
    if set(value) != {"type", "value"}:
        raise RustCompilerError("Query compiler returned an invalid scalar.")
    raw = value["value"]
    if kind == "bool" and type(raw) is bool:
        return raw
    try:
        if not isinstance(kind, str):
            raise ValueError
        raw = _text(raw)
        converters = {"int": int, "float": float, "decimal": Decimal, "string": str,
                      "date": date.fromisoformat, "datetime": datetime.fromisoformat,
                      "time": time.fromisoformat}
        result = converters[kind](raw)
        encode_scalar(result)
        return result
    except (KeyError, TypeError, ValueError, ArithmeticError, RustCompilerUnsupported) as exc:
        raise RustCompilerError("Query compiler returned an invalid scalar.") from exc


def compiler_request(query: QuerySpec, model: SemanticModel | None,
                     fields: Mapping[str, Any], dataset_name: str) -> bytes:
    if has_calculated_query_fields(query, model, dataset_name):
        raise RustCompilerUnsupported("Calculated fields require the semantic runtime.")
    visits = 0
    has_measures = False
    measure_names: set[str] = set()

    def expression(node: Any, depth: int = 0) -> dict[str, Any]:
        nonlocal visits, has_measures
        visits += 1
        if visits > MAX_VISITS or depth > MAX_DEPTH:
            raise RustCompilerUnsupported("Query compiler expression budget exceeded.")
        kind = _text(node.kind)
        has_measures |= kind == "measure_ref"
        if kind == "measure_ref":
            measure_names.add(_text(node.name))
        if kind not in {"literal", "field_ref", "measure_ref", "binary", "agg"}:
            raise RustCompilerUnsupported("Query compiler expression is unsupported.")
        if len(node.children) > 2:
            raise RustCompilerUnsupported("Query compiler expression arity is unsupported.")
        return {"kind": kind, "name": _text(node.name), "entity": _text(node.entity or ""),
                "op": _text(node.op), "value": encode_scalar(node.value),
                "children": [expression(child, depth + 1) for child in node.children]}

    if query.parameters or query.selections:
        raise RustCompilerUnsupported("Query compiler parameters or selections are unsupported.")
    if (len(query.select) > 256 or len(query.filters) > 256 or len(query.sort_by) > 256
            or len(query.group_by) > 256 or len(fields) > 2048):
        raise RustCompilerUnsupported("Query compiler collection budget exceeded.")
    selected = [{"expression": expression(item.expression), "alias": _text(item.alias)}
                for item in query.select]
    filters = []
    for predicate in query.filters:
        visits += len(predicate.values)
        if visits > MAX_VISITS:
            raise RustCompilerUnsupported("Query compiler operand budget exceeded.")
        physical = fields.get(predicate.expression.name)
        values = []
        for value in predicate.values:
            if physical is not None and physical.physical_type == "date" and isinstance(value, str):
                try:
                    value = date.fromisoformat(value)
                except ValueError as exc:
                    raise RustCompilerUnsupported("Query compiler date operand is invalid.") from exc
            elif physical is not None and physical.physical_type == "timestamp" and isinstance(value, str):
                try:
                    day = date.fromisoformat(value)
                except ValueError:
                    day = None
                if day is not None:
                    if physical.timezone is not None:
                        raise RustCompilerUnsupported("Query compiler date operand cannot filter aware timestamps.")
                    value = datetime(day.year, day.month, day.day)
            values.append(encode_scalar(value))
        filters.append({"op": _text(predicate.op), "expression": expression(predicate.expression),
                        "values": values})
    groups = [expression(node) for node in query.group_by]
    sorts = [{"expression": expression(key.expression), "direction": _text(key.direction)}
             for key in query.sort_by]
    metrics = {}
    if has_measures and model is not None:
        if len(model.metrics) > 512:
            raise RustCompilerUnsupported("Query compiler metric budget exceeded.")
        catalog = {_text(metric.name): metric.expression for metric in model.metrics}
        while pending_names := measure_names - metrics.keys():
            for name in pending_names:
                if name not in catalog:
                    raise RustCompilerUnsupported("Query compiler metric is unknown.")
                metrics[name] = expression(catalog[name])
    pending_expressions = [(item["expression"], 0) for item in selected]
    while pending_expressions:
        node, depth = pending_expressions.pop()
        visits += 1
        if visits > MAX_VISITS or depth > MAX_DEPTH:
            raise RustCompilerUnsupported("Query compiler expanded expression budget exceeded.")
        pending_expressions.extend((child, depth + 1) for child in node["children"])
        if node["kind"] == "measure_ref" and node["name"] in metrics:
            pending_expressions.append((metrics[node["name"]], depth + 1))
    if model is not None and model.rls_intents:
        pending = [(policy.expression, 0) for policy in model.rls_intents]
        while pending:
            node, depth = pending.pop()
            visits += 1
            if visits > MAX_VISITS or depth > MAX_DEPTH:
                raise RustCompilerUnsupported("Query compiler policy budget exceeded.")
            pending.extend((child, depth + 1) for child in node.children)
    request = {"protocol": 1, "dataset_name": _text(dataset_name),
               "fields": {_text(name): _text(field.physical_type) for name, field in fields.items()},
               "metrics": metrics, "query": {"select": selected, "filters": filters,
               "group_by": groups, "sort_by": sorts, "parameters": {}, "selections": []}}
    try:
        payload = bytearray()
        encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
        for chunk in encoder.iterencode(request):
            encoded = chunk.encode("utf-8")
            if len(payload) + len(encoded) > MAX_INPUT_BYTES:
                raise RustCompilerUnsupported("Query compiler input byte budget exceeded.")
            payload.extend(encoded)
    except (TypeError, ValueError, UnicodeError) as exc:
        raise RustCompilerUnsupported("Query compiler input is unsupported.") from exc
    return bytes(payload)


def _invoke(payload: bytes, config: RustCompilerConfig) -> bytes:
    binary = config.binary
    if binary is None or not binary.is_file() or (os.name == "nt" and binary.suffix.lower() != ".exe"):
        raise RustCompilerError("Query compiler server binary is unavailable.")
    if len(payload) > MAX_INPUT_BYTES:
        raise RustCompilerUnsupported("Query compiler input byte budget exceeded.")
    environment = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
                   if key in os.environ}
    output: list[bytes] = []
    try:
        process = subprocess.Popen([str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.DEVNULL, env=environment, shell=False, bufsize=0,
                                   creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    except OSError as exc:
        raise RustCompilerError("Query compiler could not start.") from exc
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
            stdin.close()

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, MAX_OUTPUT_BYTES + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > MAX_OUTPUT_BYTES:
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
        stdin.close()
        stdout.close()
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustCompilerError("Query compiler deadline exceeded.")
    if not output or len(output[0]) > MAX_OUTPUT_BYTES:
        raise RustCompilerError("Query compiler output byte budget exceeded.")
    if process.returncode != 0:
        raise RustCompilerError("Query compiler failed.")
    return output[0]


def compile_query(payload: bytes, config: RustCompilerConfig) -> QueryCompilation:
    response = _invoke(payload, config)
    try:
        result = json.loads(response)
        if not isinstance(result, dict) or type(result.get("protocol")) is not int or result["protocol"] != 1:
            raise ValueError
        status = result.get("status")
        if status == "unsupported":
            raise RustCompilerUnsupported("Rust query compiler does not support this query.")
        if status == "bounds":
            raise RustCompilerError("Rust query compiler budget exceeded.")
        if status == "invalid":
            raise RustCompilerError("Rust query compiler rejected invalid input.")
        if status != "ok":
            raise ValueError
        names = result["output_names"]
        projections = result["projections"]
        if (not isinstance(names, list) or not isinstance(projections, list)
                or not 0 < len(names) == len(projections) <= 256
                or len(set(names)) != len(names) or type(result["aggregates"]) is not bool):
            raise ValueError
        for key in ("projection_params", "filter_params"):
            if not isinstance(result[key], list) or len(result[key]) > MAX_VISITS:
                raise ValueError
        return QueryCompilation(
            projections=tuple(_response_text(value) for value in projections),
            output_names=tuple(_response_text(value, MAX_SCALAR_BYTES) for value in names),
            group_sql=_response_text(result["group_sql"]),
            aggregates=result["aggregates"], filter_sql=_response_text(result["filter_sql"]),
            projection_params=tuple(decode_scalar(value) for value in result["projection_params"]),
            filter_params=tuple(decode_scalar(value) for value in result["filter_params"]),
            order_sql=_response_text(result["order_sql"]))
    except RustCompilerUnsupported:
        raise
    except (KeyError, TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustCompilerError("Query compiler returned an invalid response.") from exc
