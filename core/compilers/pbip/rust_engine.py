from __future__ import annotations

import base64
import gzip
import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from datetime import date, datetime
from decimal import Decimal
from enum import StrEnum
from pathlib import Path
from typing import Any

from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import Expression, SemanticModel

ENGINE_ENV = "DATAVIZ_PBIP_EXPORT_ENGINE"
BINARY_ENV = "DATAVIZ_PBIP_RUST_EXPORTER_PATH"
PROTOCOL = "dataviz.pbip_export.v1"
DEFAULT_TIMEOUT_SECONDS = 120.0
DEFAULT_MAX_INPUT_BYTES = 64 * 1024 * 1024
DEFAULT_MAX_OUTPUT_BYTES = 128 * 1024 * 1024
MAX_EXPR_DEPTH = 48
MAX_EXPR_VISITS = 16_384
MAX_ENTITIES = 512
MAX_DATASETS = 1_024
MAX_FIELDS_PER_ENTITY = 2_048
MAX_RELATIONSHIPS = 4_096
MAX_RLS_INTENTS = 2_048
MAX_ROWS_PER_DATASET = 500_000
MAX_TOTAL_ROWS = 1_000_000
MAX_METRICS = 4_096
MAX_PARAMETERS = 1_024
MAX_FILTERS = 2_048
MAX_CROSS_FILTERS = 4_096
MAX_PAGES = 256
MAX_VISUALS_PER_PAGE = 512
MAX_BINDINGS_PER_VISUAL = 2_048
MAX_FILTER_VALUES = 65_536
MAX_ALLOWED_VALUES = 65_536
_MAX_SCALAR_DEPTH = 64
_MAX_SCALAR_NODES = 262_144
MAX_REPORTED_PATHS = 16
_READ_CHUNK_BYTES = 64 * 1024
_REAP_SECONDS = 5.0
_ERROR_CODES = frozenset({"input_limit", "output_limit", "bounds", "invalid_input", "unsupported"})
_BASE64_PAYLOAD_RE = re.compile(r'Binary\.FromText\("([^"]+)", BinaryEncoding\.Base64\)')

logger = logging.getLogger("core.compilers.pbip.rust_engine")


class _TraversalBudget:
    __slots__ = ("limit", "count")

    def __init__(self, limit: int) -> None:
        self.limit = limit
        self.count = 0

    def consume(self) -> None:
        self.count += 1
        if self.count > self.limit:
            raise RustExportFailed("bounds", "traversal node budget exceeded")


class ExportEngine(StrEnum):
    PYTHON = "python"
    SHADOW = "shadow"
    RUST = "rust"


