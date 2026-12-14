from __future__ import annotations

import logging
import math
import os
import re
from collections.abc import Sequence

from lark import Lark, Transformer, v_args
from lark.exceptions import VisitError

from core.contracts.semantic_ir import DataType, Expression, walk_expression

_GRAMMAR = r"""
?start: expr
?expr: if_expr | case_expr | or_expr
if_expr: "IF"i expr "THEN"i expr elseif_clause* else_clause? "END"i
elseif_clause: "ELSEIF"i expr "THEN"i expr
else_clause: "ELSE"i expr
case_expr: "CASE"i expr case_clause+ else_clause? "END"i
case_clause: "WHEN"i expr "THEN"i expr
?or_expr: and_expr ("OR"i and_expr)*
?and_expr: comparison ("AND"i comparison)*
?comparison: sum_expr (COMP_OP sum_expr)?
?sum_expr: product (ADD_OP product)*
?product: unary (MUL_OP unary)*
?unary: "NOT"i unary       -> not_expr
      | "-" unary           -> neg_expr
      | atom
?atom: parameter_ref
     | field_ref
     | lod_expr
     | function_call
     | NUMBER                -> number
     | STRING                -> string
     | "TRUE"i              -> true
     | "FALSE"i             -> false
     | "NULL"i              -> null
     | "(" expr ")"
parameter_ref: "[" "Parameters"i "]" "." "[" FIELD_NAME "]"
field_ref: "[" FIELD_NAME "]"
lod_expr: "{" LOD_KIND [field_ref ("," field_ref)*] ":" expr "}"
function_call: NAME "(" [expr ("," expr)*] ")"
COMP_OP: "<>" | "!=" | "<=" | ">=" | "=" | "<" | ">"
ADD_OP: "+" | "-"
MUL_OP: "*" | "/"
LOD_KIND: "FIXED"i | "INCLUDE"i | "EXCLUDE"i
NAME: /[A-Za-z_][A-Za-z0-9_]*/
FIELD_NAME: /[^\]]+/
STRING: /'(?:[^'\\]|\\.)*'/ | /"(?:[^"\\]|\\.)*"/
%import common.SIGNED_NUMBER -> NUMBER
%import common.WS
%ignore WS
"""

_PARSER = Lark(_GRAMMAR, parser="lalr", start="start")
_COMMENT_RE = re.compile(r"//[^\r\n]*")


def _binary(op: str, left: Expression, right: Expression) -> Expression:
    mapped = {
        "+": "add",
        "-": "sub",
        "*": "mul",
        "/": "div",
        "=": "eq",
        "!=": "ne",
        "<>": "ne",
        "<": "lt",
        "<=": "le",
        ">": "gt",
        ">=": "ge",
        "AND": "and",
        "OR": "or",
    }[op.upper()]
    return Expression(kind="binary", op=mapped, children=(left, right))


def _fold(items: Sequence[object]) -> Expression:
    result = items[0]
    assert isinstance(result, Expression)
    for index in range(1, len(items), 2):
        right = items[index + 1]
        assert isinstance(right, Expression)
        result = _binary(str(items[index]), result, right)
    return result


def replacement_literals(pattern: str, replacement: str) -> tuple[str, str]:
    escaped = "".join("\\" + c if c in r"\.^$*+?{}[]()|" else c for c in pattern)
    return escaped, replacement.replace("\\", "\\\\")


