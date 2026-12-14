
from __future__ import annotations

import ast
import json
import math
import re
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any

import pandas as pd

from core import rust_semantic_oracle as bridge
from core.migration_oracle import _semantic_data_directory

ContextRun = tuple[str, dict[str, Any], dict[str, Any]]

_MAX_MEASURES_MODULE_BYTES = 4 * 1024 * 1024
_ALLOWED_IMPORTS = frozenset({"pandas", "numpy", "math"})
_ALLOWED_FROM_IMPORTS: dict[str, frozenset[str]] = {
    "__future__": frozenset({"annotations"}),
    "typing": frozenset({"Any", "Mapping", "Optional", "Sequence", "Union"}),
    "core.python_measure_converter": frozenset({"_tableau_condition", "_tableau_if"}),
    "math": frozenset(
        {"ceil", "exp", "fabs", "floor", "isclose", "isfinite", "isnan", "log", "sqrt"}
    ),
}
_SAFE_CALL_NAMES = frozenset(
    {
        "NotImplementedError",
        "ValueError",
        "_tableau_condition",
        "_tableau_if",
        "abs",
        "all",
        "any",
        "bool",
        "dict",
        "enumerate",
        "float",
        "int",
        "len",
        "list",
        "max",
        "min",
        "range",
        "round",
        "set",
        "sorted",
        "str",
        "sum",
        "tuple",
        "zip",
    }
)
_SAFE_METHODS = frozenset(
    {
        "DataFrame",
        "Series",
        "abs",
        "all",
        "any",
        "astype",
        "ceil",
        "clip",
        "concat",
        "contains",
        "copy",
        "count",
        "drop",
        "dropna",
        "endswith",
        "exp",
        "fabs",
        "fillna",
        "floor",
        "get",
        "groupby",
        "isclose",
        "isfinite",
        "isna",
        "isnan",
        "isnull",
        "items",
        "keys",
        "log",
        "lower",
        "map",
        "max",
        "mean",
        "median",
        "min",
        "notna",
        "notnull",
        "nunique",
        "replace",
        "reset_index",
        "round",
        "split",
        "sqrt",
        "startswith",
        "std",
        "strftime",
        "strip",
        "sum",
        "to_datetime",
        "to_numeric",
        "to_series",
        "transform",
        "upper",
        "values",
        "var",
        "where",
    }
)
_SAFE_ATTRIBUTES = _SAFE_METHODS | frozenset(
    {"columns", "dtypes", "empty", "iloc", "index", "loc", "nan", "shape", "size", "str"}
)
_SAFE_TRANSFORM_AGGS = frozenset(
    {"count", "max", "mean", "median", "min", "nunique", "std", "sum", "var"}
)
_FORBIDDEN_NAMES = frozenset(
    {
        "__build_class__",
        "__import__",
        "breakpoint",
        "builtins",
        "classmethod",
        "compile",
        "ctypes",
        "delattr",
        "dir",
        "eval",
        "exec",
        "exit",
        "getattr",
        "globals",
        "help",
        "importlib",
        "input",
        "locals",
        "marshal",
        "memoryview",
        "object",
        "open",
        "os",
        "pathlib",
        "pickle",
        "property",
        "quit",
        "setattr",
        "shutil",
        "socket",
        "staticmethod",
        "subprocess",
        "super",
        "sys",
        "type",
        "vars",
    }
)


def _is_safe_literal_expr(node: ast.AST) -> bool:
    if isinstance(node, ast.Constant):
        return isinstance(node.value, (bool, int, float, str, type(None)))
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.UAdd, ast.USub)):
        return isinstance(node.operand, ast.Constant) and isinstance(
            node.operand.value, (int, float)
        )
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        return all(_is_safe_literal_expr(item) for item in node.elts)
    if isinstance(node, ast.Dict):
        return all(
            key is not None and _is_safe_literal_expr(key) and _is_safe_literal_expr(value)
            for key, value in zip(node.keys, node.values, strict=True)
        )
    return False


