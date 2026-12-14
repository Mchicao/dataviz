
from __future__ import annotations

import hashlib
import math
import re
import uuid
from collections.abc import Callable, Sequence
from dataclasses import asdict, dataclass
from time import monotonic
from typing import Any

from psycopg2.extensions import DATE, PYDATETIME, PYDATETIMETZ, new_type, register_type

from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.runtime.connectors.local import ConnectorLimits
from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import _arrow_schema, canonical_frames, canonical_json
from apps.dataviz_service.tabular.csv import (
    MAX_IMPORT_BYTES,
    MAX_IMPORT_ROWS,
    MAX_IMPORT_SECONDS,
    TabularBudgetExceeded,
)
from core.connectors import rust_postgres_compile as rust_postgres
from core.connectors.postgres import (
    PostgresColumnInfo,
    PostgresConfig,
    PostgresConnector,
    PostgresConnectorError,
    SecretResolver,
    _default_connect,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression

_IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,127}\Z")


def _register_finite_temporal_types(connection: Any) -> None:
    for oid, original in ((1082, DATE), (1114, PYDATETIME), (1184, PYDATETIMETZ)):
        def cast(value: str | None, cursor: Any, parser: Any = original) -> Any:
            if value in {"infinity", "-infinity"}:
                raise ValueError("PostgreSQL infinite temporal values are not representable.")
            return parser(value, cursor)
        register_type(new_type((oid,), f"DATAVIZ_FINITE_TEMPORAL_{oid}", cast), connection)


class SourceReadError(Exception):
    pass


def _schema_drift_python(projection: Sequence[DatasetPhysicalField], columns: Sequence[PostgresColumnInfo]) -> None:
    discovered = {column.name: column for column in columns}
    neutral = {"int64": "integer", "string": "string", "decimal": "decimal",
               "boolean": "boolean", "date": "date", "timestamp": "datetime"}
    for field in projection:
        column = discovered.get(field.name)
        if (column is None or column.neutral_type != neutral[field.physical_type]
                or column.nullable != field.nullable
                or (field.physical_type == "decimal" and
                    (column.precision, column.scale) != (field.precision, field.scale))
                or (field.physical_type == "timestamp" and column.source_type !=
                    ("timestamp with time zone" if field.timezone else "timestamp without time zone"))):
            raise ValueError("Configured source schema drift detected.")


def _schema_drift(projection: Sequence[DatasetPhysicalField], columns: Sequence[PostgresColumnInfo]) -> None:
    rust_postgres.dispatch(
        "schema_drift", lambda: _schema_drift_python(projection, columns),
        lambda: rust_postgres.schema_drift_native(projection, columns),
        mode_env=rust_postgres.SCHEMA_DRIFT_MODE_ENV, compared_errors=(ValueError, KeyError),
    )


