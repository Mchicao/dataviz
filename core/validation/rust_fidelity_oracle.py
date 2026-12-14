from __future__ import annotations

import json
import logging
import math
import os
import stat
import subprocess
import threading
import time
from collections.abc import Mapping
from dataclasses import fields, is_dataclass
from enum import Enum
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.contracts.capabilities import (
    SCHEMA_VERSION as CAPABILITIES_SCHEMA_VERSION,
)
from core.contracts.capabilities import (
    CapabilityVerdict,
    EvidenceRef,
    ReasonCode,
    SupportLevel,
)
from core.contracts.fidelity import SCHEMA_VERSION as FIDELITY_SCHEMA_VERSION
from core.contracts.fidelity import FidelityReport
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.provenance import sanitize_relative_path
from core.contracts.semantic_ir import SemanticModel

if TYPE_CHECKING:
    from core.validation.fidelity_oracle import (
        FidelityOracle,
        ForecastAssessment,
        ValueCheck,
    )

PROTOCOL = "dataviz.fidelity_oracle.v1"
MODE_ENV = "DATAVIZ_FIDELITY_ORACLE_MODE"
BINARY_ENV = "DATAVIZ_FIDELITY_ORACLE_BINARY"
MAX_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_NODES = 200_000
MAX_DEPTH = 64
MAX_STRING = 16_384
MAX_FILES = 4_096
MAX_ITEMS = 8_192
TIMEOUT_SECONDS = 10.0

_NATIVE_FILTER_OPS = frozenset(
    {
        "eq",
        "ne",
        "gt",
        "gte",
        "lt",
        "lte",
        "in",
        "not_in",
        "between",
        "is_null",
        "is_not_null",
        "contains",
        "not_contains",
        "starts_with",
        "equals",
        "not_equals",
        "greater_than",
        "less_than",
        "not_starts_with",
    }
)

_NATIVE_INTENTS = frozenset(
    {
        "bar",
        "column",
        "line",
        "area",
        "scatter",
        "pie",
        "donut",
        "treemap",
        "map",
        "table",
        "pivot_matrix",
        "waterfall",
        "slicer_filter",
        "text_box",
        "image",
    }
)

_PATH_EVIDENCE_KINDS = frozenset(
    {"screenshot", "structural_audit", "test_output", "log", "calculation_trace"}
)

_logger = logging.getLogger(__name__)


class RustFidelityOracleError(ValueError):
    pass


