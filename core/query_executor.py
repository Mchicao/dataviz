
from __future__ import annotations

from collections.abc import Callable, Mapping
from threading import Event
from typing import Any

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import SemanticModel
from core.result_parser import parse_query_result
from core.security.credential_safety import sanitize_text


def _is_cancelled(cancel: Event | Callable[[], bool] | None) -> bool:
    if cancel is None:
        return False
    return cancel.is_set() if isinstance(cancel, Event) else bool(cancel())


def _diagnostic(code: str, message: str) -> dict[str, str]:
    return {"code": code, "message": message}


def _cancelled_result() -> dict[str, object]:
    return {
        "status": "cancelled",
        "error": "query_cancelled",
        "diagnostics": [_diagnostic("query_cancelled", "La consulta fue cancelada.")],
    }


def execute_ast_query(
    query: QuerySpec,
    dataset: Dataset,
    *,
    model: SemanticModel | None = None,
    parameters: Mapping[str, Any] | None = None,
    cancel: Event | Callable[[], bool] | None = None,
) -> dict[str, object]:
    if _is_cancelled(cancel):
        return _cancelled_result()

    effective_query = QuerySpec(
        from_datasource=query.from_datasource,
        select=query.select,
        filters=[*query.filters, *query.selections],
        group_by=query.group_by,
        sort_by=query.sort_by,
        limit=query.limit,
        parameters={},
        selections=[],
    )
    try:
        result = QueryExecutor(
            model=model,
            parameters=query.parameters,
            runtime_parameters=parameters,
        ).execute(effective_query, dataset)
    except Exception as exc:
        safe_msg, _ = sanitize_text(str(exc), source="query_execution")
        return {
            "status": "error",
            "error": "query_execution_error",
            "message": safe_msg,
            "diagnostics": [_diagnostic(type(exc).__name__, safe_msg)],
        }

    if _is_cancelled(cancel):
        return _cancelled_result()
    return parse_query_result(result)


def execute_query(
    query: QuerySpec | str,
    config: Mapping[str, Any],
    *,
    dataset: Dataset | None = None,
    model: SemanticModel | None = None,
    parameters: Mapping[str, Any] | None = None,
    cancel: Event | Callable[[], bool] | None = None,
) -> dict[str, object]:
    if _is_cancelled(cancel):
        return _cancelled_result()
    if isinstance(query, QuerySpec):
        source = dataset or config.get("dataset")
        if not isinstance(source, Dataset):
            return {
                "status": "error",
                "error": "dataset_unavailable",
                "diagnostics": [
                    _diagnostic("dataset_unavailable", "El dataset de consulta no está disponible.")
                ],
            }
        return execute_ast_query(
            query,
            source,
            model=model or config.get("semantic_model"),
            parameters=parameters,
            cancel=cancel,
        )

    if isinstance(query, str):
        cleaned = query.strip()
        inner_no_trailing = cleaned.rstrip(";").strip()
        if ";" in inner_no_trailing or not cleaned:
            return {
                "status": "error",
                "error": "query_not_allowed",
                "message": "Raw SQL execution is quarantined to single-statement read-only SELECT queries.",
                "diagnostics": [
                    _diagnostic("query_not_allowed", "Raw SQL execution is quarantined to single-statement read-only SELECT queries.")
                ],
            }
        first_token = inner_no_trailing.split()[0].lower() if inner_no_trailing.split() else ""
        if first_token not in {"select", "with"}:
            return {
                "status": "error",
                "error": "read_only_violation",
                "message": f"Raw SQL statement '{first_token.upper()}' rejected: only read-only SELECT is allowed.",
                "diagnostics": [
                    _diagnostic("read_only_violation", f"Raw SQL statement '{first_token.upper()}' rejected: only read-only SELECT is allowed.")
                ],
            }

    return _execute_postgres_query(query, config, cancel=cancel)


def _execute_postgres_query(
    query: str | tuple[str, str, list[str]],
    config: Mapping[str, Any],
    *,
    cancel: Event | Callable[[], bool] | None = None,
) -> dict[str, object]:
    try:
        import psycopg2
    except ImportError:
        return {
            "status": "error",
            "error": "psycopg2_unavailable",
            "message": "Librería psycopg2 no encontrada.",
            "diagnostics": [_diagnostic("psycopg2_unavailable", "Librería psycopg2 no encontrada.")],
        }

    conn = cursor = None
    try:
        conn = psycopg2.connect(
            host=config.get("server"),
            port=config.get("port", 5439),
            user=config.get("username"),
            password=config.get("password"),
            dbname=config.get("database"),
            connect_timeout=10,
        )
        if hasattr(conn, "set_session"):
            conn.set_session(readonly=True, autocommit=False)
        cursor = conn.cursor()
        cursor.execute("SET TRANSACTION READ ONLY")
        if _is_cancelled(cancel):
            return _cancelled_result()
        statement = query if isinstance(query, str) else _column_validation_sql(conn, *query)
        cursor.execute(statement)
        if cursor.description:
            columns = [description[0] for description in cursor.description]
            rows = [dict(zip(columns, row, strict=True)) for row in cursor.fetchall()]
            return {
                "status": "success",
                "columns": columns,
                "data": rows,
                "row_count": len(rows),
                "diagnostics": [],
            }
        return {
            "status": "success",
            "message": "Query executed successfully (no rows)",
            "diagnostics": [],
        }
    except Exception as exc:
        safe_msg, _ = sanitize_text(str(exc), source="query_execution")
        return {
            "status": "error",
            "error": "query_execution_error",
            "message": safe_msg,
            "diagnostics": [_diagnostic(type(exc).__name__, safe_msg)],
        }
    finally:
        if cursor is not None:
            cursor.close()
        if conn is not None:
            if hasattr(conn, "rollback"):
                try:
                    conn.rollback()
                except Exception:
                    pass
            conn.close()


def validate_columns_sql(
    schema: str, table: str, columns: list[str], config: dict[str, Any]
) -> dict[str, object]:
    return _execute_postgres_query((schema, table, columns), config)


def _column_validation_sql(connection: Any, schema: str, table: str, columns: list[str]) -> Any:
    if not columns or any(not name or "\x00" in name for name in (schema, table, *columns)):
        raise ValueError("Column validation requires nonempty SQL identifiers without NUL bytes")
    try:
        from psycopg2 import sql
        from psycopg2.extensions import connection as PostgresConnection
    except ImportError:
        PostgresConnection = None

    if PostgresConnection is not None and isinstance(connection, PostgresConnection):
        return sql.SQL("SELECT {} FROM {} LIMIT 1").format(
            sql.SQL(", ").join(sql.Identifier(name) for name in columns),
            sql.Identifier(schema, table),
        )

    def quote(name: str) -> str:
        return '"' + name.replace('"', '""') + '"'

    return "SELECT {} FROM {}.{} LIMIT 1".format(
        ", ".join(map(quote, columns)), quote(schema), quote(table)
    )

__all__ = ["execute_ast_query", "execute_query", "validate_columns_sql"]