@dataclass(frozen=True)
class PostgresSourceProfile:
    tenant_id: str
    project_id: str
    profile_id: str
    label: str
    allowed_principals: frozenset[str]
    config: PostgresConfig
    schema_name: str
    table_name: str
    projection: tuple[DatasetPhysicalField, ...]
    max_rows: int = MAX_IMPORT_ROWS
    max_bytes: int = MAX_IMPORT_BYTES
    max_seconds: float = MAX_IMPORT_SECONDS

    def __post_init__(self) -> None:
        rust_postgres.dispatch(
            "profile_admission", self._profile_admission_python,
            lambda: rust_postgres.profile_admission_native(
                self, rows_ceiling=MAX_IMPORT_ROWS, bytes_ceiling=MAX_IMPORT_BYTES, seconds_ceiling=MAX_IMPORT_SECONDS,
            ),
            mode_env=rust_postgres.PROFILE_ADMISSION_MODE_ENV,
            compared_errors=(ValueError, TypeError, OverflowError),
        )
        _arrow_schema(self.projection)

    def _profile_admission_python(self) -> None:
        if isinstance(self.config, PostgresConfig) and self.config.sslmode != "verify-full":
            raise ValueError("Configured extracts require verified TLS with sslmode=verify-full")
        if (any(not isinstance(value, str) or not _IDENTIFIER.fullmatch(value)
                for value in (self.schema_name, self.table_name))
                or not isinstance(self.config, PostgresConfig)
                or not self.allowed_principals or any(not item for item in self.allowed_principals)
                or any(not isinstance(value, str) or not value.strip() or len(value) > 128
                       or any(ord(ch) < 32 for ch in value)
                       for value in (self.tenant_id, self.project_id, self.profile_id, self.label))
                or not 1 <= len(self.projection) <= 128
                or any(not _IDENTIFIER.fullmatch(field.name) for field in self.projection)
                or len({field.name.casefold() for field in self.projection}) != len(self.projection)):
            raise ValueError("Invalid configured PostgreSQL profile")
        if (type(self.max_rows) is not int or not 1 <= self.max_rows <= MAX_IMPORT_ROWS
                or type(self.max_bytes) is not int or not 1 <= self.max_bytes <= MAX_IMPORT_BYTES
                or isinstance(self.max_seconds, bool) or not math.isfinite(self.max_seconds)
                or not 0 < self.max_seconds <= MAX_IMPORT_SECONDS
                or not math.isfinite(self.config.connect_timeout_seconds)
                or not 1 <= self.config.connect_timeout_seconds <= self.max_seconds):
            raise ValueError("Invalid configured PostgreSQL budgets")
        if any(field.physical_type == "float64" or
               (field.physical_type == "timestamp" and field.time_unit != "us") for field in self.projection):
            raise ValueError("Configured extracts require exact types and microsecond timestamps")

    @property
    def source_id(self) -> str:
        identity = {"tenant": self.tenant_id, "project": self.project_id, "profile": self.profile_id,
                    "config": self.config.to_dict(), "schema": self.schema_name, "table": self.table_name,
                    "projection": [asdict(field) for field in self.projection]}
        return "pgsrc_" + hashlib.sha256(canonical_json(identity)).hexdigest()


class PostgresSourceDirectory:

    def __init__(self, profiles: Sequence[PostgresSourceProfile], *, secret_resolver: SecretResolver,
                 connection_factory: Callable[[PostgresConfig, str], Any] | None = None) -> None:
        if not callable(secret_resolver):
            raise ValueError("An injected password-ref resolver is required")
        self._profiles = {(p.tenant_id, p.project_id, p.profile_id): p for p in profiles}
        if len(self._profiles) != len(profiles):
            raise ValueError("Duplicate configured PostgreSQL profiles")
        self._secret_resolver = secret_resolver
        self._connection_factory = connection_factory or _default_connect

    def available(self, tenant_id: str, project_id: str, principal_id: str) -> list[dict[str, Any]]:
        return [{"id": p.profile_id, "source_id": p.source_id, "name": p.label,
                 "schema": [asdict(field) for field in p.projection]}
                for p in self._profiles.values() if p.tenant_id == tenant_id and p.project_id == project_id
                and principal_id in p.allowed_principals]

    def resolve(self, tenant_id: str, project_id: str, principal_id: str, profile_id: str) -> PostgresSourceProfile:
        profile = self._profiles.get((tenant_id, project_id, profile_id))
        if profile is None or principal_id not in profile.allowed_principals:
            raise AccessDeniedError("Configured source is unavailable or not authorized.")
        return profile

    def read(self, profile: PostgresSourceProfile, schema: tuple[DatasetPhysicalField, ...], max_rows: int,
             *, authorize: Callable[[], None], cancel: Callable[[], bool] = lambda: False) -> Dataset:
        if schema != profile.projection:
            raise ValueError("Configured source schema changed; create a new source instead.")
        started = monotonic()
        guard = _ReadGuard(profile, min(max_rows, profile.max_rows), started, cancel)

        def connect(config: PostgresConfig, password: str) -> _BoundedConnection:
            guard.check()
            connection = self._connection_factory(config, password)
            try:
                _register_finite_temporal_types(connection)
                cursor = connection.cursor()
                try:
                    cursor.execute("SET TRANSACTION READ ONLY")
                    cursor.execute("SELECT set_config('statement_timeout', %s, true)",
                                   (str(max(1, int((profile.max_seconds - (monotonic() - started)) * 1000))),))
                finally:
                    cursor.close()
                return _BoundedConnection(connection, guard)
            except Exception:
                connection.close()
                raise

        authorize()
        guard.check()
        try:
            with PostgresConnector(profile.config, connection_factory=connect) as connector:
                connector.connect(self._secret_resolver)
                authorize()
                table = connector.discover_relation(profile.schema_name, profile.table_name)
                authorize()
                _schema_drift(schema, table.columns)
                guard.check()
                spec = QuerySpec(from_datasource=f"{profile.schema_name}.{profile.table_name}",
                    select=[SelectItem(Expression(kind="field_ref", name=field.name)) for field in schema])
                result = connector.query(spec, limits=ConnectorLimits(max_rows=guard.max_rows + 1,
                    max_seconds=profile.max_seconds, batch_size=256), cancel=cancel)
                guard.check()
                authorize()
                if result.stopped_reason != "complete" or len(result.rows) > guard.max_rows:
                    raise TabularBudgetExceeded("Source extraction did not complete within its budgets.")
                if result.column_names != tuple(field.name for field in schema):
                    raise ValueError("Source projection changed.")
                return Dataset.from_records(profile.source_id, result.rows, columns=result.column_names)
        except PostgresConnectorError:
            if guard.failure is not None:
                raise guard.failure from None
            raise SourceReadError("Configured PostgreSQL source could not be read.") from None
        except (AccessDeniedError, ValueError):
            raise
        except Exception:
            raise SourceReadError("Configured PostgreSQL source could not be read.") from None


