from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge
from core.sql_dialect import SQLDialect, get_dialect
from core.twb_column_auditor import audit_tableau_file

if TYPE_CHECKING:
    from core.sql_query_optimizer import OptimizedQuery

PROTOCOL = "dataviz.sql_query_optimizer.v1"
MODE_ENV = "DATAVIZ_SQL_QUERY_OPTIMIZER_MODE"
BINARY_ENV = "DATAVIZ_SQL_QUERY_OPTIMIZER_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_STRIP_CHARS = '[]`"'
_QUERY_KEYS = frozenset(
    {
        "source_index",
        "datasource_name",
        "schema",
        "table",
        "original_columns",
        "used_columns",
        "columns",
        "sql",
        "savings_percent",
        "datasource_id",
        "db_type",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustSqlQueryOptimizerError(ValueError):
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
    "rust_sql_query_optimizer",
    "SQL query optimizer",
    RustSqlQueryOptimizerError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-sql-query-optimizer", BINARY_ENV, RustSqlQueryOptimizerError, "SQL query optimizer"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be a str or None.")
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be an int.")
    return value


def _require_finite_float(value: Any, name: str) -> float:
    if type(value) not in (int, float):
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be numeric.")
    out = float(value)
    if not math.isfinite(out):
        raise RustSqlQueryOptimizerError(f"SQL query optimizer {name} must be finite.")
    return out


def _dialect_payload(dialect: SQLDialect) -> dict[str, str]:
    return {
        "name": _require_str(dialect.name, "dialect.name"),
        "code": _require_str(dialect.code, "dialect.code"),
        "open_quote": _require_str(dialect.open_quote, "dialect.open_quote"),
        "close_quote": _require_str(dialect.close_quote, "dialect.close_quote"),
    }


def _extract_filter(
    ds_name: str, ds_caption: str, filters_dict: Any
) -> tuple[str | None, tuple[Any, ...]]:
    suggested_where: Any = ""
    if filters_dict:
        if ds_name in filters_dict:
            suggested_where = filters_dict[ds_name]
        elif ds_caption in filters_dict:
            suggested_where = filters_dict[ds_caption]

    if isinstance(suggested_where, Mapping):
        filter_sql = suggested_where.get("sql")
        raw_parameters = suggested_where.get("params", ())
        if not isinstance(filter_sql, str) or not filter_sql.strip():
            raise ValueError("filter mappings require a non-empty sql value")
        if isinstance(raw_parameters, (str, bytes)):
            raise TypeError("filter params must be a sequence of driver values")
        return filter_sql, tuple(raw_parameters)
    if isinstance(suggested_where, tuple) and len(suggested_where) == 2:
        filter_sql, raw_parameters = suggested_where
        if not isinstance(filter_sql, str) or not filter_sql.strip():
            raise ValueError("filter tuples require a non-empty sql value")
        if isinstance(raw_parameters, (str, bytes)):
            raise TypeError("filter params must be a sequence of driver values")
        return filter_sql, tuple(raw_parameters)
    if suggested_where:
        raise TypeError("filters must provide SQL and driver parameters")
    return None, ()


def _serialize_queries_request(
    audit: Any, filters_dict: Any
) -> tuple[list[dict[str, Any]], dict[int, tuple[Any, ...]]]:
    if not hasattr(audit, "datasources"):
        raise RustSqlQueryOptimizerError("SQL query optimizer audit must have datasources.")
    datasources = audit.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustSqlQueryOptimizerError("SQL query optimizer audit.datasources must be a list.")

    serialized_ds: list[dict[str, Any]] = []
    parameters_by_index: dict[int, tuple[Any, ...]] = {}
    seen_names: set[str] = set()

    for idx, ds in enumerate(datasources):
        name = _require_str(getattr(ds, "name", None), "ds.name")
        caption = _require_str(getattr(ds, "caption", None), "ds.caption")
        table = _require_opt_str(getattr(ds, "table", None), "ds.table")
        schema = _require_opt_str(getattr(ds, "schema", None), "ds.schema")
        connection_class = _require_opt_str(
            getattr(ds, "connection_class", None), "ds.connection_class"
        )
        used_columns = _require_int(getattr(ds, "used_columns", None), "ds.used_columns")
        total_columns = _require_int(getattr(ds, "total_columns", None), "ds.total_columns")
        usage_percent = _require_finite_float(
            getattr(ds, "usage_percent", None), "ds.usage_percent"
        )
        columns = getattr(ds, "columns", None)
        if not isinstance(columns, list) or len(columns) > MAX_ITEMS:
            raise RustSqlQueryOptimizerError("SQL query optimizer ds.columns must be a list.")
        serialized_cols = [
            {
                "name": _require_str(getattr(col, "name", None), "column.name"),
                "is_used": _require_bool(getattr(col, "is_used", None), "column.is_used"),
                "is_calculated": _require_bool(
                    getattr(col, "is_calculated", None), "column.is_calculated"
                ),
            }
            for col in columns
        ]

        is_active = False
        if name not in seen_names:
            seen_names.add(name)
            if used_columns != 0 and table:
                has_used_non_calc = any(
                    col["is_used"] and not col["is_calculated"] for col in serialized_cols
                )
                if has_used_non_calc and table.strip(_STRIP_CHARS):
                    is_active = True

        dialect_payload: dict[str, str] | None = None
        filter_sql: str | None = None
        if is_active:
            dialect = get_dialect(connection_class)
            dialect_payload = _dialect_payload(dialect)
            filter_sql, parameters = _extract_filter(name, caption, filters_dict)
            parameters_by_index[idx] = parameters

        serialized_ds.append(
            {
                "name": name,
                "caption": caption,
                "table": table,
                "schema": schema,
                "connection_class": connection_class,
                "used_columns": used_columns,
                "total_columns": total_columns,
                "usage_percent": usage_percent,
                "columns": serialized_cols,
                "dialect": dialect_payload,
                "filter_sql": filter_sql,
            }
        )

    return serialized_ds, parameters_by_index


def _reconstruct_queries(
    payload: Any, parameters_by_index: dict[int, tuple[Any, ...]]
) -> list[OptimizedQuery]:
    from core.sql_query_optimizer import OptimizedQuery

    if not isinstance(payload, list) or len(payload) > MAX_ITEMS:
        raise RustSqlQueryOptimizerError("SQL query optimizer queries payload must be a list.")
    queries: list[OptimizedQuery] = []
    for item in payload:
        if not isinstance(item, dict) or set(item) != _QUERY_KEYS:
            raise RustSqlQueryOptimizerError("SQL query optimizer query payload shape is invalid.")
        source_index = _require_int(item["source_index"], "query.source_index")
        if source_index not in parameters_by_index:
            raise RustSqlQueryOptimizerError("SQL query optimizer query source_index is invalid.")
        raw_columns = item["columns"]
        if not isinstance(raw_columns, list) or len(raw_columns) > MAX_ITEMS:
            raise RustSqlQueryOptimizerError("SQL query optimizer query.columns must be a list.")
        columns = [_require_str(col, "query.columns[]") for col in raw_columns]
        queries.append(
            OptimizedQuery(
                datasource_name=_require_str(item["datasource_name"], "query.datasource_name"),
                schema=_require_str(item["schema"], "query.schema"),
                table=_require_str(item["table"], "query.table"),
                original_columns=_require_int(item["original_columns"], "query.original_columns"),
                used_columns=_require_int(item["used_columns"], "query.used_columns"),
                columns=columns,
                sql=_require_str(item["sql"], "query.sql"),
                savings_percent=_require_finite_float(
                    item["savings_percent"], "query.savings_percent"
                ),
                datasource_id=_require_str(item["datasource_id"], "query.datasource_id"),
                db_type=_require_opt_str(item["db_type"], "query.db_type"),
                parameters=parameters_by_index.pop(source_index),
            )
        )
    if parameters_by_index:
        raise RustSqlQueryOptimizerError("SQL query optimizer missed expected query outputs.")
    return queries


def generate_optimized_queries_with_filters_native(
    file_path: str,
    filters_dict: dict | None = None,
    audit_loader: Callable[[str], Any] | None = None,
) -> list[OptimizedQuery]:
    loader = audit_loader or audit_tableau_file
    audit = loader(file_path)
    serialized_ds, parameters_by_index = _serialize_queries_request(audit, filters_dict)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_optimized_queries",
            "datasources": serialized_ds,
        }
    )
    if set(response) != {"protocol", "status", "queries"}:
        raise RustSqlQueryOptimizerError("SQL query optimizer response shape is invalid.")
    return _reconstruct_queries(response["queries"], parameters_by_index)