class RustExporterUnavailable(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(f"Rust PBIP exporter is not available: {code}")
        self.code = code


class RustExportFailed(RuntimeError):
    def __init__(self, code: str, detail: str = "") -> None:
        message = (
            f"Rust PBIP exporter failed ({code}): {detail}"
            if detail
            else f"Rust PBIP exporter failed: {code}"
        )
        super().__init__(message)
        self.code = code
        self.detail = detail


@dataclass(frozen=True)
class ExportOutcome:
    mode: ExportEngine
    engine: str
    status: str
    reason: str | None = None
    differences: int = 0
    paths: tuple[str, ...] = field(default_factory=tuple)

    def as_log(self) -> dict[str, Any]:
        return {
            "mode": self.mode.value,
            "engine": self.engine,
            "status": self.status,
            "reason": self.reason,
            "differences": self.differences,
            "paths": list(self.paths),
        }


def configured_engine() -> ExportEngine:
    raw = os.environ.get(ENGINE_ENV, "").strip().lower()
    if not raw:
        return ExportEngine.PYTHON
    try:
        return ExportEngine(raw)
    except ValueError as exc:
        raise ValueError(f"{ENGINE_ENV} must be one of python, shadow or rust") from exc


def binary_configured() -> bool:
    return bool(os.environ.get(BINARY_ENV, "").strip())


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    if not raw:
        raise RustExporterUnavailable("binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise RustExporterUnavailable("binary_path_not_absolute")
    if not path.is_file():
        raise RustExporterUnavailable("binary_missing")
    return path


def _child_environment() -> dict[str, str]:
    keys = ("SYSTEMROOT", "WINDIR") if os.name == "nt" else ()
    return {k: os.environ[k] for k in keys if k in os.environ}


def run_bounded(
    command: Sequence[str],
    *,
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
    input_bytes: bytes | None = None,
) -> bytes:
    creationflags = subprocess.CREATE_NO_WINDOW if os.name == "nt" and hasattr(subprocess, "CREATE_NO_WINDOW") else 0
    try:
        process = subprocess.Popen(
            list(command),
            stdin=subprocess.DEVNULL if input_bytes is None else subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=_child_environment(),
            close_fds=True,
            creationflags=creationflags,
        )
    except OSError as exc:
        raise RustExportFailed("spawn_failed") from exc

    chunks: list[bytes] = []
    overflow = threading.Event()
    stdout = process.stdout
    stdin = process.stdin
    if stdout is None or (input_bytes is not None and stdin is None):
        process.kill()
        process.wait(timeout=_REAP_SECONDS)
        raise RustExportFailed("spawn_failed")

    def feed() -> None:
        if stdin is None or input_bytes is None:
            return
        try:
            view = memoryview(input_bytes)
            while view:
                written = stdin.write(view)
                if written is None or written <= 0:
                    break
                view = view[written:]
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

    writer = threading.Thread(target=feed, name="pbip-rust-export-stdin", daemon=True)

    def drain() -> None:
        size = 0
        try:
            while block := stdout.read(_READ_CHUNK_BYTES):
                size += len(block)
                if size > max_output_bytes:
                    overflow.set()
                    process.kill()
                    return
                chunks.append(block)
        except (OSError, ValueError):
            return

    reader = threading.Thread(target=drain, name="pbip-rust-export-stdout", daemon=True)
    deadline = time.monotonic() + timeout_seconds
    reader.start()
    writer.start()
    try:
        reader.join(timeout_seconds)
        if reader.is_alive():
            raise RustExportFailed("timeout")
        if overflow.is_set():
            raise RustExportFailed("output_limit")
        try:
            returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.0))
        except subprocess.TimeoutExpired as exc:
            raise RustExportFailed("timeout") from exc
        if returncode != 0:
            raise RustExportFailed("exit_status")
        return b"".join(chunks)
    finally:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=_REAP_SECONDS)
        except subprocess.TimeoutExpired:
            logger.error("pbip_rust_export_reap_timeout")
        writer.join(_REAP_SECONDS)
        reader.join(_REAP_SECONDS)
        if not reader.is_alive():
            stdout.close()


def _json_scalar(
    value: Any,
    *,
    preserve_nonfinite: bool,
    _depth: int = 0,
    _budget: _TraversalBudget | None = None,
) -> Any:
    if _budget is None:
        _budget = _TraversalBudget(_MAX_SCALAR_NODES)
    if _depth > _MAX_SCALAR_DEPTH:
        raise RustExportFailed("bounds", "scalar depth budget exceeded")
    _budget.consume()
    if isinstance(value, bool):
        return value
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        if not math.isfinite(value):
            if not preserve_nonfinite:
                return None
            if math.isnan(value):
                return {"$nonfinite": "nan"}
            return {"$nonfinite": "inf" if value > 0 else "-inf"}
        return value
    if value is None or isinstance(value, str):
        return value
    if isinstance(value, (date, datetime)):
        return value.isoformat()
    if isinstance(value, Decimal):
        fval = float(value)
        return _json_scalar(
            fval,
            preserve_nonfinite=preserve_nonfinite,
            _depth=_depth + 1,
            _budget=_budget,
        )
    if isinstance(value, bytes):
        return base64.b64encode(value).decode("ascii")
    if isinstance(value, (list, tuple)):
        return [
            _json_scalar(
                item,
                preserve_nonfinite=preserve_nonfinite,
                _depth=_depth + 1,
                _budget=_budget,
            )
            for item in value
        ]
    if isinstance(value, Mapping):
        return {
            str(k): _json_scalar(
                v,
                preserve_nonfinite=preserve_nonfinite,
                _depth=_depth + 1,
                _budget=_budget,
            )
            for k, v in value.items()
        }
    isoformat = getattr(value, "isoformat", None)
    if callable(isoformat):
        return str(isoformat())
    return str(value)