class _ReadGuard:
    def __init__(self, profile: PostgresSourceProfile, max_rows: int, started: float,
                 cancel: Callable[[], bool]) -> None:
        self.profile, self.max_rows, self.started = profile, max_rows, started
        self.cancel = cancel
        self.rows = 0
        self.bytes = sum(len(frame) for frame in canonical_frames(profile.projection, iter(())))
        self.failure: Exception | None = None

    def check(self) -> None:
        try:
            if self.bytes > self.profile.max_bytes:
                raise TabularBudgetExceeded("Source exceeds the import scan byte budget.")
            if self.cancel() or monotonic() - self.started > self.profile.max_seconds:
                raise TabularBudgetExceeded("Source extraction cancelled or exceeded its time budget.")
        except Exception as exc:
            self.failure = exc
            raise

    def admit(self, rows: list[Any], names: tuple[str, ...]) -> None:
        self.check()
        try:
            self.rows += len(rows)
            if self.rows > self.max_rows:
                raise TabularBudgetExceeded("Source exceeds the import row budget.")
            frames = canonical_frames(self.profile.projection,
                (dict(zip(names, row, strict=True)) for row in rows))
            next(frames)
            next(frames)
            for frame in frames:
                self.bytes += len(frame)
                if self.bytes > self.profile.max_bytes:
                    raise TabularBudgetExceeded("Source exceeds the import scan byte budget.")
        except Exception as exc:
            self.failure = exc
            raise

    def statement_timeout_ms(self) -> str:
        self.check()
        return str(max(1, int((self.profile.max_seconds - (monotonic() - self.started)) * 1000)))


class _BoundedConnection:
    def __init__(self, connection: Any, guard: _ReadGuard) -> None:
        self.connection, self.guard = connection, guard

    def cursor(self) -> _BoundedCursor:
        return _BoundedCursor(self.connection, self.guard)

    def close(self) -> None:
        self.connection.close()


class _BoundedCursor:
    def __init__(self, connection: Any, guard: _ReadGuard) -> None:
        self.connection, self.guard = connection, guard
        self.cursor: Any = None

    @property
    def description(self) -> Any:
        return self.cursor.description

    def execute(self, sql: str, params: tuple[Any, ...]) -> None:
        self._refresh_timeout()
        metadata = "information_schema.columns" in sql
        self.cursor = self.connection.cursor() if metadata else self.connection.cursor(name="dv_extract_" + uuid.uuid4().hex)
        self.cursor.execute(sql, params)
        if not metadata:
            self._refresh_timeout()
            self.cursor.fetchmany(0)

    def fetchall(self) -> Any:
        self._refresh_timeout()
        return self.cursor.fetchall()

    def fetchmany(self, size: int) -> Any:
        self._refresh_timeout()
        rows = self.cursor.fetchmany(min(size, self.guard.max_rows - self.guard.rows + 1))
        self.guard.admit(rows, tuple(item[0] for item in self.cursor.description))
        return rows

    def _refresh_timeout(self) -> None:
        timeout = self.guard.statement_timeout_ms()
        control = self.connection.cursor()
        try:
            control.execute("SELECT set_config('statement_timeout', %s, true)", (timeout,))
        finally:
            control.close()

    def close(self) -> None:
        if self.cursor is not None:
            self.cursor.close()
