from __future__ import annotations

import json
import logging
import os
import re
from collections.abc import Callable
from enum import StrEnum
from pathlib import Path
from typing import Any

from core.contracts.connector import SCHEMA_VERSION as CONNECTOR_SCHEMA_VERSION
from core.contracts.source_ast import SourceNode
from core.importers.powerbi.rust_engine import RustImportFailed, run_bounded

MODE_ENV = "DATAVIZ_POWERBI_DIAGNOSIS_MODE"
BINARY_ENV = "DATAVIZ_POWERBI_DIAGNOSIS_BINARY"
PROTOCOL = "dataviz.powerbi_source_diagnosis.v1"
DEFAULT_TIMEOUT_SECONDS = 60.0
DEFAULT_MAX_OUTPUT_BYTES = 16 * 1024 * 1024
MAX_INPUT_BYTES = 8 * 1024 * 1024
MAX_NODES = 100_000
MAX_NODE_DEPTH = 128
MAX_ENTRIES = 100_000
_ERROR_CODES = frozenset({"malformed_input", "input_limit", "invalid_input"})
_NODE_KEYS = frozenset(
    {
        "node_id",
        "kind",
        "origin_kind",
        "origin_tag",
        "name",
        "attributes",
        "raw_payload",
        "children",
    }
)
_PARTITION_KEYS = frozenset(
    {
        "datasource",
        "element",
        "table",
        "kind",
        "requires_connection",
        "connection_functions",
        "native_query",
        "connection_ref",
        "connector_id",
        "connector_contract_version",
        "source_support",
        "connection_state",
        "manual_review_required",
        "manual_review_cause",
        "status",
        "cause",
    }
)
_DATA_SOURCE_TAGS = frozenset({"structured_data_source", "provider_data_source", "data_source"})
_STATUSES = frozenset({"pending_credentials", "declared"})
_CAUSES = frozenset({"credentials_not_available", "unsupported_source_type", None})
_SOURCE_SUPPORTS = frozenset({"recognized", "unsupported", "not_applicable"})
_CONNECTION_STATES = frozenset({"pending_connection", "declared", "unsupported"})
_SENSITIVE_QUERY_KEYS = frozenset(
    {
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "client_secret",
        "authorization",
        "sig",
        "sas_token",
        "signature",
    }
)
_SENSITIVE_QUERY_TOKEN_RE = re.compile(r"[?&;]([A-Za-z0-9_\-]+)=([^&\"'\s<>#]+)")
_CONNECTION_FUNCTION_RE = re.compile(r"^[A-Za-z][A-Za-z0-9.]*$")

logger = logging.getLogger("core.importers.powerbi.rust_source_diagnosis")


class DiagnosisMode(StrEnum):
    PYTHON = "python"
    SHADOW = "shadow"
    RUST = "rust"