def _serialize_expression(
    expr: Expression,
    *,
    _depth: int = 0,
    _expr_budget: _TraversalBudget | None = None,
    _scalar_budget: _TraversalBudget | None = None,
) -> dict[str, Any]:
    if _expr_budget is None:
        _expr_budget = _TraversalBudget(MAX_EXPR_VISITS)
    if _scalar_budget is None:
        _scalar_budget = _TraversalBudget(_MAX_SCALAR_NODES)
    if _depth > MAX_EXPR_DEPTH:
        raise RustExportFailed("bounds", "expression depth budget exceeded")
    _expr_budget.consume()
    val = expr.value
    if expr.kind == "lookup_map" and isinstance(val, Mapping):
        if any(type(k) is not str for k in val):
            encoded_value: Any = {
                "__typed_entries__": [
                    [
                        _json_scalar(k, preserve_nonfinite=True, _budget=_scalar_budget),
                        _json_scalar(v, preserve_nonfinite=True, _budget=_scalar_budget),
                    ]
                    for k, v in val.items()
                ]
            }
        else:
            encoded_value = {
                k: _json_scalar(v, preserve_nonfinite=True, _budget=_scalar_budget)
                for k, v in val.items()
            }
    elif expr.kind == "window" and isinstance(val, Mapping):
        encoded_value = _json_scalar(val, preserve_nonfinite=True, _budget=_scalar_budget)
    else:
        encoded_value = _json_scalar(val, preserve_nonfinite=True, _budget=_scalar_budget)
    data_type = expr.data_type.value if hasattr(expr.data_type, "value") else str(expr.data_type)
    return {
        "kind": expr.kind,
        "value": encoded_value,
        "data_type": data_type,
        "name": expr.name,
        "entity": expr.entity,
        "op": expr.op,
        "distinct": expr.distinct,
        "children": [
            _serialize_expression(
                c,
                _depth=_depth + 1,
                _expr_budget=_expr_budget,
                _scalar_budget=_scalar_budget,
            )
            for c in expr.children
        ],
    }


