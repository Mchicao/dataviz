from __future__ import annotations

import re
from dataclasses import replace
from operator import add, mul, sub
from typing import cast

from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Cardinality,
    CrossFilterDirection,
    DataType,
    Entity,
    Expression,
    Field,
    Grain,
    JoinKeyMode,
    Metric,
    Parameter,
    Relationship,
    SemanticModel,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode, walk_source_node
from core.importers.powerbi.dax_engine import (
    BLANK,
    BLANK_COUNTABLE_TYPES,
    COUNTABLE_TYPES,
    EMPTY_TEXT,
    MAX_FORMULA_BYTES,
    MAX_PARSE_DEPTH,
    MAX_SCALAR_BYTES,
    MAX_TOKENS,
    MAX_VISITS,
    NUMERIC_SORTS,
    ONE,
    ZERO,
    DaxEngineError,
    classify_lowered,
    compile_batch,
    uses_blank_arithmetic,
    validate_expression,
)
from core.importers.powerbi.rust_ir_compiler import dispatch as _rust_dispatch

_TYPE_MAP: dict[str, DataType] = {
    "string": DataType.STRING,
    "integer": DataType.INTEGER,
    "int64": DataType.INTEGER,
    "int32": DataType.INTEGER,
    "decimal": DataType.DECIMAL,
    "double": DataType.DECIMAL,
    "boolean": DataType.BOOLEAN,
    "datetime": DataType.DATETIME,
    "date": DataType.DATE,
    "time": DataType.TIME,
    "binary": DataType.BINARY,
    "variant": DataType.VARIANT,
    "unknown": DataType.UNKNOWN,
}

_AGG_MAP: dict[str, str] = {
    "sum": "sum",
    "average": "avg",
    "avg": "avg",
    "min": "min",
    "max": "max",
    "count": "count",
    "distinctcount": "count_distinct",
    "countrows": "count",
}

_MEASURE_AGGREGATES: dict[str, str] = {
    "sum": "sum",
    "average": "avg",
    "avg": "avg",
    "min": "min",
    "max": "max",
}

_CARDINALITY_MAP: dict[str, str] = {
    "onetoone": "one_to_one",
    "onetomany": "one_to_many",
    "manytoone": "many_to_one",
    "manytomany": "many_to_many",
}


def _data_type(token: str) -> DataType:
    if not isinstance(token, str):
        return DataType.UNKNOWN
    mapped = _TYPE_MAP.get(token.strip().lower())
    return mapped if mapped is not None else DataType.UNKNOWN


def _normalize_cardinality(token: str) -> str | None:
    if token == "":
        return "many_to_one"
    if not isinstance(token, str):
        return None
    return _CARDINALITY_MAP.get(token.strip().lower().replace("_", ""))


def _cross_filter(token: str) -> str:
    low = token.lower() if isinstance(token, str) else ""
    return "both" if "both" in low else "single"


_TOKEN_RE = re.compile(
    r"""
    \s*(?:
        (?P<str>"(?:[^"]|"")*")        |
        (?P<num>\d+\.\d+|\.\d+|\d+)     |
        (?P<ref>'(?:''|[^'])*'\[[^\]]+\]) |
        (?P<uref>[A-Za-z_][A-Za-z0-9_]*\[[^\]]+\])  |
        (?P<col>\[[^\]]+\])             |
        (?P<id>[A-Za-z_][A-Za-z0-9_]*)  |
        (?P<op>[+\-*/&(),])
    )
    """,
    re.VERBOSE,
)


class _DaxUnmapped(Exception):
    pass


def _tokenize_dax(text: str, *, extensions: bool = False) -> list[tuple[str, str]]:
    if len(text.encode("utf-8")) > MAX_FORMULA_BYTES:
        raise _DaxUnmapped("formula_limit")
    tokens: list[tuple[str, str]] = []
    pos = 0
    while pos < len(text):
        if text[pos].isspace():
            pos += 1
            continue
        m = _TOKEN_RE.match(text, pos)
        if not m or m.end() == pos:
            raise _DaxUnmapped("unrecognized_token")
        pos = m.end()
        kind = m.lastgroup
        if kind is not None:
            val = m.group(kind)
            if len(val.encode("utf-8")) > MAX_SCALAR_BYTES or (val == "," and not extensions):
                raise _DaxUnmapped("token_limit")
            tokens.append((kind, val))
            if len(tokens) > MAX_TOKENS:
                raise _DaxUnmapped("token_limit")
    return tokens


def _dax_literal(tok: tuple[str, str]) -> Expression:
    kind, val = tok
    if kind == "str":
        return Expression(
            kind="literal", value=val[1:-1].replace('""', '"'), data_type=DataType.STRING
        )
    if kind == "num":
        if "." in val:
            return Expression(kind="literal", value=float(val), data_type=DataType.DECIMAL)
        return Expression(kind="literal", value=int(val), data_type=DataType.INTEGER)
    if kind == "id":
        up = val.upper()
        if up == "TRUE":
            return Expression(kind="literal", value=True, data_type=DataType.BOOLEAN)
        if up == "FALSE":
            return Expression(kind="literal", value=False, data_type=DataType.BOOLEAN)
        if up in {"BLANK", "NULL"}:
            return Expression(kind="literal", value=None, data_type=DataType.UNKNOWN)
    raise _DaxUnmapped("not_literal")


def _dax_reference(
    tok: tuple[str, str],
    known_measures: dict[str, str],
    qualified_references: dict[tuple[str, str], Expression],
) -> Expression:
    kind, val = tok
    if kind in ("ref", "uref"):
        reference = _column_reference(val)
        if reference is not None:
            table, column = reference
            resolved = qualified_references.get((table.casefold(), column.casefold()))
            if resolved is not None:
                return resolved
        raise _DaxUnmapped("unresolved_reference")
    if kind == "col":
        name = val[1:-1]
        measure = known_measures.get(name.casefold())
        if measure is not None:
            return Expression(kind="measure_ref", name=measure)
        return Expression(kind="field_ref", name=name, entity="")
    raise _DaxUnmapped("not_reference")


