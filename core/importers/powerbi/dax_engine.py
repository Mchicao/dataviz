from __future__ import annotations

import json
import logging
import math
import os
from collections.abc import Callable, Mapping, Sequence
from dataclasses import asdict, dataclass
from operator import add, mul, sub
from pathlib import Path
from typing import Any

from core.contracts.semantic_ir import DataType, Expression
from core.importers.powerbi.rust_engine import RustImportFailed, run_bounded

ENGINE_ENV = "DATAVIZ_POWERBI_DAX_ENGINE"
BINARY_ENV = "DATAVIZ_POWERBI_DAX_RUST_PATH"
PROTOCOL = "dataviz.dax_lowering.v2"
MAX_INPUT_BYTES = 4 * 1024 * 1024
MAX_OUTPUT_BYTES = 8 * 1024 * 1024
MAX_EXPRESSIONS = 8192
MAX_REFERENCES = 8192
MAX_FORMULA_BYTES = 16384
MAX_SCALAR_BYTES = 4096
MAX_TOKENS = 2048
MAX_PARSE_DEPTH = 32
MAX_TREE_DEPTH = 64
MAX_VISITS = 8192
MAX_MODEL_VISITS = 65536
TIMEOUT_SECONDS = 5.0
WHOLE_NUMBER_MIN = -(2**63) + 1
WHOLE_NUMBER_MAX = 2**63 - 2
EXACT_DOUBLE_INTEGER = 2**53
logger = logging.getLogger(__name__)

_EXPRESSION_KEYS = frozenset(
    {"kind", "value", "data_type", "name", "entity", "op", "distinct", "children"}
)
_ARITY = {
    "literal": 0,
    "field_ref": 0,
    "measure_ref": 0,
    "unary": 1,
    "binary": 2,
    "agg": 1,
    "conditional": 3,
}
_OPERATORS = {"unary": {"neg"}, "binary": {"add", "sub", "mul", "div", "concat", "eq", "or"}}
_AGGREGATES = {"sum", "avg", "min", "max"}
_NUMERIC_OR_BLANK_AGGREGATES = {"sum", "avg"}
_LITERAL_TYPES: dict[type, DataType] = {
    str: DataType.STRING,
    int: DataType.INTEGER,
    float: DataType.DECIMAL,
    bool: DataType.BOOLEAN,
    type(None): DataType.UNKNOWN,
}
_FOLDS = {"add": add, "sub": sub, "mul": mul}
_NULLABLE_ARITHMETIC = frozenset({"add", "sub"})
_DENSE_SORTS = frozenset({"number", "numeric"})
NUMERIC_SORTS = frozenset({"number", "numeric", "numeric_or_blank"})
ZERO = Expression(kind="literal", value=0, data_type=DataType.INTEGER)
ONE = Expression(kind="literal", value=1, data_type=DataType.INTEGER)
EMPTY_TEXT = Expression(kind="literal", value="", data_type=DataType.STRING)
BLANK = Expression(kind="literal")
COUNTABLE_TYPES = frozenset(
    {
        DataType.INTEGER,
        DataType.DECIMAL,
        DataType.STRING,
        DataType.DATE,
        DataType.DATETIME,
        DataType.TIME,
    }
)
BLANK_COUNTABLE_TYPES = COUNTABLE_TYPES | {DataType.BOOLEAN}


class DaxEngineError(ValueError):
    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(f"DAX lowering unavailable: {code}")


def _byte_length(value: str) -> int:
    try:
        return len(value.encode("utf-8"))
    except UnicodeError:
        raise DaxEngineError("invalid_unicode") from None


def configured_engine() -> str:
    mode = os.environ.get(ENGINE_ENV, "python").strip().lower() or "python"
    if mode not in {"python", "shadow", "rust"}:
        raise DaxEngineError("invalid_engine")
    return mode


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    path = Path(raw)
    if not raw or not path.is_absolute() or not path.is_file():
        raise DaxEngineError("binary_not_absolute_prebuilt_file")
    if (os.name == "nt" and path.suffix.lower() != ".exe") or not os.access(path, os.X_OK):
        raise DaxEngineError("binary_not_executable")
    return path