def _serialize_model(model: SemanticModel) -> dict[str, Any]:
    if len(model.entities) > MAX_ENTITIES:
        raise RustExportFailed("bounds", "SemanticModel entities budget exceeded")
    if len(model.relationships) > MAX_RELATIONSHIPS:
        raise RustExportFailed("bounds", "SemanticModel relationships budget exceeded")
    if len(model.metrics) > MAX_METRICS:
        raise RustExportFailed("bounds", "SemanticModel metrics budget exceeded")
    if len(model.parameters) > MAX_PARAMETERS:
        raise RustExportFailed("bounds", "SemanticModel parameters budget exceeded")
    if len(model.filters) > MAX_FILTERS:
        raise RustExportFailed("bounds", "SemanticModel filters budget exceeded")
    if len(model.rls_intents) > MAX_RLS_INTENTS:
        raise RustExportFailed("bounds", "SemanticModel rls_intents budget exceeded")
    entities_payload: list[dict[str, Any]] = []
    for entity in model.entities:
        if len(entity.fields) > MAX_FIELDS_PER_ENTITY:
            raise RustExportFailed("bounds", "Entity fields budget exceeded")
        entities_payload.append(
            {
                "name": entity.name,
                "description": entity.description,
                "hidden": entity.hidden,
                "grain": (
                    {"fields": list(entity.grain.fields), "description": entity.grain.description}
                    if entity.grain is not None
                    else None
                ),
                "fields": [
                    {
                        "name": f.name,
                        "data_type": f.data_type.value if hasattr(f.data_type, "value") else str(f.data_type),
                        "is_key": f.is_key,
                        "nullable": f.nullable,
                        "hidden": f.hidden,
                        "description": f.description,
                        "source_column": f.source_column,
                        "expression": (
                            _serialize_expression(f.expression)
                            if f.expression is not None
                            else None
                        ),
                    }
                    for f in entity.fields
                ],
            }
        )
    params_payload: list[dict[str, Any]] = []
    for p in model.parameters:
        if len(p.allowed_values) > MAX_ALLOWED_VALUES:
            raise RustExportFailed("bounds", "Parameter allowed_values budget exceeded")
        params_payload.append(
            {
                "name": p.name,
                "data_type": p.data_type.value if hasattr(p.data_type, "value") else str(p.data_type),
                "is_set": p.is_set,
                "default_value": _json_scalar(p.default_value, preserve_nonfinite=True),
                "allowed_values": [
                    _json_scalar(v, preserve_nonfinite=True) for v in p.allowed_values
                ],
                "expression": (
                    _serialize_expression(p.expression) if p.expression is not None else None
                ),
                "description": p.description,
            }
        )
    filters_payload: list[dict[str, Any]] = []
    for flt in model.filters:
        if len(flt.values) > MAX_FILTER_VALUES:
            raise RustExportFailed("bounds", "Filter values budget exceeded")
        filters_payload.append(
            {
                "name": flt.name,
                "target": _serialize_expression(flt.target),
                "operator": flt.operator,
                "values": [_json_scalar(v, preserve_nonfinite=True) for v in flt.values],
                "applies_to": list(flt.applies_to),
                "description": flt.description,
                "viewer_hidden": flt.viewer_hidden,
                "viewer_locked": flt.viewer_locked,
            }
        )
    return {
        "schema_version": model.schema_version,
        "name": model.name,
        "description": model.description,
        "entities": entities_payload,
        "relationships": [
            {
                "name": rel.name,
                "from_entity": rel.from_entity,
                "from_fields": list(rel.from_fields),
                "to_entity": rel.to_entity,
                "to_fields": list(rel.to_fields),
                "cardinality": rel.cardinality,
                "cross_filter": rel.cross_filter,
                "active": rel.active,
                "description": rel.description,
                "join_key_mode": rel.join_key_mode,
            }
            for rel in model.relationships
        ],
        "metrics": [
            {
                "name": m.name,
                "expression": _serialize_expression(m.expression),
                "entity": m.entity,
                "data_type": m.data_type.value if hasattr(m.data_type, "value") else str(m.data_type),
                "format_string": m.format_string,
                "description": m.description,
                "hidden": m.hidden,
            }
            for m in model.metrics
        ],
        "parameters": params_payload,
        "filters": filters_payload,
        "rls_intents": [
            {
                "name": r.name,
                "entity": r.entity,
                "expression": _serialize_expression(r.expression),
                "roles": list(r.roles),
                "description": r.description,
            }
            for r in model.rls_intents
        ],
    }


def _serialize_datasets(datasets: Mapping[str, Dataset]) -> dict[str, Any]:
    if len(datasets) > MAX_DATASETS:
        raise RustExportFailed("bounds", "datasets budget exceeded")
    out: dict[str, Any] = {}
    total_rows = 0
    for key, ds in datasets.items():
        if len(ds.columns) > MAX_FIELDS_PER_ENTITY:
            raise RustExportFailed("bounds", "dataset columns budget exceeded")
        if len(ds.rows) > MAX_ROWS_PER_DATASET:
            raise RustExportFailed("bounds", "dataset row budget exceeded")
        total_rows += len(ds.rows)
        if total_rows > MAX_TOTAL_ROWS:
            raise RustExportFailed("bounds", "total row budget exceeded")
        out[str(key)] = {
            "name": ds.name,
            "columns": list(ds.columns),
            "rows": [
                {col: _json_scalar(row.get(col), preserve_nonfinite=False) for col in ds.columns}
                for row in ds.rows
            ],
        }
    return out