def _parse_expression(
    text: str,
    known_measures: dict[str, str],
    qualified_references: dict[tuple[str, str], Expression],
    *,
    extensions: bool,
    column_types: dict[tuple[str, str], DataType] | None = None,
) -> Expression:
    try:
        tokens = _tokenize_dax(text, extensions=extensions)
    except UnicodeError:
        raise _DaxUnmapped("invalid_unicode") from None
    if not tokens:
        raise _DaxUnmapped("empty expression")
    parser = _DaxParser(
        tokens, known_measures, qualified_references, column_types, extensions=extensions
    )
    expr = parser.parse_expression()
    if parser.pos != len(tokens):
        raise _DaxUnmapped("trailing_tokens")
    try:
        classify_lowered(expr)
    except DaxEngineError:
        raise _DaxUnmapped("unsupported_semantics") from None
    return expr


def _lower_dax_batch(
    texts: list[str],
    measures: dict[str, str],
    references: dict[tuple[str, str], Expression],
    column_types: dict[tuple[str, str], DataType],
) -> list[Expression | None]:
    def oracle(text: str) -> Expression | None:
        try:
            return _parse_expression(
                text, measures, references, extensions=True, column_types=column_types
            )
        except (_DaxUnmapped, ValueError, OverflowError):
            return None

    return compile_batch(texts, measures, references, oracle, column_types=column_types)


def _lowering_class(expr: Expression, children: list[str | None]) -> str:
    if expr.kind == "literal":
        if expr.value is None:
            return "blank"
        return "const" if type(expr.value) in {int, float} else "other"
    if expr.kind == "measure_ref":
        return "reference"
    if expr.kind == "agg":
        sums = expr.name in {"sum", "avg"} and expr.children[0].kind == "field_ref"
        return "nullable" if sums else "other"
    if expr.kind == "unary":
        return "const" if expr.op == "neg" and children == ["const"] else "other"
    if expr.kind != "binary":
        return "other"
    if expr.op in {"add", "sub", "mul", "div"} and children == ["const", "const"]:
        return "const"
    if expr.op == "mul" and set(children) <= {"const", "nullable"}:
        return "nullable"
    if expr.op in {"add", "sub"} and set(children) <= {"const", "dense"}:
        return "dense"
    return "other"