def _validate_annotation(node: ast.AST | None) -> None:
    if node is None:
        return
    if isinstance(node, ast.Constant) and (node.value is None or isinstance(node.value, str)):
        return
    if isinstance(node, ast.Name):
        if node.id.startswith("__") or node.id in _FORBIDDEN_NAMES:
            raise ValueError(f"anotación no permitida: {node.id}")
        return
    if isinstance(node, ast.Attribute):
        if node.attr.startswith("_") or node.attr not in _SAFE_ATTRIBUTES:
            raise ValueError(f"atributo de anotación no permitido: {node.attr}")
        _validate_annotation(node.value)
        return
    if isinstance(node, ast.Subscript):
        _validate_annotation(node.value)
        _validate_annotation(node.slice)
        return
    if isinstance(node, ast.Tuple):
        for item in node.elts:
            _validate_annotation(item)
        return
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        _validate_annotation(node.left)
        _validate_annotation(node.right)
        return
    raise ValueError(f"anotación no soportada: {type(node).__name__}")


def _validate_expr(node: ast.AST, allowed_call_names: frozenset[str]) -> None:
    if isinstance(node, ast.Constant):
        return
    if isinstance(node, ast.Name):
        if node.id.startswith("__") or node.id in _FORBIDDEN_NAMES:
            raise ValueError(f"identificador no permitido en measures.py: {node.id}")
        return
    if isinstance(node, ast.Attribute):
        if node.attr.startswith("_") or node.attr not in _SAFE_ATTRIBUTES:
            raise ValueError(f"atributo no permitido en measures.py: {node.attr}")
        _validate_expr(node.value, allowed_call_names)
        return
    if isinstance(node, ast.Call):
        if isinstance(node.func, ast.Name):
            if node.func.id not in allowed_call_names:
                raise ValueError(f"llamada no permitida en measures.py: {node.func.id}")
        elif isinstance(node.func, ast.Attribute):
            if node.func.attr.startswith("_") or node.func.attr not in _SAFE_METHODS:
                raise ValueError(f"método no permitido en measures.py: {node.func.attr}")
            _validate_expr(node.func.value, allowed_call_names)
            if node.func.attr == "transform":
                if (
                    len(node.args) != 1
                    or node.keywords
                    or not isinstance(node.args[0], ast.Constant)
                    or not isinstance(node.args[0].value, str)
                    or node.args[0].value not in _SAFE_TRANSFORM_AGGS
                ):
                    raise ValueError("llamada transform no permitida en measures.py")
        else:
            raise ValueError(f"llamada dinámica no permitida en measures.py: {type(node.func).__name__}")
        for arg in node.args:
            _validate_expr(arg, allowed_call_names)
        for keyword in node.keywords:
            if keyword.arg is None or keyword.arg.startswith("_"):
                raise ValueError("argumento keyword no permitido en measures.py")
            _validate_expr(keyword.value, allowed_call_names)
        return
    if isinstance(node, ast.BinOp):
        _validate_expr(node.left, allowed_call_names)
        _validate_expr(node.right, allowed_call_names)
        return
    if isinstance(node, ast.UnaryOp):
        _validate_expr(node.operand, allowed_call_names)
        return
    if isinstance(node, ast.BoolOp):
        for value in node.values:
            _validate_expr(value, allowed_call_names)
        return
    if isinstance(node, ast.Compare):
        _validate_expr(node.left, allowed_call_names)
        for comparator in node.comparators:
            _validate_expr(comparator, allowed_call_names)
        return
    if isinstance(node, ast.IfExp):
        _validate_expr(node.test, allowed_call_names)
        _validate_expr(node.body, allowed_call_names)
        _validate_expr(node.orelse, allowed_call_names)
        return
    if isinstance(node, ast.Subscript):
        _validate_expr(node.value, allowed_call_names)
        _validate_expr(node.slice, allowed_call_names)
        return
    if isinstance(node, ast.Slice):
        if node.lower is not None:
            _validate_expr(node.lower, allowed_call_names)
        if node.upper is not None:
            _validate_expr(node.upper, allowed_call_names)
        if node.step is not None:
            _validate_expr(node.step, allowed_call_names)
        return
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        for item in node.elts:
            _validate_expr(item, allowed_call_names)
        return
    if isinstance(node, ast.Dict):
        for key, value in zip(node.keys, node.values, strict=True):
            if key is not None:
                _validate_expr(key, allowed_call_names)
            _validate_expr(value, allowed_call_names)
        return
    raise ValueError(f"expresión no permitida en measures.py: {type(node).__name__}")