@v_args(inline=True)
class _ToExpression(Transformer):
    def number(self, token):
        text = str(token)
        if "." in text or "e" in text or "E" in text:
            value: int | float = float(text)
            if not math.isfinite(value):
                raise ValueError("Tableau numeric literal is not finite")
        else:
            value = int(text)
        return Expression(kind="literal", value=value)

    def string(self, token):
        raw = str(token)
        quote = raw[0]
        value = raw[1:-1].replace(f"\\{quote}", quote).replace("\\\\", "\\")
        return Expression(kind="literal", value=value)

    def true(self) -> Expression:
        return Expression(kind="literal", value=True, data_type=DataType.BOOLEAN)

    def false(self) -> Expression:
        return Expression(kind="literal", value=False, data_type=DataType.BOOLEAN)

    def null(self) -> Expression:
        return Expression(kind="literal", value=None)

    def field_ref(self, name) -> Expression:
        return Expression(kind="field_ref", name=str(name))

    def parameter_ref(self, name) -> Expression:
        return Expression(kind="parameter_ref", name=str(name))

    def not_expr(self, value: Expression) -> Expression:
        return Expression(kind="unary", op="not", children=(value,))

    def neg_expr(self, value: Expression) -> Expression:
        return Expression(kind="unary", op="neg", children=(value,))

    def comparison(self, *items: object) -> Expression:
        return _fold(items)

    def sum_expr(self, *items: object) -> Expression:
        return _fold(items)

    def product(self, *items: object) -> Expression:
        return _fold(items)

    def and_expr(self, *items: Expression) -> Expression:
        result = items[0]
        for item in items[1:]:
            result = _binary("AND", result, item)
        return result

    def or_expr(self, *items: Expression) -> Expression:
        result = items[0]
        for item in items[1:]:
            result = _binary("OR", result, item)
        return result

    def else_clause(self, value: Expression) -> tuple[str, Expression]:
        return ("else", value)

    def elseif_clause(
        self, condition: Expression, value: Expression
    ) -> tuple[str, Expression, Expression]:
        return ("elseif", condition, value)

    def if_expr(self, condition: Expression, value: Expression, *tail: object) -> Expression:
        fallback = Expression(kind="literal", value=None)
        branches: list[tuple[Expression, Expression]] = [(condition, value)]
        for item in tail:
            if isinstance(item, tuple) and item[0] == "elseif":
                branches.append((item[1], item[2]))
            elif isinstance(item, tuple) and item[0] == "else":
                fallback = item[1]
        for branch_condition, branch_value in reversed(branches):
            fallback = Expression(
                kind="conditional",
                children=(branch_condition, branch_value, fallback),
            )
        return fallback

    def case_clause(self, key: Expression, value: Expression) -> tuple[Expression, Expression]:
        return (key, value)

    def case_expr(self, selector: Expression, *items: object) -> Expression:
        fallback = Expression(kind="literal", value=None)
        branches: list[tuple[Expression, Expression]] = []
        for item in items:
            if isinstance(item, tuple) and item and item[0] == "else":
                fallback = item[1]
            elif isinstance(item, tuple):
                branches.append((item[0], item[1]))
        for key, value in reversed(branches):
            fallback = Expression(
                kind="conditional",
                children=(_binary("=", selector, key), value, fallback),
            )
        return fallback

    def function_call(self, name, *arguments: Expression) -> Expression:
        function = str(name).lower()
        if function in {"int", "to_integer"}:
            if len(arguments) != 1 or not isinstance(arguments[0], Expression):
                raise ValueError("INT requires exactly one argument")
            return Expression(kind="func", name="to_integer", children=arguments)
        if function == "replace":
            text, pattern, replacement = arguments
            if not all(
                arg.kind == "literal" and isinstance(arg.value, str) for arg in (pattern, replacement)
            ) or not pattern.value:
                raise ValueError("REPLACE requires literal strings and a nonempty search term")
            escaped, literal = replacement_literals(pattern.value, replacement.value)
            return Expression(
                kind="func",
                name="regexp_replace",
                children=(
                    text,
                    Expression(kind="literal", value=escaped),
                    Expression(kind="literal", value=literal),
                ),
            )
        if function == "iif":
            if len(arguments) not in (3, 4):
                raise ValueError("IIF requires three or four arguments")
            condition, yes, no = arguments[:3]
            unknown = arguments[3] if len(arguments) == 4 else self.null()
            choice = Expression(kind="conditional", children=(condition, yes, no))
            if any(index >= 256 for index, _ in enumerate(walk_expression(condition))):
                raise ValueError("IIF condition exceeds expansion budget")
            if condition.op in {"eq", "ne"}:
                left, right = condition.children
                if right.kind == "literal" and right.value is None:
                    return choice
                guard = _binary("OR", _binary("=", left, self.null()), _binary("=", right, self.null()))
            else:
                guard = _binary("=", condition, self.null())
            return Expression(kind="conditional", children=(guard, unknown, choice))
        if function == "left":
            text, length = arguments
            if length.kind != "literal" or type(length.value) is not int or length.value < 0:
                raise ValueError("LEFT requires a nonnegative integer literal length")
            return Expression(kind="func", name="substring", children=(text, self.number("0"), length))
        if function == "isnull":
            if len(arguments) != 1 or not isinstance(arguments[0], Expression):
                raise ValueError("ISNULL requires exactly one argument")
            return _binary("=", arguments[0], self.null())
        aggregate = {"countd": "count_distinct"}.get(function, function)
        if aggregate in {"sum", "avg", "count", "count_distinct", "min", "max", "median"}:
            return Expression(kind="agg", name=aggregate, children=tuple(arguments))
        if function.startswith("window_"):
            return Expression(
                kind="window", name=function.removeprefix("window_"), children=tuple(arguments)
            )
        if function == "lookup":
            return Expression(kind="window", name="lookup", children=tuple(arguments))
        if function == "size":
            return Expression(kind="window", name="size")
        mapped = {
            "ifnull": "coalesce",
            "len": "length",
            "regexp_extract_nth": "regexp_extract",
            "str": "to_string",
        }.get(function, function)
        return Expression(kind="func", name=mapped, children=tuple(arguments))

    def lod_expr(self, kind, *items: Expression) -> Expression:
        expressions = tuple(item for item in items if isinstance(item, Expression))
        if not expressions:
            raise ValueError("LOD requires a body")
        return Expression(
            kind="lod", name=str(kind).lower(), children=(expressions[-1], *expressions[:-1])
        )