class _DaxParser:
    def __init__(
        self,
        tokens: list[tuple[str, str]],
        known_measures: dict[str, str],
        qualified_references: dict[tuple[str, str], Expression],
        column_types: dict[tuple[str, str], DataType] | None,
        *,
        extensions: bool = False,
    ) -> None:
        self.tokens = tokens
        self.pos = 0
        self.known_measures = known_measures
        self.qualified_references = qualified_references
        self.column_types = column_types or {}
        self.extensions = extensions
        self.depth = 0
        self._classes: dict[int, tuple[Expression, str]] = {}

    def _remember(self, expr: Expression, lowering_class: str) -> Expression:
        self._classes[id(expr)] = (expr, lowering_class)
        return expr

    def _known(self, expr: Expression) -> str | None:
        known = self._classes.get(id(expr))
        return known[1] if known is not None and known[0] is expr else None

    def _class(self, expr: Expression) -> str:
        pending = [expr]
        while pending:
            node = pending[-1]
            if self._known(node) is not None:
                pending.pop()
                continue
            unknown = [child for child in node.children if self._known(child) is None]
            if unknown:
                pending.extend(unknown)
                continue
            pending.pop()
            self._remember(node, _lowering_class(node, [self._known(c) for c in node.children]))
        return self._known(expr) or "other"

    def _zero_filled(self, operand: Expression) -> Expression:
        test = Expression(kind="binary", op="eq", children=(operand, BLANK))
        return self._remember(
            Expression(kind="conditional", children=(test, ZERO, operand)), "dense"
        )

    def _blank_guarded(self, op: str, operand: Expression, *, zero_left: bool) -> Expression:
        test = Expression(kind="binary", op="eq", children=(operand, BLANK))
        pair = (ZERO, operand) if zero_left else (operand, ZERO)
        computed = Expression(kind="binary", op=op, children=pair)
        return self._remember(
            Expression(kind="conditional", children=(test, BLANK, computed)), "nullable"
        )

    def _arithmetic(self, op: str, left: Expression, right: Expression) -> Expression:
        dense = {"const", "dense"}
        left_class, right_class = self._class(left), self._class(right)
        if "other" in {left_class, right_class} or {left_class, right_class} <= dense:
            return Expression(kind="binary", op=op, children=(left, right))
        if left_class == right_class == "blank":
            return BLANK
        if left_class == "blank":
            if right_class in dense:
                return Expression(kind="binary", op=op, children=(ZERO, right))
            return self._blank_guarded(op, right, zero_left=True)
        if right_class == "blank":
            if left_class in dense:
                return Expression(kind="binary", op=op, children=(left, ZERO))
            return self._blank_guarded(op, left, zero_left=False)
        if left_class in dense:
            return Expression(kind="binary", op=op, children=(left, self._zero_filled(right)))
        if right_class in dense:
            return Expression(kind="binary", op=op, children=(self._zero_filled(left), right))
        filled = Expression(kind="binary", op=op, children=(left, self._zero_filled(right)))
        test = Expression(kind="binary", op="eq", children=(left, BLANK))
        guarded = self._blank_guarded(op, right, zero_left=True)
        return self._remember(
            Expression(kind="conditional", children=(test, guarded, filled)), "nullable"
        )

    def peek(self) -> tuple[str, str] | None:
        return self.tokens[self.pos] if self.pos < len(self.tokens) else None

    def advance(self) -> tuple[str, str]:
        tok = self.tokens[self.pos]
        self.pos += 1
        return tok

    def parse_expression(self) -> Expression:
        left = self.parse_additive()
        while self.peek() == ("op", "&"):
            self.advance()
            left = Expression(kind="binary", op="concat", children=(left, self.parse_additive()))
        return left

    def parse_additive(self) -> Expression:
        left = self.parse_multiplicative()
        while True:
            tok = self.peek()
            if tok is None or tok[0] != "op" or tok[1] not in {"+", "-"}:
                break
            self.advance()
            right = self.parse_multiplicative()
            left = self._arithmetic("add" if tok[1] == "+" else "sub", left, right)
        return left

    def parse_multiplicative(self) -> Expression:
        left = self.parse_primary()
        while True:
            tok = self.peek()
            if tok is None or tok[0] != "op" or tok[1] not in "*/":
                break
            self.advance()
            right = self.parse_primary()
            left = Expression(
                kind="binary", op="mul" if tok[1] == "*" else "div", children=(left, right)
            )
        return left

    def parse_primary(self) -> Expression:
        self.depth += 1
        try:
            if self.depth > MAX_PARSE_DEPTH:
                raise _DaxUnmapped("depth_limit")
            return self._parse_primary()
        finally:
            self.depth -= 1

    def _parse_primary(self) -> Expression:
        tok = self.peek()
        if tok is None:
            raise _DaxUnmapped("unexpected end of expression")
        kind, val = tok

        if kind == "op" and val == "(":
            self.advance()
            inner = self.parse_expression()
            close = self.peek()
            if close is None or close != ("op", ")"):
                raise _DaxUnmapped("missing closing paren")
            self.advance()
            return inner

        if kind == "op" and val == "-":
            self.advance()
            return Expression(kind="unary", op="neg", children=(self.parse_primary(),))

        if (
            kind == "id"
            and self.pos + 1 < len(self.tokens)
            and self.tokens[self.pos + 1] == ("op", "(")
        ):
            return self.parse_function()

        if kind in ("str", "num") or (
            kind == "id" and val.upper() in {"TRUE", "FALSE", "BLANK", "NULL"}
        ):
            self.advance()
            return _dax_literal(tok)

        if kind in ("ref", "uref", "col"):
            self.advance()
            return _dax_reference(tok, self.known_measures, self.qualified_references)

        raise _DaxUnmapped("unexpected_primary")

    def parse_function(self) -> Expression:
        name_tok = self.advance()
        self.advance()
        fname = name_tok[1].lower()
        args = self._parse_args()
        upper = name_tok[1].upper()
        if self.extensions:
            if upper in {"COUNT", "COUNTA", "COUNTBLANK"} and len(args) == 1:
                return self._count(upper, args[0])
            if upper in {"TRUE", "FALSE", "BLANK"} and not args:
                return _dax_literal(("id", upper))
            if upper == "ISBLANK" and len(args) == 1:
                if args[0].kind not in {"literal", "field_ref"}:
                    raise _DaxUnmapped("unsupported_blank_operand")
                return Expression(
                    kind="binary", op="eq", children=(args[0], Expression(kind="literal"))
                )
            if upper == "SWITCH":
                return _lower_boolean_switch(args)
            if upper == "DIVIDE":
                raise _DaxUnmapped("unsupported_numeric_conversion")
        if upper in {"DIVIDE"} and len(args) == 2:
            return Expression(kind="binary", op="div", children=(args[0], args[1]))
        if fname in _MEASURE_AGGREGATES:
            agg_name = _MEASURE_AGGREGATES[fname]
            if len(args) == 1:
                if args[0].kind != "field_ref":
                    raise _DaxUnmapped("aggregation_requires_column")
                return Expression(kind="agg", name=agg_name, children=(args[0],))
            raise _DaxUnmapped("aggregation_arity")
        raise _DaxUnmapped("unsupported_function")

    def _count(self, name: str, field: Expression) -> Expression:
        if field.kind != "field_ref":
            raise _DaxUnmapped("aggregation_requires_column")
        data_type = self.column_types.get((field.entity, field.name))
        allowed = BLANK_COUNTABLE_TYPES if name == "COUNTBLANK" else COUNTABLE_TYPES
        if name != "COUNTA" and data_type not in allowed:
            raise _DaxUnmapped("unsupported_count_type")
        missing = Expression(kind="binary", op="eq", children=(field, BLANK))
        if name == "COUNTBLANK" and data_type is DataType.STRING:
            empty = Expression(kind="binary", op="eq", children=(field, EMPTY_TEXT))
            missing = Expression(kind="binary", op="or", children=(missing, empty))
        branches = (ONE, BLANK) if name == "COUNTBLANK" else (BLANK, ONE)
        indicator = Expression(kind="conditional", children=(missing, *branches))
        return Expression(kind="agg", name="sum", children=(indicator,))

    def _parse_args(self) -> list[Expression]:
        args: list[Expression] = []
        if self.peek() == ("op", ")"):
            self.advance()
            return args
        args.append(self.parse_expression())
        while self.peek() == ("op", ","):
            self.advance()
            args.append(self.parse_expression())
        close = self.peek()
        if close != ("op", ")"):
            raise _DaxUnmapped("missing closing paren in argument list")
        self.advance()
        return args


def _lower_boolean_switch(args: list[Expression]) -> Expression:
    if len(args) < 3 or args[0].kind != "literal" or args[0].value is not True:
        raise _DaxUnmapped("unsupported_switch_selector")
    pairs = args[1:]
    fallback = pairs.pop() if len(pairs) % 2 else Expression(kind="literal")
    results = [*pairs[1::2], fallback]
    if any(expr.kind != "literal" for expr in results):
        raise _DaxUnmapped("unsupported_switch_result")
    types = {expr.data_type for expr in results if expr.value is not None}
    if len(types) > 1:
        raise _DaxUnmapped("switch_type_conversion")
    for condition in pairs[::2]:
        if not (
            (condition.kind == "literal" and type(condition.value) is bool)
            or (
                condition.kind == "binary"
                and condition.op == "eq"
                and condition.children[1] == Expression(kind="literal")
            )
        ):
            raise _DaxUnmapped("unsupported_switch_condition")
    for index in range(len(pairs) - 2, -1, -2):
        fallback = Expression(
            kind="conditional", children=(pairs[index], pairs[index + 1], fallback)
        )
    return fallback


