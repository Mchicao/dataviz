
from __future__ import annotations

import re
from collections.abc import Iterator
from pathlib import PurePosixPath
from typing import Any
from unicodedata import category
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

from core.contracts.connector import SCHEMA_VERSION as CONNECTOR_SCHEMA_VERSION
from core.contracts.source_ast import NodeKind, SourceNode
from core.importers.powerbi.rust_source_diagnosis import (
    DiagnosisMode,
    classify_partition_with_rust,
    configured_mode,
    diagnose_sources_with_rust,
    log_python_error,
    shadow_compare,
)
from core.security.credential_safety import REDACTED, sanitize_json_value

STATUS_PENDING_CREDENTIALS = "pending_credentials"
STATUS_DECLARED = "declared"
CAUSE_CREDENTIALS_NOT_AVAILABLE = "credentials_not_available"
CAUSE_UNSUPPORTED_SOURCE_TYPE = "unsupported_source_type"

CONNECTION_STATE_PENDING = "pending_connection"
CONNECTION_STATE_DECLARED = "declared"
CONNECTION_STATE_UNSUPPORTED = "unsupported"

SOURCE_SUPPORT_RECOGNIZED = "recognized"
SOURCE_SUPPORT_UNSUPPORTED = "unsupported"
SOURCE_SUPPORT_NOT_APPLICABLE = "not_applicable"

EXTERNAL_CONNECTION_FUNCTIONS: frozenset[str] = frozenset(
    {
        "Sql.Database",
        "Sql.Databases",
        "Value.NativeQuery",
        "Odbc.DataSource",
        "Odbc.Query",
        "OleDb.DataSource",
        "OleDb.Query",
        "Web.Contents",
        "WebAction.Request",
        "File.Contents",
        "Folder.Files",
        "Folder.Contents",
        "SharePoint.Contents",
        "SharePoint.Files",
        "SharePoint.Tables",
        "Snowflake.Databases",
        "PostgreSQL.Database",
        "MySQL.Database",
        "Oracle.Database",
        "Teradata.Database",
        "IBM.Db2.Database",
        "AnalysisServices.Database",
        "AnalysisServices.Databases",
        "Salesforce.Data",
    }
)

_NON_CONNECTION_PARTITION_KINDS: frozenset[str] = frozenset(
    {"m", "calculated", "calculationgroup", "entity", "policyrange", ""}
)
_M_TEXT = r'"(?:[^\"]|"\")*"'
_M_COMMENT = r'//[^\r\n\x85\u2028\u2029]*|/\*.*?(?:\*/|\Z)'
_M_TRIVIA = rf'(?:\s|{_M_COMMENT})*'
_M_CONNECTION_NAME = "|".join(re.escape(fn) for fn in sorted(EXTERNAL_CONNECTION_FUNCTIONS))
_M_CALL_RE = re.compile(
    rf'{_M_TEXT}|{_M_COMMENT}|(?P<function>{_M_CONNECTION_NAME}){_M_TRIVIA}\(',
    re.DOTALL,
)
_M_TRIVIA_RE = re.compile(_M_TRIVIA, re.DOTALL)
_M_TEXT_RE = re.compile(_M_TEXT)

