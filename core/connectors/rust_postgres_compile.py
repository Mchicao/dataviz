from __future__ import annotations

import logging
import math
import re
from collections.abc import Callable, Iterator, Sequence
from time import monotonic
from typing import TYPE_CHECKING, Any, NoReturn, TypeVar

from core.contracts.query_ast import ALLOWED_OPS, QuerySpec
from core.contracts.semantic_ir import Expression
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from apps.dataviz_service.storage.postgres import DatasetPhysicalField
    from apps.dataviz_service.tabular.postgres import PostgresSourceProfile
    from core.connectors.postgres import PostgresColumnInfo

COMPILE_MODE_ENV = "DATAVIZ_POSTGRES_COMPILE_MODE"
NEUTRAL_TYPE_MODE_ENV = "DATAVIZ_POSTGRES_NEUTRAL_TYPE_MODE"
SCHEMA_DRIFT_MODE_ENV = "DATAVIZ_POSTGRES_SCHEMA_DRIFT_MODE"
PROFILE_ADMISSION_MODE_ENV = "DATAVIZ_POSTGRES_PROFILE_ADMISSION_MODE"
BINARY_ENV = "DATAVIZ_POSTGRES_COMPILE_BINARY"
PROTOCOL = "dataviz.query_compiler.postgres.v1"
MAX_BYTES = 1_048_576

Compilation = tuple[str, tuple[Any, ...]]
_T = TypeVar("_T")
_LIKE_OPS = frozenset({"contains", "starts_with", "ends_with",
                       "not_contains", "not_starts_with", "not_ends_with"})
_NULL_OPS = frozenset({"is_null", "is_not_null"})
_NEUTRAL_TYPES = frozenset({"boolean", "integer", "decimal", "float", "date", "datetime", "binary", "string"})
_QUERY_ERRORS = frozenset({
    "policy requires an explicit select list (SELECT * is not allowed)",
    "duplicate output column labels",
    "output labels must contain no NUL and be at most 63 UTF-8 bytes",
    "only plain field_ref select items are supported (aggregations and expressions are fail-closed unsupported)",
    "predicates must reference a plain field_ref",
    "set membership requires at least one value",
    "between requires exactly two values",
    "group_by is fail-closed unsupported (aggregation pushdown=false)",
    "sort_by must reference a plain field_ref",
})
_PROFILE_ERRORS = frozenset({
    "Configured extracts require verified TLS with sslmode=verify-full",
    "Invalid configured PostgreSQL profile",
    "Invalid configured PostgreSQL budgets",
    "Configured extracts require exact types and microsecond timestamps",
})
_DRIFT_ERROR = "Configured source schema drift detected."
_COLUMN = r'"[A-Za-z_][A-Za-z_0-9]*"'
_PROJECTION = rf'{_COLUMN}(?: AS "(?:[^"%\x00]|""|%%)+")?'
_PREDICATE_BODY = (
    r"[<>]=? %s|<> %s|= %s|(?:NOT )?IN \(%s(?:, %s)*\)"
    r"|BETWEEN %s AND %s|IS (?:NOT )?NULL|(?:NOT )?LIKE %s ESCAPE '\\'"
)
_PREDICATE = rf"{_COLUMN} (?:{_PREDICATE_BODY})"
_ORDER = rf"{_COLUMN} (?:ASC|DESC)"
_SQL = re.compile(
    rf"SELECT {_PROJECTION}(?:, {_PROJECTION})* FROM (?P<table>{_COLUMN}(?:\.{_COLUMN})*)"
    rf"(?: WHERE (?P<filters>{_PREDICATE}(?: AND {_PREDICATE})*))?"
    rf"(?: ORDER BY (?P<order>{_ORDER}(?:, {_ORDER})*))?(?P<limit> LIMIT %s)?"
)
_PREDICATES = re.compile(rf"(?P<column>{_COLUMN}) (?P<operator>{_PREDICATE_BODY})")
_OPERATORS = {
    "eq": "=", "ne": "<>", "gt": ">", "gte": ">=", "lt": "<", "lte": "<=",
    "in": "IN", "not_in": "NOT IN", "between": "BETWEEN", "is_null": "IS NULL",
    "is_not_null": "IS NOT NULL", **{op: "NOT LIKE" if op.startswith("not_") else "LIKE" for op in _LIKE_OPS},
}


class RustPostgresError(RuntimeError):
    pass


_BRIDGE = RustBridge(
    "postgres_rust_shadow",
    "PostgreSQL compiler",
    RustPostgresError,
    lambda: BridgeLimits(5.0, MAX_BYTES, MAX_BYTES),
    logger=logging.getLogger(__name__),
    env_keys=("SystemRoot", "WINDIR", "TEMP", "TMP"),
)


