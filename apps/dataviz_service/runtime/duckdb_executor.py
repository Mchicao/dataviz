
from __future__ import annotations

import logging
import math
import os
import re
import tempfile
import threading
import time
from collections import OrderedDict, deque
from collections.abc import Callable, Iterator, Mapping
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, field, replace
from datetime import date, datetime
from datetime import time as clock_time
from decimal import Decimal
from functools import cache
from pathlib import Path
from typing import TYPE_CHECKING, Any
from weakref import WeakSet

from apps.dataviz_service.runtime.errors import (
    DataVizRuntimeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.relationship_keys import (
    BLANK_DATE_PART_KEY,
    INVALID_DATE_PART_KEY,
    ISO_TEMPORAL_PATTERN,
    check_key_schemas,
)
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.runtime.rust_compiler import (
    QueryCompilation,
    RustCompilerConfig,
    RustCompilerError,
    RustCompilerUnsupported,
    compile_query,
    compiler_request,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel, walk_expression

if TYPE_CHECKING:
    from apps.dataviz_service.runtime.relationships import LookupPlan
    from apps.dataviz_service.storage.postgres import DatasetManifest
    from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, StagedSnapshot

_AGG_NAMES = {"sum", "avg", "count", "min", "max", "count_distinct"}
_FILTER_OPS = {"eq", "ne", "in", "not_in", "between", "gt", "ge", "gte", "lt", "le", "lte",
               "is_null", "is_not_null"}
_RLS_BINARY = {"eq", "ne", "lt", "le", "gt", "ge", "and", "or"}
_RLS_TEXT = {"lower": str.lower, "upper": str.upper, "trim": lambda value: value.strip()}
_DATE_PARTS = {"year", "month", "day", "quarter"}
_LOGGER = logging.getLogger(__name__)
_MIB = 1024**2


@cache
def _resources() -> tuple[int, int]:
    cpus = getattr(os, "process_cpu_count", os.cpu_count)() or 1
    memory = 1024 * _MIB
    if os.name == "nt":
        import ctypes

        class MemoryStatus(ctypes.Structure):
            _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32),
                        ("total_physical", ctypes.c_uint64), ("remaining", ctypes.c_uint64 * 6)]

        status = MemoryStatus(length=ctypes.sizeof(MemoryStatus))
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            memory = status.total_physical
    else:
        try:
            memory = os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE")
        except (OSError, ValueError):
            pass
        try:
            memory = min(memory, int(Path("/sys/fs/cgroup/memory.max").read_text()))
        except (OSError, ValueError):
            pass
        try:
            quota, period = Path("/sys/fs/cgroup/cpu.max").read_text().split()
            cpus = min(cpus, max(1, int(quota) // int(period)))
        except (OSError, ValueError):
            pass
    return cpus, memory


def _default_concurrency() -> int:
    cpus, memory = _resources()
    return max(2, min(16, cpus // 2, memory // (768 * _MIB)))


def _memory_limit(slots: int) -> str:
    return f"{max(1, min(1024, _resources()[1] // (3 * slots * _MIB)))}MiB"


class UnsupportedQueryError(RuntimeError):
    pass


class QueryDeadlineExceededError(RuntimeError):
    pass


class QueryResultTooLargeError(DataVizRuntimeError):
    pass


@dataclass(frozen=True)
class DuckDBLimits:

    memory_limit: str = field(default_factory=lambda: _memory_limit(_default_concurrency()))
    threads: int = field(default_factory=lambda: max(1, min(6, _resources()[0] // 2)))
    deadline_seconds: float = 30.0
    max_result_rows: int = 10_000
    max_concurrent_queries: int = field(default_factory=_default_concurrency)
    max_tenant_queries: int = field(default_factory=lambda: _default_concurrency() // 2)
    session_cache_bytes: int = field(default_factory=lambda: min(1024 * _MIB, _resources()[1] // 16))
    max_spill_bytes: int = 1024**3

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[1-9][0-9]*\s*(?:[kmgt]i?)?b", self.memory_limit, re.IGNORECASE):
            raise ValueError("DuckDB memory_limit must be a positive byte size")
        if not math.isfinite(self.deadline_seconds) or self.deadline_seconds <= 0:
            raise ValueError("DuckDB deadline_seconds must be finite and positive")
        if any(type(v) is not int or v < 1 for v in (
            self.threads, self.max_result_rows, self.max_concurrent_queries, self.max_tenant_queries,
        )):
            raise ValueError("DuckDB threads, row and concurrency limits must be positive integers")
        if self.max_tenant_queries > max(1, self.max_concurrent_queries - 1):
            raise ValueError("DuckDB tenant concurrency must leave capacity for other tenants")
        if any(type(v) is not int or v < 0 for v in (self.session_cache_bytes, self.max_spill_bytes)):
            raise ValueError("DuckDB cache and spill budgets must be non-negative integers")

    @classmethod
    def from_environment(cls) -> DuckDBLimits:
        defaults = cls()
        slots = int(os.getenv("DATAVIZ_DUCKDB_MAX_CONCURRENT_QUERIES", defaults.max_concurrent_queries))
        return cls(
            memory_limit=os.getenv("DATAVIZ_DUCKDB_MEMORY_LIMIT", _memory_limit(max(1, slots))),
            threads=int(os.getenv("DATAVIZ_DUCKDB_THREADS", defaults.threads)),
            deadline_seconds=float(os.getenv("DATAVIZ_DUCKDB_DEADLINE_SECONDS", defaults.deadline_seconds)),
            max_result_rows=int(os.getenv("DATAVIZ_DUCKDB_MAX_RESULT_ROWS", defaults.max_result_rows)),
            max_concurrent_queries=slots,
            max_tenant_queries=int(os.getenv("DATAVIZ_DUCKDB_MAX_TENANT_QUERIES", max(1, slots // 2))),
            session_cache_bytes=int(os.getenv("DATAVIZ_DUCKDB_SESSION_CACHE_BYTES", defaults.session_cache_bytes)),
            max_spill_bytes=int(os.getenv("DATAVIZ_DUCKDB_MAX_SPILL_BYTES", defaults.max_spill_bytes)),
        )


@dataclass(frozen=True)
class _SnapshotQuery(QueryCompilation):
    derived: tuple[str, ...]


@dataclass
class _Session:
    connection: Any
    directory: tempfile.TemporaryDirectory[str]
    views: tuple[tuple[str, DatasetManifest], ...]
    identity: tuple[bytes, ...] | None = None
    cost: int = 0
    verified: set[str] = field(default_factory=set)

    def close(self) -> None:
        try:
            self.connection.close()
        finally:
            self.directory.cleanup()


_SessionKey = tuple["DatasetSnapshotStorage", str, tuple[tuple[str, str], ...], DuckDBLimits]
_SnapshotView = tuple[str, "DatasetManifest", str | None]
_KEY_TYPES = frozenset({"string", "int64", "boolean", "date"})
_ISO_TEXT = r"^[0-9]{4}-[0-9]{2}-[0-9]{2}([T ]([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9](\.[0-9]{1,6})?)?)?$"
_DAY_US = 86_400_000_000


@dataclass(frozen=True, eq=False)
class WindowedDataset(Dataset):
    has_more: bool = False
    total_rows: int | None = None

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Dataset):
            return NotImplemented
        return (self.name, self.columns, self.rows) == (other.name, other.columns, other.rows)


def window_rows(rows: tuple[Any, ...], query: QuerySpec, max_result_rows: int) -> tuple[tuple[Any, ...], bool]:
    if query.limit is not None and query.limit <= max_result_rows:
        return rows[:query.limit], len(rows) > query.limit
    if len(rows) > max_result_rows:
        raise QueryResultTooLargeError(f"Query exceeds max_result_rows ({max_result_rows}).")
    return rows, False


def windowed(dataset: Dataset, query: QuerySpec, has_more: bool) -> Dataset:
    if query.limit is None and query.offset is None:
        return dataset
    offset = query.offset or 0
    total = None if has_more or (offset and not dataset.rows) else offset + len(dataset.rows)
    return WindowedDataset(dataset.name, dataset.columns, dataset.rows, has_more, total)


def _identifier(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def _date_part_key_sql(reference: str, field: Any) -> str:
    if field.physical_type == "date":
        return reference
    if field.physical_type == "timestamp":
        return f"CAST({reference} AS DATE)"
    return f"CAST(substr({reference}, 1, 10) AS DATE)"


def _date_part_checks(view: str, field: Any, unique: bool) -> list[tuple[str, str]]:
    column = _identifier(field.name)
    checks = []
    if field.physical_type == "string":
        checks.append((
            f"SELECT 1 FROM {_identifier(view)} WHERE {column} IS NOT NULL AND ("
            f"NOT regexp_full_match({column}, '{ISO_TEMPORAL_PATTERN}') "
            f"OR substr({column}, 1, 4) = '0000' "
            f"OR TRY_CAST(substr({column}, 1, 10) AS DATE) IS NULL) LIMIT 1",
            INVALID_DATE_PART_KEY,
        ))
    if unique:
        checks.append((f"SELECT 1 FROM {_identifier(view)} WHERE {column} IS NULL LIMIT 1", BLANK_DATE_PART_KEY))
    return checks


class DuckDBQueryExecutor:

    def __init__(self, *, limits: DuckDBLimits | None = None, work_dir: Path | None = None,
                 compiler: RustCompilerConfig | None = None) -> None:
        self.limits = limits or DuckDBLimits()
        self.work_dir = work_dir or Path(".cache/duckdb_workers")
        self.compiler = compiler or RustCompilerConfig.from_environment()
        self._sessions: OrderedDict[_SessionKey, deque[_Session]] = OrderedDict()
        self._session_bytes = 0
        self._storages: WeakSet[DatasetSnapshotStorage] = WeakSet()
        self._lock = threading.Lock()
        self._admission = threading.Condition(self._lock)
        self._running: dict[str, int] = {}
        self._generations: dict[str, int] = {}
        self._closed = False

    def close(self) -> None:
        with self._lock:
            self._closed = True
            while self._sessions:
                for session in self._sessions.popitem()[1]:
                    session.close()
            self._session_bytes = 0

    def evict_tenant(self, tenant_id: str) -> None:
        with self._lock:
            if tenant_id in self._running:
                self._generations[tenant_id] = self._generations.get(tenant_id, 0) + 1
            for key in tuple(self._sessions):
                if key[1] == tenant_id:
                    for session in self._sessions.pop(key):
                        self._session_bytes -= session.cost
                        session.close()
            storages = tuple(self._storages)
        for storage in storages:
            storage.evict_tenant(tenant_id)

    def _compile_expression(
        self, expression: Any, parameters: Mapping[str, Any] | None, fields: Mapping[str, Any],
        params: list[Any], aggregates: list[str], dataset_name: str | None = None,
    ) -> str:
        kind = expression.kind
        if kind == "parameter_ref":
            if parameters is None or expression.name not in parameters:
                raise UnsupportedQueryError("Unknown query parameter.")
            expression = Expression(kind="literal", value=parameters[expression.name])
            kind = expression.kind
        if kind == "literal":
            value = expression.value
            if value is None:
                return "NULL"
            if isinstance(value, float) and value != value or value in (float("inf"), float("-inf")):
                raise UnsupportedQueryError("non-finite float literal")
            if isinstance(value, Decimal) and not value.is_finite():
                raise UnsupportedQueryError("non-finite decimal literal")
            params.append(value)
            return "?"
        if kind == "field_ref":
            if (expression.entity not in {"", None, dataset_name}
                    or expression.name not in fields):
                raise UnsupportedQueryError(f"field_ref fuera del dataset físico: {expression.name!r}")
            return _identifier(expression.name)
        if kind == "func" and expression.name in _DATE_PARTS and len(expression.children) == 1:
            inner = self._compile_expression(expression.children[0], parameters, fields, params, aggregates, dataset_name)
            return f"{expression.name.upper()}({inner})"
        if kind == "agg":
            if expression.name not in _AGG_NAMES or not expression.children:
                raise UnsupportedQueryError(f"agg no soportado: {expression.name!r}")
            argument = expression.children[0]
            if argument.kind == "agg" and argument.name in {"sum", "min", "max"} and len(argument.children) == 1:
                argument = argument.children[0]
            inner = self._compile_expression(argument, parameters, fields, params, aggregates, dataset_name)
            name: str = expression.name
            if argument.kind == "field_ref" and fields[argument.name].physical_type == "float64":
                name = {"sum": "fsum", "avg": "favg"}.get(name, name)
            aggregate = self._compile_aggregate(name, inner)
            aggregates.append(aggregate)
            if len(expression.children) == 2:
                predicate = self._compile_expression(
                    expression.children[1], parameters, fields, params, aggregates, dataset_name)
                return f"{aggregate} FILTER (WHERE {predicate})"
            return aggregate
        if kind == "binary":
            if expression.op not in {"add", "sub", "mul", "div", "mod",
                                     "eq", "ne", "gt", "ge", "lt", "le"}:
                raise UnsupportedQueryError(f"operador binario no soportado: {expression.op!r}")
            left = self._compile_expression(
                expression.children[0], parameters, fields, params, aggregates, dataset_name)
            right = self._compile_expression(
                expression.children[1], parameters, fields, params, aggregates, dataset_name)
            op = expression.op
            if op == "div":
                return f"({left}) / NULLIF(({right}), 0)"
            if op == "mod":
                return f"({left}) % NULLIF(({right}), 0)"
            if op in {"eq", "ne"}:
                null_safe = "IS NOT DISTINCT FROM" if op == "eq" else "IS DISTINCT FROM"
                return f"({left}) {null_safe} ({right})"
            sql_op = {"add": "+", "sub": "-", "mul": "*",
                      "gt": ">", "ge": ">=", "lt": "<", "le": "<=",
                      "and": "AND", "or": "OR"}[op]
            return f"({left}) {sql_op} ({right})"
        if kind == "conditional" and len(expression.children) == 3:
            condition, then, otherwise = (
                self._compile_condition(expression.children[0], parameters, fields, params, aggregates, dataset_name),
                self._compile_expression(expression.children[1], parameters, fields, params, aggregates, dataset_name),
                self._compile_expression(expression.children[2], parameters, fields, params, aggregates, dataset_name),
            )
            return f"(CASE WHEN {condition} THEN {then} ELSE {otherwise} END)"
        if kind == "func" and expression.name == "date_diff" and len(expression.children) == 2:
            start, end = expression.children
            types = {self._scalar_type(child, fields) for child in (start, end)}
            if start.kind != "field_ref" or end.kind != "field_ref" or len(types) != 1:
                raise UnsupportedQueryError("date_diff requires two columns of one temporal type.")
            left = self._compile_expression(start, parameters, fields, params, aggregates, dataset_name)
            right = self._compile_expression(end, parameters, fields, params, aggregates, dataset_name)
            if types == {"date"}:
                return f"(({right}) - ({left}))"
            if types != {"string"}:
                raise UnsupportedQueryError("date_diff requires ISO text or date columns.")
            span = f"(epoch_us(CAST({right} AS TIMESTAMP)) - epoch_us(CAST({left} AS TIMESTAMP)))"
            pattern = "'" + _ISO_TEXT + "'"
            return (f"(CASE WHEN {left} IS NULL OR {right} IS NULL THEN NULL "
                    f"WHEN regexp_full_match({left}, {pattern}) AND regexp_full_match({right}, {pattern}) "
                    f"THEN ({span} - ((({span}) % {_DAY_US} + {_DAY_US}) % {_DAY_US})) // {_DAY_US} "
                    "ELSE error('date_diff requires ISO dates') END)")
        raise UnsupportedQueryError(f"expresión no soportada por DuckDB: {kind!r}")

    def _compile_condition(
        self, expression: Any, parameters: Mapping[str, Any] | None, fields: Mapping[str, Any],
        params: list[Any], aggregates: list[str], dataset_name: str | None,
    ) -> str:
        if expression.kind == "unary" and expression.op == "not" and len(expression.children) == 1:
            inner = self._compile_condition(expression.children[0], parameters, fields, params, aggregates, dataset_name)
            return f"(NOT {inner})"
        if expression.kind != "binary" or len(expression.children) != 2:
            raise UnsupportedQueryError("Conditional requires a boolean comparison.")
        if expression.op in {"and", "or"}:
            left, right = (self._compile_condition(child, parameters, fields, params, aggregates, dataset_name)
                           for child in expression.children)
            return f"({left} {expression.op.upper()} {right})"
        if expression.op not in {"eq", "ne", "gt", "ge", "lt", "le"}:
            raise UnsupportedQueryError("Conditional requires a boolean comparison.")
        types = {self._scalar_type(child, fields) for child in expression.children} - {"null"}
        if None in types or len(types) > 1 and types not in ({"int", "float"}, {"int", "decimal"}):
            raise UnsupportedQueryError("Conditional comparison requires compatible scalar types.")
        sql = self._compile_expression(expression, parameters, fields, params, aggregates, dataset_name)
        return f"COALESCE({sql}, FALSE)"

    @staticmethod
    def _scalar_type(expression: Any, fields: Mapping[str, Any]) -> str | None:
        if expression.kind == "literal":
            value = expression.value
            if value is None:
                return "null"
            return {bool: "boolean", int: "int", float: "float", Decimal: "decimal", str: "string"}.get(type(value))
        if expression.kind == "field_ref" and expression.name in fields:
            physical = fields[expression.name].physical_type
            return {"int64": "int", "float64": "float"}.get(physical, physical)
        return None

    @staticmethod
    def _compile_aggregate(name: str, inner: str) -> str:
        if name == "count":
            return f"COUNT({inner})"
        if name == "count_distinct":
            return f"COUNT(DISTINCT ({inner}))"
        return f"{name.upper()}({inner})"

    def _compile_filter(
        self, predicate: Predicate, fields: Mapping[str, Any], params: list[Any], dataset_name: str,
    ) -> str:
        expr = predicate.expression
        physical = None
        if expr.kind == "field_ref":
            physical = fields[expr.name]
            kind = physical.physical_type
        elif (expr.kind == "func" and expr.name in _DATE_PARTS and len(expr.children) == 1
              and expr.children[0].kind == "field_ref"):
            kind = "int64"
        else:
            raise UnsupportedQueryError("Unsupported filter expression.")
        target = self._compile_expression(expr, None, fields, params, [], dataset_name)
        text_op = predicate.op.removeprefix("not_")
        if text_op in {"contains", "starts_with", "ends_with"} and kind == "string":
            params.append(str(predicate.values[0]).casefold())
            negate = "NOT " if predicate.op.startswith("not_") else ""
            return f"{negate}{text_op}(snapshot_casefold({target}), ?)"
        if predicate.op not in _FILTER_OPS:
            raise UnsupportedQueryError(f"filtro no soportado: {predicate.op!r}")
        values = [_filter_operand(kind, operand, physical) for operand in predicate.values]
        if predicate.op in {"is_null", "is_not_null"}:
            return f"({target}) IS {'NOT ' if predicate.op == 'is_not_null' else ''}NULL"
        if predicate.op == "eq":
            params.append(values[0])
            return f"({target}) IS NOT DISTINCT FROM ?"
        if predicate.op == "ne":
            params.append(values[0])
            return f"({target}) IS DISTINCT FROM ?"
        if predicate.op in {"in", "not_in"}:
            if not values:
                return "FALSE" if predicate.op == "in" else "TRUE"
            parts = [f"({target}) IS NOT DISTINCT FROM ?" for _ in values]
            params.extend(values)
            joined = " OR ".join(parts) if predicate.op == "in" else " AND ".join(
                f"NOT ({part})" for part in parts)
            return f"({joined})"
        if predicate.op == "between":
            params.extend([values[0], values[1]])
            return f"({target}) BETWEEN ? AND ?"
        sql_op = {"gt": ">", "ge": ">=", "gte": ">=", "lt": "<", "le": "<=", "lte": "<="}[predicate.op]
        params.append(values[0])
        return f"({target}) {sql_op} ?"

    def _compile_rls(
        self, model: SemanticModel | None, dataset_name: str, principal: Any,
        rls_roles: frozenset[str], fields: Mapping[str, Any], params: list[Any],
    ) -> str:
        if model is None or not model.rls_intents:
            return "TRUE"
        if principal is None:
            raise UnsupportedQueryError("RLS requiere principal autenticado")
        if model.relationships:
            raise UnsupportedQueryError("RLS con relaciones no soportado en DuckDB")
        if dataset_name not in {entity.name for entity in model.entities}:
            raise UnsupportedQueryError("RLS datasource sin entidad canónica")
        require_physical_rls_identity(model, dataset_name)
        policies = [policy for policy in model.rls_intents if policy.entity == dataset_name]
        compiled_policies: list[tuple[str, list[Any]]] = []
        for policy in policies:
            self._validate_rls_boolean(policy.expression, fields)
            if any(not isinstance(role, str) or not role.strip() for role in policy.roles):
                raise UnsupportedQueryError("RLS role inválido")
            policy_params: list[Any] = []
            compiled_policies.append((
                self._compile_rls_expression(policy.expression, dataset_name, principal,
                                             fields, policy_params), policy_params))
        active = [policy for policy in policies if not policy.roles
                  or rls_roles.intersection(policy.roles)]
        if any(policy.roles for policy in policies) and not any(policy.roles for policy in active):
            return "FALSE"
        compiled = []
        for policy, (sql, policy_params) in zip(policies, compiled_policies, strict=True):
            if not policy.roles or rls_roles.intersection(policy.roles):
                compiled.append(sql)
                params.extend(policy_params)
        if not compiled:
            return "TRUE"
        return " AND ".join(f"({part}) IS TRUE" for part in compiled)

    def _validate_rls_boolean(self, expression: Any, fields: Mapping[str, Any]) -> None:
        if expression.kind == "literal" and type(expression.value) is bool:
            return
        if expression.kind == "field_ref" and expression.name in fields:
            if (fields[expression.name].physical_type == "boolean"
                    and expression.data_type.value == "boolean"):
                return
        if expression.kind == "binary" and expression.op in {"eq", "ne", "lt", "le", "gt", "ge"}:
            return
        if expression.kind == "func" and expression.name in {"contains", "is_blank"}:
            return
        if ((expression.kind == "binary" and expression.op in {"and", "or"})
                or (expression.kind == "unary" and expression.op == "not")):
            for child in expression.children:
                self._validate_rls_boolean(child, fields)
            return
        raise UnsupportedQueryError("RLS policy must return a boolean")

    def _compile_rls_expression(
        self, expression: Any, dataset_name: str, principal: Any,
        fields: Mapping[str, Any], params: list[Any],
    ) -> str:
        kind = expression.kind
        if kind == "literal":
            if expression.value is not None and type(expression.value) not in {str, bool, int, float}:
                raise UnsupportedQueryError("tipo literal RLS fuera del subconjunto")
            if isinstance(expression.value, float) and (
                    expression.value != expression.value or expression.value in (float("inf"), float("-inf"))):
                raise UnsupportedQueryError("literal RLS no finito")
            return self._compile_expression(expression, None, fields, params, [])
        if kind == "principal":
            attribute = expression.name or "id"
            if attribute not in {"id", "tenant_id", "email"} or principal is None:
                raise UnsupportedQueryError("atributo de identidad RLS no confiable")
            value = getattr(principal, attribute, None)
            if not isinstance(value, str) or not value.strip():
                raise UnsupportedQueryError("identidad RLS ausente")
            params.append(value)
            return "?"
        if kind == "field_ref":
            if expression.entity not in {"", dataset_name} or expression.name not in fields:
                raise UnsupportedQueryError("RLS requiere campo físico de su entidad")
            if fields[expression.name].physical_type not in {"string", "boolean", "int64", "float64"}:
                raise UnsupportedQueryError("tipo escalar RLS fuera del subconjunto")
            column = _identifier(expression.name)
            if fields[expression.name].physical_type == "float64":
                return f"CASE WHEN NOT isfinite({column}) THEN error('Invalid RLS value') ELSE {column} END"
            return column
        if kind == "func":
            name = expression.name
            if len(expression.children) != (2 if name == "contains" else 1):
                raise UnsupportedQueryError("Invalid RLS function arity.")
            args = [self._compile_rls_expression(child, dataset_name, principal, fields, params)
                    for child in expression.children]
            types = [self._rls_scalar_type(child, fields) for child in expression.children]
            if name == "is_blank":
                return f"COALESCE({args[0]}, '') = ''" if types[0] == "string" else f"({args[0]}) IS NULL"
            if any(arg not in {"string", "null"} for arg in types):
                raise UnsupportedQueryError("RLS text operations require string arguments.")
            if name == "contains":
                return f"COALESCE(contains({args[0]}, COALESCE({args[1]}, 'None')), FALSE)"
            if name in _RLS_TEXT:
                return f"snapshot_{name}({args[0]})"
            raise UnsupportedQueryError("Unsupported RLS function.")
        if kind == "binary" and expression.op in _RLS_BINARY:
            if expression.op in {"and", "or"}:
                self._validate_rls_boolean(expression, fields)
            else:
                types = {self._rls_scalar_type(child, fields) for child in expression.children} - {"null"}
                if len(types) > 1:
                    raise UnsupportedQueryError("comparación RLS requiere tipos compatibles sin coerción")
            left = self._compile_rls_expression(
                expression.children[0], dataset_name, principal, fields, params)
            right = self._compile_rls_expression(
                expression.children[1], dataset_name, principal, fields, params)
            if expression.op in {"eq", "ne"}:
                sql_op = "=" if expression.op == "eq" else "<>"
                return f"({left}) {sql_op} ({right})"
            sql_op = {"lt": "<", "le": "<=", "gt": ">", "ge": ">=",
                      "and": "AND", "or": "OR"}[expression.op]
            return f"({left}) {sql_op} ({right})"
        if kind == "unary" and expression.op == "not":
            self._validate_rls_boolean(expression, fields)
            inner = self._compile_rls_expression(
                expression.children[0], dataset_name, principal, fields, params)
            return f"(NOT ({inner}))"
        raise UnsupportedQueryError("expresión RLS fuera del subconjunto DuckDB")

    @staticmethod
    def _rls_scalar_type(expression: Any, fields: Mapping[str, Any]) -> str:
        if expression.kind == "literal":
            value = expression.value
            if value is None:
                return "null"
            if type(value) is int:
                if not -(2**63) <= value < 2**63:
                    raise UnsupportedQueryError("RLS integer outside the signed 64-bit range.")
                return "int64"
            if type(value) is float:
                return "float64"
            return "boolean" if type(value) is bool else "string"
        if expression.kind == "principal" or (expression.kind == "func" and expression.name in _RLS_TEXT):
            return "string"
        if expression.kind == "field_ref":
            return fields[expression.name].physical_type
        return "boolean"

    def _validate_projection(
        self, query: QuerySpec, model: SemanticModel | None, fields: Mapping[str, Any],
        dataset_name: str,
    ) -> _SnapshotQuery:
        parameters = {p.name: p.default_value for p in model.parameters} if model else {}
        parameters.update(query.parameters)
        resolve = _resolver(model, dataset_name)
        select = query.select or [SelectItem(Expression(kind="field_ref", name=name)) for name in fields]
        group = [resolve(expr) for expr in query.group_by]
        expressions = [resolve(item.expression) for item in select]
        grouped = bool(group) or any(
            node.kind == "agg" for item, expr in zip(select, expressions, strict=True)
            if item.expression.kind != "field_ref" for node in walk_expression(expr))
        params: list[Any] = []
        derived_params: list[Any] = []
        aggregates: list[str] = []
        derived: list[str] = []
        columns: dict[Expression, str] = {}

        def column(expr: Expression) -> str:
            if expr.kind == "field_ref":
                return self._compile_expression(expr, parameters, fields, params, [], dataset_name)
            if expr.kind not in {"lod", "func"}:
                raise UnsupportedQueryError("Unsupported grouping expression.")
            if expr not in columns:
                if expr.kind == "lod":
                    sql = self._compile_lod(expr, group, parameters, fields, derived_params, dataset_name)
                else:
                    sql = self._compile_expression(expr, parameters, fields, derived_params, [], dataset_name)
                alias = f'"__snapshot_derived_{len(columns)}"'
                derived.append(f"({sql}) AS {alias}")
                columns[expr] = alias
            return columns[expr]

        def bucket_parts(lod: Expression) -> tuple[str, str]:
            alias = column(lod)
            keys = self._lod_dimensions(lod, group)
            return alias, "struct_pack(" + ", ".join(
                [*(f"k{index} := {column(key)}" for index, key in enumerate(keys)), f"v := {alias}"]) + ")"

        def include_aggregate(name: str, lod: Expression, condition: Expression | None) -> str:
            predicate = None if condition is None else self._compile_expression(
                condition, parameters, fields, params, aggregates, dataset_name)
            return self._bucket_aggregate(name, *bucket_parts(lod), predicate)

        group_sql = ", ".join(column(expr) for expr in group)
        projections: list[str] = []
        output: list[str] = []
        seen: dict[str, int] = {}
        for item, expr in zip(select, expressions, strict=True):
            if expr in group:
                sql = column(expr)
            elif expr.kind == "lod":
                sql = column(expr)
                if grouped:
                    sql = (include_aggregate("sum", expr, None) if expr.name == "include"
                           else f'FIRST({sql} ORDER BY "__snapshot_row")')
                    aggregates.append(sql)
            elif (expr.kind == "agg" and len(expr.children) <= 2
                  and expr.children[0].kind == "lod" and expr.children[0].name == "include"):
                condition = expr.children[1] if len(expr.children) == 2 else None
                sql = include_aggregate(expr.name, expr.children[0], condition)
                aggregates.append(sql)
            else:
                sql = self._compile_expression(expr, parameters, fields, params, aggregates, dataset_name)
            base = item.alias or (item.expression.name if item.expression.kind in {"field_ref", "measure_ref"} else "")
            if not base:
                raise UnsupportedQueryError("Calculated projections require an alias.")
            count = seen.get(base, 0)
            name = base if count == 0 else f"{base}_{count}"
            seen[base] = count + 1
            projections.append(f"({sql}) AS {_identifier(name)}")
            output.append(name)

        filter_params: list[Any] = []
        filters = []
        for predicate in (*query.filters, *query.selections):
            predicate = replace(predicate, expression=resolve(predicate.expression))
            sql = self._compile_filter(predicate, fields, filter_params, dataset_name)
            filters.append(f"({sql})")
        order = _order_by(query, select, output, resolve, bool(aggregates))
        return _SnapshotQuery(tuple(projections), tuple(output), group_sql, bool(aggregates),
                              " AND ".join(filters), (*params, *derived_params), tuple(filter_params),
                              order, tuple(derived))

    @staticmethod
    def _bucket_aggregate(name: str, alias: str, struct: str, predicate: str | None) -> str:
        if name in {"count", "count_distinct"}:
            where = " AND ".join(part for part in (f"{alias} IS NOT NULL", predicate) if part)
            inner = f"({struct})" if name == "count" else alias
            return f"COUNT(DISTINCT {inner}) FILTER (WHERE {where})"
        rows = f"list({struct})" + (f" FILTER (WHERE {predicate})" if predicate else "")
        return f"list_{name}(list_transform(list_distinct({rows}), lambda s: s.v))"

    @staticmethod
    def _lod_dimensions(expression: Expression, group: list[Expression]) -> list[Expression]:
        dimensions = list(expression.children[1:])
        if expression.name == "fixed":
            return dimensions
        if any(item.kind != "field_ref" for item in group):
            raise UnsupportedQueryError("LOD group requires physical dimensions.")
        if expression.name == "exclude":
            excluded = {(item.entity, item.name) for item in dimensions}
            return [item for item in group if (item.entity, item.name) not in excluded]
        known = {(item.entity, item.name) for item in group}
        return [*group, *(item for item in dimensions if (item.entity, item.name) not in known)]

    def _compile_lod(
        self, expression: Expression, group: list[Expression], parameters: Mapping[str, Any],
        fields: Mapping[str, Any], params: list[Any], dataset_name: str,
    ) -> str:
        body, *dimensions = expression.children
        if body.kind != "agg" or any(item.kind != "field_ref" for item in dimensions):
            raise UnsupportedQueryError("LOD requires physical dimensions and an aggregate.")
        sql = self._compile_expression(body, parameters, fields, params, [], dataset_name)
        partition = ", ".join(self._compile_expression(item, parameters, fields, params, [], dataset_name)
                              for item in self._lod_dimensions(expression, group))
        return f"{sql} OVER (PARTITION BY {partition})" if partition else f"{sql} OVER ()"

    def _compile_query(
        self, query: QuerySpec, model: SemanticModel | None, fields: Mapping[str, Any],
        dataset_name: str, principal: Any, rls_roles: frozenset[str],
    ) -> tuple[QueryCompilation, str, list[Any]]:
        mode = self.compiler.mode
        payload = None
        if mode != "python":
            try:
                payload = compiler_request(query, model, fields, dataset_name)
            except RustCompilerUnsupported as exc:
                _LOGGER.info("query_compiler", extra={"compiler_mode": mode,
                             "compiler_outcome": "unsupported", "compiler_backend": "python" if mode == "shadow" else "none"})
                if mode == "rust":
                    raise UnsupportedQueryError("Rust query compiler input is unsupported.") from exc
        rls_params: list[Any] = []
        rls_sql = self._compile_rls(model, dataset_name, principal, rls_roles, fields, rls_params)
        if mode == "rust":
            assert payload is not None
            try:
                compiled = compile_query(payload, self.compiler)
            except RustCompilerUnsupported as exc:
                _LOGGER.info("query_compiler", extra={"compiler_mode": mode,
                             "compiler_outcome": "unsupported", "compiler_backend": "none"})
                raise UnsupportedQueryError("Rust query compiler does not support this query.") from exc
            except RustCompilerError:
                _LOGGER.warning("query_compiler", extra={"compiler_mode": mode,
                                "compiler_outcome": "failed", "compiler_backend": "none"})
                raise
            _LOGGER.info("query_compiler", extra={"compiler_mode": mode,
                         "compiler_outcome": "compiled", "compiler_backend": "rust"})
        else:
            compiled = self._validate_projection(query, model, fields, dataset_name)
            if mode == "shadow" and payload is not None:
                try:
                    candidate = compile_query(payload, self.compiler)
                    outcome = "matched" if compiled.parity_key() == candidate.parity_key() else "mismatch"
                except RustCompilerUnsupported:
                    outcome = "unsupported"
                except RustCompilerError:
                    outcome = "failed"
                _LOGGER.info("query_compiler", extra={"compiler_mode": mode,
                             "compiler_outcome": outcome, "compiler_backend": "python"})
        params = [*compiled.projection_params, *rls_params, *compiled.filter_params]
        return compiled, rls_sql, params

    def execute_snapshot(
        self, *, tenant_id: str, version_id: str, query: QuerySpec,
        model: SemanticModel | None, principal: Any, rls_roles: frozenset[str],
        storage: Any, manifest: DatasetManifest | Mapping[str, Any], dataset_name: str,
        manifest_sha256: str | None = None,
        deadline: float | None = None,
    ) -> Dataset:
        from apps.dataviz_service.storage.postgres import DatasetManifest
        from apps.dataviz_service.storage.snapshots import manifest_from_dict

        if principal is not None and principal.tenant_id != tenant_id:
            raise SemanticRLSUnavailableError("RLS identity does not belong to the tenant.")
        try:
            parsed = manifest if isinstance(manifest, DatasetManifest) else manifest_from_dict(manifest)
            if parsed.tenant_id != tenant_id or parsed.datasource != query.from_datasource:
                raise RuntimeMaterializationError("Snapshot binding identity mismatch.")
            if model and model.rls_intents and dataset_name != parsed.datasource:
                raise SemanticRLSUnavailableError("RLS requires the canonical dataset identity.")
            fields = {field.name: field for field in parsed.schema}
            names = {name.casefold() for name in fields}
            if (len(names) != len(fields) or {"file_row_number", "__snapshot_row"}.intersection(names)
                    or any(name.startswith("__snapshot_derived_") for name in names)):
                raise UnsupportedQueryError("Ambiguous or reserved snapshot column.")
            if _references_shadow(query, model, dataset_name, names):
                raise UnsupportedQueryError("Calculated field shadows a snapshot column.")
            compiled, rls_sql, params = self._compile_query(
                query, model, fields, dataset_name, principal, rls_roles)
        except (TypeError, KeyError, ValueError, AttributeError, IndexError) as exc:
            raise UnsupportedQueryError("snapshot o AST fuera del subconjunto DuckDB") from exc

        return self._execute_compiled(
            storage, (("snapshot_rows", parsed, manifest_sha256),), compiled, "snapshot_rows",
            params, rls_sql, query, dataset_name, deadline=deadline)

    def execute_relationships(
        self, *, tenant_id: str, plan: LookupPlan, sources: Mapping[str, tuple[DatasetManifest, str]],
        parameters: Mapping[str, Any], principal: Any, rls_roles: frozenset[str], storage: Any,
        deadline: float | None = None,
    ) -> Dataset:
        deadline = self._resolve_deadline(deadline)
        if principal is not None and principal.tenant_id != tenant_id:
            raise SemanticRLSUnavailableError("RLS identity does not belong to the tenant.")
        base = plan.query.from_datasource
        steps = plan.resolved_steps()
        required = plan.resolved_required()
        lookup_steps = tuple(step for step in steps if step.mode == "lookup")
        entities = sorted(sources)
        names = {entity: f"snapshot_rows_{index}" for index, entity in enumerate(entities)}
        aliases = {base: '"__base"', **{step.child: f'"__lookup_view_{i}"' for i, step in enumerate(lookup_steps)}}
        try:
            schemas = {}
            for entity in entities:
                manifest = sources[entity][0]
                if manifest.tenant_id != tenant_id or manifest.datasource != entity:
                    raise RuntimeMaterializationError("Snapshot binding identity mismatch.")
                fields = {field.name: field for field in manifest.schema}
                folded = {name.casefold() for name in fields}
                if len(folded) != len(fields) or {"file_row_number", "__snapshot_row"} & folded:
                    raise UnsupportedQueryError("Ambiguous or reserved snapshot column.")
                schemas[entity] = fields
            if set(plan.entities) - set(entities):
                raise RuntimeMaterializationError("Relationship snapshot binding is missing.")
            check_key_schemas(plan.relationships, plan.physical, schemas)

            def column(owner: str, name: str) -> str:
                return f"{aliases[owner]}.{_identifier(plan.physical[owner, name])}"

            def key(step: Any, owner: str, name: str, reference: str) -> str:
                if step.relationship.join_key_mode != "date_part":
                    return reference
                return _date_part_key_sql(reference, schemas[owner][plan.physical[owner, name]])

            joined = {alias: schemas[owner][plan.physical[owner, name]]
                      for (owner, name), alias in plan.columns.items()}
            if any(alias.casefold().startswith("__snapshot_") for alias in joined):
                raise UnsupportedQueryError("Reserved relationship column.")
            source_params: list[Any] = []
            base_rows = _identifier(names[base])
            if base in plan.secured:
                rls = self._compile_rls(plan.secured[base], base, principal, rls_roles,
                                        schemas[base], source_params)
                base_rows = f"(SELECT * FROM {base_rows} WHERE {rls})"
            joins, checks = [], []
            used = {owner for owner, _ in plan.columns}
            for step in reversed(lookup_steps):
                if step.child in used:
                    used.add(step.parent)
            children: dict[str, list[Any]] = {}
            for step in steps:
                children.setdefault(step.parent, []).append(step)
                date_part = step.relationship.join_key_mode == "date_part"
                for entity, keys, unique in ((step.parent, step.parent_fields, step.parent_unique),
                                             (step.child, step.child_fields, step.child_unique)):
                    for name in keys:
                        field = schemas[entity][plan.physical[entity, name]]
                        if date_part:
                            checks.extend(_date_part_checks(names[entity], field, unique))
                        elif field.physical_type not in _KEY_TYPES:
                            raise UnsupportedQueryError("Relationship key type is unsupported in DuckDB.")

                def unique_keys(owner: str, fields: tuple[str, ...], step: Any = step) -> list[str]:
                    return [key(step, owner, name, _identifier(plan.physical[owner, name])) for name in fields]

                if step.child_unique:
                    checks.append((
                        self._duplicate_check(names[step.child], unique_keys(step.child, step.child_fields)),
                        "Duplicate lookup key would cause aggregate fanout.",
                    ))
                if step.parent_unique:
                    message = (
                        "Duplicate fact key violates one-to-one relationship."
                        if step.relationship.cardinality == "one_to_one"
                        else "Duplicate key violates one-side relationship uniqueness."
                    )
                    checks.append((
                        self._duplicate_check(names[step.parent], unique_keys(step.parent, step.parent_fields)),
                        message,
                    ))
                if step.mode == "lookup" and step.child in used:
                    pairs = zip(step.parent_fields, step.child_fields, strict=True)
                    on = " AND ".join(
                        f"{key(step, step.parent, left, column(step.parent, left))} = "
                        f"{key(step, step.child, right, column(step.child, right))}"
                        for left, right in pairs
                    )
                    joins.append(f"LEFT JOIN {_identifier(names[step.child])} AS {aliases[step.child]} ON {on}")

            semi_counter = 0

            def exists_clause(step: Any, parent_alias: str) -> str:
                nonlocal semi_counter
                child = step.child
                child_alias = f'"__semi_{semi_counter}"'
                semi_counter += 1
                local_where: list[str] = []
                if child in plan.secured:
                    rls = self._compile_rls(plan.secured[child], child, principal, rls_roles,
                                            schemas[child], source_params)
                    local_where.append(f"({rls})")
                for predicate in plan.semijoin_filters.get(child, ()):
                    pred_sql = self._compile_filter(predicate, schemas[child], source_params, child)
                    local_where.append(f"({pred_sql})")
                child_source = (
                    f"(SELECT * FROM {_identifier(names[child])} WHERE {' AND '.join(local_where)})"
                    if local_where else _identifier(names[child])
                )
                match = " AND ".join(
                    f"{key(step, child, right, f'{child_alias}.{_identifier(plan.physical[child, right])}')} = "
                    f"{key(step, step.parent, left, f'{parent_alias}.{_identifier(plan.physical[step.parent, left])}')}"
                    for left, right in zip(step.parent_fields, step.child_fields, strict=True)
                )
                nested = [exists_clause(grandchild, child_alias)
                          for grandchild in children.get(child, ()) if grandchild.child in required]
                where = " AND ".join([match, *nested])
                return f"EXISTS (SELECT 1 FROM {child_source} AS {child_alias} WHERE {where})"

            conditions = [exists_clause(step, '"__base"') for step in children.get(base, ()) if step.child in required]
            projections = [f"{column(owner, name)} AS {_identifier(alias)}"
                           for (owner, name), alias in plan.columns.items()]
            projections.append('"__base"."__snapshot_row" AS "__snapshot_row"')
            source = (f'(SELECT {", ".join(projections)} FROM {base_rows} AS "__base" {" ".join(joins)}'
                      + (f" WHERE {' AND '.join(conditions)}" if conditions else "") + ")")
            query = replace(plan.query, parameters={**parameters, **plan.query.parameters})
            compiled = self._validate_projection(query, None, joined, base)
        except (TypeError, KeyError, ValueError, AttributeError, IndexError) as exc:
            raise UnsupportedQueryError("Relationship query is outside the DuckDB subset.") from exc
        params = [*compiled.projection_params, *source_params, *compiled.filter_params]
        views = tuple((names[entity], *sources[entity]) for entity in entities)
        return self._execute_compiled(storage, views, compiled, source, params, "TRUE", query, base,
                                      tuple(checks), deadline)

    def _resolve_deadline(self, deadline: float | None) -> float:
        now = time.monotonic()
        ceiling = now + self.limits.deadline_seconds
        if deadline is None:
            return ceiling
        if type(deadline) not in {int, float} or not math.isfinite(deadline):
            raise ValueError("DuckDB deadline must be a finite monotonic timestamp.")
        if deadline <= now:
            raise QueryDeadlineExceededError("DuckDB deadline exceeded")
        return min(float(deadline), ceiling)

    @staticmethod
    def _duplicate_check(view: str, keys: list[str]) -> str:
        present = " AND ".join(f"{key} IS NOT NULL" for key in keys)
        return (f"SELECT 1 FROM {_identifier(view)} WHERE {present} GROUP BY {', '.join(keys)} "
                "HAVING COUNT(*) > 1 LIMIT 1")

    def _execute_compiled(
        self, storage: Any, views: tuple[_SnapshotView, ...], compiled: QueryCompilation, source: str,
        params: list[Any], rls_sql: str, query: QuerySpec, dataset_name: str,
        checks: tuple[tuple[str, str], ...] = (), deadline: float | None = None,
    ) -> Dataset:
        import duckdb
        from duckdb.sqltypes import HUGEINT

        deadline = self._resolve_deadline(deadline)
        where = " AND ".join(part for part in (rls_sql, compiled.filter_sql) if part)
        if isinstance(compiled, _SnapshotQuery) and compiled.derived:
            source = f"(SELECT *, {', '.join(compiled.derived)} FROM {source} WHERE {where})"
            where = ""
        sql = f"SELECT {', '.join(compiled.projections)} FROM {source} AS __snapshot_data"
        if where:
            sql += f" WHERE {where}"
        if compiled.group_sql:
            sql += f" GROUP BY {compiled.group_sql}"
        if compiled.order_sql:
            sql += f" ORDER BY {compiled.order_sql}"
        cap = self.limits.max_result_rows
        window = cap if query.limit is None else min(query.limit, cap)
        sql += f" LIMIT {window + 1}"
        if query.offset:
            sql += f" OFFSET {min(query.offset, 2**62)}"

        try:
            with self._session(storage, views, sql, params, deadline) as session:
                for check, message in checks:
                    if check not in session.verified:
                        if session.connection.execute(check).fetchone() is not None:
                            raise RuntimeMaterializationError(message)
                        session.verified.add(check)
                result = session.connection.sql(sql, params=params)
                types = result.types
                table = result.to_arrow_table()
        except duckdb.OutOfMemoryException as exc:
            raise RuntimeError("DuckDB memory limit exceeded") from exc
        except (duckdb.InterruptException, duckdb.IOException):
            raise
        except duckdb.Error as exc:
            raise UnsupportedQueryError("Query is incompatible with the snapshot schema.") from exc
        indexes, has_more = window_rows(tuple(range(table.num_rows)), query, cap)
        table = table.slice(0, len(indexes))
        columns = []
        for dtype, column in zip(types, table.columns, strict=True):
            values = column.to_pylist()
            if dtype == HUGEINT:
                values = [int(value) if value is not None else None for value in values]
            columns.append(values)
        rows = tuple({name: _convert(value) for name, value in zip(compiled.output_names, row, strict=True)}
                     for row in zip(*columns, strict=True))
        result_set = Dataset(name=f"{dataset_name}__result", columns=compiled.output_names, rows=rows)
        return windowed(result_set, query, has_more)

    @contextmanager
    def _session(
        self, storage: DatasetSnapshotStorage, views: tuple[_SnapshotView, ...], sql: str, params: list[Any],
        deadline: float,
    ) -> Iterator[_Session]:
        tenant_id = views[0][1].tenant_id
        for _, manifest, _ in views:
            if manifest.tenant_id != tenant_id:
                raise RuntimeMaterializationError("Snapshot binding identity mismatch.")
            if sum(file.bytes for file in manifest.files) > storage.max_snapshot_bytes:
                raise RuntimeMaterializationError("Snapshot exceeds byte budget.")
        bound = tuple((name, manifest) for name, manifest, _ in views)
        key = (storage, tenant_id, tuple((name, digest or "") for name, _, digest in views), self.limits)
        with self._admitted(tenant_id, deadline), ExitStack() as leases:
            session = None
            try:
                with self._lock:
                    if self._closed:
                        raise RuntimeError("DuckDB executor is closed.")
                    self._storages.add(storage)
                    generation = self._generations.get(tenant_id, 0)
                    if idle := self._sessions.get(key):
                        session = idle.pop()
                        if not idle:
                            del self._sessions[key]
                        self._session_bytes -= session.cost
                if session is None:
                    session = self._open_session(bound, sql, params)
                elif session.views != bound:
                    raise RuntimeMaterializationError("Snapshot manifest digest mismatch.")
                snapshots = []
                for index, (_, manifest, digest) in enumerate(views):
                    directory = Path(session.directory.name) / f"view_{index}"
                    directory.mkdir(exist_ok=True)
                    try:
                        snapshots.append(leases.enter_context(storage.query_files(
                            manifest, directory, manifest_sha256=digest, deadline=deadline)))
                    except TimeoutError as exc:
                        raise QueryDeadlineExceededError("Snapshot staging deadline exceeded.") from exc
                    except ValueError as exc:
                        raise RuntimeMaterializationError("Dataset object integrity mismatch") from exc
                identities = tuple(snapshot.identity for snapshot in snapshots)
                identity = None if None in identities else identities
                if session.identity is None or session.identity != identity:
                    if session.identity is not None and identity is not None:
                        session.close()
                        session = self._open_session(bound, sql, params)
                    session.verified.clear()
                    for (name, manifest), snapshot in zip(bound, snapshots, strict=True):
                        self._bind_snapshot(session, name, manifest, snapshot, deadline)
                    session.identity = identity
                with _deadline(session.connection, deadline):
                    yield session
                if all(snapshot.reusable() for snapshot in snapshots) and self._retain_session(
                        key, session, generation):
                    session = None
            finally:
                if session is not None:
                    session.close()

    def _retain_session(self, key: _SessionKey, session: _Session, generation: int) -> bool:
        import duckdb

        budget = self.limits.session_cache_bytes
        connection_reserve = (16 + self.limits.threads * 2) * _MIB
        if connection_reserve > budget:
            return False
        try:
            used, spilled = session.connection.execute(
                "SELECT sum(memory_usage_bytes), sum(temporary_storage_bytes) FROM duckdb_memory()"
            ).fetchall()[0]
        except duckdb.Error:
            return False
        if spilled or type(used) is not int or used < 0:
            return False
        session.cost = connection_reserve + used
        with self._lock:
            if (self._closed or session.cost > budget
                    or self._generations.get(session.views[0][1].tenant_id, 0) != generation):
                return False
            while self._session_bytes + session.cost > budget:
                oldest = next(iter(self._sessions))
                idle = self._sessions[oldest]
                old = idle.popleft()
                if not idle:
                    del self._sessions[oldest]
                self._session_bytes -= old.cost
                old.close()
            self._sessions.setdefault(key, deque()).append(session)
            self._sessions.move_to_end(key)
            self._session_bytes += session.cost
            return True

    @contextmanager
    def _admitted(self, tenant_id: str, deadline: float) -> Iterator[None]:
        def available() -> bool:
            return (sum(self._running.values()) < self.limits.max_concurrent_queries
                    and self._running.get(tenant_id, 0) < self.limits.max_tenant_queries)

        with self._admission:
            if not self._admission.wait_for(available, timeout=max(0.0, deadline - time.monotonic())):
                raise QueryDeadlineExceededError("DuckDB worker unavailable.")
            self._running[tenant_id] = self._running.get(tenant_id, 0) + 1
        try:
            yield
        finally:
            with self._admission:
                remaining = self._running.pop(tenant_id) - 1
                if remaining:
                    self._running[tenant_id] = remaining
                else:
                    self._generations.pop(tenant_id, None)
                self._admission.notify_all()

    def _open_session(self, views: tuple[tuple[str, DatasetManifest], ...], sql: str,
                      params: list[Any]) -> _Session:
        import duckdb
        import pyarrow as pa

        from apps.dataviz_service.storage.snapshots import _arrow_schema

        self.work_dir.mkdir(parents=True, exist_ok=True)
        directory = tempfile.TemporaryDirectory(dir=self.work_dir, prefix="exec_")
        connection = None
        try:
            connection = duckdb.connect(config={
                "memory_limit": self.limits.memory_limit,
                "threads": str(self.limits.threads),
                "temp_directory": str(Path(directory.name) / "spill"),
                "max_temp_directory_size": f"{self.limits.max_spill_bytes}B",
                "parquet_metadata_cache": "true",
                "TimeZone": "UTC",
            })
            for name, function in {**_RLS_TEXT, "casefold": str.casefold}.items():
                connection.create_function(f"snapshot_{name}", function, ["VARCHAR"], "VARCHAR")
            for name, manifest in views:
                empty = _arrow_schema(manifest.schema).append(pa.field("__snapshot_row", pa.int64()))
                connection.register(name, pa.Table.from_batches([], schema=empty))
            try:
                connection.execute("EXPLAIN " + sql, params)
            except (TypeError, ValueError) as exc:
                raise UnsupportedQueryError("AST no compilable sobre el esquema físico") from exc
            for name, _ in views:
                connection.unregister(name)
            return _Session(connection, directory, views)
        except BaseException:
            if connection is not None:
                connection.close()
            directory.cleanup()
            raise

    def _bind_snapshot(self, session: _Session, name: str, manifest: DatasetManifest,
                       snapshot: StagedSnapshot, deadline: float) -> None:
        import pyarrow.parquet as pq

        from apps.dataviz_service.storage.snapshots import _arrow_schema

        schema = _arrow_schema(manifest.schema)
        sources = []
        offset = 0
        for destination, file_ref in zip(snapshot.paths, manifest.files, strict=True):
            with pq.ParquetFile(destination) as parquet:
                actual = parquet.schema_arrow
                if (actual.names != schema.names or parquet.metadata.num_rows != file_ref.rows
                        or any(not _compatible_type(a.type, b.type) for a, b in zip(actual, schema, strict=True))):
                    raise ValueError("Invalid snapshot scalar schema or row count.")
            path = "'" + str(destination.resolve()).replace("'", "''") + "'"
            sources.append(f'SELECT *, file_row_number + {offset} AS "__snapshot_row" '
                           f"FROM read_parquet({path}, file_row_number=true, hive_partitioning=false)")
            offset += file_ref.rows
        with _deadline(session.connection, deadline):
            session.connection.execute(
                f"CREATE OR REPLACE TEMP VIEW {_identifier(name)} AS " + " UNION ALL ".join(sources))


def _compatible_type(actual: Any, expected: Any) -> bool:
    import pyarrow as pa

    return actual == expected or (
        pa.types.is_decimal(actual) and pa.types.is_decimal(expected)
        and actual.scale <= expected.scale
        and actual.precision - actual.scale <= expected.precision - expected.scale)


@contextmanager
def _deadline(connection: Any, deadline: float) -> Iterator[None]:
    import duckdb

    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise QueryDeadlineExceededError("DuckDB deadline exceeded")
    expired = threading.Event()

    def interrupt() -> None:
        expired.set()
        connection.interrupt()

    watchdog = threading.Timer(seconds, interrupt)
    watchdog.start()
    try:
        yield
    except (duckdb.IOException, duckdb.InterruptException) as exc:
        if expired.is_set():
            raise QueryDeadlineExceededError("DuckDB deadline exceeded") from exc
        raise
    finally:
        watchdog.cancel()
        watchdog.join()
    if expired.is_set():
        raise QueryDeadlineExceededError("DuckDB deadline exceeded")


def _resolver(model: SemanticModel | None, dataset_name: str) -> Callable[[Expression], Expression]:
    calculated = {field.name: field.expression for entity in (model.entities if model else ())
                  if entity.name == dataset_name for field in entity.fields if field.expression is not None}
    metrics = None
    visits = 0

    def resolve(expr: Expression, seen: frozenset[tuple[str, str]] = frozenset()) -> Expression:
        nonlocal metrics, visits
        visits += 1
        if visits > 4096 or len(seen) > 32 or expr.kind == "opaque":
            raise UnsupportedQueryError("Unsupported query dependency.")
        if expr.kind == "field_ref" and expr.entity not in {"", dataset_name}:
            raise UnsupportedQueryError("Field is outside this dataset.")
        if expr.kind == "measure_ref" or (expr.kind == "field_ref" and expr.name in calculated):
            key = (expr.kind, expr.name)
            if key in seen:
                raise UnsupportedQueryError("Cyclic expression reference.")
            if expr.kind == "measure_ref":
                if metrics is None:
                    metrics = {metric.name: metric.expression for metric in (model.metrics if model else ())}
                target = metrics[expr.name]
            else:
                target = calculated[expr.name]
            return resolve(target, seen | {key})
        if not expr.children:
            return expr
        return replace(expr, children=tuple(resolve(child, seen) for child in expr.children))

    return resolve


def _references_shadow(query: QuerySpec, model: SemanticModel | None, dataset_name: str,
                       physical: set[str]) -> bool:
    calculated = {field.name: field.expression for entity in (model.entities if model else ())
                  if entity.name == dataset_name for field in entity.fields if field.expression is not None}
    shadowed = physical.intersection(name.casefold() for name in calculated)
    if not shadowed or model is None:
        return False
    if not query.select:
        return True
    metrics = {metric.name: metric.expression for metric in model.metrics}
    pending = [*(item.expression for item in query.select), *query.group_by,
               *(predicate.expression for predicate in (*query.filters, *query.selections)),
               *(key.expression for key in query.sort_by)]
    expanded: set[tuple[str, str]] = set()
    while pending:
        for node in walk_expression(pending.pop()):
            if node.kind == "field_ref" and node.entity in {"", None, dataset_name}:
                if node.name.casefold() in shadowed:
                    return True
                target = calculated.get(node.name)
            elif node.kind == "measure_ref":
                target = metrics.get(node.name)
            else:
                continue
            if target is not None and (node.kind, node.name) not in expanded:
                expanded.add((node.kind, node.name))
                pending.append(target)
    return False


def _order_by(query: QuerySpec, select: list[SelectItem], output: list[str],
              resolve: Callable[[Expression], Expression], aggregates: bool) -> str:
    aliases = {item.expression.name: name for item, name in zip(select, output, strict=True)
               if item.expression.kind in {"field_ref", "measure_ref"}}
    order = []
    for key in query.sort_by:
        expr = key.expression
        if expr.kind not in {"field_ref", "measure_ref"}:
            raise UnsupportedQueryError("Sort key must refer to an output column.")
        if expr.kind != "field_ref" or expr.entity or expr.name not in output:
            resolve(expr)
        name = aliases.get(expr.name, expr.name)
        if name not in output:
            raise UnsupportedQueryError("Sort key is outside the query output.")
        direction = "DESC NULLS FIRST" if key.direction == "desc" else "ASC NULLS LAST"
        order.append(f"{output.index(name) + 1} {direction}")
    if query.group_by:
        order.append('MIN(__snapshot_data."__snapshot_row")')
    elif not aggregates:
        order.append('__snapshot_data."__snapshot_row"')
    return ", ".join(order)


def _filter_operand(kind: str, operand: Any, physical: Any = None) -> Any:
    if operand is None:
        return None
    if kind == "timestamp" and physical is not None and isinstance(operand, datetime):
        if (operand.tzinfo is not None) != (physical.timezone == "UTC"):
            raise UnsupportedQueryError("Timestamp operand timezone differs from the column.")
        if getattr(operand, "nanosecond", 0):
            if physical.time_unit == "us":
                raise UnsupportedQueryError("Timestamp operand is finer than the column unit.")
            return operand.isoformat()
    if kind == "timestamp" and isinstance(operand, str):
        try:
            day = date.fromisoformat(operand)
        except ValueError:
            day = None
        if day is not None:
            if physical is not None and physical.timezone is not None:
                raise UnsupportedQueryError("Date operand cannot filter a timezone-aware timestamp.")
            return datetime(day.year, day.month, day.day)
    if (kind == "boolean") != isinstance(operand, bool):
        raise UnsupportedQueryError("operando de filtro incompatible con la columna")
    if isinstance(operand, float) and not math.isfinite(operand):
        raise UnsupportedQueryError("Filter operands must be finite.")
    if kind == "decimal" and isinstance(operand, float):
        return Decimal(repr(operand))
    if kind == "date" and isinstance(operand, str):
        try:
            return date.fromisoformat(operand)
        except ValueError as exc:
            raise UnsupportedQueryError("fecha de filtro inválida") from exc
    return operand


def _convert(value: Any) -> Any:
    if value is None or type(value) in (str, bool, int):
        return value
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("dataset value must be finite")
        return value
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise ValueError("dataset value must be finite")
        return value
    if isinstance(value, (date, clock_time)):
        return value
    raise ValueError("dataset value is not scalar")