def validate_expression(expression: Expression) -> int:
    visits = 0
    pending = [(expression, 1)]
    while pending:
        node, depth = pending.pop()
        visits += 1
        if depth > MAX_TREE_DEPTH or visits > MAX_VISITS:
            raise DaxEngineError("expression_limit")
        for value in (node.value, node.name, node.entity, node.kind, node.op):
            if isinstance(value, str) and _byte_length(value) > MAX_SCALAR_BYTES:
                raise DaxEngineError("scalar_limit")
            if isinstance(value, float) and not math.isfinite(value):
                raise DaxEngineError("scalar_limit")
            if isinstance(value, int) and not isinstance(value, bool) and len(str(value)) > 256:
                raise DaxEngineError("scalar_limit")
        pending.extend((child, depth + 1) for child in node.children)
    return visits


def canonical_expression(expression: Expression) -> str:
    validate_expression(expression)
    return json.dumps(
        asdict(expression),
        sort_keys=True,
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
    )


def _unsupported() -> DaxEngineError:
    return DaxEngineError("unsupported_semantics")


def _number(value: object) -> int | float:
    if type(value) is int and WHOLE_NUMBER_MIN <= value <= WHOLE_NUMBER_MAX:
        return value
    if type(value) is float and math.isfinite(value):
        return value
    raise _unsupported()


def _fold(op: str, left: int | float, right: int | float) -> int | float:
    try:
        if op != "div":
            return _number(_FOLDS[op](left, right))
        exact = type(left) is int and type(right) is int
        if right == 0 or (exact and max(abs(left), abs(right)) > EXACT_DOUBLE_INTEGER):
            raise _unsupported()
        return _number(left / right)
    except (KeyError, OverflowError, ZeroDivisionError):
        raise _unsupported() from None


def _switch_result_type(node: Expression, sort: tuple[str, Any]) -> DataType | None:
    if sort[0] == "switch":
        return sort[1]
    if node.kind != "literal":
        raise _unsupported()
    return None if node.value is None else node.data_type


def _is_zero(node: Expression) -> bool:
    return (
        node.kind == "literal"
        and type(node.value) is int
        and node.value == 0
        and node.data_type is DataType.INTEGER
    )


def _is_blank(node: Expression) -> bool:
    return node.kind == "literal" and node.value is None and node.data_type is DataType.UNKNOWN


def _same(left: Expression | None, right: Expression) -> bool:
    if left is right:
        return True
    return (
        left is not None
        and left == right
        and json.dumps(asdict(left), sort_keys=True) == json.dumps(asdict(right), sort_keys=True)
    )


def _blank_tested(node: Expression) -> Expression | None:
    if node.kind == "binary" and node.op == "eq" and _is_blank(node.children[1]):
        return node.children[0]
    return None


def _count_indicator(
    node: Expression, column_types: Mapping[tuple[str, str], DataType] | None = None
) -> bool:
    condition, missing, present = node.children
    text = condition.kind == "binary" and condition.op == "or"
    field = _blank_tested(condition.children[0] if text else condition)
    if field is None or field.kind != "field_ref":
        return False
    if text:
        empty = condition.children[1]
        if empty.kind != "binary" or empty.op != "eq" or empty.children != (field, EMPTY_TEXT):
            return False
    if _is_blank(missing):
        return not text and present == ONE
    if column_types is not None:
        data_type = column_types.get((field.entity, field.name))
        if data_type not in BLANK_COUNTABLE_TYPES or text != (data_type is DataType.STRING):
            return False
    return missing == ONE and _is_blank(present)


def _nullable_operand(node: Expression, marks: set[str]) -> bool:
    if node.kind == "measure_ref":
        return True
    return _classify(node, marks)[0] == "numeric_or_blank"


def _zero_filled(node: Expression, operand: Expression) -> bool:
    return (
        node.kind == "conditional"
        and _same(_blank_tested(node.children[0]), operand)
        and _is_zero(node.children[1])
        and _same(node.children[2], operand)
    )


