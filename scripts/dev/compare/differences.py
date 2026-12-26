import base64
import gzip
import json
import re
from collections.abc import Iterator
from pathlib import Path
from typing import Any

PAYLOAD = re.compile(rb'Binary\.FromText\("([A-Za-z0-9+/=]+)"')
ELAPSED = re.compile(rb'(?<="import_compile_ms":)[0-9.eE+-]+')
SHOWN = 80
ROUNDING = 1e-10
EQUIVALENT = "equivalent, "


class Number(str):
    pass


def files(folder: Path) -> set[Path]:
    return {path.relative_to(folder) for path in folder.rglob("*") if path.is_file()}


def shown(value: Any) -> str:
    text = str(value) if isinstance(value, Number) else json.dumps(value, ensure_ascii=False)
    return text if len(text) <= SHOWN else text[:SHOWN] + "..."


def parsed(data: bytes) -> Any:
    return json.loads(data, parse_float=Number, parse_int=Number, parse_constant=Number)


def leaves(left: Any, right: Any, path: str = "$") -> Iterator[tuple[str, Any, Any]]:
    if type(left) is type(right) and isinstance(left, dict):
        for key in sorted(left.keys() | right.keys()):
            place = f"{path}.{key}"
            if key not in left:
                yield place, "missing", right[key]
            elif key not in right:
                yield place, left[key], "missing"
            else:
                yield from leaves(left[key], right[key], place)
    elif type(left) is type(right) and isinstance(left, list):
        if len(left) != len(right):
            yield f"{path}.length", Number(len(left)), Number(len(right))
        for index, (one, other) in enumerate(zip(left, right)):
            yield from leaves(one, other, f"{path}[{index}]")
    elif type(left) is not type(right) or left != right:
        yield path, left, right


def spread(left: Any, right: Any) -> float | None:
    if not isinstance(left, Number) or not isinstance(right, Number):
        return None
    one, other = float(left), float(right)
    return abs(one - other) / max(abs(one), abs(other), 1e-300)


def close(left: Any, right: Any) -> bool:
    apart = spread(left, right)
    return left == right if apart is None else apart <= ROUNDING


def table_rows(visual: Any) -> list[tuple[Any, ...]] | None:
    if not isinstance(visual, dict) or not visual:
        return None
    columns = [visual[name] for name in sorted(visual)]
    if not all(isinstance(column, list) and len(column) == len(columns[0]) for column in columns):
        return None
    return sorted(
        zip(*columns),
        key=lambda row: [
            f"{float(value):.9g}" if isinstance(value, Number) else json.dumps(value)
            for value in row
        ],
    )


def ties_swapped(left: Any, right: Any) -> bool:
    if type(left) is not type(right) or not isinstance(left, dict) or left.keys() != right.keys():
        return False
    ranked = any(
        isinstance(left[name], list)
        and isinstance(right[name], list)
        and len(left[name]) == len(right[name])
        and any(isinstance(value, Number) for value in left[name])
        and all(map(close, left[name], right[name]))
        for name in left
    )
    rows, others = table_rows(left), table_rows(right)
    if not ranked or rows is None or others is None:
        return False
    return all(all(map(close, one, other)) for one, other in zip(rows, others, strict=True))


def same_visuals(left: bytes, right: bytes) -> bool:
    one, other = parsed(left), parsed(right)
    visuals, others = one.pop("visuals"), other.pop("visuals")
    return (
        one == other
        and visuals.keys() == others.keys()
        and all(
            all(close(first, second) for _, first, second in leaves(visual, others[name]))
            or ties_swapped(visual, others[name])
            for name, visual in visuals.items()
        )
    )


def explained(left: bytes, right: bytes) -> str:
    try:
        found = list(leaves(parsed(left), parsed(right)))
    except ValueError:
        rows = zip(left.splitlines(), right.splitlines())
        for number, (one, other) in enumerate(rows, 1):
            if one != other:
                texts = (shown(line.decode(errors="replace").strip()) for line in (one, other))
                return f"line {number}: rust {next(texts)}, blood {next(texts)}"
        return f"{len(left)} bytes in rust, {len(right)} in blood"
    if not found:
        return "equal values, different key order or number text"
    path, one, other = found[0]
    spreads = [spread(one, other) for _, one, other in found]
    numeric = [value for value in spreads if value is not None]
    summary = f"{len(found)} values, first {path}: rust {shown(one)}, blood {shown(other)}"
    if len(numeric) == len(found):
        kind = EQUIVALENT if max(numeric) <= ROUNDING else ""
        return f"{kind}{summary}; largest relative difference {max(numeric):.1e}"
    return summary


def same_rows(left: bytes, right: bytes) -> bool:
    try:
        rows = [parsed(data) for data in (left, right)]
    except ValueError:
        return False
    if not all(isinstance(value, list) for value in rows):
        return False
    texts = [sorted(json.dumps(row, sort_keys=True) for row in value) for value in rows]
    return texts[0] == texts[1]


def tables(data: bytes) -> tuple[bytes, list[bytes]]:
    payloads = [gzip.decompress(base64.b64decode(found)) for found in PAYLOAD.findall(data)]
    return PAYLOAD.sub(b"", data), payloads


def file_difference(rust: Path, blood: Path) -> str | None:
    left, right = rust.read_bytes(), blood.read_bytes()
    if left == right:
        return None
    if rust.name == "validation.json":
        left, right = ELAPSED.sub(b"", left), ELAPSED.sub(b"", right)
    if rust.suffix != ".tmdl":
        if left == right:
            return None
        reason = explained(left, right)
        if rust.name != "runtime_results.json" or reason.startswith(EQUIVALENT):
            return reason
        if same_visuals(left, right):
            return f"{EQUIVALENT}rows tied except for rounding in another order"
        return reason
    (left, rust_tables), (right, blood_tables) = tables(left), tables(right)
    if left != right:
        return explained(left, right)
    for one, other in zip(rust_tables, blood_tables, strict=True):
        if one != other and same_rows(one, other):
            return f"{EQUIVALENT}the same table rows in another order"
        if one != other:
            return f"table data, {explained(one, other)}"
    return None


def folder_differences(rust: Path, blood: Path) -> list[str]:
    left, right = files(rust), files(blood)
    found = [f"{path}: only in rust" for path in sorted(left - right)]
    found += [f"{path}: only in blood" for path in sorted(right - left)]
    for path in sorted(left & right):
        reason = file_difference(rust / path, blood / path)
        if reason:
            found.append(f"{path}: {reason}")
    return found