def dispatch(
    operation: str,
    oracle: Callable[[], _T],
    native: Callable[[], _T],
    *,
    mode_env: str,
    compared_errors: tuple[type[BaseException], ...] = (),
    equivalent: Callable[[_T, _T], bool] | None = None,
) -> _T:
    return _BRIDGE.dispatch(
        _BRIDGE.mode(mode_env), oracle, native, op=operation,
        policy=ShadowPolicy(compared_errors=compared_errors, report_outcome=True),
        equivalent=equivalent,
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_rust_binary(
        "dataviz-query-compiler", BINARY_ENV, RustPostgresError, "PostgreSQL compiler",
    )
    return _BRIDGE.invoke(payload, monotonic() + _BRIDGE.limits().timeout_seconds, binary=binary)


def _invalid_response() -> NoReturn:
    raise _BRIDGE.fail(Failure.RESPONSE_UNSUPPORTED)


def _call(
    op: str, args: dict[str, Any], on_error: Callable[[dict[str, Any]], NoReturn] = lambda _: _invalid_response(),
) -> Any:
    payload = _BRIDGE.encode({"protocol": PROTOCOL, "op": op, "args": args})
    response = _BRIDGE.decode(_invoke(payload), PROTOCOL)
    if response.get("status") == "ok" and set(response) == {"protocol", "status", "result"}:
        return response["result"]
    if response.get("status") == "error":
        on_error(response)
    _BRIDGE.rejected(response)


def _expression(expression: Expression) -> dict[str, Any]:
    return {"kind": expression.kind, "name": expression.name, "has_children": bool(expression.children)}


def _wire_limit(value: int | None) -> int | str | bool | None:
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        return False
    number = int.__int__(value)
    return number if number < 2**64 else str(number)


def _compile_error(
    response: dict[str, Any], spec: QuerySpec, predicates: Sequence[dict[str, Any]], like_errors: dict[int, Exception],
) -> NoReturn:
    from core.connectors.postgres import PostgresUnsupportedQueryError

    if response.get("class") != "PostgresUnsupportedQueryError":
        _invalid_response()
    message = response.get("message")
    if (set(response) == {"protocol", "status", "class", "message"}
            and isinstance(message, str) and message in _QUERY_ERRORS):
        raise PostgresUnsupportedQueryError(message, operation="compile")
    if set(response) != {"protocol", "status", "class", "reason", "subject"}:
        _invalid_response()
    reason, subject = response["reason"], response["subject"]
    columns = [item.expression.name for item in (*spec.select, *spec.filters, *spec.selections, *spec.sort_by)]
    if ((reason == "invalid_datasource" and subject == spec.from_datasource)
            or (reason == "invalid_column" and isinstance(subject, str) and subject in columns)):
        label = "datasource" if reason == "invalid_datasource" else "column"
        message = (f"invalid {label} identifier {subject!r}; only [A-Za-z_][A-Za-z0-9_]* "
                   "segments are allowed (no raw SQL)")
    elif reason == "qualified_column" and isinstance(subject, str) and subject in columns:
        message = f"column reference {subject!r} must be unqualified"
    elif (reason == "unknown_operator" and isinstance(subject, str) and subject not in ALLOWED_OPS
          and any(item["op"] == subject for item in predicates)):
        message = f"operator {subject!r} is not in the allowlist {sorted(ALLOWED_OPS)}"
    elif reason == "invalid_limit" and subject is None and _wire_limit(spec.limit) is False:
        message = f"limit must be a non-negative int, got {spec.limit!r}"
    elif reason == "like_arity" and type(subject) is int and 0 <= subject < len(predicates):
        if subject in like_errors:
            raise like_errors[subject]
        predicate = predicates[subject]
        if predicate["op"] not in _LIKE_OPS or predicate["like_text"] is not None:
            _invalid_response()
        message = f"{predicate['op']} requires exactly one non-null value"
    else:
        _invalid_response()
    raise PostgresUnsupportedQueryError(message, operation="compile")


def _expected_params(
    predicates: Sequence[dict[str, Any]], values: Sequence[tuple[Any, ...]], limit: int | None,
) -> Iterator[tuple[dict[str, Any], Any]]:
    from core.connectors.postgres import _like_value_escape

    for index, (predicate, operands) in enumerate(zip(predicates, values, strict=True)):
        op = predicate["op"]
        if op in _NULL_OPS:
            continue
        if op in _LIKE_OPS:
            text = predicate["like_text"]
            if not isinstance(text, str):
                _invalid_response()
            pattern = _like_value_escape(text)
            if not op.endswith("starts_with"):
                pattern = "%" + pattern
            if not op.endswith("ends_with"):
                pattern += "%"
            yield {"like": pattern}, pattern
        else:
            for offset, value in enumerate(operands):
                yield {"pred": index, "value": offset}, value
    if limit is not None:
        yield {"limit": _wire_limit(limit)}, limit


def _bind_params(
    refs: list[Any], predicates: Sequence[dict[str, Any]], values: Sequence[tuple[Any, ...]], limit: int | None,
) -> tuple[Any, ...]:
    params: list[Any] = []
    expected = _expected_params(predicates, values, limit)
    for ref in refs:
        item = next(expected, None)
        if item is None or not isinstance(ref, dict):
            _invalid_response()
        keys, value = item
        if ref != keys or any(type(ref[key]) is not type(keys[key]) for key in keys):
            _invalid_response()
        params.append(ref["like"] if "like" in ref else value)
    if next(expected, None) is not None:
        _invalid_response()
    return tuple(params)


def _validate_sql(sql: str, spec: QuerySpec, predicates: Sequence[dict[str, Any]], limit: int | None) -> None:
    from core.connectors.postgres import _expression_is_field_ref

    parsed = _SQL.fullmatch(sql)
    table = '"' + spec.from_datasource.replace('.', '"."') + '"'
    if not parsed or parsed["table"] != table or spec.group_by:
        _invalid_response()
    projections = []
    for item in spec.select:
        if not _expression_is_field_ref(item.expression):
            _invalid_response()
        column = f'"{item.expression.name}"'
        if item.alias:
            alias = item.alias.replace('"', '""').replace("%", "%%")
            column += f' AS "{alias}"'
        projections.append(column)
    if not sql.startswith(f"SELECT {', '.join(projections)} FROM {table}"):
        _invalid_response()
    matches = list(_PREDICATES.finditer(parsed["filters"] or ""))
    if len(matches) != len(predicates):
        _invalid_response()
    for match, predicate in zip(matches, predicates, strict=True):
        expression = predicate["expression"]
        clause = match["operator"]
        op = predicate["op"]
        if (expression["kind"] != "field_ref" or expression["has_children"]
                or match["column"][1:-1] != expression["name"]
                or clause.partition(" (")[0].partition(" %s")[0] != _OPERATORS.get(op)
                or (op in ("in", "not_in", "between") and clause.count("%s") != predicate["value_count"])):
            _invalid_response()
    order = []
    for key in spec.sort_by:
        if not _expression_is_field_ref(key.expression):
            _invalid_response()
        direction = "ASC" if key.direction == "asc" else "DESC"
        order.append(f'"{key.expression.name}" {direction}')
    if (parsed["order"] or "") != ", ".join(order) or bool(parsed["limit"]) != (limit is not None):
        _invalid_response()


def compile_native(spec: QuerySpec, row_cap: int | None = None) -> Compilation:
    from core.connectors.postgres import _output_column_names

    predicates = (*spec.filters, *spec.selections)
    values = [tuple(predicate.values) for predicate in predicates]
    like_errors: dict[int, Exception] = {}
    encoded: list[dict[str, Any]] = []
    for index, (predicate, operands) in enumerate(zip(predicates, values, strict=True)):
        item: dict[str, Any] = {
            "op": predicate.op, "expression": _expression(predicate.expression), "value_count": len(operands),
        }
        if predicate.op in _LIKE_OPS:
            item["like_text"] = None
            if len(operands) == 1 and operands[0] is not None:
                try:
                    item["like_text"] = str(operands[0])
                except Exception as error:
                    like_errors[index] = error
        encoded.append(item)

    limit = spec.limit
    cap_applies = row_cap is not None and (limit is None or limit > row_cap)
    effective_limit = row_cap if cap_applies else limit
    result = _call("compile", {
        "datasource": spec.from_datasource,
        "select": [{"expression": _expression(item.expression), "alias": item.alias or ""} for item in spec.select],
        "predicates": encoded,
        "group_by": bool(spec.group_by),
        "sort_by": [{"expression": _expression(key.expression), "direction": key.direction} for key in spec.sort_by],
        "limit": None if cap_applies else _wire_limit(limit),
        "row_cap": _wire_limit(row_cap) if cap_applies else None,
    }, lambda response: _compile_error(response, spec, encoded, like_errors))
    if (not isinstance(result, dict) or set(result) != {"sql", "params", "output_names"}
            or not isinstance(result["sql"], str) or not isinstance(result["params"], list)
            or result["output_names"] != list(_output_column_names(spec))):
        _invalid_response()
    _validate_sql(result["sql"], spec, encoded, effective_limit)
    return result["sql"], _bind_params(result["params"], encoded, values, effective_limit)


def same_compilation(left: Compilation, right: Compilation) -> bool:
    return left[0] == right[0] and len(left[1]) == len(right[1]) and all(
        a is b or (type(a) is str and type(b) is str and a == b)
        for a, b in zip(left[1], right[1], strict=True)
    )


def neutral_types_native(sources: Sequence[str]) -> tuple[str, ...]:
    result = _call("neutral_type", {"sources": sources})
    if (not isinstance(result, list) or len(result) != len(sources)
            or any(not isinstance(item, str) or item not in _NEUTRAL_TYPES for item in result)):
        _invalid_response()
    return tuple(result)


def _admission_error(
    response: dict[str, Any], messages: frozenset[str], *, timing_error: Exception | None = None,
    physical_types: frozenset[str] = frozenset(),
) -> NoReturn:
    message = response.get("message")
    if (set(response) == {"protocol", "status", "class", "message"}
            and response["class"] == "ValueError" and isinstance(message, str) and message in messages):
        raise ValueError(message)
    if set(response) == {"protocol", "status", "class", "reason", "subject"}:
        if (response["class"] == "ValueError" and response["reason"] == "budget_conversion"
                and response["subject"] is None and timing_error is not None):
            raise timing_error
        subject = response["subject"]
        if (response["class"] == "KeyError" and response["reason"] == "physical_type"
                and isinstance(subject, str) and subject in physical_types):
            raise KeyError(subject)
    _invalid_response()


def schema_drift_native(projection: Sequence[DatasetPhysicalField], columns: Sequence[PostgresColumnInfo]) -> None:
    result = _call("schema_drift", {
        "projection": [{"name": field.name, "physical_type": field.physical_type, "nullable": field.nullable,
                        "precision": field.precision, "scale": field.scale, "has_timezone": bool(field.timezone)}
                       for field in projection],
        "columns": [{"name": column.name, "neutral_type": column.neutral_type, "source_type": column.source_type,
                     "nullable": column.nullable, "precision": column.precision, "scale": column.scale}
                    for column in columns],
    }, lambda response: _admission_error(response, frozenset({_DRIFT_ERROR}),
                                         physical_types=frozenset(field.physical_type for field in projection)))
    if result is not None:
        _invalid_response()


def _timing(profile: PostgresSourceProfile, ceiling: float) -> dict[str, Any]:
    seconds = profile.max_seconds
    connect = profile.config.connect_timeout_seconds
    if isinstance(seconds, bool) or not math.isfinite(seconds) or not math.isfinite(connect):
        return {"kind": "invalid"}
    if type(seconds) in (int, float) and type(connect) in (int, float):
        return {"kind": "numeric", "seconds": seconds, "connect": connect}
    return {"kind": "checked", "valid": 0 < seconds <= ceiling and 1 <= connect <= seconds}


def _budget_candidate(value: int) -> int | None:
    return value if type(value) is int and 0 <= value < 2**64 else None


def profile_admission_native(
    profile: PostgresSourceProfile, *, rows_ceiling: int, bytes_ceiling: int, seconds_ceiling: float,
) -> None:
    from core.connectors.postgres import PostgresConfig

    config_valid = isinstance(profile.config, PostgresConfig)
    verified_tls = config_valid and profile.config.sslmode == "verify-full"
    timing_error = None
    timing = {"kind": "invalid"}
    if verified_tls:
        try:
            timing = _timing(profile, seconds_ceiling)
        except (ValueError, TypeError, OverflowError) as error:
            timing_error = error
            timing = {"kind": "conversion_error"}
    projection = profile.projection
    result = _call("profile_admission", {
        "config_valid": config_valid,
        "verified_tls": verified_tls,
        "principals_valid": bool(profile.allowed_principals) and all(profile.allowed_principals),
        **{key: value[:129] if isinstance(value, str) else None for key, value in (
            ("schema_name", profile.schema_name), ("table_name", profile.table_name),
            ("tenant_id", profile.tenant_id), ("project_id", profile.project_id),
            ("profile_id", profile.profile_id), ("label", profile.label),
        )},
        "projection": [{"name": field.name[:129], "physical_type": field.physical_type, "time_unit": field.time_unit}
                       for field in projection] if 1 <= len(projection) <= 128 else [],
        "max_rows": _budget_candidate(profile.max_rows),
        "max_bytes": _budget_candidate(profile.max_bytes),
        "rows_ceiling": rows_ceiling, "bytes_ceiling": bytes_ceiling, "seconds_ceiling": seconds_ceiling,
        "timing": timing,
    }, lambda response: _admission_error(response, _PROFILE_ERRORS, timing_error=timing_error))
    if result is not None:
        _invalid_response()
