from __future__ import annotations

import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from core.compilers.tableau_formula import replacement_literals, strip_tableau_comments
from core.contracts.semantic_ir import (
    ALLOWED_AGG_FUNCS,
    ALLOWED_LOD_NAMES,
    ALLOWED_SCALAR_FUNCS,
    ALLOWED_WINDOW_FUNCS,
    Expression,
)

PROTOCOL = "dataviz.tableau_formula.v1"
FORMULA_BYTES = 16_384
MAX_INPUT_BYTES = 128 * 1024
MAX_OUTPUT_BYTES = 1024 * 1024
MAX_NODES = 4_096
MAX_DEPTH = 512
MAX_STRING = 16_384
MAX_NESTING = 200
MAX_CONCURRENCY = 4
TIMEOUT_SECONDS = 5.0
_NODE_KEYS = frozenset(
    {"kind", "value", "data_type", "name", "entity", "op", "distinct", "children"}
)
_CLOSED_KINDS = frozenset(
    {
        "literal",
        "field_ref",
        "parameter_ref",
        "unary",
        "binary",
        "conditional",
        "func",
        "agg",
        "lod",
        "window",
    }
)
_BRACKETS = {"(": ")", "{": "}"}
_COMMENT_RE = re.compile(r"//[^\r\n]*")
_NUMBER_TOKEN_RE = re.compile(r"[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?")
_CALL_TOKEN = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(|[(){},]")
_GATE = threading.BoundedSemaphore(MAX_CONCURRENCY)
_logger = logging.getLogger(__name__)


class RustTableauFormulaError(ValueError):
    pass


def _preflight(formula: str) -> None:
    if not isinstance(formula, str):
        raise RustTableauFormulaError("Tableau formula must be a string.")
    try:
        encoded = formula.encode("utf-8")
    except UnicodeError:
        raise RustTableauFormulaError("Tableau formula is not valid UTF-8.") from None
    if len(encoded) > FORMULA_BYTES:
        raise RustTableauFormulaError("Tableau formula byte budget exceeded.")
    cleaned = strip_tableau_comments(formula)
    stack: list[str] = []
    index = 0
    length = len(cleaned)
    while index < length:
        character = cleaned[index]
        if character in {"'", '"'}:
            quote = character
            index += 1
            closed = False
            while index < length:
                inner = cleaned[index]
                if inner == "\\":
                    index += 2
                    if index > length:
                        raise RustTableauFormulaError("Tableau formula is malformed.")
                elif inner == quote:
                    index += 1
                    closed = True
                    break
                else:
                    index += 1
            if not closed:
                raise RustTableauFormulaError("Tableau formula is malformed.")
        elif character == "[":
            if len(stack) + 1 > MAX_NESTING:
                raise RustTableauFormulaError("Tableau formula nesting budget exceeded.")
            end = cleaned.find("]", index + 1)
            if end == -1:
                raise RustTableauFormulaError("Tableau formula is malformed.")
            index = end + 1
        elif character in _BRACKETS:
            stack.append(_BRACKETS[character])
            if len(stack) > MAX_NESTING:
                raise RustTableauFormulaError("Tableau formula nesting budget exceeded.")
            index += 1
        elif character in {")", "]", "}"}:
            if not stack or stack.pop() != character:
                raise RustTableauFormulaError("Tableau formula is malformed.")
            index += 1
        else:
            index += 1
    if stack:
        raise RustTableauFormulaError("Tableau formula is malformed.")


def _request(formula: str) -> bytes:
    _preflight(formula)
    payload = json.dumps(
        {"protocol": PROTOCOL, "formula": formula},
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
    ).encode("utf-8")
    if len(payload) > MAX_INPUT_BYTES:
        raise RustTableauFormulaError("Tableau formula request budget exceeded.")
    return payload


def _invoke(payload: bytes) -> bytes:
    raw = os.environ.get("DATAVIZ_TABLEAU_FORMULA_BINARY", "")
    binary = Path(raw)
    if (
        not raw
        or not binary.is_absolute()
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustTableauFormulaError(
            "Tableau-formula binary requires an absolute server-owned executable path."
        )
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            shell=False,
            env=environment,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError:
        raise RustTableauFormulaError("Tableau-formula native process could not start.") from None
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout
    output = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            pending = memoryview(payload)
            while pending:
                count = stdin.write(pending)
                if count is None or count <= 0:
                    break
                pending = pending[count:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read() -> None:
        try:
            while chunk := stdout.read(min(65_536, MAX_OUTPUT_BYTES + 1 - len(output))):
                output.extend(chunk)
                if len(output) > MAX_OUTPUT_BYTES:
                    flooded.set()
                    break
        except (OSError, ValueError):
            pass

    writer = threading.Thread(target=write, daemon=True)
    reader = threading.Thread(target=read, daemon=True)
    deadline = time.monotonic() + TIMEOUT_SECONDS
    writer.start()
    reader.start()
    try:
        while process.poll() is None:
            if flooded.is_set() or time.monotonic() >= deadline:
                raise RustTableauFormulaError("Tableau-formula native process exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise RustTableauFormulaError("Tableau-formula native process failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise RustTableauFormulaError("Tableau-formula native response exceeded its budget.")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustTableauFormulaError("Tableau-formula response has duplicate keys.")
        result[key] = value
    return result


def _reject_constant(value: str) -> Any:
    raise ValueError(value)


def _check_string(value: Any) -> str:
    if not isinstance(value, str) or len(value) > MAX_STRING:
        raise RustTableauFormulaError("Tableau-formula response string is invalid.")
    return value


def _generated_arguments(name: str, children: list[Any], evidence: dict[str, Any]) -> bool:
    if len(children) != 3 or not all(
        isinstance(child, dict) and child.get("kind") == "literal" for child in children[1:]
    ):
        return False
    first, second = (child["value"] for child in children[1:])
    if name == "substring":
        return (
            type(first) is int
            and first == 0
            and type(second) is int
            and second in evidence["left"]
        )
    return name == "regexp_replace" and (first, second) in evidence["replace"]


def _validate_node(
    node: Any, evidence: dict[str, Any], depth: int, nodes: int, *, generated: bool = False
) -> int:
    if not isinstance(node, dict) or set(node) != _NODE_KEYS:
        raise RustTableauFormulaError("Tableau-formula response node shape is invalid.")
    nodes += 1
    if nodes > MAX_NODES or depth > MAX_DEPTH:
        raise RustTableauFormulaError("Tableau-formula response structural budget exceeded.")
    kind = node["kind"]
    if kind not in _CLOSED_KINDS:
        raise RustTableauFormulaError("Tableau-formula response kind is not allowed.")
    name = _check_string(node["name"])
    entity = _check_string(node["entity"])
    op = _check_string(node["op"])
    if entity or node["distinct"] is not False or node["data_type"] not in {"unknown", "boolean"}:
        raise RustTableauFormulaError("Tableau-formula response node attributes are invalid.")
    children = node["children"]
    if not isinstance(children, list) or len(children) > MAX_NODES - nodes:
        raise RustTableauFormulaError("Tableau-formula response children are invalid.")
    value = node["value"]
    if kind == "literal":
        if children or name or op:
            raise RustTableauFormulaError("Tableau-formula literal must have no children.")
        if value is not None:
            if type(value) not in {bool, int, float, str}:
                raise RustTableauFormulaError("Tableau-formula literal value is invalid.")
            if isinstance(value, int) and type(value) is int and value.bit_length() > 63:
                raise RustTableauFormulaError("Tableau-formula literal integer is out of range.")
            if isinstance(value, float) and not math.isfinite(value):
                raise RustTableauFormulaError("Tableau-formula literal must be finite.")
            if isinstance(value, str):
                _check_string(value)
                if not generated and value not in evidence["strings"]:
                    raise RustTableauFormulaError(
                        "Tableau-formula literal is not covered by its source."
                    )
            elif isinstance(value, (int, float)) and not isinstance(value, bool):
                if not generated and value not in evidence["numbers"]:
                    raise RustTableauFormulaError(
                        "Tableau-formula literal is not covered by its source."
                    )
        if isinstance(value, bool) != (node["data_type"] == "boolean"):
            raise RustTableauFormulaError("Tableau-formula boolean literal is invalid.")
        return nodes
    if value is not None:
        raise RustTableauFormulaError("Tableau-formula non-literal must not have a value.")
    if kind in {"field_ref", "parameter_ref"}:
        if not name or children:
            raise RustTableauFormulaError("Tableau-formula reference is invalid.")
        if name not in evidence["fields"]:
            raise RustTableauFormulaError("Tableau-formula reference is not covered by its source.")
        return nodes
    if kind == "unary":
        if op not in {"neg", "not"} or len(children) != 1:
            raise RustTableauFormulaError("Tableau-formula unary is invalid.")
    elif kind == "binary":
        if op not in {"add", "sub", "mul", "div", "eq", "ne", "lt", "le", "gt", "ge", "and", "or"}:
            raise RustTableauFormulaError("Tableau-formula binary operator is not allowed.")
        if len(children) != 2:
            raise RustTableauFormulaError("Tableau-formula binary requires two children.")
    elif kind == "conditional":
        if len(children) != 3:
            raise RustTableauFormulaError("Tableau-formula conditional requires three children.")
    elif kind == "func":
        if name not in ALLOWED_SCALAR_FUNCS:
            raise RustTableauFormulaError("Tableau-formula function is not allowed.")
        if name == "to_integer" and len(children) != 1:
            raise RustTableauFormulaError("INT requires exactly one argument.")
    elif kind == "agg":
        if name not in ALLOWED_AGG_FUNCS or not 1 <= len(children) <= 2:
            raise RustTableauFormulaError("Tableau-formula aggregation is invalid.")
    elif kind == "window":
        if name not in ALLOWED_WINDOW_FUNCS:
            raise RustTableauFormulaError("Tableau-formula window function is not allowed.")
        if name == "size" and children:
            raise RustTableauFormulaError("Tableau-formula size must have no children.")
    elif kind == "lod":
        if name not in ALLOWED_LOD_NAMES or not children:
            raise RustTableauFormulaError("Tableau-formula lod is invalid.")
    derived = kind == "func" and _generated_arguments(name, children, evidence)
    for index, child in enumerate(children):
        nodes = _validate_node(child, evidence, depth + 1, nodes, generated=derived and index > 0)
    return nodes


def _call_evidence(
    code: str, source: str, literals: dict[str, str]
) -> tuple[set[str], set[int], set[tuple[str, str]]]:
    functions: set[str] = set()
    lengths: set[int] = set()
    replacements: set[tuple[str, str]] = set()
    stack: list[tuple[str, list[int]]] = []
    for token in _CALL_TOKEN.finditer(code):
        if token[0][-1] in "({":
            stack.append(((token[1] or "").lower(), []))
        elif not stack:
            continue
        elif token[0] == ",":
            stack[-1][1].append(token.start())
        else:
            name, commas = stack.pop()
            if name:
                functions.add(name.removeprefix("window_"))
            if name == "left" and len(commas) == 1:
                length = source[commas[0] + 1 : token.start()].strip()
                if re.fullmatch(r"\+?[0-9]{1,19}", length):
                    lengths.add(int(length))
            elif name == "replace" and len(commas) == 2:
                pattern = literals.get(source[commas[0] + 1 : commas[1]].strip())
                replacement = literals.get(source[commas[1] + 1 : token.start()].strip())
                if pattern and replacement is not None:
                    replacements.add(replacement_literals(pattern, replacement))
    return functions, lengths, replacements


def _source_evidence(formula: str) -> dict[str, Any]:
    cleaned = strip_tableau_comments(formula)
    fields: set[str] = set()
    literals: dict[str, str] = {}
    code_chunks: list[str] = []
    chunk_start = 0
    index = 0
    length = len(cleaned)
    while index < length:
        character = cleaned[index]
        if character in {"'", '"'}:
            code_chunks.append(cleaned[chunk_start:index])
            start = index
            quote = character
            index += 1
            while index < length:
                inner = cleaned[index]
                if inner == "\\":
                    index += 2
                elif inner == quote:
                    index += 1
                    raw = cleaned[start:index]
                    literals[raw] = raw[1:-1].replace(f"\\{quote}", quote).replace("\\\\", "\\")
                    break
                else:
                    index += 1
            code_chunks.append(" " * (index - start))
            chunk_start = index
        elif character == "[":
            code_chunks.append(cleaned[chunk_start:index])
            start = index
            end = cleaned.find("]", index + 1)
            if end == -1:
                index += 1
            else:
                fields.add(cleaned[index + 1 : end].lstrip())
                index = end + 1
            code_chunks.append(" " * (index - start))
            chunk_start = index
        else:
            index += 1
    code_chunks.append(cleaned[chunk_start:])
    code = "".join(code_chunks)
    functions, lengths, replacements = _call_evidence(code, cleaned, literals)
    numbers: set[Any] = set()
    for match in _NUMBER_TOKEN_RE.finditer(code):
        text = match.group(0)
        unsigned = text.lstrip("+-")
        for candidate in (text, unsigned):
            try:
                numbers.add(
                    float(candidate) if any(ch in candidate for ch in ".eE") else int(candidate)
                )
            except ValueError:
                continue
    return {
        "fields": fields,
        "strings": set(literals.values()),
        "left": lengths,
        "replace": replacements,
        "numbers": numbers,
        "functions": functions,
    }


def _build_expression(root: dict[str, Any]) -> Expression:
    done: list[Expression] = []
    stack: list[tuple[dict[str, Any], bool]] = [(root, False)]
    while stack:
        node, ready = stack.pop()
        if not ready:
            stack.append((node, True))
            for child in reversed(node["children"]):
                stack.append((child, False))
            continue
        children = tuple(done[len(done) - len(node["children"]) :])
        del done[len(done) - len(node["children"]) :]
        done.append(
            Expression(
                kind=node["kind"],
                value=node["value"],
                data_type=node["data_type"],
                name=node["name"],
                op=node["op"],
                distinct=node["distinct"],
                children=children,
            )
        )
    return done[0]


def _function_coverage(node: Any, evidence: dict[str, Any]) -> None:
    pending = [node]
    while pending:
        current = pending.pop()
        if current["kind"] in {"func", "agg", "window", "lod"} and current["name"] not in {
            "fixed",
            "include",
            "exclude",
        }:
            name = current["name"]
            aliases = {
                "count_distinct": {"count_distinct", "countd"},
                "coalesce": {"coalesce", "ifnull"},
                "length": {"length", "len"},
                "regexp_extract": {"regexp_extract", "regexp_extract_nth"},
                "to_string": {"to_string", "str"},
                "to_integer": {"to_integer", "int"},
            }
            candidates = aliases.get(name, {name})
            if not candidates & evidence["functions"] and not (
                current["kind"] == "func"
                and _generated_arguments(name, current["children"], evidence)
            ):
                raise RustTableauFormulaError(
                    "Tableau-formula lowering is not covered by its source."
                )
        pending.extend(current["children"])


def _response(raw: bytes, formula: str) -> Expression:
    if len(raw) > MAX_OUTPUT_BYTES:
        raise RustTableauFormulaError("Tableau-formula output byte budget exceeded.")
    try:
        response = json.loads(
            raw,
            object_pairs_hook=_pairs,
            parse_constant=_reject_constant,
        )
    except ValueError:
        raise RustTableauFormulaError("Tableau-formula native response is invalid.") from None
    if (
        not isinstance(response, dict)
        or set(response) != {"protocol", "status", "expression"}
        or response["protocol"] != PROTOCOL
        or response["status"] != "ok"
        or not isinstance(response["expression"], dict)
    ):
        raise RustTableauFormulaError("Tableau-formula native worker rejected the request.")
    evidence = _source_evidence(formula)
    try:
        _validate_node(response["expression"], evidence, 1, 0)
        _function_coverage(response["expression"], evidence)
        return _build_expression(response["expression"])
    except (ValueError, TypeError, KeyError, IndexError, RecursionError) as exc:
        if isinstance(exc, RustTableauFormulaError):
            raise
        raise RustTableauFormulaError("Tableau-formula native response is invalid.") from None


def parse_native(formula: str) -> Expression:
    if not isinstance(formula, str):
        raise RustTableauFormulaError("Tableau formula must be a string.")
    if not strip_tableau_comments(formula).strip():
        raise ValueError("Tableau formula is empty")
    payload = _request(formula)
    with _GATE:
        raw = _invoke(payload)
    return _response(raw, formula)


def _same_expression(left: Expression, right: Any) -> bool:
    pending = [(left, right)]
    while pending:
        left_node, right_node = pending.pop()
        if not isinstance(right_node, Expression):
            return False
        if (
            left_node.kind != right_node.kind
            or left_node.value != right_node.value
            or type(left_node.value) is not type(right_node.value)
            or left_node.data_type != right_node.data_type
            or left_node.name != right_node.name
            or left_node.op != right_node.op
            or left_node.distinct != right_node.distinct
            or len(left_node.children) != len(right_node.children)
        ):
            return False
        pending.extend(zip(left_node.children, right_node.children, strict=True))
    return True


def shadow_parse(formula: str, original: Expression) -> None:
    try:
        with _GATE:
            native = _response(_invoke(_request(formula)), formula)
        status = "match" if _same_expression(original, native) else "mismatch"
    except BaseException:
        status = "rejected"
    _logger.info("rust_tableau_formula status=%s", status)
