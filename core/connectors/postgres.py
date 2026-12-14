
from __future__ import annotations

import math
import re
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, replace
from time import monotonic as _monotonic
from typing import Any, ClassVar

from apps.dataviz_service.runtime.connectors.local import (
    CancelToken,
    ConnectorLimits,
    _cancel_checker,
)
from apps.dataviz_service.runtime.query_planner import QueryPlanner
from core.connectors import rust_postgres_compile as rust_postgres
from core.contracts.connector import (
    SCHEMA_VERSION,
    AuthKind,
    AuthSupport,
    CapabilitySupport,
    ConnectorCapabilityContract,
    CredentialRef,
    ErrorCategory,
    ErrorSemantics,
    ExecutionMode,
    LimitsSupport,
    PushdownSupport,
    QueryKind,
    QuerySupport,
    SchemaDiscoveryLevel,
)
from core.contracts.query_ast import ALLOWED_OPS, QueryPolicy, QuerySpec
from core.contracts.semantic_ir import Expression
from core.security.credential_safety import sanitize_text

_COLUMN_DISCOVERY_SQL = """
    SELECT column_name, data_type, udt_name
    FROM information_schema.columns
    WHERE table_schema = %s AND table_name = %s
    ORDER BY ordinal_position
    LIMIT %s
"""

_NEUTRAL_BY_PG_TYPE: dict[str, str] = {
    "boolean": "boolean",
    "bigint": "integer",
    "integer": "integer",
    "smallint": "integer",
    "serial": "integer",
    "bigserial": "integer",
    "numeric": "decimal",
    "decimal": "decimal",
    "real": "float",
    "double precision": "float",
    "date": "date",
    "timestamp without time zone": "datetime",
    "timestamp with time zone": "datetime",
    "time without time zone": "datetime",
    "character varying": "string",
    "character": "string",
    "text": "string",
    "name": "string",
    "uuid": "string",
    "json": "string",
    "jsonb": "string",
    "bytea": "binary",
    "ARRAY": "string",
}

_IDENTIFIER_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")

_LIKE_NEEDS_ESCAPE = re.compile(r"[\\%_]")

_DEFAULT_MAX_ROWS = 10_000
_DEFAULT_MAX_SECONDS = 30.0


class PostgresConnectorError(Exception):

    def __init__(self, message: str, *, backend: str = "postgresql", operation: str) -> None:
        super().__init__(f"{backend} {operation} failed: {message}")
        self.backend = backend
        self.operation = operation


class CredentialResolutionError(PostgresConnectorError):
    pass


class PostgresUnsupportedQueryError(PostgresConnectorError):
    pass


def _sanitize(message: str) -> str:
    cleaned, _ = sanitize_text(message, source="postgres_connector")
    return cleaned


def _default_connect(config: PostgresConfig, password: str) -> Any:
    import psycopg2

    return psycopg2.connect(
        host=config.host,
        port=config.port,
        database=config.database,
        user=config.username,
        password=password,
        connect_timeout=math.ceil(config.connect_timeout_seconds),
        sslmode=config.sslmode,
    )


@dataclass(frozen=True)
class PostgresConfig:

    host: str
    port: int
    database: str
    username: str
    credential_ref: CredentialRef
    connect_timeout_seconds: float = 10.0
    sslmode: str = "verify-full"

    def __post_init__(self) -> None:
        if not isinstance(self.host, str) or not self.host.strip():
            raise ValueError("PostgresConfig.host is required")
        if isinstance(self.port, bool) or not isinstance(self.port, int) or not (1 <= self.port <= 65535):
            raise ValueError(f"PostgresConfig.port must be 1..65535, got {self.port!r}")
        if not isinstance(self.database, str) or not self.database.strip():
            raise ValueError("PostgresConfig.database is required")
        if not isinstance(self.username, str) or not self.username.strip():
            raise ValueError("PostgresConfig.username is required")
        timeout = self.connect_timeout_seconds
        if (isinstance(timeout, bool) or not isinstance(timeout, (int, float))
                or not math.isfinite(timeout) or timeout <= 0):
            raise ValueError(f"PostgresConfig.connect_timeout_seconds must be positive, got {timeout!r}")
        if not isinstance(self.credential_ref, CredentialRef):
            raise TypeError("PostgresConfig.credential_ref must be a CredentialRef")
        if not isinstance(self.sslmode, str) or self.sslmode not in {"disable", "require", "verify-ca", "verify-full"}:
            raise ValueError("PostgresConfig.sslmode must explicitly select TLS verification or disable it")

    def to_dict(self) -> dict[str, Any]:
        return {
            "host": self.host,
            "port": self.port,
            "database": self.database,
            "username": self.username,
            "credential_ref": self.credential_ref.to_dict(),
            "connect_timeout_seconds": self.connect_timeout_seconds,
            "sslmode": self.sslmode,
        }


