
from __future__ import annotations

import json
from calendar import monthrange
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from dataclasses import field as dc_field
from datetime import MAXYEAR, MINYEAR, date
from typing import Any, Literal

from core import rust_core_contracts_engine as engine
from core.contracts.semantic_ir import Expression, _to_jsonable

SCHEMA_VERSION: str = "2.1.0"

ALLOWED_OPS: frozenset[str] = frozenset(
    {
        "eq",
        "ne",
        "gt",
        "gte",
        "lt",
        "lte",
        "in",
        "not_in",
        "between",
        "contains",
        "not_contains",
        "starts_with",
        "not_starts_with",
        "ends_with",
        "not_ends_with",
        "is_null",
        "is_not_null",
        "relative_date",
    }
)

RELATIVE_DATE_DIRECTIONS: frozenset[str] = frozenset({"last", "this", "next"})
RELATIVE_DATE_UNITS: frozenset[str] = frozenset(
    {"day", "week", "month", "year", "calendar_week", "calendar_month", "calendar_year"}
)
MAX_RELATIVE_DATE_COUNT = 1000
MAX_RELATIVE_DATE_BATCH = 4096
_INVALID_RELATIVE_DATE = "invalid relative_date values"
_RELATIVE_DATE_RANGE = "relative_date window is out of range"

ALLOWED_FUNCS: frozenset[str] = frozenset(
    {"sum", "avg", "count", "count_distinct", "min", "max", "median"}
)

_VALID_DIRECTIONS: frozenset[str] = frozenset({"asc", "desc"})

SortDirection = Literal["asc", "desc"]
PredicateValue = str | int | float | bool | None


def _is_real_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def relative_date_tuple(values: Any) -> tuple[str, int, str, bool]:
    if type(values) not in (list, tuple) or len(values) != 4:
        raise ValueError(_INVALID_RELATIVE_DATE)
    direction, count, unit, include_today = values
    if (
        type(direction) is not str
        or direction not in RELATIVE_DATE_DIRECTIONS
        or type(count) is not int
        or not 1 <= count <= MAX_RELATIVE_DATE_COUNT
        or type(unit) is not str
        or unit not in RELATIVE_DATE_UNITS
        or type(include_today) is not bool
    ):
        raise ValueError(_INVALID_RELATIVE_DATE)
    calendar = unit.startswith("calendar_")
    if direction == "this":
        valid = count == 1 and include_today and (calendar or unit == "day")
    else:
        valid = not (calendar and include_today)
    if not valid:
        raise ValueError(_INVALID_RELATIVE_DATE)
    return direction, count, unit, include_today


def _ordinal_date(ordinal: int) -> date:
    try:
        return date.fromordinal(ordinal)
    except (ValueError, OverflowError):
        raise ValueError(_RELATIVE_DATE_RANGE) from None


def _shift_date(day: date, unit: str, amount: int) -> date:
    if unit == "day":
        return _ordinal_date(day.toordinal() + amount)
    if unit in {"week", "calendar_week"}:
        return _ordinal_date(day.toordinal() + 7 * amount)
    year, month = divmod(day.year * 12 + day.month - 1 + amount * (12 if unit.endswith("year") else 1), 12)
    if not MINYEAR <= year <= MAXYEAR:
        raise ValueError(_RELATIVE_DATE_RANGE)
    return date(year, month + 1, min(day.day, monthrange(year, month + 1)[1]))


def _period_start(day: date, unit: str) -> date:
    if unit == "calendar_week":
        return _ordinal_date(day.toordinal() - (day.weekday() + 1) % 7)
    if unit == "calendar_month":
        return day.replace(day=1)
    if unit == "calendar_year":
        return date(day.year, 1, 1)
    return day


def resolve_relative_date(values: Any, anchor: date) -> tuple[date, date]:
    direction, count, unit, include_today = relative_date_tuple(values)
    if type(anchor) is not date:
        raise TypeError("relative_date anchor must be a date")
    if direction == "this" or unit.startswith("calendar_"):
        current = _period_start(anchor, unit)
        if direction == "last":
            return _shift_date(current, unit, -count), current
        start = current if direction == "this" else _shift_date(current, unit, 1)
        return start, _shift_date(start, unit, count)
    if direction == "last":
        end = _shift_date(anchor, "day", 1) if include_today else anchor
        return _shift_date(end, unit, -count), end
    start = anchor if include_today else _shift_date(anchor, "day", 1)
    return start, _shift_date(start, unit, count)


def _wire_date(value: Any) -> date:
    text = engine.result_as(value, str)
    try:
        parsed = date.fromisoformat(text)
    except ValueError:
        parsed = None
    if parsed is None or parsed.isoformat() != text:
        raise engine.RustCoreContractsEngineError("Core contracts engine returned an invalid date.")
    return parsed