def _blank_guarded(node: Expression, op: str, operand: Expression, *, zero_left: bool) -> bool:
    if node.kind != "conditional" or not _is_blank(node.children[1]):
        return False
    computed = node.children[2]
    return (
        _same(_blank_tested(node.children[0]), operand)
        and computed.kind == "binary"
        and computed.op == op
        and _is_zero(computed.children[0 if zero_left else 1])
        and _same(computed.children[1 if zero_left else 0], operand)
    )


def _template_sort(node: Expression, marks: set[str]) -> str | None:
    tested = _blank_tested(node.children[0])
    if tested is None or not _nullable_operand(tested, marks):
        return None
    when_blank, otherwise = node.children[1], node.children[2]
    if _is_zero(when_blank) and _same(otherwise, tested):
        marks.add("blank_arithmetic")
        return "numeric"
    op = otherwise.op if otherwise.kind == "binary" else ""
    if op not in _NULLABLE_ARITHMETIC:
        raise _unsupported()
    if _is_blank(when_blank) and (
        _blank_guarded(node, op, tested, zero_left=True)
        or _blank_guarded(node, op, tested, zero_left=False)
    ):
        marks.add("blank_arithmetic")
        return "numeric_or_blank"
    right = otherwise.children[1]
    if right.kind != "conditional" or not _same(otherwise.children[0], tested):
        raise _unsupported()
    operand = _blank_tested(right.children[0])
    if (
        operand is None
        or not _zero_filled(right, operand)
        or not _blank_guarded(when_blank, op, operand, zero_left=True)
        or not _nullable_operand(operand, marks)
    ):
        raise _unsupported()
    marks.add("blank_arithmetic")
    return "numeric_or_blank"


def _classify(node: Expression, marks: set[str] | None = None) -> tuple[str, Any]:
    marks = set() if marks is None else marks
    kind = node.kind
    if kind == "literal":
        if node.value is None:
            return "blank", None
        if type(node.value) is bool:
            return "boolean", node.value
        if type(node.value) is str:
            return "text", node.value
        return "number", _number(node.value)
    if kind in {"field_ref", "measure_ref"}:
        return "scalar", None
    if kind == "agg":
        operand = node.children[0]
        if node.name == "sum" and operand.kind == "conditional" and _count_indicator(operand):
            return "numeric_or_blank", None
        if node.children[0].kind != "field_ref" or node.name not in _AGGREGATES:
            raise _unsupported()
        return ("numeric_or_blank" if node.name in _NUMERIC_OR_BLANK_AGGREGATES else "scalar"), None
    if kind == "conditional":
        template = _template_sort(node, marks)
        if template is not None:
            return template, None
    sorts = [_classify(child, marks) for child in node.children]
    if kind == "unary" and node.op == "neg":
        sort, value = sorts[0]
        if sort != "number":
            raise _unsupported()
        return "number", _number(-value)
    if kind == "conditional":
        condition, result, fallback = sorts
        if condition[0] not in {"boolean", "predicate"} or node.children[1].kind != "literal":
            raise _unsupported()
        result_type = _switch_result_type(node.children[1], result)
        fallback_type = _switch_result_type(node.children[2], fallback)
        if result_type is not None and fallback_type is not None and result_type != fallback_type:
            raise _unsupported()
        return "switch", result_type or fallback_type
    if kind != "binary":
        raise _unsupported()
    (left, left_value), (right, right_value) = sorts
    if node.op == "eq":
        if node.children[0].kind not in {"literal", "field_ref"} or right != "blank":
            raise _unsupported()
        return "predicate", None
    if node.op == "concat":
        if all(
            sort == "text" or (sort == "number" and type(value) is int) for sort, value in sorts
        ):
            return "text", f"{left_value}{right_value}"
        raise _unsupported()
    if left == right == "number":
        return "number", _fold(node.op, left_value, right_value)
    if node.op in _NULLABLE_ARITHMETIC and {left, right} <= _DENSE_SORTS:
        marks.add("blank_arithmetic")
        return "numeric", None
    if node.op == "mul" and {left, right} <= {"number", "numeric_or_blank"}:
        return "numeric_or_blank", None
    raise _unsupported()


def classify_lowered(expression: Expression) -> str:
    validate_expression(expression)
    return _classify(expression)[0]


