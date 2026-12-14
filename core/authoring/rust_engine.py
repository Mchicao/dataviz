from __future__ import annotations

import json
import logging
import math
import os
import subprocess
import threading
from collections.abc import Callable
from dataclasses import asdict, replace
from pathlib import Path
from typing import Any, TypeVar

from core.authoring.diff import Change, SemanticDiff
from core.authoring.interaction_operations import InteractionOperation
from core.authoring.operations import Operation
from core.authoring.presentation_operations import (
    PresentationOperation,
    _preserve_page_query_guards,
    _preserve_visual_query_guard,
)
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PagePresentation, PresentationIR, VisualPresentation
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel

MODE_ENV = "DATAVIZ_SEMANTIC_AUTHORING_MODE"
BINARY_ENV = "DATAVIZ_SEMANTIC_AUTHORING_BINARY"
PROTOCOL = "dataviz.semantic_authoring.v1"
MODES = frozenset({"python", "shadow", "rust"})
MAX_INPUT_BYTES = 32 * 1024 * 1024
MAX_OUTPUT_BYTES = 64 * 1024 * 1024
MAX_OPERATIONS = 4096
MAX_MESSAGE_CHARS = 65_536
TIMEOUT_SECONDS = 20.0
SHADOW_CONCURRENCY = 4
_READ_CHUNK_BYTES = 65_536
_REAP_SECONDS = 5.0
_TARGETS = ("entity", "metric", "parameter", "filter", "relationship", "rls_intent")
_SECTIONS = {
    "entity": "entities",
    "metric": "metrics",
    "parameter": "parameters",
    "filter": "filters",
    "relationship": "relationships",
    "rls_intent": "rls_intents",
}
_MODEL_KEYS = frozenset({"schema_version", "name", "description", *_SECTIONS.values()})
_CHANGE_KINDS = ("added", "removed", "changed")
_REJECTION_CODES = frozenset(
    {
        "duplicate_identity",
        "missing_identity",
        "opaque_guard",
        "cycle",
        "model_invariant",
        "presentation_invariant",
        "interaction_invariant",
        "coherence",
        "missing_document",
    }
)
_TYPE_REJECTION_CODES = frozenset({"coherence_type"})
_ENGINE_STATUSES = frozenset({"invalid", "bounds"})
_COUNT_KEYS = ("pages", "visuals", "bindings", "interaction_pages", "global_filters")

logger = logging.getLogger("core.authoring.rust_engine")
_shadow_slots = threading.BoundedSemaphore(SHADOW_CONCURRENCY)

T = TypeVar("T")