def encode_build_request(
    *,
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    origin: str,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    display_name: str | None,
    relationship_strategy: str,
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES,
) -> bytes:
    pres_payload: Any = None
    if presentation is not None:
        if len(presentation.pages) > MAX_PAGES:
            raise RustExportFailed("bounds", "presentation page budget exceeded")
        for page in presentation.pages:
            if len(page.visuals) > MAX_VISUALS_PER_PAGE:
                raise RustExportFailed("bounds", "visuals per page budget exceeded")
            for visual in page.visuals:
                if len(visual.bindings) > MAX_BINDINGS_PER_VISUAL:
                    raise RustExportFailed("bounds", "visual bindings budget exceeded")
        pres_payload = _json_scalar(presentation.to_dict(), preserve_nonfinite=True)

    inter_payload: Any = None
    if interaction is not None:
        if len(interaction.pages) > MAX_PAGES:
            raise RustExportFailed("bounds", "interaction page budget exceeded")
        if len(interaction.global_filters) > MAX_FILTERS:
            raise RustExportFailed("bounds", "interaction global_filters budget exceeded")
        for flt in interaction.global_filters:
            if len(flt.values) > MAX_FILTER_VALUES:
                raise RustExportFailed("bounds", "filter values budget exceeded")
        for inter_page in interaction.pages:
            if len(inter_page.filters) > MAX_FILTERS:
                raise RustExportFailed("bounds", "page filters budget exceeded")
            if len(inter_page.cross_filters) > MAX_CROSS_FILTERS:
                raise RustExportFailed("bounds", "page cross_filters budget exceeded")
            for flt in inter_page.filters:
                if len(flt.values) > MAX_FILTER_VALUES:
                    raise RustExportFailed("bounds", "filter values budget exceeded")
        inter_payload = _json_scalar(interaction.to_dict(), preserve_nonfinite=True)

    payload: dict[str, Any] = {
        "protocol": PROTOCOL,
        "operation": "build_project",
        "origin": origin,
        "display_name": display_name,
        "relationship_strategy": relationship_strategy,
        "model": _serialize_model(model),
        "datasets": _serialize_datasets(datasets),
        "presentation": pres_payload,
        "interaction": inter_payload,
    }
    return _encode_json_bounded(payload, max_input_bytes=max_input_bytes)


def encode_expression_request(
    expr: Expression,
    *,
    default_entity: str = "",
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES,
) -> bytes:
    payload = {
        "protocol": PROTOCOL,
        "operation": "expression_to_dax",
        "expression": _serialize_expression(expr),
        "default_entity": default_entity,
    }
    return _encode_json_bounded(payload, max_input_bytes=max_input_bytes)


def _encode_json_bounded(payload: Mapping[str, Any], *, max_input_bytes: int) -> bytes:
    try:
        buf = bytearray()
        encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
        for chunk in encoder.iterencode(payload):
            encoded = chunk.encode("utf-8")
            if len(buf) + len(encoded) > max_input_bytes:
                raise RustExportFailed("input_limit", "input byte budget exceeded")
            buf.extend(encoded)
        return bytes(buf)
    except RustExportFailed:
        raise
    except (TypeError, ValueError, UnicodeError, RecursionError) as exc:
        raise RustExportFailed("invalid_input", str(exc)) from exc


def parse_build_response(output: bytes, project_factory: Callable[[Mapping[str, Any]], Any]) -> Any:
    envelope = _decode_envelope(output)
    status = envelope.get("status")
    if status == "error":
        _raise_envelope_error(envelope)
    if status != "ok" or set(envelope) != {"protocol", "status", "project"}:
        raise RustExportFailed("protocol", "unexpected ok envelope keys")
    project_raw = envelope["project"]
    if not isinstance(project_raw, dict):
        raise RustExportFailed("protocol", "project must be an object")
    try:
        return project_factory(project_raw)
    except (TypeError, ValueError, KeyError, RecursionError) as exc:
        raise RustExportFailed("invalid_project", str(exc)) from exc


def parse_expression_response(output: bytes) -> tuple[str, list[str]]:
    envelope = _decode_envelope(output)
    status = envelope.get("status")
    if status == "error":
        _raise_envelope_error(envelope)
    if status != "ok" or set(envelope) != {"protocol", "status", "dax", "notes"}:
        raise RustExportFailed("protocol", "unexpected expression envelope keys")
    dax = envelope["dax"]
    notes = envelope["notes"]
    if not isinstance(dax, str) or not isinstance(notes, list) or not all(
        isinstance(n, str) for n in notes
    ):
        raise RustExportFailed("protocol", "invalid expression response payload")
    return dax, list(notes)