def _validate_target(target: ast.AST, allowed_call_names: frozenset[str]) -> None:
    if isinstance(target, ast.Name):
        if target.id.startswith("__") or target.id in _FORBIDDEN_NAMES:
            raise ValueError(f"asignación no permitida en measures.py: {target.id}")
        return
    if isinstance(target, ast.Subscript):
        _validate_expr(target.value, allowed_call_names)
        _validate_expr(target.slice, allowed_call_names)
        return
    if isinstance(target, ast.Tuple):
        for item in target.elts:
            _validate_target(item, allowed_call_names)
        return
    raise ValueError(f"objetivo de asignación no permitido en measures.py: {type(target).__name__}")


def _validate_function_stmt(stmt: ast.stmt, allowed_call_names: frozenset[str]) -> None:
    if isinstance(stmt, ast.Pass):
        return
    if isinstance(stmt, ast.Expr):
        if isinstance(stmt.value, ast.Constant) and isinstance(stmt.value.value, str):
            return
        raise ValueError("expresión suelta no permitida en measures.py")
    if isinstance(stmt, ast.Return):
        if stmt.value is not None:
            _validate_expr(stmt.value, allowed_call_names)
        return
    if isinstance(stmt, ast.Assign):
        for target in stmt.targets:
            _validate_target(target, allowed_call_names)
        _validate_expr(stmt.value, allowed_call_names)
        return
    if isinstance(stmt, ast.AnnAssign):
        _validate_target(stmt.target, allowed_call_names)
        _validate_annotation(stmt.annotation)
        if stmt.value is not None:
            _validate_expr(stmt.value, allowed_call_names)
        return
    if isinstance(stmt, ast.AugAssign):
        _validate_target(stmt.target, allowed_call_names)
        _validate_expr(stmt.value, allowed_call_names)
        return
    if isinstance(stmt, ast.Raise):
        if stmt.cause is not None:
            raise ValueError("raise con causa no permitido en measures.py")
        if stmt.exc is not None:
            if not (
                isinstance(stmt.exc, ast.Call)
                and isinstance(stmt.exc.func, ast.Name)
                and stmt.exc.func.id in {"NotImplementedError", "ValueError"}
            ):
                raise ValueError("excepción no permitida en measures.py")
            _validate_expr(stmt.exc, allowed_call_names)
        return
    if isinstance(stmt, ast.If):
        _validate_expr(stmt.test, allowed_call_names)
        for child in stmt.body:
            _validate_function_stmt(child, allowed_call_names)
        for child in stmt.orelse:
            _validate_function_stmt(child, allowed_call_names)
        return
    raise ValueError(f"sentencia no permitida en measures.py: {type(stmt).__name__}")