class SemanticAuthoringRejected(ValueError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


class SemanticAuthoringTypeRejected(TypeError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


class SemanticAuthoringEngineError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(f"Rust semantic authoring engine failed: {code}")
        self.code = code


def configured_mode() -> str:
    mode = os.environ.get(MODE_ENV, "").strip().lower() or "python"
    if mode not in MODES:
        raise SemanticAuthoringEngineError("invalid_mode")
    return mode


def native_enabled() -> bool:
    return configured_mode() == "rust"


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    if not raw:
        raise SemanticAuthoringEngineError("binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise SemanticAuthoringEngineError("binary_path_not_absolute")
    if os.name == "nt" and path.suffix.lower() != ".exe":
        raise SemanticAuthoringEngineError("binary_not_executable")
    if not path.is_file():
        raise SemanticAuthoringEngineError("binary_missing")
    return path


def _child_environment() -> dict[str, str]:
    root = os.environ.get("SYSTEMROOT")
    return {"SYSTEMROOT": root} if os.name == "nt" and root else {}


def _invoke(binary: Path, payload: bytes) -> bytes:
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=_child_environment(),
            shell=False,
            close_fds=True,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise SemanticAuthoringEngineError("spawn_failed") from exc
    stdin, stdout = process.stdin, process.stdout
    if stdin is None or stdout is None:
        process.kill()
        process.wait(timeout=_REAP_SECONDS)
        raise SemanticAuthoringEngineError("spawn_failed")
    limit = MAX_OUTPUT_BYTES
    chunks: list[bytes] = []
    overflow = threading.Event()

    def feed() -> None:
        try:
            stdin.write(payload)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

    def drain() -> None:
        size = 0
        try:
            while block := stdout.read(_READ_CHUNK_BYTES):
                size += len(block)
                if size > limit:
                    overflow.set()
                    process.kill()
                    return
                chunks.append(block)
        except (OSError, ValueError):
            return

    writer = threading.Thread(target=feed, name="semantic-authoring-stdin", daemon=True)
    reader = threading.Thread(target=drain, name="semantic-authoring-stdout", daemon=True)
    reader.start()
    writer.start()
    try:
        reader.join(TIMEOUT_SECONDS)
        if reader.is_alive():
            raise SemanticAuthoringEngineError("timeout")
        if overflow.is_set():
            raise SemanticAuthoringEngineError("output_limit")
        try:
            returncode = process.wait(timeout=_REAP_SECONDS)
        except subprocess.TimeoutExpired as exc:
            raise SemanticAuthoringEngineError("timeout") from exc
        if returncode != 0:
            raise SemanticAuthoringEngineError("exit_status")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(timeout=_REAP_SECONDS)
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdout.close()
    return b"".join(chunks)


def _encode(request: dict[str, Any]) -> bytes:
    encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    encoded = bytearray()
    try:
        for chunk in encoder.iterencode(request):
            encoded += chunk.encode("utf-8")
            if len(encoded) > MAX_INPUT_BYTES:
                raise SemanticAuthoringEngineError("input_limit")
    except (TypeError, ValueError, UnicodeError, RecursionError) as exc:
        raise SemanticAuthoringEngineError("unsupported_input") from exc
    return bytes(encoded)


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise SemanticAuthoringEngineError("duplicate_key")
    return result


def _reject_constant(_token: str) -> Any:
    raise SemanticAuthoringEngineError("nonfinite_number")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise SemanticAuthoringEngineError("nonfinite_number")
    return value


def _call(
    request: dict[str, Any], keys: frozenset[str], *, binary: os.PathLike[str] | None = None
) -> dict[str, Any]:
    payload = _encode({"protocol": PROTOCOL, **request})
    response = _invoke(Path(binary) if binary is not None else configured_binary(), payload)
    try:
        result = json.loads(
            response,
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except (ValueError, UnicodeError, RecursionError) as exc:
        raise SemanticAuthoringEngineError("invalid_response") from exc
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise SemanticAuthoringEngineError("invalid_response")
    status = result.get("status")
    if status == "ok" and set(result) == {"protocol", "status", *keys}:
        return result
    if status == "ok" or set(result) != {"protocol", "status", "code", "message"}:
        raise SemanticAuthoringEngineError("invalid_response")
    code, message = result["code"], result["message"]
    if not isinstance(code, str) or not isinstance(message, str) or len(message) > MAX_MESSAGE_CHARS:
        raise SemanticAuthoringEngineError("invalid_response")
    if status == "rejected" and code in _REJECTION_CODES:
        raise SemanticAuthoringRejected(code, message)
    if status == "rejected" and code in _TYPE_REJECTION_CODES:
        raise SemanticAuthoringTypeRejected(code, message)
    if status in _ENGINE_STATUSES and code.isidentifier() and len(code) <= 64:
        raise SemanticAuthoringEngineError(code)
    raise SemanticAuthoringEngineError("invalid_response")


def _canonical(value: Any) -> str:
    try:
        return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    except (TypeError, ValueError, RecursionError) as exc:
        raise SemanticAuthoringEngineError("unsupported_input") from exc


def _unverified() -> SemanticAuthoringEngineError:
    return SemanticAuthoringEngineError("unverified_response")


def _expected_sections(model: SemanticModel, ops: list[Operation]) -> dict[str, dict[str, Any]]:
    sections: dict[str, dict[str, Any]] = {
        target: {item.name: item for item in getattr(model, _SECTIONS[target])} for target in _TARGETS
    }
    for op in ops:
        section = sections[op.target]
        if op.kind == "remove":
            section.pop(op.name, None)
        else:
            section[op.name] = op.payload
    return sections


def _verified_model(native: Any, model: SemanticModel, ops: list[Operation]) -> SemanticModel:
    if not isinstance(native, dict) or set(native) != _MODEL_KEYS:
        raise _unverified()
    if (native["schema_version"] != MODEL_SCHEMA_VERSION or native["name"] != model.name
            or native["description"] != model.description):
        raise _unverified()
    expected = _expected_sections(model, ops)
    try:
        rebuilt = SemanticModel(
            schema_version=model.schema_version,
            name=model.name,
            description=model.description,
            entities=list(expected["entity"].values()),
            relationships=list(expected["relationship"].values()),
            metrics=list(expected["metric"].values()),
            parameters=list(expected["parameter"].values()),
            filters=list(expected["filter"].values()),
            rls_intents=list(expected["rls_intent"].values()),
        )
        rebuilt_dict = rebuilt.to_dict()
    except (TypeError, ValueError) as exc:
        raise _unverified() from exc
    for target in _TARGETS:
        section = _SECTIONS[target]
        items = native[section]
        wanted = rebuilt_dict[section]
        if not isinstance(items, list) or len(items) != len(wanted):
            raise _unverified()
        for item, expected_item in zip(items, wanted, strict=True):
            if not isinstance(item, dict) or item.get("name") != expected_item.get("name"):
                raise _unverified()
            if _canonical(item) != _canonical(expected_item):
                raise _unverified()
    return rebuilt


def _same_semantic_value(left: Any, right: Any) -> bool:
    if isinstance(left, bool) or isinstance(right, bool):
        return type(left) is type(right) and left == right
    if isinstance(left, dict) and isinstance(right, dict):
        return left.keys() == right.keys() and all(
            _same_semantic_value(value, right[key]) for key, value in left.items()
        )
    if isinstance(left, (list, tuple)) and isinstance(right, (list, tuple)):
        return len(left) == len(right) and all(
            _same_semantic_value(a, b) for a, b in zip(left, right, strict=True)
        )
    return left == right


def _verified_diff(native: Any, before: SemanticModel, after: SemanticModel) -> SemanticDiff:
    if not isinstance(native, list):
        raise _unverified()
    claimed: set[tuple[str, str]] = set()
    for entry in native:
        if (not isinstance(entry, dict) or set(entry) != {"target", "name", "kind"}
                or entry["target"] not in _SECTIONS or entry["kind"] not in _CHANGE_KINDS
                or not isinstance(entry["name"], str)):
            raise _unverified()
        identity = (entry["target"], entry["name"])
        if identity in claimed:
            raise _unverified()
        claimed.add(identity)
    changes: list[Change] = []
    for target in _TARGETS:
        a = {item.name: item for item in getattr(before, _SECTIONS[target])}
        b = {item.name: item for item in getattr(after, _SECTIONS[target])}
        changes.extend(Change(target, name, "added", after=b[name]) for name in b if name not in a)
        changes.extend(Change(target, name, "removed", before=a[name]) for name in a if name not in b)
        changes.extend(
            Change(target, name, "changed", before=a[name], after=b[name])
            for name in a if name in b and not _same_semantic_value(asdict(a[name]), asdict(b[name]))
        )
    if [(c.target, c.name, c.kind) for c in changes] != [
        (entry["target"], entry["name"], entry["kind"]) for entry in native
    ]:
        raise _unverified()
    return SemanticDiff(tuple(changes))


def _encoded_operations(ops: Any, kind: type) -> list[dict[str, object]]:
    if not isinstance(ops, (list, tuple)) or not all(isinstance(op, kind) for op in ops):
        raise SemanticAuthoringEngineError("unsupported_input")
    if len(ops) > MAX_OPERATIONS:
        raise SemanticAuthoringEngineError("operations")
    try:
        return [op.to_dict() for op in ops]
    except (TypeError, ValueError, RecursionError) as exc:
        raise SemanticAuthoringEngineError("unsupported_input") from exc


def _document_dict(document: Any, kind: type) -> dict[str, Any]:
    if not isinstance(document, kind):
        raise SemanticAuthoringEngineError("unsupported_input")
    try:
        return document.to_dict()
    except (TypeError, ValueError, RecursionError) as exc:
        raise SemanticAuthoringEngineError("unsupported_input") from exc


def materialize(model: SemanticModel, ops: list[Operation]) -> SemanticModel:
    encoded = _encoded_operations(ops, Operation)
    result = _call(
        {"operation": "materialize", "model": _document_dict(model, SemanticModel), "ops": encoded},
        frozenset({"model"}),
    )
    return _verified_model(result["model"], model, ops)


def diff(before: SemanticModel, after: SemanticModel) -> SemanticDiff:
    result = _call(
        {
            "operation": "diff",
            "before": _document_dict(before, SemanticModel),
            "after": _document_dict(after, SemanticModel),
        },
        frozenset({"changes"}),
    )
    return _verified_diff(result["changes"], before, after)


def preview(model: SemanticModel, ops: list[Operation]) -> SemanticDiff:
    encoded = _encoded_operations(ops, Operation)
    result = _call(
        {"operation": "preview", "model": _document_dict(model, SemanticModel), "ops": encoded},
        frozenset({"model", "changes"}),
    )
    after = _verified_model(result["model"], model, ops)
    return _verified_diff(result["changes"], model, after)


def _apply_identity(section: dict[str, Any], order: list[str], kind: str, name: str, payload: Any) -> None:
    if (kind == "add") == (name in section):
        raise _unverified()
    if kind == "remove":
        del section[name]
        order.remove(name)
        return
    if kind == "add":
        order.append(name)
    section[name] = payload


def _indexed(items: tuple[Any, ...], key: str) -> tuple[dict[str, Any], list[str]]:
    section = {getattr(item, key): item for item in items}
    if len(section) != len(items):
        raise _unverified()
    return section, list(section)


def _expected_presentation(
    presentation: PresentationIR, operations: list[PresentationOperation]
) -> PresentationIR:
    pages, order = _indexed(presentation.pages, "page_id")
    for operation in operations:
        if operation.target == "page":
            payload = operation.payload
            if operation.kind == "update" and operation.name in pages:
                assert isinstance(payload, PagePresentation)
                payload = _preserve_page_query_guards(pages[operation.name], payload)
            _apply_identity(pages, order, operation.kind, operation.name, payload)
            continue
        page = pages.get(operation.page_id or "")
        if page is None:
            raise _unverified()
        visuals, visual_order = _indexed(page.visuals, "visual_id")
        payload = operation.payload
        if operation.kind == "update" and operation.name in visuals:
            assert isinstance(payload, VisualPresentation)
            payload = _preserve_visual_query_guard(visuals[operation.name], payload)
        _apply_identity(visuals, visual_order, operation.kind, operation.name, payload)
        pages[page.page_id] = replace(page, visuals=tuple(visuals[key] for key in visual_order))
    return replace(presentation, pages=tuple(pages[key] for key in order))


def _expected_interactions(
    interaction: InteractionIR, operations: list[InteractionOperation]
) -> InteractionIR:
    pages, page_order = _indexed(interaction.pages, "page_id")
    filters, filter_order = _indexed(interaction.global_filters, "filter_id")
    for operation in operations:
        if operation.target == "page":
            _apply_identity(pages, page_order, operation.kind, operation.name, operation.payload)
        else:
            _apply_identity(filters, filter_order, operation.kind, operation.name, operation.payload)
    return replace(
        interaction,
        global_filters=tuple(filters[key] for key in filter_order),
        pages=tuple(pages[key] for key in page_order),
    )


def _verified_document(native: Any, expected: PresentationIR | InteractionIR) -> None:
    try:
        expected.validate()
        wanted = expected.to_dict()
    except (TypeError, ValueError) as exc:
        raise _unverified() from exc
    if not isinstance(native, dict) or _canonical(native) != _canonical(wanted):
        raise _unverified()


def materialize_presentation(
    presentation: PresentationIR, operations: list[PresentationOperation]
) -> PresentationIR:
    encoded = _encoded_operations(operations, PresentationOperation)
    result = _call(
        {
            "operation": "materialize_presentation",
            "presentation": _document_dict(presentation, PresentationIR),
            "ops": encoded,
        },
        frozenset({"presentation"}),
    )
    expected = _expected_presentation(presentation, operations)
    _verified_document(result["presentation"], expected)
    return expected


def materialize_interactions(
    interaction: InteractionIR, operations: list[InteractionOperation]
) -> InteractionIR:
    encoded = _encoded_operations(operations, InteractionOperation)
    result = _call(
        {
            "operation": "materialize_interactions",
            "interaction": _document_dict(interaction, InteractionIR),
            "ops": encoded,
        },
        frozenset({"interaction"}),
    )
    expected = _expected_interactions(interaction, operations)
    _verified_document(result["interaction"], expected)
    return expected


def _coherence_counts(
    presentation: PresentationIR | None, interaction: InteractionIR | None
) -> dict[str, int]:
    pages = presentation.pages if presentation is not None else ()
    visuals = [visual for page in pages for visual in page.visuals]
    return {
        "pages": len(pages),
        "visuals": len(visuals),
        "bindings": sum(len(visual.bindings) for visual in visuals),
        "interaction_pages": len(interaction.pages) if interaction is not None else 0,
        "global_filters": len(interaction.global_filters) if interaction is not None else 0,
    }


def _verified_counts(
    checked: Any, presentation: PresentationIR | None, interaction: InteractionIR | None
) -> None:
    if not isinstance(checked, dict) or set(checked) != set(_COUNT_KEYS):
        raise _unverified()
    if _canonical(checked) != _canonical(_coherence_counts(presentation, interaction)):
        raise _unverified()


def validate_coherence(
    semantic: SemanticModel,
    presentation: PresentationIR | None = None,
    interaction: InteractionIR | None = None,
) -> None:
    result = _call(
        {
            "operation": "coherence",
            "semantic": _document_dict(semantic, SemanticModel),
            "presentation": None if presentation is None else _document_dict(presentation, PresentationIR),
            "interaction": None if interaction is None else _document_dict(interaction, InteractionIR),
        },
        frozenset({"checked"}),
    )
    _verified_counts(result["checked"], presentation, interaction)


D = TypeVar("D", PresentationIR, InteractionIR)


def _verified_step(
    native: Any, base: D | None, operations: list[Any], expected: Callable[[D, list[Any]], D]
) -> D | None:
    if base is None:
        if native is not None or operations:
            raise _unverified()
        return None
    result = expected(base, operations) if operations else base
    _verified_document(native, result)
    return result


def materialize_batch(
    semantic: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    semantic_ops: list[Operation],
    presentation_ops: list[PresentationOperation],
    interaction_ops: list[InteractionOperation],
) -> tuple[SemanticModel, PresentationIR | None, InteractionIR | None]:
    if (
        item_count(semantic_ops) + item_count(presentation_ops) + item_count(interaction_ops)
        > MAX_OPERATIONS
    ):
        raise SemanticAuthoringEngineError("operations")
    result = _call(
        {
            "operation": "materialize_batch",
            "semantic": _document_dict(semantic, SemanticModel),
            "presentation": None
            if presentation is None
            else _document_dict(presentation, PresentationIR),
            "interaction": None
            if interaction is None
            else _document_dict(interaction, InteractionIR),
            "semantic_ops": _encoded_operations(semantic_ops, Operation),
            "presentation_ops": _encoded_operations(presentation_ops, PresentationOperation),
            "interaction_ops": _encoded_operations(interaction_ops, InteractionOperation),
        },
        frozenset({"semantic", "presentation", "interaction", "checked"}),
    )
    model = _verified_model(result["semantic"], semantic, semantic_ops)
    new_presentation = _verified_step(
        result["presentation"], presentation, presentation_ops, _expected_presentation
    )
    new_interaction = _verified_step(
        result["interaction"], interaction, interaction_ops, _expected_interactions
    )
    if new_presentation is None and new_interaction is None:
        if result["checked"] is not None:
            raise _unverified()
    else:
        _verified_counts(result["checked"], new_presentation, new_interaction)
    return model, new_presentation, new_interaction


def model_fingerprint(value: Any) -> str:
    return _canonical(value.to_dict())


def diff_fingerprint(value: Any) -> list[tuple[str, str, str]]:
    return [(change.target, change.name, change.kind) for change in value.changes]


def no_fingerprint(_value: Any) -> None:
    return None


def _same_failure(oracle: Exception, native: Exception) -> bool:
    if isinstance(oracle, TypeError) != isinstance(native, TypeError):
        return False
    if not isinstance(oracle, (ValueError, TypeError)):
        return False
    expected, observed = str(oracle), str(native)
    cycle = "Cyclic expression dependency"
    if expected.startswith(cycle):
        return observed.startswith(cycle)
    return expected == observed


def _report(operation: str, outcome: str, oracle: str, native: str, code: str | None, items: int) -> None:
    logger.info(
        "semantic_authoring_shadow",
        extra={
            "semantic_authoring_shadow": {
                "operation": operation,
                "outcome": outcome,
                "oracle": oracle,
                "native": native,
                "code": code,
                "items": items,
            }
        },
    )


def _compare(
    operation: str,
    failure: Exception | None,
    value: Any,
    native: Callable[[], Any],
    fingerprint: Callable[[Any], Any],
    items: int,
) -> None:
    oracle = "ok" if failure is None else "error"
    if not _shadow_slots.acquire(blocking=False):
        _report(operation, "capacity", oracle, "skipped", None, items)
        return
    try:
        try:
            observed = native()
        except (SemanticAuthoringRejected, SemanticAuthoringTypeRejected) as rejected:
            same = failure is not None and _same_failure(failure, rejected)
            _report(operation, "match" if same else "mismatch", oracle, "rejected", rejected.code, items)
            return
        except SemanticAuthoringEngineError as error:
            _report(operation, "engine_error", oracle, "error", error.code, items)
            return
        same = failure is None and fingerprint(value) == fingerprint(observed)
        _report(operation, "match" if same else "mismatch", oracle, "ok", None, items)
    except Exception:
        _report(operation, "engine_error", oracle, "error", "comparison_failed", items)
    finally:
        _shadow_slots.release()


def shadowed(
    operation: str,
    oracle: Callable[[], T],
    native: Callable[[], Any],
    fingerprint: Callable[[Any], Any],
    items: int,
) -> T:
    try:
        value = oracle()
    except Exception as failure:
        _compare(operation, failure, None, native, fingerprint, items)
        raise
    _compare(operation, None, value, native, fingerprint, items)
    return value


def dispatch(
    operation: str,
    oracle: Callable[[], T],
    native: Callable[[], T],
    fingerprint: Callable[[Any], Any],
    items: int,
) -> T:
    mode = configured_mode()
    if mode == "rust":
        return native()
    if mode == "shadow":
        return shadowed(operation, oracle, native, fingerprint, items)
    return oracle()


def item_count(ops: object) -> int:
    return len(ops) if isinstance(ops, (list, tuple)) else 0


__all__ = [
    "BINARY_ENV",
    "MODES",
    "MODE_ENV",
    "PROTOCOL",
    "SemanticAuthoringEngineError",
    "SemanticAuthoringRejected",
    "SemanticAuthoringTypeRejected",
    "configured_binary",
    "configured_mode",
    "diff",
    "dispatch",
    "materialize",
    "materialize_batch",
    "materialize_interactions",
    "materialize_presentation",
    "native_enabled",
    "preview",
    "shadowed",
    "validate_coherence",
]