def generate_create_view_sql_native(
    query: OptimizedQuery, view_suffix: str = "_optimized"
) -> str:
    table = _require_str(getattr(query, "table", None), "query.table")
    schema = _require_str(getattr(query, "schema", None), "query.schema")
    columns = getattr(query, "columns", None)
    if not isinstance(columns, list) or len(columns) > MAX_ITEMS:
        raise RustSqlQueryOptimizerError("SQL query optimizer query.columns must be a list.")
    serialized_cols = [_require_str(col, "query.columns[]") for col in columns]
    original_columns = _require_int(
        getattr(query, "original_columns", None), "query.original_columns"
    )
    used_columns = _require_int(getattr(query, "used_columns", None), "query.used_columns")
    savings_percent = _require_finite_float(
        getattr(query, "savings_percent", None), "query.savings_percent"
    )
    db_type = _require_opt_str(getattr(query, "db_type", None), "query.db_type")
    suffix = _require_str(view_suffix, "view_suffix")
    dialect = get_dialect(db_type)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_create_view_sql",
            "query": {
                "table": table,
                "schema": schema,
                "columns": serialized_cols,
                "original_columns": original_columns,
                "used_columns": used_columns,
                "savings_percent": savings_percent,
                "dialect": _dialect_payload(dialect),
            },
            "view_suffix": suffix,
        }
    )
    if set(response) != {"protocol", "status", "sql"} or type(response["sql"]) is not str:
        raise RustSqlQueryOptimizerError(
            "SQL query optimizer create view response shape is invalid."
        )
    return response["sql"]