def _validate_generated_module_ast(tree: ast.Module) -> None:
    defined_functions: set[str] = set()
    imported_call_names: set[str] = set()
    for stmt in tree.body:
        if isinstance(stmt, ast.FunctionDef):
            if stmt.name.startswith("__") or stmt.name in _FORBIDDEN_NAMES:
                raise ValueError(f"nombre de función no permitido en measures.py: {stmt.name}")
            defined_functions.add(stmt.name)
        elif isinstance(stmt, ast.ImportFrom) and stmt.module == "math" and stmt.level == 0:
            allowed = _ALLOWED_FROM_IMPORTS["math"]
            for alias in stmt.names:
                if alias.name in allowed:
                    imported_call_names.add(alias.asname or alias.name)
    allowed_call_names = _SAFE_CALL_NAMES | frozenset(defined_functions) | frozenset(imported_call_names)

    for stmt in tree.body:
        if isinstance(stmt, ast.Expr):
            if isinstance(stmt.value, ast.Constant) and isinstance(stmt.value.value, str):
                continue
            raise ValueError("sentencia de nivel superior no permitida en measures.py")
        if isinstance(stmt, ast.Import):
            for alias in stmt.names:
                if alias.name not in _ALLOWED_IMPORTS:
                    raise ValueError(f"import no permitido en measures.py: {alias.name}")
                if alias.asname is not None and (
                    alias.asname.startswith("__") or alias.asname in _FORBIDDEN_NAMES
                ):
                    raise ValueError(f"alias de import no permitido en measures.py: {alias.asname}")
            continue
        if isinstance(stmt, ast.ImportFrom):
            if stmt.level != 0 or stmt.module not in _ALLOWED_FROM_IMPORTS:
                raise ValueError(f"from-import no permitido en measures.py: {stmt.module}")
            allowed_names = _ALLOWED_FROM_IMPORTS[stmt.module]
            for alias in stmt.names:
                if alias.name not in allowed_names:
                    raise ValueError(
                        f"símbolo importado no permitido en measures.py: {stmt.module}.{alias.name}"
                    )
                if alias.asname is not None and (
                    alias.asname.startswith("__") or alias.asname in _FORBIDDEN_NAMES
                ):
                    raise ValueError(f"alias de import no permitido en measures.py: {alias.asname}")
            continue
        if isinstance(stmt, ast.Assign):
            for target in stmt.targets:
                if not isinstance(target, ast.Name) or target.id.startswith("__") or target.id in _FORBIDDEN_NAMES:
                    raise ValueError("asignación de nivel superior no permitida en measures.py")
            if not _is_safe_literal_expr(stmt.value):
                raise ValueError("valor de constante no permitido en measures.py")
            continue
        if isinstance(stmt, ast.AnnAssign):
            if (
                not isinstance(stmt.target, ast.Name)
                or stmt.target.id.startswith("__")
                or stmt.target.id in _FORBIDDEN_NAMES
            ):
                raise ValueError("asignación anotada no permitida en measures.py")
            _validate_annotation(stmt.annotation)
            if stmt.value is not None and not _is_safe_literal_expr(stmt.value):
                raise ValueError("valor de constante no permitido en measures.py")
            continue
        if isinstance(stmt, ast.FunctionDef):
            if stmt.decorator_list:
                raise ValueError("decoradores no permitidos en measures.py")
            all_args = [
                *stmt.args.posonlyargs,
                *stmt.args.args,
                *stmt.args.kwonlyargs,
            ]
            if stmt.args.vararg is not None:
                all_args.append(stmt.args.vararg)
            if stmt.args.kwarg is not None:
                all_args.append(stmt.args.kwarg)
            for arg in all_args:
                if arg.arg.startswith("__") or arg.arg in _FORBIDDEN_NAMES:
                    raise ValueError(f"parámetro no permitido en measures.py: {arg.arg}")
                _validate_annotation(arg.annotation)
            for default in [*stmt.args.defaults, *stmt.args.kw_defaults]:
                if default is not None and not _is_safe_literal_expr(default):
                    raise ValueError("valor por defecto no permitido en measures.py")
            _validate_annotation(stmt.returns)
            for child in stmt.body:
                _validate_function_stmt(child, allowed_call_names)
            continue
        raise ValueError(f"sentencia de nivel superior no permitida en measures.py: {type(stmt).__name__}")


def _load_generated_module(module_path: Path) -> ModuleType:
    with module_path.open("rb") as handle:
        raw = handle.read(_MAX_MEASURES_MODULE_BYTES + 1)
    if len(raw) > _MAX_MEASURES_MODULE_BYTES:
        raise ValueError(f"El módulo generado excede el límite permitido: {module_path}")
    source = raw.decode("utf-8")
    try:
        tree = ast.parse(source, filename=str(module_path))
    except SyntaxError as error:
        raise ValueError(f"Sintaxis inválida en módulo generado {module_path}: {error.msg}") from error
    _validate_generated_module_ast(tree)
    module_name = f"_generated_measures_{abs(hash(module_path.resolve()))}"
    module = ModuleType(module_name)
    module.__file__ = str(module_path)
    code = compile(tree, str(module_path), "exec")
    exec(code, module.__dict__)
    return module


def _load_csv_frame(path: Path, cache: dict[Path, pd.DataFrame]) -> pd.DataFrame:
    resolved = path.resolve()
    cached = cache.get(resolved)
    if cached is None:
        cached = pd.read_csv(resolved)
        cache[resolved] = cached
    return cached.copy(deep=True)