@dataclass(frozen=True)
class PostgresColumnInfo:

    name: str
    neutral_type: str
    source_type: str
    nullable: bool | None = None
    precision: int | None = None
    scale: int | None = None

    def to_dict(self) -> dict[str, Any]:
        return {"name": self.name, "neutral_type": self.neutral_type, "source_type": self.source_type,
                **({"nullable": self.nullable, "precision": self.precision, "scale": self.scale}
                   if self.nullable is not None else {})}


@dataclass(frozen=True)
class PostgresTableInfo:

    schema_name: str
    name: str
    columns: tuple[PostgresColumnInfo, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_name": self.schema_name,
            "name": self.name,
            "columns": [column.to_dict() for column in self.columns],
        }


@dataclass(frozen=True)
class PostgresDiscovery:

    tables: tuple[PostgresTableInfo, ...] = ()

    @property
    def table_count(self) -> int:
        return len(self.tables)

    def get_table(self, schema_name: str, name: str) -> PostgresTableInfo | None:
        for table in self.tables:
            if table.schema_name == schema_name and table.name == name:
                return table
        return None

    def to_dict(self) -> dict[str, Any]:
        return {"tables": [table.to_dict() for table in self.tables]}


@dataclass(frozen=True)
class PostgresQueryResult:

    column_names: tuple[str, ...]
    rows: tuple[dict[str, Any], ...]
    stopped_reason: str = "complete"
    elapsed_seconds: float = 0.0
    rows_emitted: int = 0

    def to_dict(self) -> dict[str, Any]:
        return {
            "column_names": list(self.column_names),
            "rows": list(self.rows),
            "stopped_reason": self.stopped_reason,
            "elapsed_seconds": self.elapsed_seconds,
            "rows_emitted": self.rows_emitted,
        }

SecretResolver = Callable[[CredentialRef], str]


def _neutral_type(data_type: Any, udt_name: Any) -> str:
    source = str(data_type or udt_name or "").lower().strip()
    return _NEUTRAL_BY_PG_TYPE.get(source, "string")


def _neutral_types(sources: Iterable[str]) -> dict[str, str]:
    unique_sources = tuple(dict.fromkeys(sources))
    if not unique_sources:
        return {}
    types = rust_postgres.dispatch(
        "neutral_type", lambda: tuple(_neutral_type(source, None) for source in unique_sources),
        lambda: rust_postgres.neutral_types_native(unique_sources), mode_env=rust_postgres.NEUTRAL_TYPE_MODE_ENV,
    )
    return dict(zip(unique_sources, types, strict=True))


def _quote_identifier(identifier: str, *, label: str) -> str:
    parts = identifier.split(".")
    if not parts or any(not _IDENTIFIER_RE.fullmatch(part) for part in parts):
        raise PostgresUnsupportedQueryError(
            f"invalid {label} identifier {identifier!r}; only [A-Za-z_][A-Za-z0-9_]* "
            "segments are allowed (no raw SQL)",
            operation="compile",
        )
    return ".".join(f'"{part}"' for part in parts)


def _quote_column(column: str) -> str:
    if "." in column:
        raise PostgresUnsupportedQueryError(
            f"column reference {column!r} must be unqualified", operation="compile"
        )
    return _quote_identifier(column, label="column")


def _like_value_escape(value: str) -> str:
    return _LIKE_NEEDS_ESCAPE.sub(lambda m: "\\" + m.group(0), value)


def _expression_is_field_ref(expression: Expression) -> bool:
    return expression.kind == "field_ref" and not expression.children


