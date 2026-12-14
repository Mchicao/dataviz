
from __future__ import annotations

import json
import re
from pathlib import Path

from core import rust_core_toolbox as toolbox

_TABLE = re.compile(r"^table\s+(.+?)\s*$")
_COLUMN = re.compile(r"^\s*column\s+(.+?)(?:\s*=.*)?$")
_ANNOTATION = re.compile(r"^\s*annotation\s+PBI_Bridge_CaseOriginal\s*=\s*(.+?)\s*$")


def _identifier_python(token: str) -> str:
    value = token.strip()
    if value.startswith("'") and value.endswith("'"):
        return value[1:-1].replace("''", "'")
    return value


def _identifier(token: str) -> str:
    return toolbox.dispatch(
        "pbip_case_surrogates_identifier",
        lambda: _identifier_python(token),
        lambda: toolbox.require(
            toolbox.execute("pbip_case_surrogates_identifier", {"token": token}),
            str,
            "identifier",
        ),
    )


def _discover_python(pbip_root: Path) -> dict[tuple[str, str], str]:
    root = Path(pbip_root)
    mappings: dict[tuple[str, str], str] = {}
    for path in sorted(root.rglob("*.tmdl")):
        table = ""
        current_column = ""
        for line in path.read_text(encoding="utf-8").splitlines():
            table_match = _TABLE.match(line)
            if table_match:
                table = _identifier_python(table_match.group(1))
                current_column = ""
                continue
            column_match = _COLUMN.match(line)
            if column_match:
                current_column = _identifier_python(column_match.group(1))
                continue
            annotation = _ANNOTATION.match(line)
            if not annotation or not table or not current_column:
                continue
            original = json.loads(annotation.group(1))
            if not isinstance(original, str) or not original:
                raise ValueError(f"invalid PBI_Bridge_CaseOriginal in {path}")
            key = (table, original)
            previous = mappings.get(key)
            if previous is not None and previous != current_column:
                raise ValueError(f"ambiguous case surrogate for {table}.{original}")
            mappings[key] = current_column
    return mappings


def _discover_rust(pbip_root: Path) -> dict[tuple[str, str], str]:
    paths = sorted(Path(pbip_root).rglob("*.tmdl"))
    files = [path.read_text(encoding="utf-8") for path in paths]
    result = toolbox.attempt("discover_case_surrogates", {"files": files})
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code in {"annotation_invalid", "annotation_json"}:
            path = paths[result.detail["file_index"]]
            if result.code == "annotation_json":
                original = json.loads(result.detail["raw"])
                if isinstance(original, str) and original:
                    raise toolbox.unexpected(result)
            raise ValueError(f"invalid PBI_Bridge_CaseOriginal in {path}")
        if result.code == "ambiguous":
            table, original = result.detail["table"], result.detail["original"]
            raise ValueError(f"ambiguous case surrogate for {table}.{original}")
        raise toolbox.unexpected(result)
    mappings: dict[tuple[str, str], str] = {}
    for entry in toolbox.require_list(result, list, "case surrogates"):
        table, original, column = toolbox.require_list(entry, str, "case surrogate")
        mappings[(table, original)] = column
    return mappings


def discover_case_surrogates(pbip_root: Path) -> dict[tuple[str, str], str]:
    return toolbox.dispatch(
        "discover_case_surrogates",
        lambda: _discover_python(pbip_root),
        lambda: _discover_rust(pbip_root),
    )

__all__ = ["discover_case_surrogates"]