def resolve_relative_dates(specs: Sequence[Any], anchor: date) -> list[tuple[date, date]]:
    if type(anchor) is not date:
        raise TypeError("relative_date anchor must be a date")
    if len(specs) > MAX_RELATIVE_DATE_BATCH:
        raise ValueError("too many relative_date predicates")
    parsed = [relative_date_tuple(spec) for spec in specs]
    if not parsed:
        return []

    def oracle() -> list[tuple[date, date]]:
        return [resolve_relative_date(spec, anchor) for spec in parsed]

    def native() -> list[tuple[date, date]]:
        result = engine.result_as(engine.execute("relative_date_resolve", {
            "anchor": anchor.isoformat(), "specs": [list(spec) for spec in parsed],
        }), list)
        if len(result) != len(parsed):
            raise engine.RustCoreContractsEngineError("Core contracts engine result has an invalid shape.")
        windows = []
        for pair in result:
            if pair is None:
                raise ValueError(_RELATIVE_DATE_RANGE)
            bounds = engine.result_as(pair, list)
            if len(bounds) != 2:
                raise engine.RustCoreContractsEngineError("Core contracts engine result has an invalid shape.")
            start, end = _wire_date(bounds[0]), _wire_date(bounds[1])
            if start >= end:
                raise engine.RustCoreContractsEngineError("Core contracts engine returned an empty window.")
            windows.append((start, end))
        return windows

    return engine.dispatch("relative_date_resolve", oracle, native)


def _check_non_negative_int(value: Any, name: str) -> None:
    def python() -> str | None:
        return "limit" if not _is_real_int(value) or value < 0 else None

    error = python() if _is_real_int(value) and type(value) is not int else engine.validate(
        "query_ast_validate",
        python,
        lambda: {"kind": "limit", "limit": value if type(value) is int else None},
    )
    if error is not None:
        raise ValueError(f"{name} debe ser un entero no negativo")


@dataclass(frozen=True)
class Predicate:

    op: str
    expression: Expression
    values: list[PredicateValue] = dc_field(default_factory=list)

    def __post_init__(self) -> None:
        expression = isinstance(self.expression, Expression)

        def python() -> str | None:
            if not expression:
                return "expression"
            if self.op not in ALLOWED_OPS:
                return "op"
            count = len(self.values)
            if self.op in {"is_null", "is_not_null"}:
                invalid = count != 0
            elif self.op in {"in", "not_in"}:
                invalid = count < 1
            elif self.op == "between":
                invalid = count != 2
            elif self.op == "relative_date":
                invalid = count != 4
            else:
                invalid = count != 1
            if invalid:
                return "count"
            if self.op == "relative_date":
                try:
                    relative_date_tuple(self.values)
                except ValueError:
                    return "values"
            return None

        if expression and (type(self.op) is not str or type(self.values) not in (list, tuple)):
            error = python()
        else:
            error = engine.validate("query_ast_validate", python, lambda: {
                "kind": "predicate", "expression": expression,
                "op": self.op if expression else None,
                "count": len(self.values) if expression else None,
                **({"values": list(self.values)} if expression and self.op == "relative_date" else {}),
            })
        if error == "expression":
            raise TypeError("Predicate.expression must be Expression")
        if error == "op":
            raise ValueError(f"op no permitido: {self.op!r}; allowlist={sorted(ALLOWED_OPS)}")
        if error is None:
            return
        if self.op in {"is_null", "is_not_null"}:
            raise ValueError(f"{self.op} no admite valores")
        if self.op in {"in", "not_in"}:
            raise ValueError(f"{self.op} requiere al menos un valor")
        if self.op == "between":
            raise ValueError("between requiere exactamente dos valores")
        if self.op == "relative_date":
            if error == "values":
                raise ValueError(_INVALID_RELATIVE_DATE)
            raise ValueError("relative_date requiere cuatro valores")
        raise ValueError(f"{self.op} requiere exactamente un valor")


@dataclass(frozen=True)
class SelectItem:

    expression: Expression
    alias: str = ""

    def __post_init__(self) -> None:
        expression = isinstance(self.expression, Expression)
        error = engine.validate(
            "query_ast_validate", lambda: None if expression else "expression",
            lambda: {"kind": "select", "expression": expression},
        )
        if error is not None:
            raise TypeError("SelectItem.expression must be Expression")


@dataclass(frozen=True)
class SortKey:

    expression: Expression
    direction: SortDirection = "asc"

    def __post_init__(self) -> None:
        expression = isinstance(self.expression, Expression)

        def python() -> str | None:
            if not expression:
                return "expression"
            return None if self.direction in _VALID_DIRECTIONS else "direction"

        if expression and type(self.direction) is not str:
            error = python()
        else:
            error = engine.validate("query_ast_validate", python, lambda: {
                "kind": "sort", "expression": expression,
                "direction": self.direction if expression else None,
            })
        if error == "expression":
            raise TypeError("SortKey.expression must be Expression")
        if error is not None:
            raise ValueError(f"direction no permitida: {self.direction!r}")