def dispatch(
    oracle: FidelityOracle,
    model: SemanticModel,
    project: Any,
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
    mode = os.environ.get(MODE_ENV, "python")
    if mode == "python":
        return oracle._assess_python(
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
    if mode not in {"shadow", "rust"}:
        raise RustFidelityOracleError("Fidelity oracle mode must be python, shadow or rust.")
    if mode == "shadow":
        try:
            original = oracle._assess_python(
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
        except Exception:
            _logger.info("rust_fidelity_oracle status=python_error")
            raise
        try:
            native = assess_native(
                oracle,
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
            status = "match" if _equal(native.to_dict(), original.to_dict()) else "mismatch"
        except Exception:
            status = "rejected"
        _logger.info("rust_fidelity_oracle status=%s", status)
        return original
    return assess_native(
        oracle,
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


def _bounded(root: Any, *, max_str: int = MAX_STRING) -> None:
    count = 0
    size = 0
    active: set[int] = set()
    stack: list[tuple[int, Any, int]] = [(0, root, 0)]
    while stack:
        phase, node, depth = stack.pop()
        if phase == 1:
            active.discard(id(node))
            continue
        count += 1
        if count > MAX_NODES or depth > MAX_DEPTH:
            raise RustFidelityOracleError("Fidelity oracle structural budget exceeded.")
        if isinstance(node, Enum):
            stack.append((0, node.value, depth + 1))
        elif node is None or type(node) is bool:
            size += 8
        elif type(node) is int:
            if node.bit_length() > 3398:
                raise RustFidelityOracleError("Fidelity oracle integer budget exceeded.")
            size += len(str(node)) + 1
        elif type(node) is float:
            if not math.isfinite(node):
                raise RustFidelityOracleError("Fidelity oracle scalar must be finite.")
            size += 32
        elif isinstance(node, str):
            if len(node) > max_str:
                raise RustFidelityOracleError("Fidelity oracle string budget exceeded.")
            try:
                encoded = node.encode("utf-8")
            except UnicodeError:
                raise RustFidelityOracleError(
                    "Fidelity oracle string encoding is unsupported."
                ) from None
            if len(encoded) > max_str:
                raise RustFidelityOracleError("Fidelity oracle string budget exceeded.")
            size += len(encoded) + 2
        elif is_dataclass(node) and not isinstance(node, type):
            nid = id(node)
            if nid in active:
                raise RustFidelityOracleError("Fidelity oracle input contains a reference cycle.")
            active.add(nid)
            stack.append((1, node, depth))
            for item in reversed(fields(node)):
                stack.append((0, getattr(node, item.name), depth + 1))
        elif isinstance(node, Mapping):
            nid = id(node)
            if nid in active:
                raise RustFidelityOracleError("Fidelity oracle input contains a reference cycle.")
            if len(node) > MAX_NODES - count:
                raise RustFidelityOracleError("Fidelity oracle mapping budget exceeded.")
            active.add(nid)
            stack.append((1, node, depth))
            for key, item in reversed(list(node.items())):
                if not isinstance(key, str) and type(key) not in {int, float, bool}:
                    raise RustFidelityOracleError(
                        "Fidelity oracle keys must be scalar identifiers."
                    )
                stack.append((0, item, depth + 1))
                stack.append((0, key, depth + 1))
        elif isinstance(node, (list, tuple)):
            nid = id(node)
            if nid in active:
                raise RustFidelityOracleError("Fidelity oracle input contains a reference cycle.")
            if len(node) > MAX_NODES - count:
                raise RustFidelityOracleError("Fidelity oracle collection budget exceeded.")
            active.add(nid)
            stack.append((1, node, depth))
            for item in reversed(node):
                stack.append((0, item, depth + 1))
        else:
            raise RustFidelityOracleError("Fidelity oracle value type is unsupported.")
        if size > MAX_BYTES or count * 256 + size * 8 > 128 * 1024 * 1024:
            raise RustFidelityOracleError("Fidelity oracle memory budget exceeded.")


def _check_num(value: Any, label: str) -> int | float:
    if type(value) is bool or not isinstance(value, (int, float)):
        raise RustFidelityOracleError(f"Fidelity oracle {label} must be numeric.")
    if type(value) is float and not math.isfinite(value):
        raise RustFidelityOracleError(f"Fidelity oracle {label} must be finite.")
    if type(value) is int and value.bit_length() > 3398:
        raise RustFidelityOracleError(f"Fidelity oracle {label} exceeds integer bound.")
    return value


def _op_str(op: Any) -> str:
    return str(op.value) if isinstance(op, Enum) else str(op)


def _request(
    oracle: FidelityOracle,
    model: SemanticModel,
    project: Any,
    *,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    value_checks: tuple[ValueCheck, ...],
    forecasts: tuple[ForecastAssessment, ...],
    accepted: bool,
    evidence: tuple[EvidenceRef, ...],
    reviewed_by: str,
    notes: str,
) -> bytes:
    if not isinstance(model, SemanticModel):
        raise TypeError("model must be a SemanticModel")
    if presentation is not None and not isinstance(presentation, PresentationIR):
        raise TypeError("presentation must be a PresentationIR or None")
    if interaction is not None and not isinstance(interaction, InteractionIR):
        raise TypeError("interaction must be an InteractionIR or None")
    if not hasattr(project, "files"):
        raise TypeError("project must provide files")
    _bounded(
        (
            oracle.destination,
            oracle.origin,
            oracle.tolerances,
            model,
            presentation,
            interaction,
            value_checks,
            accepted,
            evidence,
            reviewed_by,
            notes,
        ),
        max_str=MAX_STRING,
    )
    _bounded(forecasts, max_str=MAX_STRING)
    files_raw = tuple(project.files)
    if len(files_raw) > MAX_FILES:
        raise RustFidelityOracleError("Fidelity oracle project file count exceeded.")
    files_payload: list[dict[str, str]] = []
    total_file_bytes = 0
    for f in files_raw:
        _bounded((f.relative_path, f.kind), max_str=MAX_STRING)
        _bounded(f.content, max_str=MAX_FILE_BYTES)
        if (
            not isinstance(f.relative_path, str)
            or not isinstance(f.kind, str)
            or not isinstance(f.content, str)
        ):
            raise RustFidelityOracleError("PBIPFile fields must be strings.")
        content_bytes = len(f.content.encode("utf-8"))
        if content_bytes > MAX_FILE_BYTES:
            raise RustFidelityOracleError("PBIPFile content budget exceeded.")
        total_file_bytes += content_bytes
        if total_file_bytes > MAX_BYTES:
            raise RustFidelityOracleError("Fidelity oracle project byte budget exceeded.")
        files_payload.append(
            {
                "relative_path": f.relative_path,
                "kind": f.kind,
                "content": f.content,
            }
        )

    tol = oracle.tolerances
    tolerances_payload = {
        "value_abs": _check_num(tol.value_abs, "tolerances.value_abs"),
        "value_rel": _check_num(tol.value_rel, "tolerances.value_rel"),
        "geometry_abs": _check_num(tol.geometry_abs, "tolerances.geometry_abs"),
        "confidence_native": _check_num(tol.confidence_native, "tolerances.confidence_native"),
        "confidence_extended": _check_num(
            tol.confidence_extended, "tolerances.confidence_extended"
        ),
        "confidence_approximate": _check_num(
            tol.confidence_approximate, "tolerances.confidence_approximate"
        ),
    }

    if (
        len(model.entities) > MAX_ITEMS
        or len(model.metrics) > MAX_ITEMS
        or len(model.relationships) > MAX_ITEMS
        or len(model.parameters) > MAX_ITEMS
        or len(model.filters) > MAX_ITEMS
    ):
        raise RustFidelityOracleError("Fidelity oracle model collection budget exceeded.")
    total_fields = sum(len(e.fields) for e in model.entities)
    if total_fields > MAX_ITEMS:
        raise RustFidelityOracleError("Fidelity oracle field budget exceeded.")

    model_payload = {
        "name": model.name,
        "entities": [
            {
                "name": e.name,
                "fields": [{"name": fld.name} for fld in e.fields],
            }
            for e in model.entities
        ],
        "metrics": [{"name": m.name} for m in model.metrics],
        "relationships": [
            {
                "name": r.name,
                "from_entity": r.from_entity,
                "to_entity": r.to_entity,
            }
            for r in model.relationships
        ],
        "parameters": [{"name": p.name} for p in model.parameters],
        "filters": [{"name": flt.name, "operator": _op_str(flt.operator)} for flt in model.filters],
    }

    pres_payload: dict[str, Any] | None = None
    if presentation is not None:
        if len(presentation.pages) > MAX_ITEMS:
            raise RustFidelityOracleError("Fidelity oracle presentation page budget exceeded.")
        pages_payload: list[dict[str, Any]] = []
        total_visuals = 0
        for page in presentation.pages:
            if len(page.visuals) > MAX_ITEMS:
                raise RustFidelityOracleError("Fidelity oracle visual budget exceeded.")
            total_visuals += len(page.visuals)
            if total_visuals > MAX_ITEMS:
                raise RustFidelityOracleError("Fidelity oracle visual budget exceeded.")
            visuals_payload: list[dict[str, Any]] = []
            for visual in page.visuals:
                if len(visual.bindings) > MAX_ITEMS:
                    raise RustFidelityOracleError("Fidelity oracle binding budget exceeded.")
                intent = (
                    str(visual.intent.value)
                    if hasattr(visual.intent, "value")
                    else str(visual.intent)
                )
                geom = visual.geometry
                visuals_payload.append(
                    {
                        "visual_id": visual.visual_id,
                        "intent": intent,
                        "title": visual.title,
                        "geometry": {
                            "x": _check_num(geom.x, "geometry.x"),
                            "y": _check_num(geom.y, "geometry.y"),
                            "width": _check_num(geom.width, "geometry.width"),
                            "height": _check_num(geom.height, "geometry.height"),
                        },
                        "bindings": [{"field_name": b.field_name} for b in visual.bindings],
                    }
                )
            pages_payload.append(
                {
                    "page_id": page.page_id,
                    "name": page.name,
                    "display_name": page.display_name,
                    "width": _check_num(page.width, "page.width"),
                    "height": _check_num(page.height, "page.height"),
                    "visuals": visuals_payload,
                }
            )
        pres_payload = {"pages": pages_payload}

    inter_payload: dict[str, Any] | None = None
    if interaction is not None:
        if len(interaction.global_filters) > MAX_ITEMS or len(interaction.pages) > MAX_ITEMS:
            raise RustFidelityOracleError("Fidelity oracle interaction budget exceeded.")
        inter_pages: list[dict[str, Any]] = []
        for ipage in interaction.pages:
            if len(ipage.filters) > MAX_ITEMS or len(ipage.cross_filters) > MAX_ITEMS:
                raise RustFidelityOracleError("Fidelity oracle page interaction budget exceeded.")
            cf_payload: list[dict[str, Any]] = []
            for cf in ipage.cross_filters:
                if len(cf.target_visual_ids) > MAX_ITEMS:
                    raise RustFidelityOracleError("Fidelity oracle cross-filter budget exceeded.")
                cf_payload.append(
                    {
                        "rule_id": cf.rule_id,
                        "source_visual_id": cf.source_visual_id,
                        "target_visual_ids": list(cf.target_visual_ids),
                        "behavior": _op_str(cf.behavior),
                        "bidirectional": bool(cf.bidirectional),
                    }
                )
            inter_pages.append(
                {
                    "page_id": ipage.page_id,
                    "filters": [
                        {"name": f.name, "operator": _op_str(f.operator)} for f in ipage.filters
                    ],
                    "cross_filters": cf_payload,
                }
            )
        inter_payload = {
            "global_filters": [
                {"name": gf.name, "operator": _op_str(gf.operator)}
                for gf in interaction.global_filters
            ],
            "pages": inter_pages,
        }

    if len(value_checks) > MAX_ITEMS or len(forecasts) > MAX_ITEMS or len(evidence) > MAX_ITEMS:
        raise RustFidelityOracleError("Fidelity oracle assessment list budget exceeded.")

    vc_payload = [
        {
            "name": vc.name,
            "expected": _check_num(vc.expected, "value_check.expected"),
            "actual": _check_num(vc.actual, "value_check.actual"),
            "source_id": vc.source_id,
            "element_kind": vc.element_kind,
        }
        for vc in value_checks
    ]

    fc_payload: list[dict[str, Any]] = []
    for fc in forecasts:
        algorithm = str(fc.metadata.get("algorithm", "unknown"))
        raw_limits = fc.metadata.get("limitations") or []
        limitations = [str(line).strip() for line in raw_limits if str(line).strip()]
        if len(limitations) > MAX_ITEMS:
            raise RustFidelityOracleError("Fidelity oracle forecast limitations budget exceeded.")
        fc_payload.append(
            {
                "name": str(fc.name),
                "source_id": str(fc.source_id),
                "trace_path": str(fc.trace_path),
                "algorithm": algorithm,
                "limitations": limitations,
            }
        )

    ev_payload = [
        {
            "kind": ev.kind,
            "locator": ev.locator,
            "description": ev.description,
        }
        for ev in evidence
    ]

    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "destination": oracle.destination,
        "origin": oracle.origin,
        "tolerances": tolerances_payload,
        "model": model_payload,
        "project": {"files": files_payload},
        "presentation": pres_payload,
        "interaction": inter_payload,
        "value_checks": vc_payload,
        "forecasts": fc_payload,
        "accepted": bool(accepted),
        "evidence": ev_payload,
        "reviewed_by": reviewed_by,
        "notes": notes,
    }

    escapes: dict[str, str] = {}

    def collect_escapes(value: Any, *, is_tmdl_content: bool = False) -> None:
        if isinstance(value, str):
            if is_tmdl_content:
                return
            for ch in value:
                if not ch.isprintable() and ch not in escapes:
                    escapes[ch] = repr(ch)[1:-1]
        elif isinstance(value, dict):
            tmdl_file = is_tmdl_content or value.get("kind") == "tmdl"
            for key, item in value.items():
                collect_escapes(key, is_tmdl_content=False)
                collect_escapes(item, is_tmdl_content=(tmdl_file and key == "content"))
        elif isinstance(value, (list, tuple)):
            for item in value:
                collect_escapes(item, is_tmdl_content=is_tmdl_content)

    collect_escapes(request)
    if len(escapes) > MAX_ITEMS:
        raise RustFidelityOracleError("Fidelity oracle escape table budget exceeded.")
    request["repr_escapes"] = escapes

    encoded = bytearray()
    for part in json.JSONEncoder(
        ensure_ascii=False, allow_nan=False, separators=(",", ":")
    ).iterencode(request):
        chunk = part.encode("utf-8")
        if len(encoded) + len(chunk) > MAX_BYTES:
            raise RustFidelityOracleError("Fidelity oracle serialized input budget exceeded.")
        encoded.extend(chunk)
    return bytes(encoded)


def _validated_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if not raw or "\x00" in raw:
        raise RustFidelityOracleError(
            "Fidelity oracle binary requires an absolute server-owned executable path."
        )
    binary = Path(raw)
    if not binary.is_absolute() or binary.is_symlink():
        raise RustFidelityOracleError(
            "Fidelity oracle binary requires an absolute non-symlink executable path."
        )
    try:
        st = binary.lstat()
    except OSError:
        raise RustFidelityOracleError(
            "Fidelity oracle binary requires an existing server-owned executable path."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustFidelityOracleError(
            "Fidelity oracle binary requires a regular non-symlink executable file."
        )
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise RustFidelityOracleError(
                "Fidelity oracle binary requires a .exe executable on Windows."
            )
    elif not os.access(binary, os.X_OK):
        raise RustFidelityOracleError("Fidelity oracle binary requires executable permissions.")
    return binary


def _invoke(payload: bytes) -> bytes:
    binary = _validated_binary()
    if len(payload) > MAX_BYTES:
        raise RustFidelityOracleError("Fidelity oracle serialized input budget exceeded.")
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    creationflags = (
        subprocess.CREATE_NO_WINDOW
        if os.name == "nt" and hasattr(subprocess, "CREATE_NO_WINDOW")
        else 0
    )
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            shell=False,
            env=environment,
            close_fds=True,
            bufsize=0,
            creationflags=creationflags,
        )
    except OSError:
        raise RustFidelityOracleError("Fidelity oracle native process could not start.") from None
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
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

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
                raise RustFidelityOracleError("Fidelity oracle native process exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise RustFidelityOracleError("Fidelity oracle native process failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        try:
            stdin.close()
        except (OSError, ValueError):
            pass
        try:
            stdout.close()
        except (OSError, ValueError):
            pass
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise RustFidelityOracleError("Fidelity oracle native response exceeded its budget.")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustFidelityOracleError("Fidelity oracle response has duplicate keys.")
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
            raise RustFidelityOracleError("Fidelity oracle response structural budget exceeded.")
    if quoted or depth:
        raise RustFidelityOracleError("Fidelity oracle response is malformed.")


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


def _expected_evidence_set(project: Any, kind: str) -> set[str]:
    paths: set[str] = set()
    for f in project.files:
        if f.kind == kind:
            try:
                paths.add(sanitize_relative_path(f.relative_path))
            except ValueError:
                pass
    return paths


def _verify(
    body: dict[str, Any],
    oracle: FidelityOracle,
    model: SemanticModel,
    project: Any,
    *,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    value_checks: tuple[ValueCheck, ...],
    forecasts: tuple[ForecastAssessment, ...],
    accepted: bool,
    evidence: tuple[EvidenceRef, ...],
    reviewed_by: str,
    notes: str,
) -> FidelityReport:
    report = FidelityReport.from_dict(body)
    if not _same(body, report.to_dict()):
        raise RustFidelityOracleError("Fidelity oracle response has noncanonical shapes.")
    expected_desc = (
        f"Fidelity oracle assessment of {model.name!r} against destination {oracle.destination!r}"
    )
    if (
        report.schema_version != FIDELITY_SCHEMA_VERSION
        or report.profile.schema_version != CAPABILITIES_SCHEMA_VERSION
        or report.profile.destination != oracle.destination
        or report.profile.origin != oracle.origin
        or report.profile.description != expected_desc
        or report.accepted is not accepted
        or report.reviewed_by != reviewed_by
        or report.notes != notes
    ):
        raise RustFidelityOracleError("Fidelity oracle metadata does not match trusted inputs.")
    if len(report.evidence) != len(evidence) or any(
        actual.to_dict() != expected.to_dict()
        for actual, expected in zip(report.evidence, evidence, strict=True)
    ):
        raise RustFidelityOracleError("Fidelity oracle evidence does not match trusted inputs.")

    tmdl_paths = _expected_evidence_set(project, "tmdl")
    pbir_paths = _expected_evidence_set(project, "pbir_json")
    tol = oracle.tolerances
    verdicts = report.profile.verdicts
    cursor = 0

    def consume(element_kind: str, name: str, source_id: str) -> CapabilityVerdict:
        nonlocal cursor
        if cursor >= len(verdicts):
            raise RustFidelityOracleError("Fidelity oracle response dropped an expected verdict.")
        v = verdicts[cursor]
        cursor += 1
        if (
            v.element.element_kind != element_kind
            or v.element.name != name
            or v.element.source_id != source_id
            or v.destination != oracle.destination
        ):
            raise RustFidelityOracleError("Fidelity oracle verdict identity does not match source.")
        return v

    def check_evidence_paths(v: CapabilityVerdict, allowed: set[str]) -> None:
        for ev in v.evidence:
            if ev.kind in _PATH_EVIDENCE_KINDS and ev.locator not in allowed:
                raise RustFidelityOracleError(
                    "Fidelity oracle verdict cited unknown artifact path."
                )

    for entity in model.entities:
        ev = consume("datasource", entity.name, f"entity:{entity.name}")
        if ev.support_level is SupportLevel.UNSUPPORTED:
            if (
                ev.evidence
                or not ev.manual_review
                or ev.reason_code is not ReasonCode.NO_NATIVE_EQUIVALENT
            ):
                raise RustFidelityOracleError("Fidelity oracle missing-entity verdict is invalid.")
            continue
        if ev.support_level not in {SupportLevel.NATIVE, SupportLevel.EXTENDED}:
            raise RustFidelityOracleError("Fidelity oracle entity support level is invalid.")
        if len(ev.evidence) != 1:
            raise RustFidelityOracleError("Fidelity oracle present entity lacks evidence.")
        check_evidence_paths(ev, tmdl_paths)
        entity_locator = ev.evidence[0].locator
        for fld in entity.fields:
            fv = consume("layout", f"{entity.name}.{fld.name}", f"field:{entity.name}:{fld.name}")
            if fv.support_level not in {SupportLevel.NATIVE, SupportLevel.UNSUPPORTED}:
                raise RustFidelityOracleError("Fidelity oracle field support level is invalid.")
            if len(fv.evidence) != 1 or fv.evidence[0].locator != entity_locator:
                raise RustFidelityOracleError("Fidelity oracle field evidence mismatches table.")
            if fv.support_level is SupportLevel.UNSUPPORTED and not fv.manual_review:
                raise RustFidelityOracleError("Fidelity oracle missing field must require review.")

    for metric in model.metrics:
        mv = consume("calculated_field", metric.name, f"measure:{metric.name}")
        if mv.support_level not in {SupportLevel.NATIVE, SupportLevel.UNSUPPORTED}:
            raise RustFidelityOracleError("Fidelity oracle measure support level is invalid.")
        check_evidence_paths(mv, tmdl_paths)

    for rel in model.relationships:
        rv = consume("relationship", rel.name, f"relationship:{rel.name}")
        if rv.support_level not in {SupportLevel.NATIVE, SupportLevel.UNSUPPORTED}:
            raise RustFidelityOracleError("Fidelity oracle relationship support level is invalid.")
        check_evidence_paths(rv, tmdl_paths)

    for param in model.parameters:
        pv = consume("parameter", param.name, f"parameter:{param.name}")
        if (
            pv.support_level is not SupportLevel.APPROXIMATE
            or pv.reason_code is not ReasonCode.TARGET_LIMITATION
            or not pv.manual_review
            or pv.evidence
            or pv.confidence != tol.confidence_approximate
        ):
            raise RustFidelityOracleError("Fidelity oracle parameter verdict violates policy.")

    for flt in model.filters:
        flv = consume("filter", flt.name, f"filter:{flt.name}")
        check_evidence_paths(flv, pbir_paths)
        op_str = _op_str(flt.operator)
        if op_str not in _NATIVE_FILTER_OPS and flv.support_level is SupportLevel.NATIVE:
            raise RustFidelityOracleError("Fidelity oracle promoted non-native filter operator.")

    if presentation is not None:
        for page in presentation.pages:
            pv = consume("worksheet", page.name, f"page:{page.name}")
            if pv.support_level is SupportLevel.UNSUPPORTED:
                if pv.evidence or not pv.manual_review:
                    raise RustFidelityOracleError(
                        "Fidelity oracle missing-page verdict is invalid."
                    )
                continue
            if pv.support_level not in {SupportLevel.NATIVE, SupportLevel.APPROXIMATE}:
                raise RustFidelityOracleError("Fidelity oracle page support level is invalid.")
            if len(pv.evidence) != 1:
                raise RustFidelityOracleError("Fidelity oracle present page lacks evidence.")
            for visual in page.visuals:
                vv = consume(
                    "visual", visual.visual_id, f"visual:{page.page_id}:{visual.visual_id}"
                )
                intent = (
                    str(visual.intent.value)
                    if hasattr(visual.intent, "value")
                    else str(visual.intent)
                )
                if intent not in _NATIVE_INTENTS and vv.support_level is SupportLevel.NATIVE:
                    raise RustFidelityOracleError(
                        "Fidelity oracle promoted non-native visual intent."
                    )

    if interaction is not None:
        pres_pages = {p.page_id for p in presentation.pages} if presentation is not None else set()
        for gf in interaction.global_filters:
            gfv = consume("filter", gf.name, f"global_filter:{gf.name}")
            check_evidence_paths(gfv, pbir_paths)
            if (
                _op_str(gf.operator) not in _NATIVE_FILTER_OPS
                and gfv.support_level is SupportLevel.NATIVE
            ):
                raise RustFidelityOracleError("Fidelity oracle promoted non-native global filter.")
        for ipage in interaction.pages:
            for flt in ipage.filters:
                pfv = consume("filter", flt.name, f"page_filter:{ipage.page_id}:{flt.name}")
                if (
                    _op_str(flt.operator) not in _NATIVE_FILTER_OPS
                    and pfv.support_level is SupportLevel.NATIVE
                ):
                    raise RustFidelityOracleError(
                        "Fidelity oracle promoted non-native page filter."
                    )
            for cf in ipage.cross_filters:
                cfv = consume("layout", cf.rule_id, f"cross_filter:{ipage.page_id}:{cf.rule_id}")
                behavior = _op_str(cf.behavior)
                incomplete = (
                    ipage.page_id not in pres_pages
                    or behavior not in {"filter", "highlight", "none"}
                    or not cf.target_visual_ids
                )
                if incomplete and (
                    cfv.support_level is not SupportLevel.APPROXIMATE
                    or cfv.reason_code is not ReasonCode.NEEDS_MANUAL_VERIFICATION
                    or not cfv.manual_review
                ):
                    raise RustFidelityOracleError(
                        "Fidelity oracle promoted incomplete cross-filter."
                    )

    for vc in value_checks:
        vcv = consume(vc.element_kind, vc.name, vc.source_id)
        within = tol.value_within(vc.expected, vc.actual)
        expected_level = SupportLevel.APPROXIMATE if within else SupportLevel.UNSUPPORTED
        expected_code = (
            ReasonCode.NEEDS_MANUAL_VERIFICATION if within else ReasonCode.SEMANTIC_MISMATCH
        )
        expected_conf = tol.confidence_approximate if within else 0.1
        if (
            vcv.support_level is not expected_level
            or vcv.reason_code is not expected_code
            or vcv.confidence != expected_conf
            or not vcv.manual_review
            or vcv.evidence
        ):
            raise RustFidelityOracleError(
                "Fidelity oracle value check verdict violates tolerance policy."
            )

    for fc in forecasts:
        fcv = consume("calculation", fc.name, fc.source_id)
        if (
            fcv.support_level is not SupportLevel.APPROXIMATE
            or fcv.reason_code is not ReasonCode.NEEDS_MANUAL_VERIFICATION
            or not fcv.manual_review
            or fcv.confidence != tol.confidence_approximate
            or len(fcv.evidence) != 1
        ):
            raise RustFidelityOracleError("Fidelity oracle forecast verdict violates policy.")
        if fc.trace_path.strip():
            expected_locator = sanitize_relative_path(fc.trace_path)
            if (
                fcv.evidence[0].kind != "calculation_trace"
                or fcv.evidence[0].locator != expected_locator
            ):
                raise RustFidelityOracleError("Fidelity oracle forecast trace evidence mismatch.")
        elif (
            fcv.evidence[0].kind != "other"
            or fcv.evidence[0].locator != f"forecast_metadata:{fc.name}"
        ):
            raise RustFidelityOracleError("Fidelity oracle forecast metadata evidence mismatch.")

    if cursor != len(verdicts):
        raise RustFidelityOracleError(
            "Fidelity oracle response returned unexpected extra verdicts."
        )
    return report


def assess_native(
    oracle: FidelityOracle,
    model: SemanticModel,
    project: Any,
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
    payload = _request(
        oracle,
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
    try:
        raw = _invoke(payload)
        if len(raw) > MAX_BYTES:
            raise RustFidelityOracleError("Fidelity oracle output byte budget exceeded.")
        _response_preflight(raw)
        response = json.loads(
            raw,
            object_pairs_hook=_pairs,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
        _bounded(response, max_str=MAX_STRING)
        if (
            not isinstance(response, dict)
            or response.get("protocol") != PROTOCOL
            or not isinstance(response.get("status"), str)
        ):
            raise RustFidelityOracleError("Fidelity oracle native response envelope is invalid.")
        if response["status"] == "error":
            code = response.get("code")
            message = response.get("message")
            if code == "invalid_input" and isinstance(message, str) and message:
                raise RustFidelityOracleError(message)
            raise RustFidelityOracleError("Fidelity oracle native worker rejected the request.")
        if (
            set(response) != {"protocol", "status", "report"}
            or response["status"] != "ok"
            or not isinstance(response["report"], dict)
        ):
            raise RustFidelityOracleError("Fidelity oracle native response shape is invalid.")
        return _verify(
            response["report"],
            oracle,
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
    except RustFidelityOracleError:
        raise
    except (ValueError, TypeError, KeyError, RecursionError, UnicodeError):
        raise RustFidelityOracleError("Fidelity oracle native response is invalid.") from None