def _compile_predicate(op: str, expression: Expression, values: Sequence[Any]) -> tuple[str, list[Any]]:
    if op not in ALLOWED_OPS:
        raise PostgresUnsupportedQueryError(
            f"operator {op!r} is not in the allowlist {sorted(ALLOWED_OPS)}",
            operation="compile",
        )
    if not _expression_is_field_ref(expression):
        raise PostgresUnsupportedQueryError(
            "predicates must reference a plain field_ref", operation="compile"
        )
    column = _quote_column(expression.name)
    values_list = list(values)

    if op == "eq":
        return f"{column} = %s", values_list
    if op == "ne":
        return f"{column} <> %s", values_list
    if op == "gt":
        return f"{column} > %s", values_list
    if op == "gte":
        return f"{column} >= %s", values_list
    if op == "lt":
        return f"{column} < %s", values_list
    if op == "lte":
        return f"{column} <= %s", values_list
    if op in {"in", "not_in"}:
        if not values_list:
            raise PostgresUnsupportedQueryError("set membership requires at least one value", operation="compile")
        placeholders = ", ".join(["%s"] * len(values_list))
        keyword = "IN" if op == "in" else "NOT IN"
        return f"{column} {keyword} ({placeholders})", values_list
    if op == "between":
        if len(values_list) != 2:
            raise PostgresUnsupportedQueryError("between requires exactly two values", operation="compile")
        return f"{column} BETWEEN %s AND %s", values_list
    if op == "is_null":
        return f"{column} IS NULL", []
    if op == "is_not_null":
        return f"{column} IS NOT NULL", []

    text_ops: dict[str, str] = {
        "contains": "LIKE",
        "not_contains": "NOT LIKE",
        "starts_with": "LIKE",
        "not_starts_with": "NOT LIKE",
        "ends_with": "LIKE",
        "not_ends_with": "NOT LIKE",
    }
    like_op = text_ops.get(op)
    if like_op is not None:
        if len(values_list) != 1 or values_list[0] is None:
            raise PostgresUnsupportedQueryError(f"{op} requires exactly one non-null value", operation="compile")
        escaped = _like_value_escape(str(values_list[0]))
        if op in {"contains", "not_contains"}:
            pattern = f"%{escaped}%"
        elif op in {"starts_with", "not_starts_with"}:
            pattern = f"{escaped}%"
        else:
            pattern = f"%{escaped}"
        return f"{column} {like_op} %s ESCAPE '\\'", [pattern]
    raise PostgresUnsupportedQueryError(
        f"operator {op!r} is not supported by the postgres query compiler", operation="compile"
    )


def _output_column_names(spec: QuerySpec) -> tuple[str, ...]:
    names: list[str] = []
    for item in spec.select:
        if item.alias:
            names.append(item.alias)
        elif _expression_is_field_ref(item.expression):
            names.append(item.expression.name)
        else:
            names.append("column")
    return tuple(names)