@dataclass(frozen=True)
class QuerySpec:

    from_datasource: str
    select: list[SelectItem] = dc_field(default_factory=list)
    filters: list[Predicate] = dc_field(default_factory=list)
    group_by: list[Expression] = dc_field(default_factory=list)
    sort_by: list[SortKey] = dc_field(default_factory=list)
    limit: int | None = None
    parameters: dict[str, Any] = dc_field(default_factory=dict)
    selections: list[Predicate] = dc_field(default_factory=list)
    offset: int | None = None

    def __post_init__(self) -> None:
        if self.offset is not None:
            _check_non_negative_int(self.offset, "offset")
        datasource = bool(self.from_datasource)

        def python() -> str | None:
            if not datasource:
                return "datasource"
            if self.limit is not None and (not _is_real_int(self.limit) or self.limit < 0):
                return "limit"
            return None

        error = python() if _is_real_int(self.limit) and type(self.limit) is not int else engine.validate("query_ast_validate", python, lambda: {
            "kind": "query", "datasource": datasource,
            "limit": self.limit if self.limit is None or _is_real_int(self.limit) else False,
        })
        if error == "datasource":
            raise ValueError("from_datasource es obligatorio")
        if error is not None:
            raise ValueError("limit debe ser un entero no negativo")

    def to_dict(self) -> dict[str, Any]:
        payload = _to_jsonable(self)
        if self.offset is None:
            del payload["offset"]
        return payload

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(
            self.to_dict(),
            indent=indent,
            sort_keys=True,
            ensure_ascii=False,
        )

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> QuerySpec:
        payload = dict(data)
        payload["select"] = [_select_item(s) for s in payload.get("select", [])]
        payload["filters"] = [_predicate(p) for p in payload.get("filters", [])]
        payload["selections"] = [_predicate(p) for p in payload.get("selections", [])]
        payload["group_by"] = [_expression(g) for g in payload.get("group_by", [])]
        payload["sort_by"] = [_sort_key(s) for s in payload.get("sort_by", [])]
        return cls(**payload)

    @classmethod
    def from_json(cls, text: str) -> QuerySpec:
        return cls.from_dict(json.loads(text))


def _predicate(data: Mapping[str, Any]) -> Predicate:
    payload = dict(data)
    payload["expression"] = _expression(payload["expression"])
    return Predicate(**payload)


def _select_item(data: Mapping[str, Any]) -> SelectItem:
    payload = dict(data)
    payload["expression"] = _expression(payload["expression"])
    return SelectItem(**payload)


def _sort_key(data: Mapping[str, Any]) -> SortKey:
    payload = dict(data)
    payload["expression"] = _expression(payload["expression"])
    return SortKey(**payload)


def _expression(data: Mapping[str, Any]) -> Expression:
    payload = dict(data)
    payload["children"] = tuple(_expression(child) for child in payload.get("children", ()))
    return Expression(**payload)


@dataclass(frozen=True)
class QueryPolicy:

    allowed_datasources: frozenset[str] = frozenset()
    allowed_fields: frozenset[str] = frozenset()
    denied_fields: frozenset[str] = frozenset()
    max_limit: int | None = None
    default_limit: int | None = None
    require_non_empty_select: bool = False
    reject_raw_expressions: bool = True

    def __post_init__(self) -> None:
        if self.max_limit is not None:
            _check_non_negative_int(self.max_limit, "max_limit")
        if self.default_limit is not None:
            _check_non_negative_int(self.default_limit, "default_limit")
        overlap = self.allowed_fields & self.denied_fields
        if overlap:
            raise ValueError(
                f"campos en allowed_fields y denied_fields a la vez: {sorted(overlap)}"
            )
        if (
            self.max_limit is not None
            and self.default_limit is not None
            and self.default_limit > self.max_limit
        ):
            raise ValueError(
                f"default_limit ({self.default_limit}) no puede superar "
                f"max_limit ({self.max_limit})"
            )

    def to_dict(self) -> dict[str, Any]:
        return {
            "allowed_datasources": sorted(self.allowed_datasources),
            "allowed_fields": sorted(self.allowed_fields),
            "denied_fields": sorted(self.denied_fields),
            "max_limit": self.max_limit,
            "default_limit": self.default_limit,
            "require_non_empty_select": self.require_non_empty_select,
            "reject_raw_expressions": self.reject_raw_expressions,
        }

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(
            self.to_dict(),
            indent=indent,
            sort_keys=True,
            ensure_ascii=False,
        )

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> QueryPolicy:
        payload = dict(data)
        payload["allowed_datasources"] = frozenset(payload.get("allowed_datasources", ()))
        payload["allowed_fields"] = frozenset(payload.get("allowed_fields", ()))
        payload["denied_fields"] = frozenset(payload.get("denied_fields", ()))
        return cls(**payload)

    @classmethod
    def from_json(cls, text: str) -> QueryPolicy:
        return cls.from_dict(json.loads(text))

__all__ = [
    "ALLOWED_FUNCS",
    "ALLOWED_OPS",
    "MAX_RELATIVE_DATE_BATCH",
    "MAX_RELATIVE_DATE_COUNT",
    "RELATIVE_DATE_DIRECTIONS",
    "RELATIVE_DATE_UNITS",
    "SCHEMA_VERSION",
    "Predicate",
    "PredicateValue",
    "QueryPolicy",
    "QuerySpec",
    "SelectItem",
    "SortDirection",
    "SortKey",
    "relative_date_tuple",
    "resolve_relative_date",
    "resolve_relative_dates",
]