def _reject_nonfinite_constant(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant not allowed: {token!r}")


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, value in pairs:
        if key in out:
            raise ValueError(f"duplicate JSON object key: {key!r}")
        out[key] = value
    return out


def _decode_envelope(output: bytes) -> dict[str, Any]:
    try:
        envelope = json.loads(
            output,
            parse_constant=_reject_nonfinite_constant,
            object_pairs_hook=_reject_duplicate_keys,
        )
    except (ValueError, UnicodeDecodeError, RecursionError) as exc:
        raise RustExportFailed("malformed_output") from exc
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustExportFailed("protocol", "missing or mismatched protocol")
    return envelope


def _raise_envelope_error(envelope: Mapping[str, Any]) -> None:
    expected_keys = {"protocol", "status", "code", "message", "value_error"}
    if set(envelope) != expected_keys:
        raise RustExportFailed("protocol", "unexpected error envelope keys")
    code = envelope.get("code")
    message = envelope.get("message")
    value_error = envelope.get("value_error")
    if code not in _ERROR_CODES or not isinstance(message, str) or not isinstance(value_error, bool):
        raise RustExportFailed("protocol", "invalid error envelope fields")
    if code == "invalid_input" and value_error:
        raise ValueError(message)
    raise RustExportFailed(str(code), message)


def build_project_with_rust(
    binary: Path,
    *,
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    origin: str,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    display_name: str | None,
    relationship_strategy: str,
    project_factory: Callable[[Mapping[str, Any]], Any],
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES,
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
) -> Any:
    request_bytes = encode_build_request(
        model=model,
        datasets=datasets,
        origin=origin,
        presentation=presentation,
        interaction=interaction,
        display_name=display_name,
        relationship_strategy=relationship_strategy,
        max_input_bytes=max_input_bytes,
    )
    output = run_bounded(
        [str(binary)],
        timeout_seconds=timeout_seconds,
        max_output_bytes=max_output_bytes,
        input_bytes=request_bytes,
    )
    return parse_build_response(output, project_factory)


def expression_to_dax_with_rust(
    binary: Path,
    expr: Expression,
    *,
    default_entity: str = "",
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES,
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
) -> tuple[str, list[str]]:
    request_bytes = encode_expression_request(
        expr,
        default_entity=default_entity,
        max_input_bytes=max_input_bytes,
    )
    output = run_bounded(
        [str(binary)],
        timeout_seconds=timeout_seconds,
        max_output_bytes=max_output_bytes,
        input_bytes=request_bytes,
    )
    return parse_expression_response(output)


def _normalize_tmdl_gzip(content: str) -> str:
    def _replace(match: re.Match[str]) -> str:
        raw = gzip.decompress(base64.b64decode(match.group(1)))
        return f'Binary.FromText("<decompressed:{raw.decode("utf-8")}>", BinaryEncoding.Base64)'

    return _BASE64_PAYLOAD_RE.sub(_replace, content)


def compare_projects(
    expected: Any,
    actual: Any,
    *,
    normalize_gzip: bool = True,
) -> tuple[int, tuple[str, ...]]:
    diffs: list[str] = []
    for attr in ("schema_version", "display_name", "origin", "source_model"):
        if getattr(expected, attr) != getattr(actual, attr):
            diffs.append(f"project/{attr}")
    if expected.approximations != actual.approximations:
        if len(expected.approximations) != len(actual.approximations):
            diffs.append("project/approximations/length")
        else:
            for idx, (left, right) in enumerate(zip(expected.approximations, actual.approximations)):
                if left != right:
                    diffs.append(f"project/approximations/{idx}")
                    if len(diffs) >= MAX_REPORTED_PATHS:
                        break
    exp_files = {f.relative_path: f for f in expected.files}
    act_files = {f.relative_path: f for f in actual.files}
    if expected.file_paths != actual.file_paths:
        missing = sorted(exp_files.keys() - act_files.keys())
        extra = sorted(act_files.keys() - exp_files.keys())
        if missing:
            diffs.extend(f"files/missing/{p}" for p in missing[:MAX_REPORTED_PATHS])
        if extra:
            diffs.extend(f"files/extra/{p}" for p in extra[:MAX_REPORTED_PATHS])
        if not missing and not extra:
            diffs.append("files/order")
    for path in expected.file_paths:
        if len(diffs) >= MAX_REPORTED_PATHS:
            break
        ef = exp_files.get(path)
        af = act_files.get(path)
        if ef is None or af is None:
            continue
        if ef.kind != af.kind:
            diffs.append(f"files/{path}/kind")
            continue
        if ef.content != af.content:
            if normalize_gzip and ef.kind == "tmdl":
                try:
                    if _normalize_tmdl_gzip(ef.content) == _normalize_tmdl_gzip(af.content):
                        continue
                except (ValueError, OSError, UnicodeDecodeError):
                    pass
            diffs.append(f"files/{path}/content")
    limited = tuple(diffs[:MAX_REPORTED_PATHS])
    return len(diffs), limited


def dispatch_build_project(
    *,
    python_fn: Callable[[], Any],
    project_factory: Callable[[Mapping[str, Any]], Any],
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    origin: str,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    display_name: str | None,
    relationship_strategy: str,
) -> tuple[Any, ExportOutcome]:
    mode = configured_engine()
    if mode is ExportEngine.PYTHON:
        project = python_fn()
        outcome = ExportOutcome(mode, "python", "selected")
        return project, outcome
    if mode is ExportEngine.RUST:
        binary = configured_binary()
        project = build_project_with_rust(
            binary,
            model=model,
            datasets=datasets,
            origin=origin,
            presentation=presentation,
            interaction=interaction,
            display_name=display_name,
            relationship_strategy=relationship_strategy,
            project_factory=project_factory,
        )
        outcome = ExportOutcome(mode, "rust", "selected")
        logger.info(
            "pbip_export_engine mode=%s engine=%s status=%s",
            outcome.mode.value,
            outcome.engine,
            outcome.status,
            extra={"pbip_export": outcome.as_log()},
        )
        return project, outcome

    authoritative = python_fn()
    if not binary_configured():
        outcome = ExportOutcome(mode, "python", "skipped", "binary_not_configured")
        return authoritative, outcome
    try:
        binary = configured_binary()
        rust_project = build_project_with_rust(
            binary,
            model=model,
            datasets=datasets,
            origin=origin,
            presentation=presentation,
            interaction=interaction,
            display_name=display_name,
            relationship_strategy=relationship_strategy,
            project_factory=project_factory,
        )
    except (RustExporterUnavailable, RustExportFailed) as exc:
        outcome = ExportOutcome(mode, "python", "error", exc.code)
    except Exception as exc:
        logger.error("pbip_export_shadow_internal_error type=%s", type(exc).__name__)
        outcome = ExportOutcome(mode, "python", "error", "internal")
    else:
        count, paths = compare_projects(authoritative, rust_project, normalize_gzip=True)
        if count == 0:
            outcome = ExportOutcome(mode, "python", "match")
        else:
            outcome = ExportOutcome(mode, "python", "mismatch", None, count, paths)
    logger.info(
        "pbip_export_engine mode=%s engine=%s status=%s reason=%s differences=%d",
        outcome.mode.value,
        outcome.engine,
        outcome.status,
        outcome.reason,
        outcome.differences,
        extra={"pbip_export": outcome.as_log()},
    )
    return authoritative, outcome


__all__ = [
    "BINARY_ENV",
    "DEFAULT_MAX_INPUT_BYTES",
    "DEFAULT_MAX_OUTPUT_BYTES",
    "DEFAULT_TIMEOUT_SECONDS",
    "ENGINE_ENV",
    "ExportEngine",
    "ExportOutcome",
    "PROTOCOL",
    "RustExportFailed",
    "RustExporterUnavailable",
    "binary_configured",
    "build_project_with_rust",
    "compare_projects",
    "configured_binary",
    "configured_engine",
    "dispatch_build_project",
    "encode_build_request",
    "encode_expression_request",
    "expression_to_dax_with_rust",
    "parse_build_response",
    "parse_expression_response",
    "run_bounded",
]