def _values_match(actual: Any, expected: Any, tolerance: float) -> bool:
    if isinstance(actual, (int, float)) and isinstance(expected, (int, float)):
        return math.isclose(
            float(actual),
            float(expected),
            rel_tol=1e-9,
            abs_tol=tolerance,
        )
    return actual == expected


def _as_scalar(value: Any) -> Any:
    if hasattr(value, "item") and not isinstance(value, pd.Series):
        return value.item()
    return value


def _evaluate_context(
    function: Callable[[pd.DataFrame, dict[str, Any]], Any],
    frame: pd.DataFrame,
    parameters: dict[str, Any],
    context: dict[str, Any],
    tolerance: float,
) -> dict[str, Any]:
    filtered = frame
    errors: list[str] = []
    for expected_filter in [*context.get("filters", []), *context.get("selections", [])]:
        column = str(expected_filter["column"])
        if column not in filtered.columns:
            errors.append(f"columna de filtro ausente: {column}")
            continue
        if "values" in expected_filter:
            values = expected_filter["values"]
            if values:
                filtered = filtered.loc[filtered[column].isin(values)]
        else:
            filtered = filtered.loc[filtered[column] == expected_filter["equals"]]

    group_by = [str(column) for column in context.get("groupBy", [])]
    for column in group_by:
        if column not in filtered.columns:
            errors.append(f"columna de agrupación ausente: {column}")

    if errors:
        return {"actual": None, "actualRows": [], "errors": errors}

    if not group_by:
        actual = _as_scalar(function(filtered, parameters))
        if isinstance(actual, pd.Series):
            errors.append("la medida produjo una serie y no un escalar")
        elif not _values_match(actual, context["expected"], tolerance):
            errors.append(f"esperado={context['expected']!r} actual={actual!r}")
        return {"actual": actual, "actualRows": [], "errors": errors}

    actual_rows: list[dict[str, Any]] = []
    for key, group in filtered.groupby(group_by, dropna=False, sort=True):
        keys = key if isinstance(key, tuple) else (key,)
        actual = _as_scalar(function(group, parameters))
        actual_rows.append(
            {
                "group": dict(zip(group_by, map(_as_scalar, keys), strict=True)),
                "actual": actual,
            }
        )

    expected_rows = context.get("expectedRows", [])
    expected_by_key = {
        _group_key(row["group"]): row for row in expected_rows
    }
    actual_by_key = {_group_key(row["group"]): row for row in actual_rows}
    for key, expected_row in expected_by_key.items():
        if key not in actual_by_key:
            errors.append(f"grupo esperado ausente={expected_row['group']!r}")
    for key, actual_row in actual_by_key.items():
        expected_row = expected_by_key.get(key)
        if expected_row is None:
            errors.append(f"grupo no declarado={actual_row['group']!r}")
        elif not _values_match(
            actual_row["actual"], expected_row["expected"], tolerance
        ):
            errors.append(
                f"grupo={actual_row['group']!r} esperado={expected_row['expected']!r} "
                f"actual={actual_row['actual']!r}"
            )
    return {"actual": None, "actualRows": actual_rows, "errors": errors}


def _group_key(group: dict[str, Any]) -> tuple[Any, ...]:
    return tuple(sorted(group.items()))


def _read_measure_dax(tables_directory: Path, table: str, measure: str) -> str | None:
    candidates = [tables_directory / f"{table}.tmdl", *tables_directory.glob("*.tmdl")]
    seen: set[Path] = set()
    quoted_name = re.escape(measure)
    pattern = re.compile(
        rf"^\s*measure\s+(?:'{quoted_name}'|\"{quoted_name}\"|{quoted_name})\s*=\s*(.+)$",
        re.MULTILINE,
    )
    for path in candidates:
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        match = pattern.search(path.read_text(encoding="utf-8"))
        if match:
            return match.group(1).strip()
    return None


