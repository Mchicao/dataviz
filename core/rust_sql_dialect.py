from __future__ import annotations

import logging
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.sql_dialect import SQLDialect

PROTOCOL = "dataviz.sql_dialect.v1"
MODE_ENV = "DATAVIZ_SQL_DIALECT_MODE"
BINARY_ENV = "DATAVIZ_SQL_DIALECT_BINARY"
MAX_REQUEST_BYTES = 8 * 1024 * 1024
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_DIALECT_KEYS = frozenset(
    {
        "name",
        "code",
        "open_quote",
        "close_quote",
        "supports_ilike",
        "date_format",
    }
)
_ORACLE_VALUE_ERRORS: dict[str, str] = {
    "empty_identifier": "SQL identifiers must be non-empty strings",
    "nul_identifier": "SQL identifiers cannot contain NUL bytes",
    "empty_qualified_name": "a qualified SQL name needs at least one part",
    "empty_select_columns": "SELECT requires at least one column",
}
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustSqlDialectError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_sql_dialect",
    "SQL dialect",
    RustSqlDialectError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-sql-dialect", BINARY_ENV, RustSqlDialectError, "SQL dialect"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(
    request: dict[str, Any],
    *,
    connection_class: str | None = None,
    allow_unsupported_dialect: bool = False,
) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {
        "protocol",
        "status",
        "code",
        "message",
    }:
        code = response["code"]
        message = response["message"]
        if type(code) is str and type(message) is str:
            if (
                code == "unsupported_dialect"
                and allow_unsupported_dialect
                and message.startswith("unsupported SQL backend: ")
            ):
                from core.sql_dialect import UnsupportedDialectError

                raise UnsupportedDialectError(
                    f"unsupported SQL backend: {connection_class!r}"
                )
            expected_msg = _ORACLE_VALUE_ERRORS.get(code)
            if expected_msg is not None and message == expected_msg:
                raise ValueError(expected_msg)
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustSqlDialectError(f"SQL dialect {name} must be a str.")
    if len(value) > MAX_STRING:
        raise RustSqlDialectError(f"SQL dialect {name} exceeds string budget.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustSqlDialectError(f"SQL dialect {name} must be a str or None.")
    if len(value) > MAX_STRING:
        raise RustSqlDialectError(f"SQL dialect {name} exceeds string budget.")
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustSqlDialectError(f"SQL dialect {name} must be a bool.")
    return value


def _require_str_list(values: Any, name: str) -> list[str]:
    if not isinstance(values, (list, tuple)) or len(values) > MAX_ITEMS:
        raise RustSqlDialectError(f"SQL dialect {name} must be a sequence within budget.")
    return [_require_str(item, f"{name}[]") for item in values]


def _serialize_dialect(dialect: Any) -> dict[str, Any]:
    from core.sql_dialect import SQLDialect

    if not isinstance(dialect, SQLDialect):
        raise RustSqlDialectError("SQL dialect must be a SQLDialect instance.")
    return {
        "name": _require_str(dialect.name, "dialect.name"),
        "code": _require_str(dialect.code, "dialect.code"),
        "open_quote": _require_str(dialect.open_quote, "dialect.open_quote"),
        "close_quote": _require_str(dialect.close_quote, "dialect.close_quote"),
        "supports_ilike": _require_bool(dialect.supports_ilike, "dialect.supports_ilike"),
        "date_format": _require_str(dialect.date_format, "dialect.date_format"),
    }


def _reconstruct_dialect(payload: Any) -> SQLDialect:
    from core.sql_dialect import DIALECTS, SQLDialect

    if not isinstance(payload, dict) or set(payload) != _DIALECT_KEYS:
        raise RustSqlDialectError("SQL dialect payload shape is invalid.")
    reconstructed = SQLDialect(
        name=_require_str(payload["name"], "dialect.name"),
        code=_require_str(payload["code"], "dialect.code"),
        open_quote=_require_str(payload["open_quote"], "dialect.open_quote"),
        close_quote=_require_str(payload["close_quote"], "dialect.close_quote"),
        supports_ilike=_require_bool(payload["supports_ilike"], "dialect.supports_ilike"),
        date_format=_require_str(payload["date_format"], "dialect.date_format"),
    )
    known = DIALECTS.get(reconstructed.code)
    if known is None or not _same(known, reconstructed):
        raise RustSqlDialectError("SQL dialect payload does not match canonical dialect.")
    return known


def get_dialect_native(
    connection_class: str | None, *, strict: bool = True
) -> SQLDialect:
    conn_payload = _require_opt_str(connection_class, "connection_class")
    strict_payload = _require_bool(strict, "strict")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "get_dialect",
            "connection_class": conn_payload,
            "strict": strict_payload,
        },
        connection_class=conn_payload,
        allow_unsupported_dialect=True,
    )
    if set(response) != {"protocol", "status", "dialect"}:
        raise RustSqlDialectError("SQL dialect get_dialect response shape is invalid.")
    return _reconstruct_dialect(response["dialect"])