def rewrite_select_star_native(sql_query: str, used_columns: list[str]) -> str:
    raw_sql = _require_str(sql_query, "sql_query")
    if not isinstance(used_columns, (list, tuple)) or len(used_columns) > MAX_ITEMS:
        raise RustSqlQueryOptimizerError(
            "SQL query optimizer used_columns must be a list or tuple."
        )
    serialized_cols = [_require_str(col, "used_columns[]") for col in used_columns]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "rewrite_select_star",
            "sql_query": raw_sql,
            "used_columns": serialized_cols,
        }
    )
    if set(response) != {"protocol", "status", "sql"} or type(response["sql"]) is not str:
        raise RustSqlQueryOptimizerError(
            "SQL query optimizer rewrite response shape is invalid."
        )
    return response["sql"]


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
            for field_name in fields:
                left_val = getattr(a, field_name)
                right_val = getattr(b, field_name)
                if (
                    field_name == "savings_percent"
                    and type(left_val) in (int, float)
                    and type(right_val) in (int, float)
                ):
                    if float(left_val).hex() != float(right_val).hex():
                        return False
                else:
                    pending.append((left_val, right_val))
        elif a != b:
            return False
    return True


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_generate_optimized_queries_with_filters(
    file_path: str,
    filters_dict: dict | None,
    oracle: Callable[[str, dict | None], list[OptimizedQuery]],
    audit_loader: Callable[[str], Any] | None = None,
) -> list[OptimizedQuery]:
    return _dispatch(
        lambda: oracle(file_path, filters_dict),
        lambda: generate_optimized_queries_with_filters_native(
            file_path, filters_dict, audit_loader=audit_loader
        ),
    )


def dispatch_generate_create_view_sql(
    query: OptimizedQuery,
    view_suffix: str,
    oracle: Callable[[OptimizedQuery, str], str],
) -> str:
    return _dispatch(
        lambda: oracle(query, view_suffix),
        lambda: generate_create_view_sql_native(query, view_suffix),
    )


def dispatch_rewrite_select_star(
    sql_query: str,
    used_columns: list[str],
    oracle: Callable[[str, list[str]], str],
) -> str:
    return _dispatch(
        lambda: oracle(sql_query, used_columns),
        lambda: rewrite_select_star_native(sql_query, used_columns),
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
    "RustSqlQueryOptimizerError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_generate_create_view_sql",
    "dispatch_generate_optimized_queries_with_filters",
    "dispatch_rewrite_select_star",
    "generate_create_view_sql_native",
    "generate_optimized_queries_with_filters_native",
    "parse_response",
    "rewrite_select_star_native",
]