def _context_kinds(declaration: dict[str, Any]) -> set[str]:
    kinds: set[str] = set()
    if declaration.get("groupBy"):
        kinds.add("grouping")
    if declaration.get("filters"):
        kinds.add("filter")
    if declaration.get("selections"):
        kinds.add("selection")
    return kinds


def _evaluate_visual_coverage(
    visuals: list[dict[str, Any]],
    measure_reports: dict[str, dict[str, Any]],
    context_index: dict[str, dict[str, Any]],
) -> tuple[dict[str, dict[str, Any]], list[dict[str, str]]]:
    visual_coverage: dict[str, dict[str, Any]] = {}
    gaps: list[dict[str, str]] = []
    for visual in visuals:
        worksheet = str(visual.get("worksheet") or visual.get("name") or "")
        category_status: dict[str, dict[str, Any]] = {}
        for category, refs, kind in (
            ("calculatedMeasures", visual.get("calculatedMeasures", []), "measure"),
            ("filters", visual.get("filters", []), "filter"),
            ("groupings", visual.get("groupings", []), "grouping"),
        ):
            missing: list[str] = []
            ok = False
            for ref in refs:
                ref_name = str(ref)
                if kind == "measure":
                    report = measure_reports.get(ref_name)
                    if report is None or report["errors"]:
                        missing.append(ref_name)
                    else:
                        ok = True
                else:
                    entry = context_index.get(ref_name)
                    if entry is None or kind not in entry["kinds"] or entry["report"]["errors"]:
                        missing.append(ref_name)
                    else:
                        ok = True
            covered = bool(refs) and ok and not missing
            category_status[category] = {
                "covered": covered,
                "references": [str(ref) for ref in refs],
                "missing": missing,
            }
            if not covered:
                gaps.append({"worksheet": worksheet, "category": category})
        complete = all(status["covered"] for status in category_status.values())
        visual_coverage[worksheet] = {
            "worksheet": worksheet,
            **category_status,
            "complete": complete,
        }
    return visual_coverage, gaps


def _run_measure(
    function: Callable[[pd.DataFrame, dict[str, Any]], Any],
    frame: pd.DataFrame,
    expected_measure: dict[str, Any],
) -> tuple[Any, list[str], list[ContextRun]]:
    errors: list[str] = []
    actual = function(frame.copy(deep=True), expected_measure.get("parameters", {}))
    actual = _as_scalar(actual)
    if isinstance(actual, pd.Series):
        errors.append("la medida produjo una serie y no un escalar")
    elif not _values_match(
        actual,
        expected_measure["expected"],
        float(expected_measure.get("absTolerance", 1e-9)),
    ):
        errors.append(f"esperado={expected_measure['expected']!r} actual={actual!r}")

    contexts: list[ContextRun] = []
    for context in expected_measure.get("contexts", []):
        context_name = str(context["name"])
        context_report = _evaluate_context(
            function,
            frame,
            expected_measure.get("parameters", {}),
            context,
            float(expected_measure.get("absTolerance", 1e-9)),
        )
        contexts.append((context_name, context, context_report))
    return actual, errors, contexts


def validate_semantic_oracle(oracle_path: str | Path, migration_root: str | Path) -> dict[str, Any]:
    return bridge.dispatch(
        lambda: _validate_semantic_oracle_python(oracle_path, migration_root),
        lambda: _validate_semantic_oracle_native(oracle_path, migration_root),
    )