_SENSITIVE_QUERY_KEYS: frozenset[str] = frozenset(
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


def _sanitize_url_identity(url: str) -> str:
    try:
        parts = urlsplit(url)
    except ValueError:
        return REDACTED
    if not parts.scheme or not parts.netloc:
        return url
    netloc = parts.hostname or ""
    if not netloc:
        return url
    if ":" in netloc:
        netloc = f"[{netloc}]"
    try:
        port = parts.port
    except ValueError:
        port = None
    if port is not None:
        netloc = f"{netloc}:{port}"
    kept = [
        (key, value)
        for key, value in parse_qsl(parts.query, keep_blank_values=True)
        if key.lower() not in _SENSITIVE_QUERY_KEYS
    ]
    return urlunsplit((parts.scheme.lower(), netloc, parts.path, urlencode(kept), parts.fragment))


def _sanitized_ref_value(value: str) -> str:
    return _sanitize_url_identity(value) if "://" in value else value


def _connection_calls(m_text: str) -> Iterator[re.Match[str]]:
    for match in _M_CALL_RE.finditer(m_text):
        if match.group("function") is None:
            continue
        start = match.start()
        if start:
            previous = m_text[start - 1]
            if category(previous) in {"Lu", "Ll", "Lt", "Lm", "Lo", "Nl", "Nd", "Pc", "Mn", "Mc", "Cf"}:
                continue
            if previous == "." and m_text[start - 2:start] != "..":
                continue
        yield match


def _find_connection_functions(m_text: str) -> list[str]:
    return list(dict.fromkeys(match.group("function") for match in _connection_calls(m_text or "")))


def _first_string_literals(fn: str, m_text: str, count: int = 2) -> list[str]:
    match = next((item for item in _connection_calls(m_text or "") if item.group("function") == fn), None)
    if match is None:
        return []
    position = match.end()
    literals: list[str] = []
    while len(literals) < count:
        trivia = _M_TRIVIA_RE.match(m_text, position)
        assert trivia is not None
        literal = _M_TEXT_RE.match(m_text, trivia.end())
        if literal is None:
            break
        trivia = _M_TRIVIA_RE.match(m_text, literal.end())
        assert trivia is not None
        separator = m_text[trivia.end():trivia.end() + 1]
        if separator not in {",", ")"}:
            break
        literals.append(literal.group()[1:-1].replace('""', '"'))
        if separator != ",":
            break
        position = trivia.end() + 1
    return literals


def _connection_ref(fn: str, m_text: str) -> dict[str, str] | None:
    if fn in {"Sql.Database", "PostgreSQL.Database"}:
        args = _first_string_literals(fn, m_text)
        if not args:
            return None
        ref: dict[str, str] = {"server": args[0]}
        if len(args) > 1:
            ref["database"] = args[1]
        return ref
    label = {
        "Web.Contents": "url",
        "WebAction.Request": "url",
        "File.Contents": "path",
        "SharePoint.Contents": "url",
        "SharePoint.Files": "url",
    }.get(fn, "ref")
    args = _first_string_literals(fn, m_text, count=1)
    return {label: args[0]} if args else None


def _safe_connection_ref(fn: str, m_text: str) -> dict[str, str] | None:
    ref = _connection_ref(fn, m_text)
    if ref is None:
        return None
    ref = {key: _sanitized_ref_value(value) for key, value in ref.items()}
    safe_ref, _report = sanitize_json_value(ref, source="connection_ref")
    return safe_ref if isinstance(safe_ref, dict) else None


def _connector_for_file_ref(m_text: str) -> str | None:
    args = _first_string_literals("File.Contents", m_text, count=1)
    if not args:
        return None
    suffix = PurePosixPath(args[0].replace("\\", "/")).suffix.casefold()
    return {".csv": "csv", ".parquet": "parquet"}.get(suffix)


def _canonical_connector_id(functions: list[str], m_text: str) -> str | None:
    for fn in functions:
        if fn in {"Sql.Database", "Sql.Databases"}:
            return "sqlserver"
        if fn == "PostgreSQL.Database":
            return "postgresql"
        if fn in {"Web.Contents", "WebAction.Request"}:
            return "http"
        if fn == "File.Contents":
            return _connector_for_file_ref(m_text)
    return None


def _migration_fields(*, requires_connection: bool, connector_id: str | None) -> dict[str, Any]:
    if not requires_connection:
        return {
            "connector_id": None,
            "connector_contract_version": None,
            "source_support": SOURCE_SUPPORT_NOT_APPLICABLE,
            "connection_state": CONNECTION_STATE_DECLARED,
            "manual_review_required": False,
            "manual_review_cause": None,
        }
    if connector_id is not None:
        return {
            "connector_id": connector_id,
            "connector_contract_version": CONNECTOR_SCHEMA_VERSION,
            "source_support": SOURCE_SUPPORT_RECOGNIZED,
            "connection_state": CONNECTION_STATE_PENDING,
            "manual_review_required": True,
            "manual_review_cause": CAUSE_CREDENTIALS_NOT_AVAILABLE,
        }
    return {
        "connector_id": None,
        "connector_contract_version": None,
        "source_support": SOURCE_SUPPORT_UNSUPPORTED,
        "connection_state": CONNECTION_STATE_UNSUPPORTED,
        "manual_review_required": True,
        "manual_review_cause": CAUSE_UNSUPPORTED_SOURCE_TYPE,
    }


def classify_partition(
    *,
    name: str,
    table: str,
    source_kind: str,
    m_text: str,
) -> dict[str, Any]:
    mode = configured_mode()
    if mode is DiagnosisMode.RUST:
        return classify_partition_with_rust(
            name=name, table=table, source_kind=source_kind, m_text=m_text
        )
    try:
        entry = _classify_partition_python(
            name=name, table=table, source_kind=source_kind, m_text=m_text
        )
    except Exception:
        if mode is DiagnosisMode.SHADOW:
            log_python_error("classify_partition")
        raise
    if mode is DiagnosisMode.SHADOW:
        shadow_compare(
            lambda: classify_partition_with_rust(
                name=name, table=table, source_kind=source_kind, m_text=m_text
            ),
            entry,
            scope="classify_partition",
        )
    return entry


def _classify_partition_python(
    *,
    name: str,
    table: str,
    source_kind: str,
    m_text: str,
) -> dict[str, Any]:
    kind = (source_kind or "").strip()
    functions = _find_connection_functions(m_text) if kind.lower() == "m" else []
    external_kind = bool(kind) and kind.lower() not in _NON_CONNECTION_PARTITION_KINDS
    requires_connection = external_kind or bool(functions)
    connector_id = _canonical_connector_id(functions, m_text) if functions else None
    first_identity_fn = next((fn for fn in functions if fn != "Value.NativeQuery"), "")

    entry: dict[str, Any] = {
        "datasource": f"{table}/{name}",
        "element": "partition",
        "table": table,
        "kind": kind,
        "requires_connection": requires_connection,
        "connection_functions": functions,
        "native_query": "Value.NativeQuery" in functions,
        "connection_ref": (
            _safe_connection_ref(first_identity_fn, m_text) if first_identity_fn else None
        ),
        **_migration_fields(requires_connection=requires_connection, connector_id=connector_id),
    }
    if requires_connection:
        entry["status"] = STATUS_PENDING_CREDENTIALS
        entry["cause"] = CAUSE_CREDENTIALS_NOT_AVAILABLE
    else:
        entry["status"] = STATUS_DECLARED
        entry["cause"] = None
    return entry


def _data_source_block_entry(node: SourceNode) -> dict[str, Any]:
    return {
        "datasource": node.name,
        "element": node.origin_tag,
        "table": None,
        "kind": str(node.attributes.get("kind", "")),
        "requires_connection": True,
        "connection_functions": [],
        "native_query": False,
        "connection_ref": None,
        "status": STATUS_PENDING_CREDENTIALS,
        "cause": CAUSE_CREDENTIALS_NOT_AVAILABLE,
        **_migration_fields(requires_connection=True, connector_id=None),
    }


def diagnose_sources(root: SourceNode) -> list[dict[str, Any]]:
    mode = configured_mode()
    if mode is DiagnosisMode.RUST:
        return diagnose_sources_with_rust(root)
    try:
        entries = _diagnose_sources_python(root)
    except Exception:
        if mode is DiagnosisMode.SHADOW:
            log_python_error("diagnose_sources")
        raise
    if mode is DiagnosisMode.SHADOW:
        shadow_compare(lambda: diagnose_sources_with_rust(root), entries, scope="diagnose_sources")
    return entries


def _diagnose_sources_python(root: SourceNode) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []

    def visit(node: SourceNode) -> None:
        if node.origin_tag == "partition":
            entries.append(
                _classify_partition_python(
                    name=node.name,
                    table=str(node.attributes.get("table", "")),
                    source_kind=str(node.attributes.get("source_kind", "")),
                    m_text=str(node.attributes.get("source_expression", "")),
                )
            )
        elif node.kind is NodeKind.UNKNOWN and node.origin_tag in (
            "structured_data_source",
            "provider_data_source",
            "data_source",
        ):
            entries.append(_data_source_block_entry(node))
        for child in node.children:
            visit(child)

    visit(root)
    return entries

__all__ = [
    "CAUSE_CREDENTIALS_NOT_AVAILABLE",
    "CAUSE_UNSUPPORTED_SOURCE_TYPE",
    "CONNECTION_STATE_DECLARED",
    "CONNECTION_STATE_PENDING",
    "CONNECTION_STATE_UNSUPPORTED",
    "EXTERNAL_CONNECTION_FUNCTIONS",
    "SOURCE_SUPPORT_NOT_APPLICABLE",
    "SOURCE_SUPPORT_RECOGNIZED",
    "SOURCE_SUPPORT_UNSUPPORTED",
    "STATUS_DECLARED",
    "STATUS_PENDING_CREDENTIALS",
    "classify_partition",
    "diagnose_sources",
]