class RustDiagnosisUnavailable(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(f"Rust Power BI source diagnosis is not available: {code}")
        self.code = code


class RustDiagnosisFailed(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(f"Rust Power BI source diagnosis failed: {code}")
        self.code = code


def configured_mode() -> DiagnosisMode:
    raw = os.environ.get(MODE_ENV, "").strip().lower()
    if not raw:
        return DiagnosisMode.PYTHON
    try:
        return DiagnosisMode(raw)
    except ValueError as exc:
        raise ValueError(f"{MODE_ENV} must be one of python, shadow or rust") from exc


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    if not raw:
        raise RustDiagnosisUnavailable("binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise RustDiagnosisUnavailable("binary_path_not_absolute")
    if path.is_symlink():
        raise RustDiagnosisUnavailable("binary_is_symlink")
    if not path.is_file():
        raise RustDiagnosisUnavailable("binary_missing")
    if os.name == "nt" and path.suffix.lower() != ".exe":
        raise RustDiagnosisUnavailable("binary_not_executable")
    return path


def _admit_node(node: Any, depth: int, counter: list[int]) -> None:
    counter[0] += 1
    if counter[0] > MAX_NODES or depth > MAX_NODE_DEPTH:
        raise RustDiagnosisFailed("input_limit")
    if not isinstance(node, dict) or not set(node) <= _NODE_KEYS:
        raise RustDiagnosisFailed("invalid_input")
    attributes = node.get("attributes", {})
    if not isinstance(attributes, dict):
        raise RustDiagnosisFailed("invalid_input")
    children = node.get("children", [])
    if not isinstance(children, list):
        raise RustDiagnosisFailed("invalid_input")
    for child in children:
        _admit_node(child, depth + 1, counter)


def _encode_request(payload: dict[str, Any]) -> bytes:
    try:
        data = json.dumps(
            payload, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode("utf-8")
    except (TypeError, ValueError) as exc:
        raise RustDiagnosisFailed("invalid_input") from exc
    if len(data) > MAX_INPUT_BYTES:
        raise RustDiagnosisFailed("input_limit")
    return data


def _reject_constant(name: str) -> None:
    raise ValueError(f"non-finite number in response: {name}")


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    keys = [key for key, _ in pairs]
    if len(keys) != len(set(keys)):
        raise ValueError("duplicate object keys in response")
    return dict(pairs)


def parse_response(output: bytes) -> list[dict[str, Any]]:
    try:
        envelope = json.loads(
            output.decode("utf-8"),
            parse_constant=_reject_constant,
            object_pairs_hook=_reject_duplicate_keys,
        )
    except (ValueError, UnicodeDecodeError, RecursionError) as exc:
        raise RustDiagnosisFailed("malformed_output") from exc
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustDiagnosisFailed("protocol")
    status = envelope.get("status")
    if status == "error":
        code = envelope.get("code")
        if code not in _ERROR_CODES or set(envelope) != {"protocol", "status", "code"}:
            raise RustDiagnosisFailed("protocol")
        raise RustDiagnosisFailed(str(code))
    if status != "ok" or set(envelope) != {"protocol", "status", "entries"}:
        raise RustDiagnosisFailed("protocol")
    entries = envelope["entries"]
    if not isinstance(entries, list) or len(entries) > MAX_ENTRIES:
        raise RustDiagnosisFailed("protocol")
    return entries


def _collect_identities(root: dict[str, Any]) -> set[tuple[str, str]]:
    identities: set[tuple[str, str]] = set()
    stack: list[tuple[dict[str, Any], int]] = [(root, 1)]
    visited: set[int] = set()
    while stack:
        node, depth = stack.pop()
        if id(node) in visited or depth > MAX_NODE_DEPTH:
            continue
        visited.add(id(node))
        if not isinstance(node, dict):
            continue
        origin_tag = str(node.get("origin_tag", ""))
        name = str(node.get("name", ""))
        attributes = node.get("attributes", {})
        if origin_tag == "partition":
            table = str(attributes.get("table", "")) if isinstance(attributes, dict) else ""
            identities.add(("partition", f"{table}/{name}"))
        elif origin_tag in _DATA_SOURCE_TAGS:
            identities.add((origin_tag, name))
        for child in node.get("children", []) or []:
            if isinstance(child, dict):
                stack.append((child, depth + 1))
    return identities


def _sensitive_tokens(root: dict[str, Any]) -> set[str]:
    tokens: set[str] = set()
    stack: list[tuple[dict[str, Any], int]] = [(root, 1)]
    visited: set[int] = set()
    while stack:
        node, depth = stack.pop()
        if id(node) in visited or depth > MAX_NODE_DEPTH:
            continue
        visited.add(id(node))
        if not isinstance(node, dict):
            continue
        attributes = node.get("attributes", {})
        if isinstance(attributes, dict):
            for value in attributes.values():
                if isinstance(value, str):
                    for match in _SENSITIVE_QUERY_TOKEN_RE.finditer(value):
                        if match.group(1).lower() in _SENSITIVE_QUERY_KEYS:
                            tokens.add(match.group(2))
        for child in node.get("children", []) or []:
            if isinstance(child, dict):
                stack.append((child, depth + 1))
    return {token for token in tokens if len(token) >= 4}


def _verify_entries(entries: list[dict[str, Any]], identities: set[tuple[str, str]]) -> None:
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != _PARTITION_KEYS:
            raise RustDiagnosisFailed("invalid_entries")
        if (str(entry["element"]), str(entry["datasource"])) not in identities:
            raise RustDiagnosisFailed("identity_mismatch")
        if entry["status"] not in _STATUSES or entry["cause"] not in _CAUSES:
            raise RustDiagnosisFailed("invalid_entries")
        if entry["source_support"] not in _SOURCE_SUPPORTS:
            raise RustDiagnosisFailed("invalid_entries")
        if entry["connection_state"] not in _CONNECTION_STATES:
            raise RustDiagnosisFailed("invalid_entries")
        if not isinstance(entry["requires_connection"], bool):
            raise RustDiagnosisFailed("invalid_entries")
        if not isinstance(entry["native_query"], bool):
            raise RustDiagnosisFailed("invalid_entries")
        if not isinstance(entry["manual_review_required"], bool):
            raise RustDiagnosisFailed("invalid_entries")
        if not isinstance(entry["connection_functions"], list) or not all(
            isinstance(function, str)
            and bool(_CONNECTION_FUNCTION_RE.fullmatch(function))
            and "." in function
            for function in entry["connection_functions"]
        ):
            raise RustDiagnosisFailed("invalid_entries")


def _verify_no_sensitive_tokens(entries: list[dict[str, Any]], tokens: set[str]) -> None:
    if not tokens:
        return
    dumped = json.dumps(entries, ensure_ascii=False)
    for token in tokens:
        if token in dumped:
            raise RustDiagnosisFailed("sensitive_output")


def _run_rust(payload: dict[str, Any]) -> list[dict[str, Any]]:
    binary = configured_binary()
    data = _encode_request(payload)
    try:
        output = run_bounded(
            [str(binary)],
            timeout_seconds=DEFAULT_TIMEOUT_SECONDS,
            max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
            input_bytes=data,
        )
    except RustImportFailed as exc:
        raise RustDiagnosisFailed(exc.code) from exc
    return parse_response(output)


def classify_partition_with_rust(
    *,
    name: str,
    table: str,
    source_kind: str,
    m_text: str,
) -> dict[str, Any]:
    payload = {
        "protocol": PROTOCOL,
        "op": "classify_partition",
        "connector_schema_version": CONNECTOR_SCHEMA_VERSION,
        "name": name,
        "table": table,
        "source_kind": source_kind,
        "m_text": m_text,
    }
    identities = {("partition", f"{table}/{name}")}
    tokens = {
        match.group(2)
        for match in _SENSITIVE_QUERY_TOKEN_RE.finditer(m_text or "")
        if match.group(1).lower() in _SENSITIVE_QUERY_KEYS and len(match.group(2)) >= 4
    }
    entries = _run_rust(payload)
    if len(entries) != 1:
        raise RustDiagnosisFailed("invalid_entries")
    _verify_entries(entries, identities)
    _verify_no_sensitive_tokens(entries, tokens)
    return entries[0]


def diagnose_sources_with_rust(root: SourceNode) -> list[dict[str, Any]]:
    root_payload = root.to_dict()
    counter = [0]
    _admit_node(root_payload, 1, counter)
    payload = {
        "protocol": PROTOCOL,
        "op": "diagnose_sources",
        "connector_schema_version": CONNECTOR_SCHEMA_VERSION,
        "root": root_payload,
    }
    entries = _run_rust(payload)
    _verify_entries(entries, _collect_identities(root_payload))
    _verify_no_sensitive_tokens(entries, _sensitive_tokens(root_payload))
    return entries


def _canonical(value: Any) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False)


def shadow_compare(rust_call: Callable[[], Any], python_value: Any, *, scope: str) -> None:
    try:
        rust_value = rust_call()
    except Exception:
        logger.info("powerbi_rust_diagnosis_shadow scope=%s status=rejected", scope)
        return
    status = "match" if _canonical(rust_value) == _canonical(python_value) else "mismatch"
    logger.info("powerbi_rust_diagnosis_shadow scope=%s status=%s", scope, status)


def log_python_error(scope: str) -> None:
    logger.info("powerbi_rust_diagnosis_shadow scope=%s status=python_error", scope)


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "DiagnosisMode",
    "RustDiagnosisFailed",
    "RustDiagnosisUnavailable",
    "classify_partition_with_rust",
    "configured_binary",
    "configured_mode",
    "diagnose_sources_with_rust",
    "log_python_error",
    "parse_response",
    "shadow_compare",
]