def _validate_semantic_oracle_native(
    oracle_path: str | Path, migration_root: str | Path
) -> dict[str, Any]:
    oracle_path = bridge.checked_path(oracle_path)
    migration_root = bridge.checked_path(migration_root)
    oracle_text = bridge.read_text(oracle_path)
    measures_directory = migration_root / "PythonMeasures"
    manifest_error: OSError | None = None
    manifest_text: str | None = None
    try:
        manifest_text = bridge.read_text(
            bridge.inside(migration_root, measures_directory / "measures.manifest.json")
        )
    except OSError as error:
        manifest_error = error
    plan = bridge.plan_native(oracle_text, manifest_text)
    if manifest_error is not None or manifest_text is None:
        raise manifest_error or FileNotFoundError(str(measures_directory))
    module = _load_generated_module(
        bridge.inside(migration_root, measures_directory / "measures.py")
    )
    data_directory = bridge.inside(migration_root, _semantic_data_directory(migration_root))
    tables_directory = bridge.inside(
        migration_root, data_directory.parent / "definition" / "tables"
    )

    csv_cache: dict[Path, pd.DataFrame] = {}
    executed: dict[str, tuple[Any, dict[str, dict[str, Any]]]] = {}
    executions: list[dict[str, Any] | None] = []
    for name, expected_measure, execution in zip(
        plan["names"], plan["measures"], plan["executions"], strict=True
    ):
        if execution is None:
            executions.append(None)
            continue
        frame = _load_csv_frame(
            bridge.inside(data_directory, data_directory / execution["csv"]),
            csv_cache,
        )
        function = getattr(module, execution["function"])
        actual, errors, contexts = _run_measure(function, frame, expected_measure)
        executed[name] = (actual, {key: report for key, _, report in contexts})
        executions.append(
            {
                "errors": errors,
                "contexts": [
                    {"name": key, "errors": report["errors"]} for key, _, report in contexts
                ],
            }
        )

    files: list[str] = []
    positions: dict[Path, int] = {}
    tables: list[list[int]] = []
    for table in plan["daxTables"]:
        order: list[int] = []
        seen: set[Path] = set()
        for path in [tables_directory / f"{table}.tmdl", *tables_directory.glob("*.tmdl")]:
            if path in seen or not path.is_file():
                continue
            seen.add(path)
            if path not in positions:
                positions[path] = len(files)
                files.append(bridge.read_text(bridge.inside(tables_directory, path)))
            order.append(positions[path])
        tables.append(order)

    report = bridge.report_native(
        plan,
        {
            "oracle": oracle_text,
            "manifest": manifest_text,
            "executions": executions,
            "tables": tables,
            "files": files,
            "oraclePath": str(oracle_path),
            "migrationRoot": str(migration_root),
        },
    )
    for name, (actual, contexts) in executed.items():
        report["measures"][name]["actual"] = actual
        report["measures"][name]["contexts"] = contexts
    return report


def _validate_semantic_oracle_python(
    oracle_path: str | Path, migration_root: str | Path
) -> dict[str, Any]:
    oracle_path = Path(oracle_path).resolve()
    migration_root = Path(migration_root).resolve()
    oracle = json.loads(oracle_path.read_text(encoding="utf-8"))
    if oracle.get("schemaVersion") not in {1, 2, 3}:
        raise ValueError("schemaVersion de oracle semántico no soportada")

    measures_directory = migration_root / "PythonMeasures"
    generated_manifest = json.loads(
        (measures_directory / "measures.manifest.json").read_text(encoding="utf-8")
    )
    generated_by_name = {str(item["name"]): item for item in generated_manifest}
    module = _load_generated_module(measures_directory / "measures.py")
    data_directory = _semantic_data_directory(migration_root)
    tables_directory = data_directory.parent / "definition" / "tables"

    csv_cache: dict[Path, pd.DataFrame] = {}
    measure_reports: dict[str, dict[str, Any]] = {}
    context_index: dict[str, dict[str, Any]] = {}
    for expected_measure in oracle.get("measures", []):
        name = str(expected_measure["name"])
        errors: list[str] = []
        generated = generated_by_name.get(name)
        actual: Any = None
        actual_dax: str | None = None
        context_reports: dict[str, dict[str, Any]] = {}
        if generated is None:
            errors.append("medida ausente en el manifiesto generado")
        elif generated.get("status") != "supported":
            errors.append(f"medida no ejecutable: {generated.get('reason', '')}")
        else:
            frame = _load_csv_frame(
                data_directory / str(expected_measure["csv"]),
                csv_cache,
            )
            function = getattr(module, str(generated["function"]))
            actual, value_errors, contexts = _run_measure(function, frame, expected_measure)
            errors.extend(value_errors)
            for context_name, context, context_report in contexts:
                context_reports[context_name] = context_report
                context_index[context_name] = {
                    "measure": name,
                    "kinds": _context_kinds(context),
                    "report": context_report,
                }
                errors.extend(
                    f"contexto {context_name}: {error}" for error in context_report["errors"]
                )

        if generated is not None and expected_measure.get("expectedDax"):
            actual_dax = _read_measure_dax(
                tables_directory,
                str(generated["table"]),
                name,
            )
            if actual_dax is None:
                errors.append("medida ausente en TMDL")
            elif re.sub(r"\s+", "", actual_dax) != re.sub(
                r"\s+", "", str(expected_measure["expectedDax"])
            ):
                errors.append(
                    f"DAX esperado={expected_measure['expectedDax']!r} actual={actual_dax!r}"
                )

        measure_reports[name] = {
            "actual": actual,
            "expected": expected_measure["expected"],
            "dax": actual_dax,
            "contexts": context_reports,
            "errors": errors,
        }

    visuals = oracle.get("visuals", [])
    if visuals:
        visual_coverage, visual_gaps = _evaluate_visual_coverage(
            visuals, measure_reports, context_index
        )
    else:
        visual_coverage, visual_gaps = {}, []

    success = bool(measure_reports) and all(
        not report["errors"] for report in measure_reports.values()
    )
    success = success and not visual_gaps
    return {
        "schemaVersion": int(oracle["schemaVersion"]),
        "oracle": str(oracle_path),
        "migrationRoot": str(migration_root),
        "success": success,
        "measures": measure_reports,
        "visualCoverage": visual_coverage,
        "visualCoverageGaps": visual_gaps,
    }