def uses_blank_arithmetic(expression: Expression) -> bool:
    validate_expression(expression)
    marks: set[str] = set()
    _classify(expression, marks)
    return bool(marks)


@dataclass
class _DecodeState:
    fields: frozenset[Expression]
    measures: frozenset[str]
    measure_keys: frozenset[str]
    column_types: Mapping[tuple[str, str], DataType]
    visits: int = 0


def _decode_expression(payload: Any, depth: int, state: _DecodeState) -> Expression:
    state.visits += 1
    if (
        depth > MAX_TREE_DEPTH
        or state.visits > MAX_MODEL_VISITS
        or type(payload) is not dict
        or payload.keys() != _EXPRESSION_KEYS
    ):
        raise DaxEngineError("invalid_expression")
    kind = payload["kind"]
    children = payload["children"]
    value = payload["value"]
    name = payload["name"]
    entity = payload["entity"]
    if (
        kind not in _ARITY
        or type(children) is not list
        or len(children) != _ARITY[kind]
        or payload["distinct"] is not False
        or not all(type(payload[key]) is str for key in ("data_type", "name", "entity", "op"))
        or payload["op"] not in _OPERATORS.get(kind, {""})
    ):
        raise DaxEngineError("invalid_expression")
    if kind == "literal":
        literal_type = _LITERAL_TYPES.get(type(value))
        if literal_type is None or payload["data_type"] != literal_type.value:
            raise DaxEngineError("invalid_expression")
    elif value is not None or payload["data_type"] != DataType.UNKNOWN.value:
        raise DaxEngineError("invalid_expression")
    if kind == "field_ref":
        reference = Expression(kind="field_ref", entity=entity, name=name)
        bare = entity == "" and name.casefold() not in state.measure_keys
        if not name or not (bare or reference in state.fields):
            raise DaxEngineError("invalid_expression")
    elif kind == "measure_ref":
        if entity or name not in state.measures:
            raise DaxEngineError("invalid_expression")
    elif kind == "agg":
        if entity or name not in _AGGREGATES:
            raise DaxEngineError("invalid_expression")
    elif name or entity:
        raise DaxEngineError("invalid_expression")
    decoded = tuple(_decode_expression(child, depth + 1, state) for child in children)
    if (
        kind == "agg"
        and decoded[0].kind == "conditional"
        and not _count_indicator(decoded[0], state.column_types)
    ):
        raise DaxEngineError("invalid_expression")
    return Expression(
        kind=kind,
        value=value,
        data_type=DataType(payload["data_type"]),
        name=name,
        entity=entity,
        op=payload["op"],
        children=decoded,
    )


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise DaxEngineError("duplicate_key")
    return result


def _reject_constant(_token: str) -> Any:
    raise DaxEngineError("nonfinite_number")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise DaxEngineError("nonfinite_number")
    return value