_COLUMN_REF_RE = re.compile(
    r"^\s*(?:'((?:''|[^'])+)'|([A-Za-z_][A-Za-z0-9_ ]*))\s*\[([^\]]+)\]\s*$"
)
_FUNCTION_RE = re.compile(r"^\s*([A-Za-z][A-Za-z0-9_.]*)\s*\((.*)\)\s*$", re.DOTALL)
_NUMBER_RE = re.compile(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$")


def _column_reference(text: str) -> tuple[str, str] | None:
    match = _COLUMN_REF_RE.match(text or "")
    if match is None:
        return None
    table = (match.group(1) or match.group(2) or "").replace("''", "'")
    column = match.group(3).replace("]]", "]")
    return table, column


def _split_dax_arguments(text: str) -> list[str]:
    parts: list[str] = []
    start = 0
    paren = brace = bracket = 0
    in_string = False
    in_identifier = False
    index = 0
    while index < len(text):
        char = text[index]
        if in_string:
            if char == '"':
                if index + 1 < len(text) and text[index + 1] == '"':
                    index += 2
                    continue
                in_string = False
            index += 1
            continue
        if in_identifier:
            if char == "'":
                if index + 1 < len(text) and text[index + 1] == "'":
                    index += 2
                    continue
                in_identifier = False
            index += 1
            continue
        if char == '"':
            in_string = True
        elif char == "'":
            in_identifier = True
        elif char == "(":
            paren += 1
        elif char == ")":
            paren = max(0, paren - 1)
        elif char == "{":
            brace += 1
        elif char == "}":
            brace = max(0, brace - 1)
        elif char == "[":
            bracket += 1
        elif char == "]":
            bracket = max(0, bracket - 1)
        elif char == "," and paren == 0 and brace == 0 and bracket == 0:
            parts.append(text[start:index].strip())
            start = index + 1
        index += 1
    tail = text[start:].strip()
    if tail or parts:
        parts.append(tail)
    return parts


def _dax_function(text: str) -> tuple[str, list[str]] | None:
    match = _FUNCTION_RE.match(text or "")
    if match is None:
        return None
    return match.group(1).upper(), _split_dax_arguments(match.group(2))


def _average_elapsed_days(text: str, dates: set[tuple[str, str]]) -> Expression | None:
    outer = _dax_function(text)
    if not outer or outer[0] != "AVERAGEX" or len(outer[1]) != 2:
        return None
    owner, body = outer[1]
    inner = _dax_function(body)
    if not inner or inner[0] != "DATEDIFF" or len(inner[1]) != 3 or inner[1][2].upper() != "DAY":
        return None
    table = _column_reference(f"{owner}[column]")
    fields = []
    for arg in inner[1][:2]:
        key = _column_reference(arg)
        if not key or key not in dates or not table or key[0] != table[0]:
            return None
        fields.append(Expression(kind="field_ref", entity=key[0], name=key[1]))
    days = Expression(kind="func", name="date_diff", children=tuple(fields))
    return Expression(kind="agg", name="avg", children=(days,))


def _dax_string_literal(text: str) -> str | None:
    value = text.strip()
    if len(value) < 2 or not value.startswith('"') or not value.endswith('"'):
        return None
    return value[1:-1].replace('""', '"')


def _table_constructor_value_type(text: str) -> DataType | None:
    value = text.strip()
    if not (value.startswith("{") and value.endswith("}")):
        return None
    items = _split_dax_arguments(value[1:-1])
    inferred = {_literal_type(item) for item in items}
    inferred.discard(None)
    return next(iter(inferred)) if len(inferred) == 1 else None


def _literal_type(text: str) -> DataType | None:
    token = text.strip()
    if _dax_string_literal(token) is not None:
        return DataType.STRING
    if token.upper() in {"TRUE", "FALSE", "TRUE()", "FALSE()"}:
        return DataType.BOOLEAN
    if _NUMBER_RE.fullmatch(token):
        return DataType.DECIMAL if "." in token else DataType.INTEGER
    return None


def _lookup_field_type(
    known_types: dict[tuple[str, str], DataType], table: str, column: str
) -> DataType | None:
    exact = known_types.get((table, column))
    if exact is not None:
        return exact
    folded = [
        data_type
        for (entity_name, field_name), data_type in known_types.items()
        if entity_name.casefold() == table.casefold() and field_name.casefold() == column.casefold()
    ]
    return folded[0] if len(folded) == 1 else None


def _infer_dax_value_type(
    expression: str,
    known_types: dict[tuple[str, str], DataType],
    *,
    table_source: str = "",
) -> DataType | None:
    text = expression.strip()
    direct = _column_reference(text)
    if direct is not None:
        return _lookup_field_type(known_types, *direct)
    literal = _literal_type(text)
    if literal is not None:
        return literal
    if text.casefold() == "[value]" and table_source:
        return _table_constructor_value_type(table_source)
    call = _dax_function(text)
    if call is None:
        return None
    name, args = call
    if name in {"COUNT", "COUNTA", "COUNTAX", "COUNTBLANK", "COUNTROWS", "DISTINCTCOUNT", "RANKX"}:
        return DataType.INTEGER
    if name in {"CALCULATE", "CALCULATETABLE"} and args:
        return _infer_dax_value_type(args[0], known_types, table_source=table_source)
    if (
        name
        in {"SUM", "AVERAGE", "AVERAGEX", "MIN", "MAX", "MINX", "MAXX", "VALUES", "SELECTEDVALUE"}
        and args
    ):
        target = args[-1] if name.endswith("X") and len(args) > 1 else args[0]
        return _infer_dax_value_type(target, known_types, table_source=table_source)
    if name in {"DIVIDE", "PERCENTILEX.INC", "PERCENTILEX.EXC"}:
        return DataType.DECIMAL
    if name in {"DATE", "DATEVALUE", "EDATE", "EOMONTH"}:
        return DataType.DATE
    if name in {"YEAR", "MONTH", "DAY", "WEEKDAY", "WEEKNUM"}:
        return DataType.INTEGER
    return None


def _calculated_table_aliases(expression: str) -> tuple[dict[str, str], str]:
    call = _dax_function(expression)
    if call is None:
        return {}, ""
    name, args = call
    if name not in {"SELECTCOLUMNS", "ADDCOLUMNS", "SUMMARIZE"} or not args:
        return {}, args[0] if args else ""
    aliases: dict[str, str] = {}
    if name in {"SELECTCOLUMNS", "ADDCOLUMNS"}:
        index = 1
        while index + 1 < len(args):
            alias = _dax_string_literal(args[index])
            if alias is not None:
                aliases[alias] = args[index + 1]
                index += 2
            else:
                index += 1
        return aliases, args[0]
    index = 1
    while index + 1 < len(args):
        alias = _dax_string_literal(args[index])
        if alias is not None:
            aliases[alias] = args[index + 1]
            index += 2
        else:
            index += 1
    return aliases, args[0]


def _expression_text(node: SourceNode) -> str:
    raw = node.attributes.get("expression")
    if raw is None and node.origin_tag == "calculated_column" and node.raw_payload is not None:
        raw = node.raw_payload.get("expression")
    if isinstance(raw, list) and all(isinstance(line, str) for line in raw):
        return "\n".join(raw)
    return raw if isinstance(raw, str) else ""


def _bind_calculated_expression(
    expression: Expression, entity: str, fields: dict[str, str]
) -> Expression:
    if expression.kind == "field_ref":
        name = fields.get(expression.name.casefold())
        if name is None or expression.entity not in {"", entity}:
            raise DaxEngineError("calculated_column_reference_unavailable")
        return replace(expression, entity=entity, name=name)
    if expression.kind == "literal":
        return expression
    children = tuple(
        _bind_calculated_expression(child, entity, fields) for child in expression.children
    )
    if expression.kind == "conditional":
        return replace(expression, children=children)
    if (
        expression.kind == "binary"
        and expression.op == "eq"
        and children[1] == Expression(kind="literal")
    ):
        return replace(expression, children=children)
    if expression.kind == "binary" and expression.op in {"add", "sub", "mul", "concat"}:
        if all(child.kind == "literal" for child in children):
            left, right = (child.value for child in children)
            if type(left) is str and type(right) is str and expression.op == "concat":
                result = left + right
            elif (type(left) in (int, float) and type(right) in (int, float)
                    and expression.op != "concat"):
                operation = {"add": add, "sub": sub, "mul": mul}[expression.op]
                result = operation(cast(int | float, left), cast(int | float, right))
            else:
                raise DaxEngineError("calculated_column_semantics_unavailable")
            try:
                validate_expression(Expression(kind="literal", value=result))
            except DaxEngineError:
                raise DaxEngineError("calculated_column_semantics_unavailable") from None
            return replace(expression, children=children)
    if expression.kind == "unary" and expression.op == "neg":
        if children[0].kind == "literal" and type(children[0].value) in {int, float}:
            return replace(expression, children=children)
    raise DaxEngineError("calculated_column_semantics_unavailable")


def _calculated_expression_type(expression: Expression, owner: SourceNode) -> DataType:
    if expression.kind == "literal":
        return expression.data_type
    if expression.kind == "field_ref":
        return next(
            (
                _data_type(child.attributes.get("tmdl_data_type", ""))
                for child in owner.children
                if child.name == expression.name
            ),
            DataType.UNKNOWN,
        )
    if expression.kind == "conditional":
        for child in expression.children[1:]:
            result = _calculated_expression_type(child, owner)
            if result is not DataType.UNKNOWN:
                return result
        return DataType.UNKNOWN
    if expression.kind == "binary":
        if expression.op == "eq":
            return DataType.BOOLEAN
        if expression.op == "concat":
            return DataType.STRING
        types = {_calculated_expression_type(child, owner) for child in expression.children}
        return DataType.DECIMAL if DataType.DECIMAL in types else DataType.INTEGER
    return _calculated_expression_type(expression.children[0], owner)


def _reject_calculated_cycles(fields: list[Field]) -> None:
    calculated = {
        field.name.casefold(): field.expression for field in fields if field.expression is not None
    }
    dependents: dict[str, list[str]] = {name: [] for name in calculated}
    pending = dict.fromkeys(calculated, 0)
    for name, expression in calculated.items():
        nodes = [expression]
        while nodes:
            node = nodes.pop()
            target = node.name.casefold()
            if node.kind == "field_ref" and target in calculated:
                pending[name] += 1
                dependents[target].append(name)
            nodes.extend(node.children)
    ready = [name for name, count in pending.items() if count == 0]
    resolved = 0
    while ready:
        resolved += 1
        for dependent in dependents[ready.pop()]:
            pending[dependent] -= 1
            if pending[dependent] == 0:
                ready.append(dependent)
    if resolved != len(calculated):
        raise DaxEngineError("calculated_column_cycle")


def _numeric_measure_cost(
    expression: Expression,
    costs: dict[str, int | None],
    column_types: dict[tuple[str, str], DataType],
) -> int | None:
    if expression.kind == "measure_ref":
        return costs.get(expression.name)
    if classify_lowered(expression) not in NUMERIC_SORTS:
        return None
    total = 0
    pending = [expression]
    while pending:
        node = pending.pop()
        pending.extend(node.children)
        if node.kind == "measure_ref":
            cost = costs.get(node.name)
            if cost is None:
                return None
            total += cost
        else:
            total += 1
        if node.kind == "literal" and type(node.value) is float:
            return None
        if node.kind == "agg":
            field = node.children[0]
            if (
                node.name != "sum"
                or not field.entity
                or column_types.get((field.entity, field.name)) is not DataType.INTEGER
            ):
                return None
        if total > MAX_VISITS:
            return None
    return total


def _numeric_measure_costs(
    expressions: dict[str, Expression | None],
    column_types: dict[tuple[str, str], DataType],
) -> dict[str, int | None]:
    dependencies: dict[str, set[str]] = {}
    for name, expression in expressions.items():
        targets: set[str] = set()
        pending = [] if expression is None else [expression]
        while pending:
            node = pending.pop()
            pending.extend(node.children)
            if node.kind == "measure_ref":
                targets.add(node.name)
        dependencies[name] = targets
    dependents: dict[str, list[str]] = {name: [] for name in expressions}
    waiting = {name: 0 for name in expressions}
    for name, targets in dependencies.items():
        for target in targets:
            if target in dependents:
                dependents[target].append(name)
                waiting[name] += 1
    costs: dict[str, int | None] = {}
    ready = [name for name, count in waiting.items() if count == 0]
    while ready:
        name = ready.pop()
        expression = expressions[name]
        costs[name] = (
            None if expression is None else _numeric_measure_cost(expression, costs, column_types)
        )
        for dependent in dependents[name]:
            waiting[dependent] -= 1
            if waiting[dependent] == 0:
                ready.append(dependent)
    return costs


class PowerBIAstCompiler:
    def __init__(self) -> None:
        self._notes: list[str] = []
        self._qualified_references: dict[tuple[str, str], Expression] = {}
        self._expressions: dict[int, Expression | None] = {}

    def compile(self, ast: SourceAST) -> SemanticModel:
        return self.compile_with_notes(ast)[0]

    def compile_with_notes(self, ast: SourceAST) -> tuple[SemanticModel, list[str]]:
        return _rust_dispatch(self, ast)

    def _compile_python(self, ast: SourceAST) -> tuple[SemanticModel, list[str]]:
        self._notes = []
        nodes = list(walk_source_node(ast.root))

        entity_names = {
            n.name
            for n in nodes
            if n.kind is NodeKind.DATASOURCE
            and n.origin_tag == "table"
            and not n.attributes.get("neutral_parameter_table")
        }
        measure_names = {
            n.name.casefold(): n.name
            for n in nodes
            if n.kind is NodeKind.CALCULATION
            and n.origin_tag == "measure"
            and not n.attributes.get("neutral_parameter_measure")
        }
        if len(measure_names) != sum(
            n.kind is NodeKind.CALCULATION
            and n.origin_tag == "measure"
            and not n.attributes.get("neutral_parameter_measure")
            for n in nodes
        ):
            raise DaxEngineError("ambiguous_measure")
        self._qualified_references = {}
        column_types: dict[tuple[str, str], DataType] = {}
        snapshot_dates: set[tuple[str, str]] = set()
        calculated_names: set[tuple[str, str]] = set()
        for node in nodes:
            if node.name not in entity_names or node.origin_tag != "table":
                continue
            for child in node.children:
                if child.origin_tag == "calculated_column":
                    calculated = (node.name.casefold(), child.name.casefold())
                    if calculated in calculated_names:
                        raise DaxEngineError("ambiguous_calculated_column")
                    calculated_names.add(calculated)
                if child.origin_tag in {"column", "calculated_column"}:
                    reference = Expression(kind="field_ref", entity=node.name, name=child.name)
                    if child.attributes.get("snapshot_whole_days"):
                        snapshot_dates.add((node.name, child.name))
                    column_types[(node.name, child.name)] = _data_type(
                        child.attributes.get("tmdl_data_type", "")
                    )
                elif child.origin_tag == "measure" and not child.attributes.get(
                    "neutral_parameter_measure"
                ):
                    reference = Expression(kind="measure_ref", name=child.name)
                else:
                    continue
                key = (node.name.casefold(), child.name.casefold())
                if key in self._qualified_references:
                    raise DaxEngineError("ambiguous_reference")
                self._qualified_references[key] = reference

        expression_nodes = [
            node
            for node in nodes
            if node.origin_tag in {"measure", "calculated_column"}
            and not node.attributes.get("neutral_parameter_measure")
        ]

        bounded_nodes = [
            (node, text)
            for node in expression_nodes
            if len(text := _expression_text(node)) <= MAX_FORMULA_BYTES
            and len(text.encode("utf-8")) <= MAX_FORMULA_BYTES
        ]
        lowered = (
            _lower_dax_batch(
                [text for _node, text in bounded_nodes],
                measure_names,
                self._qualified_references,
                column_types,
            )
            if bounded_nodes
            else []
        )
        self._expressions = dict.fromkeys(id(node) for node in expression_nodes)
        self._expressions.update(
            (id(node), expr) for (node, _text), expr in zip(bounded_nodes, lowered, strict=True)
        )
        measure_nodes = [node for node in expression_nodes if node.origin_tag == "measure"]
        expanded = _numeric_measure_costs(
            {node.name: self._expressions.get(id(node)) for node in measure_nodes}, column_types
        )
        for node in measure_nodes:
            expression = self._expressions.get(id(node))
            if expression is None and snapshot_dates:
                formula = _expression_text(node)
                if len(formula.encode("utf-8")) <= MAX_FORMULA_BYTES:
                    self._expressions[id(node)] = _average_elapsed_days(formula, snapshot_dates)
                continue
            if (
                expression is not None
                and uses_blank_arithmetic(expression)
                and expanded.get(node.name) is None
            ):
                self._expressions[id(node)] = None

        entities: list[Entity] = []
        per_table_metrics: dict[str, list[Metric]] = {}
        standalone_metrics: list[Metric] = []
        for node in nodes:
            if (
                node.kind is NodeKind.DATASOURCE
                and node.origin_tag == "table"
                and not node.attributes.get("neutral_parameter_table")
            ):
                entity, metrics = self._build_entity(node, measure_names)
                entities.append(entity)
                per_table_metrics[entity.name] = metrics

        entities = self._infer_calculated_table_field_types(entities, nodes)

        table_metric_names = {
            metric.name for metrics in per_table_metrics.values() for metric in metrics
        }
        for node in nodes:
            if (
                node.kind is NodeKind.CALCULATION
                and node.origin_tag == "measure"
                and not node.attributes.get("neutral_parameter_measure")
            ):
                if node.name not in table_metric_names:
                    metric = self._build_metric(node, measure_names)
                    if metric is not None:
                        standalone_metrics.append(metric)

        metrics: list[Metric] = []
        seen: set[str] = set()
        for metric in (m for ms in per_table_metrics.values() for m in ms):
            if metric.name not in seen:
                metrics.append(metric)
                seen.add(metric.name)
        for m in standalone_metrics:
            if m.name not in seen:
                metrics.append(m)
                seen.add(m.name)

        relationships = [
            rel
            for rel in (
                self._build_relationship(n, entity_names)
                for n in nodes
                if n.kind is NodeKind.RELATIONSHIP and n.origin_tag == "relationship"
            )
            if rel is not None
        ]

        parameters = [
            p
            for p in (self._build_parameter(n) for n in nodes if n.kind is NodeKind.PARAMETER)
            if p is not None
        ]

        model_name = ast.root.name or "powerbi_model"
        description = self._summarize_notes()
        model = SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION,
            name=model_name,
            entities=entities,
            relationships=relationships,
            metrics=metrics,
            parameters=parameters,
            description=description,
        )
        return model, self._notes

    def _infer_calculated_table_field_types(
        self, entities: list[Entity], nodes: list[SourceNode]
    ) -> list[Entity]:
        known_types: dict[tuple[str, str], DataType] = {
            (entity.name, field.name): field.data_type
            for entity in entities
            for field in entity.fields
            if field.data_type not in {DataType.UNKNOWN, DataType.VARIANT}
        }
        table_nodes = {
            node.name: node
            for node in nodes
            if node.kind is NodeKind.DATASOURCE and node.origin_tag == "table"
        }
        current = entities
        for _ in range(max(1, len(current))):
            changed = False
            rebuilt: list[Entity] = []
            for entity in current:
                node = table_nodes.get(entity.name)
                partition_expression = ""
                if node is not None:
                    for child in node.children:
                        if (
                            child.origin_tag == "partition"
                            and str(child.attributes.get("source_kind", "")).casefold()
                            == "calculated"
                        ):
                            partition_expression = str(
                                child.attributes.get("source_expression", "") or ""
                            )
                            if partition_expression:
                                break
                aliases, table_source = _calculated_table_aliases(partition_expression)
                fields: list[Field] = []
                for field in entity.fields:
                    if field.data_type not in {DataType.UNKNOWN, DataType.VARIANT}:
                        fields.append(field)
                        continue
                    inferred: DataType | None = None
                    provenance = ""
                    direct = _column_reference(field.source_column)
                    if direct is not None:
                        inferred = _lookup_field_type(known_types, *direct)
                        provenance = f"sourceColumn {field.source_column!r}"
                    if inferred is None and field.name in aliases:
                        inferred = _infer_dax_value_type(
                            aliases[field.name], known_types, table_source=table_source
                        )
                        provenance = f"calculated-table alias {aliases[field.name]!r}"
                    if inferred is None:
                        fields.append(field)
                        continue
                    promoted = replace(field, data_type=inferred)
                    fields.append(promoted)
                    known_types[(entity.name, field.name)] = inferred
                    self._notes.append(
                        f"calculated table {entity.name!r} field {field.name!r}: "
                        f"inferred {inferred.value} from {provenance}"
                    )
                    changed = True
                rebuilt.append(replace(entity, fields=fields))
            current = rebuilt
            if not changed:
                break
        return current

    def _build_entity(
        self, node: SourceNode, measure_names: dict[str, str]
    ) -> tuple[Entity, list[Metric]]:
        fields: list[Field] = []
        key_fields: list[str] = []
        metrics: list[Metric] = []
        seen_cols: set[str] = set()
        for child in node.children:
            if child.kind in (NodeKind.FIELD, NodeKind.CALCULATION) and child.origin_tag in (
                "column",
                "calculated_column",
            ):
                if child.name in seen_cols:
                    continue
                seen_cols.add(child.name)
                field = self._build_field(child, node)
                fields.append(field)
                if field.is_key:
                    key_fields.append(field.name)
                summarize = str(child.attributes.get("summarize_by", "")).lower()
                if summarize not in {"", "none", "donotsummarize"}:
                    aggregation = _AGG_MAP.get(summarize)
                    if aggregation is not None and field.name.casefold() not in measure_names:
                        metrics.append(
                            Metric(
                                name=field.name,
                                entity=node.name,
                                expression=Expression(
                                    kind="agg",
                                    name=aggregation,
                                    children=(
                                        Expression(
                                            kind="field_ref",
                                            entity=node.name,
                                            name=field.name,
                                        ),
                                    ),
                                ),
                                data_type=field.data_type,
                            )
                        )
            elif child.kind is NodeKind.CALCULATION and child.origin_tag == "measure":
                if child.attributes.get("neutral_parameter_measure"):
                    continue
                metric = self._build_metric(child, measure_names)
                if metric is not None:
                    metrics.append(replace(metric, entity=node.name))
        _reject_calculated_cycles(fields)
        grain = Grain(fields=key_fields) if key_fields else None
        entity = Entity(
            name=node.name,
            fields=fields,
            grain=grain,
            description=node.attributes.get("description", ""),
        )
        return entity, metrics

    def _build_field(self, node: SourceNode, owner: SourceNode) -> Field:
        attrs = node.attributes
        data_type = _data_type(attrs.get("tmdl_data_type", ""))
        expression = None
        if node.origin_tag == "calculated_column":
            try:
                expression = self._expressions.get(id(node))
                if expression is None:
                    raise DaxEngineError("calculated_column_unrepresentable")
                local_fields = {
                    child.name.casefold(): child.name
                    for child in owner.children
                    if child.origin_tag in {"column", "calculated_column"}
                }
                expression = _bind_calculated_expression(expression, owner.name, local_fields)
                declared_token = str(attrs.get("tmdl_data_type", "")).strip().lower()
                result_type = _calculated_expression_type(expression, owner)
                if expression != Expression(kind="literal") and (
                    declared_token == "decimal"
                    or (data_type not in {DataType.UNKNOWN, DataType.VARIANT}
                        and result_type != data_type)
                ):
                    raise DaxEngineError("calculated_column_type_conversion")
            except DaxEngineError:
                raw = _expression_text(node)
                if not raw.strip():
                    raise
                expression = Expression(
                    kind="opaque", name="dax", value=raw,
                    data_type=data_type if data_type is not DataType.UNKNOWN else DataType.VARIANT,
                )
                self._notes.append(
                    f"calculated column {owner.name}.{node.name}: DAX is preserved as opaque; "
                    "dependent queries are unavailable"
                )
        return Field(
            name=node.name,
            data_type=data_type,
            is_key=bool(attrs.get("is_key", False)),
            nullable=True,
            hidden=bool(attrs.get("is_hidden", False)),
            source_column=attrs.get("source_column", node.name),
            expression=expression,
        )

    def _build_metric(self, node: SourceNode, measure_names: dict[str, str]) -> Metric | None:
        raw = _expression_text(node)
        data_type = _data_type(node.attributes.get("tmdl_data_type", ""))
        fmt = node.attributes.get("format_string", "")
        description = node.attributes.get("description", "")
        expr = self._expressions.get(id(node)) if raw else Expression(kind="literal")
        if expr is None:
            self._notes.append(
                f"measure {node.name!r}: DAX not representable in neutral grammar; "
                "preserved as opaque DAX"
            )
            expr = Expression(
                kind="opaque",
                name="dax",
                value=str(raw),
                data_type=data_type if data_type is not DataType.UNKNOWN else DataType.VARIANT,
            )
        return Metric(
            name=node.name,
            expression=expr,
            data_type=data_type if data_type is not DataType.UNKNOWN else DataType.DECIMAL,
            format_string=fmt,
            description=description,
            hidden=bool(node.attributes.get("is_hidden", False)),
        )

    def _build_relationship(self, node: SourceNode, entity_names: set[str]) -> Relationship | None:
        attrs = node.attributes
        from_table = attrs.get("from_table", "")
        to_table = attrs.get("to_table", "")
        from_cols = attrs.get("from_columns", [])
        to_cols = attrs.get("to_columns", [])
        if isinstance(from_cols, str):
            from_cols = [from_cols]
        if isinstance(to_cols, str):
            to_cols = [to_cols]
        join_key_mode = attrs.get("join_key_mode", "exact")
        if join_key_mode not in ("exact", "date_part"):
            raise ValueError(f"relationship {node.name!r}: unsupported join_key_mode")
        if (
            not from_table
            or not to_table
            or not from_cols
            or not to_cols
            or from_table not in entity_names
            or to_table not in entity_names
        ):
            if join_key_mode == "date_part":
                raise ValueError(f"relationship {node.name!r}: date_part endpoints are unresolved")
            self._notes.append(
                f"relationship {node.name!r}: endpoints not in known entities, skipped"
            )
            return None
        cardinality = _normalize_cardinality(attrs.get("cardinality", ""))
        if cardinality is None:
            if join_key_mode == "date_part":
                raise ValueError(f"relationship {node.name!r}: date_part cardinality unsupported")
            self._notes.append(f"relationship {node.name!r}: unsupported cardinality, skipped")
            return None
        return Relationship(
            name=node.name,
            from_entity=from_table,
            from_fields=list(from_cols),
            to_entity=to_table,
            to_fields=list(to_cols),
            cardinality=cast(Cardinality, cardinality),
            cross_filter=cast(
                CrossFilterDirection, _cross_filter(attrs.get("cross_filter", "single"))
            ),
            active=bool(attrs.get("is_active", True)),
            join_key_mode=cast(JoinKeyMode, join_key_mode),
        )

    def _build_parameter(self, node: SourceNode) -> Parameter | None:
        raw = node.attributes.get("expression", "")
        kind_token = str(node.attributes.get("kind", "")).lower()
        if kind_token and kind_token != "parameter":
            self._notes.append(
                f"expression {node.name!r}: kind={kind_token!r} not a parameter; skipped"
            )
            return None
        if node.origin_tag == "neutral_parameter":
            data_type = _data_type(str(node.attributes.get("data_type", "")))
            return Parameter(
                name=node.name,
                data_type=data_type,
                is_set=bool(node.attributes.get("is_set", False)),
                default_value=node.attributes.get("default_value"),
                allowed_values=list(node.attributes.get("allowed_values", [])),
                description=str(node.attributes.get("description", "")),
            )
        description = f"[raw expression] {raw}" if raw else ""
        return Parameter(
            name=node.name,
            data_type=DataType.UNKNOWN,
            default_value=None,
            description=description,
        )

    def _summarize_notes(self) -> str:
        if not self._notes:
            return "Compiled from Power BI Source AST (best-effort)."
        head = "Compiled from Power BI Source AST (best-effort). Approximations:"
        return head + "\n - " + "\n - ".join(self._notes)


def compile_powerbi_ast(ast: SourceAST) -> SemanticModel:
    if ast.origin_kind is not OriginKind.POWER_BI:
        raise ValueError(
            f"compile_powerbi_ast expects a power_bi SourceAST, got {ast.origin_kind!r}"
        )
    return PowerBIAstCompiler().compile(ast)


__all__ = ["PowerBIAstCompiler", "compile_powerbi_ast"]