def derive_minimum_set_per_visual(gate0_case: dict[str, Any]) -> dict[str, Any]:
    return bridge.dispatch(
        lambda: _derive_minimum_set_per_visual_python(gate0_case),
        lambda: bridge.derive_native(gate0_case),
    )


def _derive_minimum_set_per_visual_python(gate0_case: dict[str, Any]) -> dict[str, Any]:
    source = gate0_case["source"]
    target = gate0_case["target"]
    statuses = {
        item["name"]: item
        for item in target.get("calculationStatuses", [])
        if isinstance(item, dict) and isinstance(item.get("name"), str)
    }
    supported_measures = sorted(
        name
        for name, status in statuses.items()
        if status.get("status") == "supported"
    )
    filters_by_worksheet: dict[str, list[str]] = {}
    for occurrence in source.get("filterOccurrences", []):
        worksheet = str(occurrence.get("worksheet", ""))
        filters_by_worksheet.setdefault(worksheet, []).append(
            str(occurrence.get("field", ""))
        )
    visuals = []
    for worksheet in source.get("worksheetNames", []):
        worksheet = str(worksheet)
        visuals.append(
            {
                "worksheet": worksheet,
                "calculatedMeasures": {
                    "derivableFromMatrix": False,
                    "workbookSupportedSet": supported_measures,
                    "approximation": (
                        "medidas inventariadas a nivel workbook; la matriz no las "
                        "vincula a un visual específico"
                    ),
                },
                "filters": {
                    "derivableFromMatrix": True,
                    "occurrences": filters_by_worksheet.get(worksheet, []),
                },
                "groupings": {
                    "derivableFromMatrix": False,
                    "approximation": (
                        "la matriz Gate 0 no inventaría filas/jerarquías; "
                        "brecha de derivación por visual"
                    ),
                },
            }
        )
    return {
        "sourceFile": gate0_case.get("sourceFile", ""),
        "minimumSetCategories": ["calculatedMeasures", "filters", "groupings"],
        "visuals": visuals,
    }


def build_semantic_oracle_per_visual(matrix: dict[str, Any]) -> dict[str, Any]:
    return bridge.dispatch(
        lambda: _build_semantic_oracle_per_visual_python(matrix),
        lambda: bridge.build_native(matrix),
    )


def _build_semantic_oracle_per_visual_python(matrix: dict[str, Any]) -> dict[str, Any]:
    cases = [_derive_minimum_set_per_visual_python(case) for case in matrix["cases"]]
    approximations = [
        "medidas inventariadas a nivel workbook; la matriz no las vincula "
        "a un visual específico",
        "agrupaciones (filas/jerarquías) no inventariadas por la matriz Gate 0; "
        "brecha de derivación por visual",
    ]
    return {"cases": cases, "approximations": approximations}