def compile_batch(
    texts: Sequence[str],
    known_measures: dict[str, str],
    qualified_references: dict[tuple[str, str], Expression],
    oracle: Callable[[str], Expression | None],
    *,
    column_types: Mapping[tuple[str, str], DataType] | None = None,
) -> list[Expression | None]:
    if len(qualified_references) > MAX_REFERENCES or len(known_measures) > MAX_REFERENCES:
        raise DaxEngineError("model_limit")
    if any(_byte_length(text) > MAX_FORMULA_BYTES for text in texts):
        raise DaxEngineError("formula_limit")
    for key, name in known_measures.items():
        if any(_byte_length(value) > MAX_SCALAR_BYTES for value in (key, name)):
            raise DaxEngineError("scalar_limit")
    for (table, name), expression in qualified_references.items():
        if any(_byte_length(value) > MAX_SCALAR_BYTES for value in (table, name)):
            raise DaxEngineError("scalar_limit")
        if expression.kind not in {"field_ref", "measure_ref"}:
            raise DaxEngineError("invalid_reference")
        validate_expression(expression)
    mode = configured_engine()
    if mode == "python":
        results = [oracle(text) for text in texts]
        if (
            sum(validate_expression(expr) for expr in results if expr is not None)
            > MAX_MODEL_VISITS
        ):
            raise DaxEngineError("model_limit")
        return results
    expected = [oracle(text) for text in texts] if mode == "shadow" else None
    if (
        expected is not None
        and sum(validate_expression(expr) for expr in expected if expr is not None)
        > MAX_MODEL_VISITS
    ):
        raise DaxEngineError("model_limit")
    if len(texts) > MAX_EXPRESSIONS:
        if expected is not None:
            logger.warning("powerbi_dax_shadow_capacity", extra={"expressions": len(texts)})
            return expected
        raise DaxEngineError("model_limit")
    try:
        binary = configured_binary()
        refs = []
        for (table, name), expr in qualified_references.items():
            ref = asdict(expr)
            if column_types and expr.kind == "field_ref":
                ref["data_type"] = column_types.get((expr.entity, expr.name), DataType.UNKNOWN)
            refs.append([table, name, ref])
        characters = set("".join(texts))
        folds = {char: char.casefold() for char in characters if not char.isascii()}
        digits = {
            char: str(int(char)) for char in characters if not char.isascii() and char.isdecimal()
        }
        request = {
            "protocol": PROTOCOL,
            "expressions": list(texts),
            "measures": known_measures,
            "references": refs,
            "case_folds": folds,
            "decimal_digits": digits,
        }
        encoded = json.dumps(
            request, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode("utf-8")
        if len(encoded) > MAX_INPUT_BYTES:
            raise DaxEngineError("input_limit")
        output = run_bounded(
            [str(binary)],
            timeout_seconds=TIMEOUT_SECONDS,
            max_output_bytes=MAX_OUTPUT_BYTES,
            input_bytes=encoded,
        )
        results = parse_response(
            output,
            len(texts),
            measures=known_measures,
            references=qualified_references,
            column_types=column_types,
        )
        if expected is not None:
            differences = sum(
                (canonical_expression(left) if left is not None else None)
                != (canonical_expression(right) if right is not None else None)
                for left, right in zip(expected, results, strict=True)
            )
            logger.info(
                "powerbi_dax_shadow", extra={"differences": differences, "expressions": len(texts)}
            )
            return expected
        return results
    except (DaxEngineError, RustImportFailed, ValueError, RecursionError):
        if expected is not None:
            logger.warning("powerbi_dax_shadow_unavailable")
            return expected
        raise DaxEngineError("rust_unavailable") from None


def parse_response(
    output: bytes,
    count: int,
    *,
    measures: Mapping[str, str] | None = None,
    references: Mapping[tuple[str, str], Expression] | None = None,
    column_types: Mapping[tuple[str, str], DataType] | None = None,
) -> list[Expression | None]:
    if len(output) > MAX_OUTPUT_BYTES:
        raise DaxEngineError("output_limit")
    known = dict(measures or {})
    targets = list((references or {}).values())
    state = _DecodeState(
        fields=frozenset(target for target in targets if target.kind == "field_ref"),
        measures=frozenset(
            [*known.values(), *(target.name for target in targets if target.kind == "measure_ref")]
        ),
        measure_keys=frozenset(known),
        column_types=column_types or {},
    )
    try:
        payload = json.loads(
            output.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
        if (
            type(payload) is not dict
            or payload.keys() != {"protocol", "results"}
            or payload["protocol"] != PROTOCOL
        ):
            raise DaxEngineError("protocol")
        results = payload["results"]
        if type(results) is not list or len(results) != count or count > MAX_EXPRESSIONS:
            raise DaxEngineError("protocol")
        decoded: list[Expression | None] = []
        for item in results:
            if item == {"status": "unsupported", "code": "unrepresentable"}:
                decoded.append(None)
            elif (
                type(item) is dict
                and item.keys() == {"status", "expression"}
                and item["status"] == "ok"
            ):
                expression = _decode_expression(item["expression"], 1, state)
                classify_lowered(expression)
                decoded.append(expression)
            else:
                raise DaxEngineError("protocol")
        return decoded
    except (TypeError, ValueError, KeyError, RecursionError):
        raise DaxEngineError("invalid_output") from None
