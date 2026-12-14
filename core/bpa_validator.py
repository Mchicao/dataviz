
import ast
import json
import logging
import operator
import os
from dataclasses import dataclass
from functools import lru_cache
from typing import Any

from core import rust_core_pbi_analyzers as rust_analyzers

logger = logging.getLogger(__name__)

_COMPARISONS = {
    ast.Eq: operator.eq, ast.NotEq: operator.ne, ast.Lt: operator.lt,
    ast.LtE: operator.le, ast.Gt: operator.gt, ast.GtE: operator.ge,
    ast.In: lambda left, right: left in right,
    ast.NotIn: lambda left, right: left not in right,
    ast.Is: operator.is_, ast.IsNot: operator.is_not,
}
_STRING_METHOD_ARITY = {"lower": 0, "upper": 0, "strip": 0, "startswith": 1, "endswith": 1}
_MAX_MODEL_ITEMS = 10_000
_MAX_MODEL_TEXT = 2_000_000


@lru_cache(maxsize=128)
def _parse_expression(expression: str) -> ast.expr:
    if not isinstance(expression, str) or len(expression) > 4096:
        raise ValueError("Invalid BPA rule expression size or type")
    try:
        root = ast.parse(expression, mode="eval").body
    except (SyntaxError, RecursionError) as exc:
        raise ValueError("Invalid BPA rule expression syntax") from exc
    if sum(1 for _ in ast.walk(root)) > 128:
        raise ValueError("BPA rule expression exceeds the node budget")

    def check(node: ast.expr, names: set[str]) -> None:
        match node:
            case ast.Constant(value=value) if type(value) in (str, bool, int, float, type(None)):
                return
            case ast.Name(id=name) if name in names:
                return
            case ast.Attribute(value=value, attr=attr) if not attr.startswith("_"):
                children = [value]
            case ast.Subscript(value=value, slice=index):
                children = [value, index]
            case ast.List(elts=items) | ast.Tuple(elts=items):
                children = items
            case ast.UnaryOp(op=ast.Not() | ast.USub() | ast.UAdd(), operand=value):
                children = [value]
            case ast.BoolOp(values=values):
                children = values
            case ast.Compare(left=left, ops=ops, comparators=rights) if all(
                type(op) in _COMPARISONS for op in ops
            ):
                children = [left, *rights]
            case ast.Call(func=ast.Name(id="len"), args=[value], keywords=[]):
                children = [value]
            case ast.Call(
                func=ast.Name(id="any"),
                args=[ast.GeneratorExp(elt=item, generators=[generator])], keywords=[],
            ) if (
                not generator.is_async and not generator.ifs
                and isinstance(generator.target, ast.Name)
                and not generator.target.id.startswith("_")
                and generator.target.id not in names
                and len(names) == 1
            ):
                check(generator.iter, names)
                check(item, names | {generator.target.id})
                return
            case ast.Call(func=ast.Attribute(value=value, attr=method), args=args, keywords=[]) if (
                method == "get" and 1 <= len(args) <= 2
                or _STRING_METHOD_ARITY.get(method) == len(args)
            ):
                children = [value, *args]
            case _:
                raise ValueError(f"Unsupported BPA rule expression: {type(node).__name__}")
        for child in children:
            check(child, names)

    check(root, {"object"})
    return root