def quote_identifier_native(dialect: SQLDialect, identifier: str) -> str:
    dialect_payload = _serialize_dialect(dialect)
    ident_payload: str | None
    if isinstance(identifier, str):
        ident_payload = _require_str(identifier, "identifier")
    else:
        ident_payload = None
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "quote_identifier",
            "dialect": dialect_payload,
            "identifier": ident_payload,
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustSqlDialectError(
            "SQL dialect quote_identifier response shape is invalid."
        )
    return response["result"]


def quote_qualified_name_native(dialect: SQLDialect, *parts: str) -> str:
    dialect_payload = _serialize_dialect(dialect)
    if len(parts) > MAX_ITEMS:
        raise RustSqlDialectError("SQL dialect parts exceeds item budget.")
    parts_payload = [
        "" if part is None else _require_str(part, "parts[]") for part in parts
    ]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "quote_qualified_name",
            "dialect": dialect_payload,
            "parts": parts_payload,
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustSqlDialectError(
            "SQL dialect quote_qualified_name response shape is invalid."
        )
    return response["result"]


def format_column_list_native(
    dialect: SQLDialect, columns: list[str], indent: str = "    "
) -> str:
    dialect_payload = _serialize_dialect(dialect)
    cols_payload = _require_str_list(columns, "columns")
    indent_payload = _require_str(indent, "indent")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_column_list",
            "dialect": dialect_payload,
            "columns": cols_payload,
            "indent": indent_payload,
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustSqlDialectError(
            "SQL dialect format_column_list response shape is invalid."
        )
    return response["result"]


def format_sql_select_native(
    columns: list[str],
    schema: str,
    table: str,
    where_clause: str | None = None,
    dialect: SQLDialect | None = None,
    comment_header: str | None = None,
) -> str:
    cols_payload = _require_str_list(columns, "columns")
    schema_payload = "" if schema is None else _require_str(schema, "schema")
    table_payload = "" if table is None else _require_str(table, "table")
    where_payload = _require_opt_str(where_clause, "where_clause")
    dialect_payload = None if dialect is None else _serialize_dialect(dialect)
    header_payload = _require_opt_str(comment_header, "comment_header")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_sql_select",
            "columns": cols_payload,
            "schema": schema_payload,
            "table": table_payload,
            "where_clause": where_payload,
            "dialect": dialect_payload,
            "comment_header": header_payload,
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustSqlDialectError(
            "SQL dialect format_sql_select response shape is invalid."
        )
    return response["result"]


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if a.keys() != b.keys():
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            fields = tuple(a.__dataclass_fields__)
            pending.extend((getattr(a, f), getattr(b, f)) for f in fields)
        elif a != b:
            return False
    return True


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_get_dialect(
    connection_class: str | None,
    strict: bool,
    oracle: Callable[..., SQLDialect],
) -> SQLDialect:
    return _dispatch(
        lambda: oracle(connection_class, strict=strict),
        lambda: get_dialect_native(connection_class, strict=strict),
    )


def dispatch_quote_identifier(
    dialect: SQLDialect,
    identifier: str,
    oracle: Callable[[str], str],
) -> str:
    return _dispatch(
        lambda: oracle(identifier),
        lambda: quote_identifier_native(dialect, identifier),
    )


def dispatch_quote_qualified_name(
    dialect: SQLDialect,
    parts: tuple[str, ...],
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(*parts),
        lambda: quote_qualified_name_native(dialect, *parts),
    )


def dispatch_format_column_list(
    dialect: SQLDialect,
    columns: list[str],
    indent: str,
    oracle: Callable[[list[str], str], str],
) -> str:
    return _dispatch(
        lambda: oracle(columns, indent),
        lambda: format_column_list_native(dialect, columns, indent),
    )


def dispatch_format_sql_select(
    columns: list[str],
    schema: str,
    table: str,
    where_clause: str | None,
    dialect: SQLDialect | None,
    comment_header: str | None,
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(
            columns,
            schema,
            table,
            where_clause=where_clause,
            dialect=dialect,
            comment_header=comment_header,
        ),
        lambda: format_sql_select_native(
            columns,
            schema,
            table,
            where_clause=where_clause,
            dialect=dialect,
            comment_header=comment_header,
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustSqlDialectError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_format_column_list",
    "dispatch_format_sql_select",
    "dispatch_get_dialect",
    "dispatch_quote_identifier",
    "dispatch_quote_qualified_name",
    "format_column_list_native",
    "format_sql_select_native",
    "get_dialect_native",
    "parse_response",
    "quote_identifier_native",
    "quote_qualified_name_native",
]