class PostgresConnector:

    kind = "postgresql"
    CAPABILITIES: ClassVar[ConnectorCapabilityContract] = ConnectorCapabilityContract(
        schema_version=SCHEMA_VERSION,
        connector_id="postgresql",
        implementation=CapabilitySupport.SUPPORTED,
        schema_discovery=SchemaDiscoveryLevel.FULL,
        supported_types=("string", "boolean", "integer", "float", "decimal", "date", "datetime", "binary"),
        auth=AuthSupport(kinds=(AuthKind.PASSWORD_REF,)),
        query=QuerySupport(kind=QueryKind.SQL, support=CapabilitySupport.SUPPORTED, dialect="postgresql"),
        pushdown=PushdownSupport(projection=True, filter=True, aggregation=False, limit=True, dialect="postgresql"),
        streaming_row_chunkable=True,
        cancelable=True,
        limits=LimitsSupport(row_limit=True, time_limit=True, cost_limit=False),
        error_semantics=ErrorSemantics(
            support=CapabilitySupport.SUPPORTED,
            categories=(
                ErrorCategory.AUTHENTICATION,
                ErrorCategory.AUTHORIZATION,
                ErrorCategory.NOT_FOUND,
                ErrorCategory.UNSUPPORTED,
                ErrorCategory.TIMEOUT,
                ErrorCategory.CANCELLED,
                ErrorCategory.UNAVAILABLE,
                ErrorCategory.SOURCE_ERROR,
            ),
            retryable=(ErrorCategory.TIMEOUT, ErrorCategory.UNAVAILABLE),
        ),
        native_rls=False,
        execution_modes=(ExecutionMode.LIVE,),
        requires_network=True,
        description=(
            "PostgreSQL connector: password_ref auth via opaque CredentialRef, bounded "
            "metadata discovery and typed QuerySpec queries (parameterized SQL only)."
        ),
    )

    def __init__(
        self,
        config: PostgresConfig,
        *,
        connection_factory: Callable[[PostgresConfig, str], Any] | None = None,
    ) -> None:
        if not isinstance(config, PostgresConfig):
            raise TypeError("config must be a PostgresConfig")
        self._config = config
        self._connection_factory = connection_factory or _default_connect
        self._connection: Any = None
        self._planner = QueryPlanner()
        self._secret_resolver: SecretResolver | None = None

    @property
    def config(self) -> PostgresConfig:
        return self._config

    @property
    def capability_contract(self) -> ConnectorCapabilityContract:
        return self.CAPABILITIES

    def connect(self, secret_resolver: SecretResolver) -> PostgresConnector:
        if self._connection is not None:
            return self
        if not callable(secret_resolver):
            raise CredentialResolutionError("secret_resolver must be a callable", operation="connect")
        self._secret_resolver = secret_resolver
        try:
            password = secret_resolver(self._config.credential_ref)
        except Exception as error:
            raise CredentialResolutionError(
                f"secret resolver failed for ref '{self._config.credential_ref.value}': {_sanitize(str(error))}",
                operation="connect",
            ) from error
        if not isinstance(password, str) or not password:
            raise CredentialResolutionError(
                f"secret resolver returned an unusable secret for ref '{self._config.credential_ref.value}'",
                operation="connect",
            )
        try:
            self._connection = self._connection_factory(self._config, password)
        except PostgresConnectorError:
            raise
        except Exception as error:
            raise PostgresConnectorError(_sanitize(str(error)), operation="connect") from error
        finally:
            password = ""
        return self

    def _require_connection(self) -> Any:
        if self._connection is None:
            raise PostgresConnectorError(
                "connection is not established; call connect(secret_resolver) first", operation="query"
            )
        return self._connection

    def close(self) -> None:
        connection, self._connection = self._connection, None
        if connection is not None:
            method = getattr(connection, "close", None)
            if callable(method):
                method()

    def __enter__(self) -> PostgresConnector:
        return self

    def __exit__(self, exc_type: Any, exc_value: Any, traceback: Any) -> None:
        self.close()

    def discover(
        self,
        *,
        schema_limit: int = 50,
        table_limit: int = 200,
        column_limit: int = 500,
    ) -> PostgresDiscovery:
        for name, value in (
            ("schema_limit", schema_limit),
            ("table_limit", table_limit),
            ("column_limit", column_limit),
        ):
            if isinstance(value, bool) or not isinstance(value, int) or value < 1:
                raise ValueError(f"{name} must be a positive int, got {value!r}")
        connection = self._require_connection()

        def fetch_all(sql: str, params: Sequence[Any]) -> list[tuple[Any, ...]]:
            cursor = None
            try:
                cursor = connection.cursor()
                cursor.execute(sql, tuple(params))
                return list(cursor.fetchall())
            except Exception as error:
                raise PostgresConnectorError(_sanitize(str(error)), operation="discover") from error
            finally:
                if cursor is not None:
                    cursor.close()

        schemas = [
            row[0]
            for row in fetch_all(
                """
                SELECT schema_name
                FROM information_schema.schemata
                WHERE schema_name NOT LIKE 'pg_%' AND schema_name <> 'information_schema'
                ORDER BY schema_name
                LIMIT %s
                """,
                (schema_limit,),
            )
        ]
        tables: list[tuple[str, str, list[tuple[str, str]]]] = []
        for schema in schemas:
            rows = fetch_all(
                """
                SELECT table_name
                FROM information_schema.tables
                WHERE table_schema = %s
                ORDER BY table_name
                LIMIT %s
                """,
                (schema, table_limit),
            )
            for (table_name,) in rows:
                columns = [(str(name), str(data_type or udt_name or "")) for name, data_type, udt_name
                           in fetch_all(_COLUMN_DISCOVERY_SQL, (schema, table_name, column_limit))]
                tables.append((str(schema), str(table_name), columns))
        neutral = _neutral_types(source for _, _, columns in tables for _, source in columns)
        return PostgresDiscovery(tuple(
            PostgresTableInfo(schema, table, tuple(
                PostgresColumnInfo(name, neutral[source], source) for name, source in columns
            )) for schema, table, columns in tables
        ))

    def discover_relation(self, schema_name: str, table_name: str, *, column_limit: int = 128) -> PostgresTableInfo:
        _quote_column(schema_name)
        _quote_column(table_name)
        if type(column_limit) is not int or not 1 <= column_limit <= 500:
            raise ValueError("Invalid column discovery budget")
        cursor = self._require_connection().cursor()
        try:
            cursor.execute("""SELECT column_name,data_type,udt_name,is_nullable,numeric_precision,numeric_scale
                FROM information_schema.columns WHERE table_schema=%s AND table_name=%s
                ORDER BY ordinal_position LIMIT %s""", (schema_name, table_name, column_limit + 1))
            rows = cursor.fetchall()
            if not rows or len(rows) > column_limit:
                raise ValueError("Relation is missing or exceeds the column budget")
            sources = [str(dtype or udt or "") for _, dtype, udt, _, _, _ in rows]
            neutral = _neutral_types(sources)
            return PostgresTableInfo(schema_name, table_name, tuple(
                PostgresColumnInfo(str(name), neutral[source], str(dtype), nullable == "YES", precision, scale)
                for (name, dtype, _, nullable, precision, scale), source in zip(rows, sources, strict=True)))
        except Exception as error:
            raise PostgresConnectorError(_sanitize(str(error)), operation="discover") from error
        finally:
            cursor.close()

    def plan(self, spec: QuerySpec, policy: QueryPolicy | None = None) -> Any:
        planner = QueryPlanner(policy) if policy is not None else self._planner
        return planner.plan(spec)

    def compile(self, spec: QuerySpec, *, row_cap: int | None = None) -> tuple[str, tuple[Any, ...]]:
        def python() -> tuple[str, tuple[Any, ...]]:
            query = replace(spec, limit=row_cap) if row_cap is not None and (spec.limit is None or spec.limit > row_cap) else spec
            return self._compile_python(query)

        return rust_postgres.dispatch(
            "compile", python, lambda: rust_postgres.compile_native(spec, row_cap),
            mode_env=rust_postgres.COMPILE_MODE_ENV, compared_errors=(PostgresUnsupportedQueryError,),
            equivalent=rust_postgres.same_compilation,
        )

    def _compile_python(self, spec: QuerySpec) -> tuple[str, tuple[Any, ...]]:
        table = _quote_identifier(spec.from_datasource, label="datasource")
        if not spec.select:
            raise PostgresUnsupportedQueryError(
                "policy requires an explicit select list (SELECT * is not allowed)", operation="compile"
            )
        select_sql: list[str] = []
        output_names = _output_column_names(spec)
        if len(set(output_names)) != len(output_names):
            raise PostgresUnsupportedQueryError("duplicate output column labels", operation="compile")
        if any("\x00" in name or len(name.encode("utf-8")) > 63 for name in output_names):
            raise PostgresUnsupportedQueryError(
                "output labels must contain no NUL and be at most 63 UTF-8 bytes", operation="compile"
            )
        for item in spec.select:
            if _expression_is_field_ref(item.expression):
                column = _quote_column(item.expression.name)
                if item.alias:
                    alias = item.alias.replace('"', '""').replace("%", "%%")
                    column += f' AS "{alias}"'
                select_sql.append(column)
            else:
                raise PostgresUnsupportedQueryError(
                    "only plain field_ref select items are supported "
                    "(aggregations and expressions are fail-closed unsupported)",
                    operation="compile",
                )
        where_clauses: list[str] = []
        params: list[Any] = []
        for predicate in [*spec.filters, *spec.selections]:
            fragment, fragment_params = _compile_predicate(
                predicate.op, predicate.expression, predicate.values
            )
            where_clauses.append(fragment)
            params.extend(fragment_params)

        sql = f"SELECT {', '.join(select_sql)} FROM {table}"
        if where_clauses:
            sql += " WHERE " + " AND ".join(where_clauses)
        if spec.group_by:
            raise PostgresUnsupportedQueryError(
                "group_by is fail-closed unsupported (aggregation pushdown=false)", operation="compile"
            )
        order_clauses: list[str] = []
        for key in spec.sort_by:
            if not _expression_is_field_ref(key.expression):
                raise PostgresUnsupportedQueryError("sort_by must reference a plain field_ref", operation="compile")
            direction = "ASC" if key.direction == "asc" else "DESC"
            order_clauses.append(f"{_quote_column(key.expression.name)} {direction}")
        if order_clauses:
            sql += " ORDER BY " + ", ".join(order_clauses)
        if spec.limit is not None:
            if isinstance(spec.limit, bool) or not isinstance(spec.limit, int) or spec.limit < 0:
                raise PostgresUnsupportedQueryError(f"limit must be a non-negative int, got {spec.limit!r}", operation="compile")
            sql += " LIMIT %s"
            params.append(spec.limit)
        return sql, tuple(params)

    def query(
        self,
        spec: QuerySpec,
        *,
        policy: QueryPolicy | None = None,
        limits: ConnectorLimits | None = None,
        cancel: CancelToken | Callable[[], bool] | None = None,
    ) -> PostgresQueryResult:
        effective_limits = limits or ConnectorLimits()
        max_rows = effective_limits.max_rows
        if max_rows is None:
            max_rows = _DEFAULT_MAX_ROWS
        max_seconds = effective_limits.max_seconds
        if max_seconds is None:
            max_seconds = _DEFAULT_MAX_SECONDS
        if not math.isfinite(max_seconds) or max_seconds > 2_147_483.647:
            raise ValueError("PostgreSQL statement timeout is outside the supported range")
        cancelled = _cancel_checker(cancel)
        start = _monotonic()
        if cancelled():
            return PostgresQueryResult((), (), stopped_reason="cancelled")
        if max_seconds == 0:
            return PostgresQueryResult((), (), stopped_reason="time_limit")
        if max_rows == 0:
            return PostgresQueryResult((), (), stopped_reason="row_limit")

        connection = self._require_connection()
        rollback = getattr(connection, "rollback", None)
        local_timeout = callable(rollback)
        planned = self.plan(spec, policy)
        sql, params = (self.compile(planned.query, row_cap=max_rows) if local_timeout
                       else self.compile(planned.query))
        cursor = None
        try:
            cursor = connection.cursor()
            if cancelled():
                return PostgresQueryResult((), (), stopped_reason="cancelled")
            remaining_seconds = max_seconds - (_monotonic() - start)
            if remaining_seconds <= 0:
                return PostgresQueryResult((), (), stopped_reason="time_limit")
            if local_timeout:
                if getattr(connection, "autocommit", False):
                    raise PostgresConnectorError("statement timeout requires a transaction", operation="query")
                timeout_ms = max(1, int(remaining_seconds * 1000))
                cursor.execute("SET LOCAL statement_timeout = %s", (timeout_ms,))
                if cancelled():
                    return PostgresQueryResult((), (), stopped_reason="cancelled")
            cursor.execute(sql, params)
            description = list(cursor.description or [])
            column_names = tuple(str(d[0]) for d in description)
            if len(set(column_names)) != len(column_names):
                raise PostgresConnectorError("driver returned duplicate output column labels", operation="query")
            rows: list[dict[str, Any]] = []
            stop_reason = "complete"
            while True:
                if cancelled():
                    stop_reason = "cancelled"
                    break
                if _monotonic() - start >= max_seconds:
                    stop_reason = "time_limit"
                    break
                remaining = max_rows - len(rows)
                if remaining == 0:
                    stop_reason = "row_limit"
                    break
                chunk = cursor.fetchmany(min(effective_limits.batch_size, remaining))
                if not chunk:
                    break
                for driver_row in chunk[:remaining]:
                    rows.append(dict(zip(column_names, driver_row, strict=False)))
            return PostgresQueryResult(
                column_names=column_names,
                rows=tuple(rows),
                stopped_reason=stop_reason,
                elapsed_seconds=_monotonic() - start,
                rows_emitted=len(rows),
            )
        except PostgresConnectorError:
            raise
        except Exception as error:
            if getattr(error, "pgcode", None) == "57014":
                return PostgresQueryResult(
                    (), (), stopped_reason="cancelled" if cancelled() else "time_limit",
                    elapsed_seconds=_monotonic() - start,
                )
            raise PostgresConnectorError(_sanitize(str(error)), operation="query") from error
        finally:
            try:
                if cursor is not None:
                    cursor.close()
            finally:
                if local_timeout:
                    rollback()

POSTGRESQL_CAPABILITY_CONTRACT = PostgresConnector.CAPABILITIES

__all__ = [
    "POSTGRESQL_CAPABILITY_CONTRACT",
    "CredentialResolutionError",
    "PostgresColumnInfo",
    "PostgresConfig",
    "PostgresConnector",
    "PostgresConnectorError",
    "PostgresDiscovery",
    "PostgresQueryResult",
    "PostgresTableInfo",
    "PostgresUnsupportedQueryError",
    "SecretResolver",
]