def _evaluate_expression(node: ast.expr, values: dict[str, Any]) -> Any:
    def read(child: ast.expr) -> Any:
        return _evaluate_expression(child, values)

    match node:
        case ast.Constant(value=value):
            return value
        case ast.Name(id=name):
            return values[name]
        case ast.Attribute(value=value, attr=attr):
            model = read(value)
            if type(model) is dict:
                return model[attr]
        case ast.Subscript(value=value, slice=index):
            model, key = read(value), read(index)
            if type(model) is dict and type(key) is str:
                return model[key]
            if type(model) in (list, tuple, str) and type(key) is int:
                return model[key]
        case ast.List(elts=items):
            return [read(item) for item in items]
        case ast.Tuple(elts=items):
            return tuple(read(item) for item in items)
        case ast.UnaryOp(op=ast.Not(), operand=value):
            return not read(value)
        case ast.UnaryOp(op=op, operand=value):
            number = read(value)
            if type(number) in (int, float):
                return -number if isinstance(op, ast.USub) else number
        case ast.BoolOp(op=op, values=operands):
            stop_on = isinstance(op, ast.Or)
            for operand in operands[:-1]:
                result = read(operand)
                if bool(result) is stop_on:
                    return result
            return read(operands[-1])
        case ast.Compare(left=left, ops=ops, comparators=rights):
            lhs = read(left)
            for op, right in zip(ops, rights, strict=True):
                rhs = read(right)
                if not _COMPARISONS[type(op)](lhs, rhs):
                    return False
                lhs = rhs
            return True
        case ast.Call(func=ast.Name(id="len"), args=[value]):
            return len(read(value))
        case ast.Call(func=ast.Name(id="any"), args=[ast.GeneratorExp(elt=item, generators=[gen])]):
            collection = read(gen.iter)
            if type(collection) in (list, tuple):
                return any(_evaluate_expression(item, {**values, gen.target.id: value}) for value in collection)
        case ast.Call(func=ast.Attribute(value=value, attr=method), args=args):
            receiver = read(value)
            if method == "get" and type(receiver) is dict:
                return receiver.get(*(read(arg) for arg in args))
            if method in _STRING_METHOD_ARITY and type(receiver) is str:
                return getattr(str, method)(receiver, *(read(arg) for arg in args))
    raise TypeError("BPA expression is incompatible with the model field type")


def _check_model_value(value: Any, budget: list[int], depth: int = 0) -> None:
    budget[0] -= 1
    if type(value) is str:
        budget[1] -= len(value)
    if min(budget) < 0 or depth > 32:
        raise ValueError("BPA model fields exceed the evaluation budget")
    if type(value) is dict:
        for key, item in value.items():
            if type(key) is not str:
                raise TypeError("BPA model field names must be strings")
            budget[1] -= len(key)
            _check_model_value(item, budget, depth + 1)
    elif type(value) in (list, tuple):
        for item in value:
            _check_model_value(item, budget, depth + 1)
    elif type(value) not in (str, bool, int, float, type(None)):
        raise TypeError("Unsupported BPA model field type")


def _rust_evaluate(obj: dict[str, Any], parsed: ast.expr) -> bool:
    items: list[dict[str, Any]] = []
    indices: dict[int, int] = {}

    def record(value: Any) -> int:
        identifier = id(value)
        if identifier in indices:
            return indices[identifier]
        if value is None:
            row = {"type": "none"}
        elif type(value) in (int, float):
            row = {"type": type(value).__name__, "value": repr(value)}
        elif type(value) is bool:
            row = {"type": "bool", "value": value}
        elif type(value) is str:
            single = len(value) == 1 and chr(ord(value)) is value
            row = {"type": "single_text" if single else "text", "value": value}
        elif type(value) is dict:
            row = {"type": "dict", "value": {key: record(child) for key, child in value.items()}}
        else:
            row = {"type": type(value).__name__, "value": [record(child) for child in value]}
        index = len(items)
        items.append(row)
        indices[identifier] = index
        return index

    def lower(node: ast.expr) -> dict[str, Any]:
        match node:
            case ast.Constant(value=value):
                return {"kind": "item", "index": record(value)}
            case ast.Name(id=name):
                return {"kind": "object" if name == "object" else "bound"}
            case ast.Attribute(value=value, attr=attr):
                return {"kind": "attribute", "object": lower(value), "key": attr}
            case ast.Subscript(value=value, slice=index):
                return {"kind": "subscript", "object": lower(value), "key": lower(index)}
            case ast.List(elts=values) | ast.Tuple(elts=values):
                return {"kind": "sequence", "tuple": isinstance(node, ast.Tuple), "items": [lower(v) for v in values]}
            case ast.UnaryOp(op=op, operand=value):
                return {"kind": "unary", "op": type(op).__name__, "value": lower(value)}
            case ast.BoolOp(op=op, values=values):
                return {"kind": "boolean", "stop_on": isinstance(op, ast.Or), "items": [lower(v) for v in values]}
            case ast.Compare(left=left, ops=ops, comparators=rights):
                return {"kind": "compare", "first": lower(left), "rest": [(type(op).__name__, lower(right)) for op, right in zip(ops, rights, strict=True)]}
            case ast.Call(func=ast.Name(id="len"), args=[value]):
                return {"kind": "len", "value": lower(value)}
            case ast.Call(func=ast.Name(id="any"), args=[ast.GeneratorExp(elt=item, generators=[gen])]):
                return {"kind": "any", "collection": lower(gen.iter), "predicate": lower(item)}
            case ast.Call(func=ast.Attribute(value=value, attr=method), args=args):
                return {"kind": "method", "receiver": lower(value), "method": method, "args": [lower(arg) for arg in args]}
        raise ValueError("BPA rule expression was not validated")

    payload = {"model": record(obj), "expr": lower(parsed), "items": items}
    return rust_analyzers.result_as(rust_analyzers.execute("bpa_evaluate", payload), bool)