def strip_tableau_comments(formula: str) -> str:
    output: list[str] = []
    index = 0
    length = len(formula)
    while index < length:
        character = formula[index]
        if character in {"'", '"'}:
            start = index
            quote = character
            index += 1
            while index < length:
                inner = formula[index]
                if inner == "\\":
                    index += 2
                elif inner == quote:
                    index += 1
                    break
                else:
                    index += 1
            output.append(formula[start : min(index, length)])
        elif character == "[":
            end = formula.find("]", index + 1)
            if end == -1:
                output.append(formula[index:])
                break
            output.append(formula[index : end + 1])
            index = end + 1
        elif character == "/" and index + 1 < length and formula[index + 1] == "/":
            index += 2
            while index < length and formula[index] not in "\r\n":
                index += 1
        else:
            output.append(character)
            index += 1
    return "".join(output)


_FILTER_TOKEN = re.compile(
    r"""'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"|//[^\r\n]*|/\*.*?\*/"""
    r"|\[Parameters\]\s*\.\s*\[[^\]]+\]|\[(?P<field>[^\]]+)\]|(?P<index>\bINDEX\s*\(\s*\))",
    re.IGNORECASE | re.DOTALL,
)


def filter_dependencies(formula: str) -> tuple[bool, set[str]]:
    fields: set[str] = set()
    for token in _FILTER_TOKEN.finditer(formula):
        if token["index"]:
            return True, fields
        if token["field"]:
            fields.add(token["field"])
    return False, fields


def _parse_python(formula: str) -> Expression:
    cleaned = strip_tableau_comments(formula).strip()
    if not cleaned:
        raise ValueError("Tableau formula is empty")
    try:
        return _ToExpression().transform(_PARSER.parse(cleaned))
    except VisitError as exc:
        if isinstance(exc.orig_exc, ValueError):
            raise exc.orig_exc from exc
        raise


def parse_tableau_formula(formula: str) -> Expression:
    mode = os.environ.get("DATAVIZ_TABLEAU_FORMULA_MODE", "python")
    if mode == "python":
        return _parse_python(formula)
    from core.compilers import rust_tableau_formula

    if mode == "shadow":
        try:
            original = _parse_python(formula)
        except Exception:
            logging.getLogger(__name__).info("rust_tableau_formula status=python_error")
            raise
        rust_tableau_formula.shadow_parse(formula, original)
        return original
    if mode == "rust":
        return rust_tableau_formula.parse_native(formula)
    raise ValueError("Tableau formula mode must be python, shadow or rust.")


__all__ = ["parse_tableau_formula"]