def _evaluate_rule_python(obj: dict[str, Any], parsed: ast.expr) -> bool:
    try:
        return bool(_evaluate_expression(parsed, {"object": obj}))
    except (KeyError, IndexError, TypeError):
        return False


@dataclass
class BPAResult:
    rule_id: str
    rule_name: str
    severity: int
    object_name: str
    object_type: str
    message: str


class BPAValidator:
    def __init__(self, rules_path: str | None = None):
        if rules_path is None:
            rules_path = os.path.join(os.path.dirname(__file__), "best_practices.json")

        self.rules = []
        if os.path.exists(rules_path):
            with open(rules_path, encoding="utf-8") as f:
                self.rules = json.load(f)
            for rule in self.rules:
                expression = rule.get("expression", "False")
                if not isinstance(expression, str):
                    raise ValueError("BPA rule expression must be a string")
                _parse_expression(expression)
        else:
            logger.warning(f"BPA Rules file not found at {rules_path}")

    def validate_model(self, model_bim_path: str) -> list[BPAResult]:
        results = []

        if not os.path.exists(model_bim_path):
            logger.error(f"Model file not found: {model_bim_path}")
            return results

        try:
            with open(model_bim_path, encoding="utf-8") as f:
                data = json.load(f)

            model = data.get("model", {})
            tables = model.get("tables", [])

            for rule in self.rules:
                scope = rule.get("scope", "model")
                expression = rule.get("expression", "False")

                if scope == "table":
                    for table in tables:
                        if self._evaluate_rule(table, expression):
                            results.append(self._create_violation(rule, table["name"], "Table"))

                elif scope == "column":
                    for table in tables:
                        for col in table.get("columns", []):
                            if self._evaluate_rule(col, expression):
                                obj_name = f"{table['name']}[{col['name']}]"
                                results.append(self._create_violation(rule, obj_name, "Column"))

                elif scope == "measure":
                    for table in tables:
                        for measure in table.get("measures", []):
                            if self._evaluate_rule(measure, expression):
                                obj_name = f"{table['name']}[{measure['name']}]"
                                results.append(self._create_violation(rule, obj_name, "Measure"))

        except (OSError, json.JSONDecodeError) as e:
            logger.error(f"Error executing BPA: {e}")

        return results

    def _evaluate_rule(self, obj: dict[str, Any], expression: str) -> bool:
        if not isinstance(expression, str):
            raise ValueError("BPA rule expression must be a string")
        parsed = _parse_expression(expression)
        _check_model_value(obj, [_MAX_MODEL_ITEMS, _MAX_MODEL_TEXT])
        return rust_analyzers.dispatch(
            "bpa_evaluate", lambda: _evaluate_rule_python(obj, parsed), lambda: _rust_evaluate(obj, parsed)
        )

    def _create_violation(self, rule, obj_name, obj_type):
        return BPAResult(
            rule_id=rule["id"],
            rule_name=rule["name"],
            severity=rule["severity"],
            object_name=obj_name,
            object_type=obj_type,
            message=rule["description"],
        )

if __name__ == "__main__":
    dummy_model = {
        "model": {
            "tables": [
                {
                    "name": "Sales",
                    "columns": [
                        {"name": "Amount", "dataType": "double", "isHidden": False},
                        {"name": "Date", "dataType": "dateTime", "isHidden": False},
                        {"name": "ID", "dataType": "int64", "isHidden": True},
                    ],
                    "measures": [
                        {"name": "Total Sales", "expression": "SUM(Sales[Amount])"}
                    ],
                }
            ]
        }
    }

    import tempfile

    with tempfile.NamedTemporaryFile(mode="w", suffix=".bim", delete=False) as tmp:
        json.dump(dummy_model, tmp)
        tmp_path = tmp.name

    validator = BPAValidator()

    violations = validator.validate_model(tmp_path)
    for v in violations:
        print(f"[{v.rule_id}] {v.object_name}: {v.message}")

    os.remove(tmp_path)
