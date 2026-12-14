
from __future__ import annotations

import base64
import hashlib
import json
import logging
import os
import stat
import zipfile
from collections.abc import Iterable, Mapping
from pathlib import Path
from typing import Any

from core.contracts.provenance import (
    OriginKind,
    ProvenanceRecord,
    sanitize_relative_path,
)
from core.contracts.source_ast import (
    SCHEMA_VERSION,
    NodeKind,
    SourceAST,
    SourceNode,
    stable_node_id,
)
from core.importers.powerbi.rust_engine import (
    ImportEngine,
    ImportOutcome,
    RustImport,
    RustImporterUnavailable,
    RustImportFailed,
    binary_configured,
    canonical_json,
    configured_binary,
    configured_engine,
    import_with_rust,
    redacted_differences,
)
from core.importers.powerbi.source_diagnosis import classify_partition, diagnose_sources
from core.importers.powerbi.tmdl_reader import TmdlBlock, parse_tmdl
from core.security.credential_safety import (
    CredentialScanReport,
    sanitize_json_value,
    scan_artifact,
)

logger = logging.getLogger("core.importers.powerbi.importer")

_PBI_ORIGIN = OriginKind.POWER_BI


def _sanitize_tree(
    node: SourceNode,
    *,
    findings: list,
    source_prefix: str = "",
) -> SourceNode:
    safe_attrs, attr_report = sanitize_json_value(
        dict(node.attributes), source=f"{source_prefix}.attributes"
    )
    findings.extend(attr_report.findings)
    safe_payload, payload_report = (
        sanitize_json_value(dict(node.raw_payload), source=f"{source_prefix}.raw_payload")
        if node.raw_payload is not None
        else (None, CredentialScanReport())
    )
    findings.extend(payload_report.findings)
    safe_children = tuple(
        _sanitize_tree(child, findings=findings, source_prefix=f"{source_prefix}.{child.name}")
        for child in node.children
    )
    return SourceNode(
        node_id=node.node_id,
        kind=node.kind,
        origin_kind=node.origin_kind,
        origin_tag=node.origin_tag,
        name=node.name,
        attributes=safe_attrs,
        raw_payload=safe_payload,
        children=safe_children,
    )

_PARAMETER_ANNOTATION = "BI_Bridge_NeutralParameter"
_PARAMETER_MEASURE_ANNOTATION = "BI_Bridge_ParameterMeasure"

_TMDL_TYPE_HINTS: dict[str, str] = {
    "string": "string",
    "int64": "integer",
    "int32": "integer",
    "decimal": "decimal",
    "double": "decimal",
    "boolean": "boolean",
    "datetime": "datetime",
    "date": "date",
    "time": "time",
    "binary": "binary",
    "variant": "variant",
}

_CARDINALITY_TOKENS: frozenset[str] = frozenset(
    {"oneToOne", "oneToMany", "manyToOne", "manyToMany"}
)

_DATA_SOURCE_KEYWORDS = ("structuredDataSource", "providerDataSource", "dataSource")


def _decode_parameter_annotation(raw: str) -> dict[str, Any]:
    token = raw.strip().strip('"')
    try:
        payload = json.loads(base64.b64decode(token, validate=True).decode("utf-8"))
    except (ValueError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError("invalid BI_Bridge_NeutralParameter annotation") from exc
    if not isinstance(payload, dict) or not isinstance(payload.get("name"), str):
        raise ValueError("invalid BI_Bridge_NeutralParameter payload")
    return payload

_PBIP_EXT = ".pbip"
_PBIT_EXT = ".pbit"
_PBIX_EXT = ".pbix"
_MAX_PBIT_ARCHIVE_FILES = 20_000
_MAX_PBIT_EXPANDED_BYTES = 256 * 1024 * 1024
_PBIT_READ_CHUNK_BYTES = 64 * 1024
_RUST_FALLBACK_REJECTIONS = frozenset(
    {"unsupported", "sanitizer_required", "sensitive_input", "python_validation"}
)

_IGNORED_NAMES = {".platform"}


def _is_link_or_reparse(path: Path) -> bool:
    if path.is_symlink():
        return True
    if bool(getattr(os.path, "isjunction", lambda _p: False)(path)):
        return True
    try:
        st = path.lstat()
    except OSError:
        return False
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & reparse_flag)


def _check_regular_entry(path: Path) -> os.stat_result:
    if _is_link_or_reparse(path):
        raise ValueError(
            f"Symlinked or junctioned Power BI artifact is not allowed: {path.name}"
        )
    st = path.lstat()
    if not (stat.S_ISREG(st.st_mode) or stat.S_ISDIR(st.st_mode)):
        raise ValueError(f"Non-regular Power BI artifact is not allowed: {path.name}")
    return st


def _ensure_contained(path: Path, root: Path, *, allow_root: bool = False) -> Path:
    root_resolved = root.resolve()
    _check_regular_entry(root_resolved)
    matched_base: Path | None = None
    rel_parts: tuple[str, ...] = ()
    for base in (root, root_resolved):
        try:
            rel_parts = path.relative_to(base).parts
            matched_base = base
            break
        except ValueError:
            continue
    if matched_base is not None:
        current = matched_base
        for part in rel_parts:
            current = current / part
            _check_regular_entry(current)
    else:
        _check_regular_entry(path)
    resolved = path.resolve()
    if allow_root:
        if resolved != root_resolved and root_resolved not in resolved.parents:
            raise ValueError(f"Power BI artifact escapes project root: {path.name}")
    elif resolved == root_resolved or root_resolved not in resolved.parents:
        raise ValueError(f"Power BI artifact escapes project root: {path.name}")
    return resolved


def _is_contained_dir(path: Path, root: Path, *, allow_root: bool = False) -> bool:
    if not _is_link_or_reparse(path) and not path.exists():
        return False
    safe = _ensure_contained(path, root, allow_root=allow_root)
    return stat.S_ISDIR(safe.lstat().st_mode)


def _is_contained_file(path: Path, root: Path) -> bool:
    if not _is_link_or_reparse(path) and not path.exists():
        return False
    safe = _ensure_contained(path, root)
    return stat.S_ISREG(safe.lstat().st_mode)


def _iter_contained_entries(directory: Path, root: Path) -> list[Path]:
    safe_dir = _ensure_contained(directory, root, allow_root=True)
    items: list[Path] = []
    with os.scandir(safe_dir) as scan:
        for entry in scan:
            entry_path = Path(entry.path)
            _ensure_contained(entry_path, root)
            items.append(entry_path)
    items.sort(key=lambda item: item.name)
    return items


def _walk_contained_files(directory: Path, root: Path) -> list[Path]:
    safe_dir = _ensure_contained(directory, root, allow_root=True)
    files: list[Path] = []
    pending: list[Path] = [safe_dir]
    while pending:
        current = pending.pop()
        with os.scandir(current) as scan:
            for entry in scan:
                entry_path = Path(entry.path)
                safe_entry = _ensure_contained(entry_path, root)
                st = safe_entry.lstat()
                if stat.S_ISDIR(st.st_mode):
                    pending.append(safe_entry)
                elif stat.S_ISREG(st.st_mode):
                    files.append(safe_entry)
    files.sort()
    return files


def _read_contained_bytes(path: Path, root: Path) -> bytes:
    safe = _ensure_contained(path, root)
    st = _check_regular_entry(safe)
    if not stat.S_ISREG(st.st_mode):
        raise ValueError(f"Expected regular file inside project root: {path.name}")
    return safe.read_bytes()


def _read_contained_text(path: Path, root: Path, *, errors: str = "strict") -> str:
    safe = _ensure_contained(path, root)
    st = _check_regular_entry(safe)
    if not stat.S_ISREG(st.st_mode):
        raise ValueError(f"Expected regular file inside project root: {path.name}")
    return safe.read_text(encoding="utf-8-sig", errors=errors)


def _looks_like_pbixproj(path: Path) -> bool:
    if not _is_contained_dir(path, path, allow_root=True):
        return False
    return _is_contained_file(path / ".pbixproj.json", path) or (
        _is_contained_dir(path / "Model", path) and _is_contained_dir(path / "Report", path)
    )


def _compute_folder_hash(root: Path) -> str:
    root_resolved = root.resolve()
    digest = hashlib.sha256()
    files = _walk_contained_files(root_resolved, root_resolved)
    for path in files:
        if path.name in _IGNORED_NAMES:
            continue
        safe = _ensure_contained(path, root_resolved)
        rel = safe.relative_to(root_resolved).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        with safe.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        digest.update(b"\0")
    return digest.hexdigest()


def _sanitize_path(source_path: Path, workspace_root: Path | None) -> str:
    root = (workspace_root or Path.cwd()).resolve()
    try:
        relative = source_path.resolve().relative_to(root)
        candidate = relative.as_posix()
    except ValueError:
        candidate = source_path.name
    if not candidate or candidate == ".":
        candidate = source_path.name
    return sanitize_relative_path(candidate)


def _json_loads(text: str, source_label: str) -> Any:
    stripped = text.strip()
    if not stripped:
        return {}
    try:
        return json.loads(stripped)
    except json.JSONDecodeError as exc:
        raise ValueError(f"Invalid JSON in {source_label}: {exc.msg}") from exc


def _read_json_file(path: Path, root: Path | None = None) -> Any:
    if root is not None:
        return _json_loads(_read_contained_text(path, root), str(path.name))
    _check_regular_entry(path)
    return _json_loads(path.read_text(encoding="utf-8-sig"), str(path.name))


def _data_type_hint(tmdl_type: str) -> str:
    return _TMDL_TYPE_HINTS.get(tmdl_type.strip().lower(), "unknown")


def _as_jsonable(obj: Any) -> Any:
    try:
        json.dumps(obj)
        return obj
    except (TypeError, ValueError):
        return str(obj)


def _pbir_filter_items(data: Any) -> list[Any]:
    if not isinstance(data, dict):
        return []
    config = data.get("filterConfig")
    if isinstance(config, dict):
        items = config.get("filters")
        if isinstance(items, list):
            return list(items)
    legacy = data.get("filters")
    return list(legacy) if isinstance(legacy, list) else []


def _pbir_source_entity(expression: Any) -> str | None:
    if not isinstance(expression, dict) or set(expression) != {"SourceRef"}:
        return None
    source = expression["SourceRef"]
    if not isinstance(source, dict) or set(source) != {"Entity"}:
        return None
    entity = source["Entity"]
    return entity if isinstance(entity, str) and entity else None


def _pbir_group_ref(expression: Any) -> tuple[str, str, tuple[str, ...]]:
    if not isinstance(expression, dict) or set(expression) != {
        "Expression",
        "Property",
        "GroupedColumns",
    }:
        raise ValueError("Unsupported PBIR projection: GroupRef shape")
    entity = _pbir_source_entity(expression["Expression"])
    target = expression["Property"]
    grouped = expression["GroupedColumns"]
    if entity is None or not isinstance(target, str) or not target:
        raise ValueError("Unsupported PBIR projection: GroupRef identity")
    if not isinstance(grouped, list) or not grouped:
        raise ValueError("Unsupported PBIR projection: GroupRef grouped columns")
    dependencies: list[str] = []
    for item in grouped:
        column = item.get("Column") if isinstance(item, dict) and len(item) == 1 else None
        if (
            not isinstance(column, dict)
            or set(column) != {"Expression", "Property"}
            or _pbir_source_entity(column["Expression"]) != entity
        ):
            raise ValueError("Unsupported PBIR projection: GroupRef grouped column")
        name = column["Property"]
        if not isinstance(name, str) or not name or name == target or name in dependencies:
            raise ValueError("Unsupported PBIR projection: GroupRef grouped column")
        dependencies.append(name)
    return entity, target, tuple(dependencies)


_PBIR_AGGREGATES: dict[int, str] = {
    0: "sum",
    1: "avg",
    2: "count_distinct",
    3: "min",
    4: "max",
    5: "count",
}
_PBIR_NUMERIC_AGGREGATES: frozenset[str] = frozenset({"sum", "avg"})
_PBIR_NUMERIC_HINTS: frozenset[str] = frozenset({"integer", "decimal"})


def _pbir_aggregation(expression: Any) -> tuple[str, str, str]:
    if not isinstance(expression, dict) or set(expression) != {"Expression", "Function"}:
        raise ValueError("Unsupported PBIR projection: Aggregation shape")
    function = expression["Function"]
    operation = _PBIR_AGGREGATES.get(function) if type(function) is int else None
    argument = expression["Expression"]
    column = argument.get("Column") if isinstance(argument, dict) and len(argument) == 1 else None
    if operation is None or not isinstance(column, dict) or set(column) != {"Expression", "Property"}:
        raise ValueError("Unsupported PBIR projection: Aggregation function or argument")
    entity = _pbir_source_entity(column["Expression"])
    name = column["Property"]
    if entity is None or not isinstance(name, str) or not name:
        raise ValueError("Unsupported PBIR projection identity")
    return entity, name, operation


def _pbir_hierarchy_level(expression: Any) -> tuple[str, ...]:
    if not isinstance(expression, dict) or set(expression) != {"Expression", "Level"}:
        raise ValueError("Unsupported PBIR projection: HierarchyLevel shape")
    source = expression["Expression"]
    hierarchy = source.get("Hierarchy") if isinstance(source, dict) and len(source) == 1 else None
    if not isinstance(hierarchy, dict) or set(hierarchy) != {"Expression", "Hierarchy"}:
        raise ValueError("Unsupported PBIR projection: HierarchyLevel source")
    name = hierarchy["Hierarchy"]
    level = expression["Level"]
    if not isinstance(name, str) or not name or not isinstance(level, str) or not level:
        raise ValueError("Unsupported PBIR projection identity")
    owner = hierarchy["Expression"]
    entity = _pbir_source_entity(owner)
    if entity is not None:
        return entity, name, level
    variation = (
        owner.get("PropertyVariationSource") if isinstance(owner, dict) and len(owner) == 1 else None
    )
    if not isinstance(variation, dict) or set(variation) != {"Expression", "Name", "Property"}:
        raise ValueError("Unsupported PBIR projection identity")
    entity = _pbir_source_entity(variation["Expression"])
    variation_name = variation["Name"]
    column = variation["Property"]
    if (
        entity is None
        or not isinstance(variation_name, str)
        or not variation_name
        or not isinstance(column, str)
        or not column
    ):
        raise ValueError("Unsupported PBIR projection identity")
    return entity, column, variation_name, name, level


def _pbir_hierarchy_columns(
    nodes: Iterable[SourceNode],
) -> dict[tuple[str, str, str], str | None]:
    resolved: dict[tuple[str, str, str], str | None] = {}
    for table in nodes:
        if table.origin_tag != "table":
            continue
        for hierarchy in table.children:
            if hierarchy.origin_tag != "hierarchy":
                continue
            levels = hierarchy.attributes.get("levels")
            columns = hierarchy.attributes.get("level_columns")
            if not isinstance(levels, list) or not isinstance(columns, list):
                continue
            if len(levels) != len(columns):
                continue
            for level, column in zip(levels, columns, strict=True):
                if not isinstance(level, str):
                    continue
                key = (table.name, hierarchy.name, level)
                valid = isinstance(column, str) and bool(column) and key not in resolved
                resolved[key] = column if valid else None
    return resolved


def _pbir_auto_date_levels(
    nodes: Iterable[SourceNode],
) -> dict[tuple[str, ...], tuple[str, str, str] | None]:
    nodes = list(nodes)
    tables: dict[str, list[SourceNode]] = {}
    relationships: dict[str, list[SourceNode]] = {}
    for node in nodes:
        if node.origin_tag == "table":
            tables.setdefault(node.name, []).append(node)
        elif node.origin_tag == "relationship":
            relationships.setdefault(node.name, []).append(node)
    levels = _pbir_hierarchy_columns(nodes)

    def only(items: list[SourceNode] | None) -> SourceNode | None:
        return items[0] if items is not None and len(items) == 1 else None

    def children(table: SourceNode, tags: set[str], name: str | None = None) -> list[SourceNode]:
        return [
            child
            for child in table.children
            if child.origin_tag in tags and (name is None or child.name == name)
        ]

    def local_date_table(fact: str, column: str, name: str, date: str) -> SourceNode | None:
        table = only(tables.get(name))
        if table is None:
            return None
        marks = children(table, {"annotation"}, "__PBI_LocalDateTable")
        partitions = children(table, {"partition"})
        dates = children(table, {"column"}, date)
        quoted = "'" + fact.replace("'", "''") + "'"
        calendar = (
            f"Calendar(Date(Year(MIN({quoted}[{column}])), 1, 1), "
            f"Date(Year(MAX({quoted}[{column}])), 12, 31))"
        )
        if (
            len(marks) != 1
            or str(marks[0].attributes.get("value", "")).strip().lower() != "true"
            or len(partitions) != 1
            or str(partitions[0].attributes.get("source_kind", "")).lower() != "calculated"
            or " ".join(str(partitions[0].attributes.get("source_expression", "")).split())
            != calendar
            or len(dates) != 1
            or dates[0].attributes.get("data_type_hint") != "datetime"
        ):
            return None
        return table

    def resolve(fact: str, column: SourceNode, variation: Any, hierarchy: str, level: str):
        if not isinstance(variation, dict):
            return None
        relationship = only(relationships.get(str(variation.get("relationship") or "")))
        default = variation.get("default_hierarchy")
        if relationship is None or not isinstance(default, str):
            return None
        local, default_hierarchy = _split_property_ref(default)
        attributes = relationship.attributes
        payload = relationship.raw_payload if isinstance(relationship.raw_payload, dict) else {}
        properties = payload.get("properties")
        targets = attributes.get("to_columns")
        if (
            default_hierarchy != hierarchy
            or attributes.get("from_table") != fact
            or attributes.get("from_columns") != [column.name]
            or attributes.get("to_table") != local
            or not isinstance(targets, list)
            or len(targets) != 1
            or attributes.get("is_active") is not True
            or attributes.get("cross_filter") not in {"single", "oneDirection"}
            or attributes.get("cardinality") not in {"", "many_to_one"}
            or not isinstance(properties, dict)
            or properties.get("joinOnDateBehavior") != "datePartOnly"
            or column.attributes.get("data_type_hint") not in {"datetime", "date"}
        ):
            return None
        date = str(targets[0])
        table = local_date_table(fact, column.name, local, date)
        target = levels.get((local, hierarchy, level))
        if table is None or target is None or len(children(table, {"column", "calculated_column"}, target)) != 1:
            return None
        return local, target, date

    resolved: dict[tuple[str, ...], tuple[str, str, str] | None] = {}
    for table in nodes:
        if table.origin_tag != "table":
            continue
        for column in children(table, {"column", "calculated_column"}):
            variations = column.attributes.get("variations")
            if not isinstance(variations, list):
                continue
            names = [item.get("name") for item in variations if isinstance(item, dict)]
            for variation in variations:
                name = variation.get("name") if isinstance(variation, dict) else None
                default = variation.get("default_hierarchy") if isinstance(variation, dict) else None
                if not isinstance(name, str) or not isinstance(default, str):
                    continue
                local, hierarchy = _split_property_ref(default)
                for (owner, candidate, level), target in levels.items():
                    if owner != local or candidate != hierarchy or target is None:
                        continue
                    key = (table.name, column.name, name, hierarchy, level)
                    unique = names.count(name) == 1 and key not in resolved
                    resolved[key] = (
                        resolve(table.name, column, variation, hierarchy, level) if unique else None
                    )
    return resolved


def _pbir_projection_config(data: dict[str, Any]) -> dict[str, Any] | None:
    visual = data.get("visual")
    if not isinstance(visual, dict):
        return None
    query = visual.get("query", {})
    state = query.get("queryState") if isinstance(query, dict) else None
    if not isinstance(state, dict) or not state:
        return None
    projections: dict[str, list[dict[str, str]]] = {}
    for role, bucket in state.items():
        items = bucket.get("projections") if isinstance(bucket, dict) else None
        if not isinstance(items, list):
            raise ValueError("Unsupported PBIR projection bucket")
        normalized = []
        for item in items:
            field = item.get("field") if isinstance(item, dict) else None
            if not isinstance(field, dict) or len(field) != 1:
                raise ValueError("Unsupported PBIR projection field")
            kind = next(iter(field))
            expression = field[kind]
            operation = None
            level = ""
            if kind == "GroupRef":
                entity, name, _dependencies = _pbir_group_ref(expression)
            elif kind == "Aggregation":
                entity, name, operation = _pbir_aggregation(expression)
            elif kind == "HierarchyLevel":
                key = _pbir_hierarchy_level(expression)
                entity, name, level = key[0], key[1], key[-1]
            elif kind not in {"Column", "Measure"} or not isinstance(expression, dict):
                raise ValueError(
                    "Unsupported PBIR projection expression; requires Column, Measure, "
                    "GroupRef, Aggregation or HierarchyLevel"
                )
            else:
                if set(expression) != {"Expression", "Property"}:
                    raise ValueError("Unsupported PBIR projection identity")
                entity = _pbir_source_entity(expression["Expression"])
                name = expression.get("Property")
            if not isinstance(entity, str) or not entity or not isinstance(name, str) or not name:
                raise ValueError("Unsupported PBIR projection identity")
            table = entity.replace("'", "''")
            reference: dict[str, str] = {"queryRef": f"'{table}'[{name}]"}
            if kind == "HierarchyLevel":
                reference["hierarchy_level"] = level
            if operation is not None:
                reference["aggregation"] = operation
            normalized.append(reference)
        projections[role] = normalized
    return {
        "singleVisual": {"visualType": visual.get("visualType", ""), "projections": projections}
    }


def _pbir_field_tokens(
    identities: list[tuple[str, str]],
) -> dict[str, list[tuple[str, str]]]:
    tokens: dict[str, list[tuple[str, str]]] = {}
    for entity, name in identities:
        for token in {name, f"{entity}.{name}"}:
            tokens.setdefault(token, []).append((entity, name))
    return tokens


def _pbir_binding_token(
    entity: str,
    name: str,
    tokens: Mapping[str, list[tuple[str, str]]],
    shadows: set[str] | frozenset[str],
    *,
    qualify_shadowed: bool = False,
) -> str:
    qualified = f"{entity}.{name}"
    intended = [(entity, name)]
    if (
        (name in shadows and not qualify_shadowed)
        or qualified in shadows
        or tokens.get(qualified) != intended
    ):
        raise ValueError(
            "Unsupported PBIR projection: ambiguous or implicit measure column "
            "(ambiguous or shadowed field token)"
        )
    return name if name not in shadows and tokens.get(name) == intended else qualified


def _validate_pbir_projection_identities(root: SourceNode) -> None:
    nodes = []
    pending = [root]
    while pending:
        node = pending.pop()
        nodes.append(node)
        pending.extend(node.children)
    columns: dict[str, list[SourceNode]] = {}
    measures: dict[str, list[SourceNode]] = {}
    parameter_names = {node.name for node in nodes if node.origin_tag == "expression"}
    owners: dict[str, str] = {}
    for node in nodes:
        if node.origin_tag == "table":
            owners.update({child.node_id: node.name for child in node.children})
    for node in nodes:
        if node.origin_tag in {"column", "calculated_column"}:
            columns.setdefault(node.name, []).append(node)
        elif node.origin_tag == "measure":
            measures.setdefault(node.name, []).append(node)
    tokens = _pbir_field_tokens([
        (owners.get(node.node_id, ""), name)
        for name, matches in columns.items() for node in matches
    ])
    shadows = set(measures) | parameter_names | {
        name for name, matches in columns.items()
        if any(str(item.attributes.get("summarize_by", "")).lower()
               not in {"", "none", "donotsummarize"} for item in matches)
    }

    def declared_column(name: str, entity: str) -> SourceNode | None:
        matches = [item for item in columns.get(name, []) if owners.get(item.node_id) == entity]
        if (
            len(matches) != 1
            or name in measures
            or name in parameter_names
        ):
            return None
        _pbir_binding_token(entity, name, tokens, shadows)
        return matches[0]

    def plain(column: SourceNode) -> bool:
        summarize = str(column.attributes.get("summarize_by", "")).lower()
        return summarize in {"", "none", "donotsummarize"}

    hierarchy_columns = _pbir_hierarchy_columns(nodes)
    auto_dates = _pbir_auto_date_levels(nodes)

    for node in nodes:
        if node.kind is not NodeKind.VISUAL or not isinstance(node.raw_payload, dict):
            continue
        visual = node.raw_payload.get("visual", {})
        query = visual.get("query", {}) if isinstance(visual, dict) else {}
        state = query.get("queryState", {}) if isinstance(query, dict) else {}
        for bucket in state.values() if isinstance(state, dict) else ():
            for projection in bucket.get("projections", []):
                field = projection["field"]
                kind = next(iter(field))
                if kind == "Aggregation":
                    entity, name, operation = _pbir_aggregation(field[kind])
                elif kind == "HierarchyLevel":
                    key = _pbir_hierarchy_level(field[kind])
                    if len(key) == 5:
                        auto_date = auto_dates.get(key)
                        entity, name = auto_date[:2] if auto_date is not None else (key[0], "")
                    else:
                        entity, name = key[0], hierarchy_columns.get((key[0], key[1], key[2])) or ""
                else:
                    name = field[kind]["Property"]
                    entity = field[kind]["Expression"]["SourceRef"]["Entity"]
                if kind == "GroupRef":
                    dependencies = _pbir_group_ref(field[kind])[2]
                    target = declared_column(name, entity)
                    if (
                        target is None
                        or target.origin_tag != "calculated_column"
                        or not plain(target)
                        or any(declared_column(item, entity) is None for item in dependencies)
                    ):
                        raise ValueError(
                            "Unsupported PBIR projection: GroupRef target or grouped column "
                            "is not a declared grouping identity"
                        )
                elif kind == "Column":
                    matches = [item for item in columns.get(name, [])
                               if owners.get(item.node_id) == entity]
                    if len(matches) != 1 or not plain(matches[0]):
                        raise ValueError(
                            "Unsupported PBIR projection: ambiguous or implicit measure column"
                        )
                    _pbir_binding_token(entity, name, tokens, shadows)
                elif kind == "Aggregation":
                    matches = [item for item in columns.get(name, [])
                               if owners.get(item.node_id) == entity]
                    if len(matches) != 1 or (
                        operation in _PBIR_NUMERIC_AGGREGATES
                        and matches[0].attributes.get("data_type_hint") not in _PBIR_NUMERIC_HINTS
                    ):
                        raise ValueError(
                            "Unsupported PBIR projection: aggregation target is not a declared "
                            "column of a compatible type"
                        )
                    _pbir_binding_token(entity, name, tokens, shadows, qualify_shadowed=True)
                elif kind == "HierarchyLevel":
                    matches = [item for item in columns.get(name, [])
                               if owners.get(item.node_id) == entity]
                    if len(matches) != 1:
                        raise ValueError(
                            "Unsupported PBIR projection: HierarchyLevel has no declared "
                            "physical column"
                        )
                    _pbir_binding_token(entity, name, tokens, shadows, qualify_shadowed=True)
                elif kind == "Measure":
                    matches = measures.get(name, [])
                    if (len(matches) != 1 or owners.get(matches[0].node_id) != entity
                            or any(not plain(item) for item in columns.get(name, []))):
                        raise ValueError("Unsupported PBIR projection: missing or ambiguous measure")
                else:
                    raise ValueError("Unsupported PBIR projection expression")


def _pbir_visual_title(data: dict[str, Any]) -> str:
    value: Any = data.get("visual", {})
    for key in ("visualContainerObjects", "title"):
        value = value.get(key, {}) if isinstance(value, dict) else {}
    if not isinstance(value, list) or not value:
        return ""
    value = value[0]
    for key in ("properties", "text", "expr", "Literal", "Value"):
        value = value.get(key, {}) if isinstance(value, dict) else {}
    if isinstance(value, str) and value.startswith("'") and value.endswith("'"):
        return value[1:-1].replace("''", "'")
    return ""


def _pbir_filter_node(
    *,
    report_name: str,
    scope_parts: tuple[str, ...],
    index: int,
    payload: Any,
) -> SourceNode:
    if isinstance(payload, dict):
        display = payload.get("displayName") or payload.get("name")
        name = str(display) if display else f"filter_{index}"
    else:
        name = f"filter_{index}"
    return SourceNode(
        node_id=stable_node_id(
            _PBI_ORIGIN, "report", report_name, *scope_parts, "filter", str(index)
        ),
        kind=NodeKind.FILTER,
        origin_kind=_PBI_ORIGIN,
        origin_tag="filter",
        name=name,
        raw_payload=_as_jsonable(payload),
    )


class PowerBIImporter:

    def __init__(
        self,
        source_path: str | Path,
        workspace_root: str | Path | None = None,
        *,
        max_archive_files: int = _MAX_PBIT_ARCHIVE_FILES,
        max_expanded_bytes: int = _MAX_PBIT_EXPANDED_BYTES,
    ) -> None:
        if max_archive_files <= 0 or max_expanded_bytes <= 0:
            raise ValueError("Archive budgets must be positive")
        raw_path = Path(source_path)
        if _is_link_or_reparse(raw_path):
            raise ValueError(
                f"Symlinked or junctioned Power BI artifact is not allowed: {raw_path.name}"
            )
        if not raw_path.exists():
            raise FileNotFoundError(f"Source artifact not found: {source_path}")
        _check_regular_entry(raw_path)
        path = raw_path.resolve()
        self.source_path = path
        self.workspace_root = Path(workspace_root).resolve() if workspace_root else None
        self.max_archive_files = max_archive_files
        self.max_expanded_bytes = max_expanded_bytes
        self._project_root: Path | None = None

    def _active_root(self, fallback: Path) -> Path:
        return self._project_root if self._project_root is not None else fallback.resolve()

    def import_ast(self) -> SourceAST:
        if self.source_path.is_file() and self.source_path.suffix.lower() == _PBIX_EXT:
            from core.importers.powerbi.pbix_partial import import_pbix_with_security

            return import_pbix_with_security(self)[0]
        if self.source_path.is_file() and self.source_path.suffix.lower() == _PBIT_EXT:
            return self._import_pbit()
        if _looks_like_pbixproj(self.source_path):
            return self._import_pbixproj()
        return self._import_pbip()

    def _import_pbip(self) -> SourceAST:
        root = self._resolve_pbip_root()
        self._project_root = root
        file_hash = _compute_folder_hash(root)
        semantic_dir, report_dir = self._locate_pbip_parts(root)
        artifact_path = self._relative_artifact_path(root)
        provenance = ProvenanceRecord(
            artifact_path=artifact_path,
            artifact_hash=file_hash,
            origin=_PBI_ORIGIN.value,
        )

        children: list[SourceNode] = []

        if semantic_dir is not None:
            children.append(self._parse_semantic_model(semantic_dir))
        if report_dir is not None:
            children.append(self._parse_report(report_dir))

        counter = 0
        for entry in _iter_contained_entries(root, root) if _is_contained_dir(root, root, allow_root=True) else []:
            if (
                _is_contained_file(entry, root)
                and entry.name not in _IGNORED_NAMES
                and entry.suffix.lower() != _PBIP_EXT
            ):
                counter += 1
                children.append(
                    self._unknown_node(("pbip", "root", entry.name, str(counter)), entry)
                )

        name = root.name if root.is_dir() else root.stem
        doc_node = SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbip", name),
            kind=NodeKind.DOCUMENT,
            origin_kind=_PBI_ORIGIN,
            origin_tag="pbip",
            name=name,
            attributes={"format": "pbip"},
            children=tuple(children),
        )
        doc = SourceAST(
            schema_version=SCHEMA_VERSION,
            origin_kind=_PBI_ORIGIN,
            root=doc_node,
            provenance=provenance,
            metadata={"source_name": name},
        )
        return self._finalize_doc(doc)

    def _finalize_doc(self, doc: SourceAST) -> SourceAST:
        _validate_pbir_projection_identities(doc.root)
        findings: list = []
        safe_root = _sanitize_tree(doc.root, findings=findings, source_prefix=doc.root.name)
        safe_metadata, _metadata_report = sanitize_json_value(
            dict(doc.metadata), source="metadata"
        )
        sanitized = SourceAST(
            schema_version=doc.schema_version,
            origin_kind=doc.origin_kind,
            root=safe_root,
            provenance=doc.provenance,
            metadata=safe_metadata,
        )
        provenance = doc.provenance.model_dump() if doc.provenance is not None else None
        entries = diagnose_sources(sanitized.root)
        for entry in entries:
            entry["provenance"] = provenance
        safe_entries, _source_report = sanitize_json_value(
            entries, source="metadata.data_sources"
        )
        sanitized.metadata["data_sources"] = safe_entries
        sanitized.validate()
        return sanitized

    def _import_pbixproj(self) -> SourceAST:
        root = self.source_path
        self._project_root = root
        provenance = ProvenanceRecord(
            artifact_path=self._relative_artifact_path(root),
            artifact_hash=_compute_folder_hash(root),
            origin=_PBI_ORIGIN.value,
        )
        children: list[SourceNode] = []
        model_dir = root / "Model"
        report_dir = root / "Report"
        if _is_contained_dir(model_dir, root):
            children.append(self._parse_semantic_model(model_dir))
        if _is_contained_dir(report_dir, root):
            children.append(self._parse_report(report_dir))

        counter = 0
        root_files: list[str] = []
        root_directories: list[str] = []
        for entry in _iter_contained_entries(root, root):
            if entry.name in {"Model", "Report"} or entry.name in _IGNORED_NAMES:
                continue
            counter += 1
            if _is_contained_file(entry, root):
                root_files.append(entry.name)
                children.append(self._unknown_node(("pbixproj", entry.name, str(counter)), entry))
            elif _is_contained_dir(entry, root):
                root_directories.append(entry.name)
                children.append(
                    self._unknown_directory_node(("pbixproj", entry.name, str(counter)), entry)
                )

        name = root.name
        doc = SourceAST(
            schema_version=SCHEMA_VERSION,
            origin_kind=_PBI_ORIGIN,
            root=SourceNode(
                node_id=stable_node_id(_PBI_ORIGIN, "pbixproj", name),
                kind=NodeKind.DOCUMENT,
                origin_kind=_PBI_ORIGIN,
                origin_tag="pbixproj",
                name=name,
                attributes={"format": "pbixproj"},
                children=tuple(children),
            ),
            provenance=provenance,
            metadata={
                "source_name": name,
                "format": "pbixproj",
                "root_files": root_files,
                "root_directories": root_directories,
            },
        )
        return self._finalize_doc(doc)

    def pbip_model_cache(self) -> Path | None:
        path = self.source_path
        if (path.is_file() and path.suffix.lower() != _PBIP_EXT) or _looks_like_pbixproj(path):
            return None
        root = self._resolve_pbip_root()
        semantic_dir, _ = self._locate_pbip_parts(root)
        if semantic_dir is None:
            return None
        cache = semantic_dir / ".pbi" / "cache.abf"
        return _ensure_contained(cache, root) if _is_contained_file(cache, root) else None

    def _resolve_pbip_root(self) -> Path:
        path = self.source_path
        if path.is_file() and path.suffix.lower() == _PBIP_EXT:
            _check_regular_entry(path.parent)
            return path.parent.resolve()
        if path.is_dir():
            pbip_entries = [
                entry
                for entry in _iter_contained_entries(path, path)
                if _is_contained_file(entry, path) and entry.suffix.lower() == _PBIP_EXT
            ]
            if not pbip_entries:
                raise ValueError(
                    f"Directory {path} is not a PBIP project: no .pbip entry file found"
                )
            return path
        raise ValueError(
            f"Unsupported PBIP source: {path}. Expected a .pbip file or project folder."
        )

    def _resolve_pbip_entry(self, root: Path) -> Path:
        if self.source_path.is_file() and self.source_path.suffix.lower() == _PBIP_EXT:
            return _ensure_contained(self.source_path, root)
        pbip_entries = [
            entry
            for entry in _iter_contained_entries(root, root)
            if _is_contained_file(entry, root) and entry.suffix.lower() == _PBIP_EXT
        ]
        if not pbip_entries:
            raise ValueError(
                f"Directory {root} is not a PBIP project: no .pbip entry file found"
            )
        if len(pbip_entries) > 1:
            raise ValueError(
                f"Ambiguous PBIP project in {root}: multiple .pbip entry files found"
            )
        return pbip_entries[0]

    @staticmethod
    def _resolve_contained_part(root: Path, base: Path, relative_ref: str, label: str) -> Path:
        cleaned = relative_ref.strip()
        if not cleaned:
            raise ValueError(f"Unresolved PBIP {label} reference: empty path")
        normalized_ref = cleaned.replace("\\", "/")
        if (
            normalized_ref.startswith("/")
            or Path(normalized_ref).is_absolute()
            or (len(normalized_ref) >= 2 and normalized_ref[1] == ":")
        ):
            raise ValueError(f"PBIP {label} reference escapes project root: {relative_ref!r}")
        root_resolved = root.resolve()
        current = _ensure_contained(base, root_resolved, allow_root=True)
        for segment in normalized_ref.split("/"):
            if not segment or segment == ".":
                continue
            if segment == "..":
                if current == root_resolved:
                    raise ValueError(
                        f"PBIP {label} reference escapes project root: {relative_ref!r}"
                    )
                current = current.parent
            else:
                current = current / segment
                if _is_link_or_reparse(current):
                    raise ValueError(
                        f"Symlinked or junctioned PBIP {label} reference is not allowed: {relative_ref!r}"
                    )
        if current == root_resolved or root_resolved not in current.parents:
            raise ValueError(f"PBIP {label} reference escapes project root: {relative_ref!r}")
        if not _is_contained_dir(current, root_resolved):
            raise ValueError(f"Unresolved PBIP {label} reference: {relative_ref!r}")
        return _ensure_contained(current, root_resolved)

    def _locate_pbip_parts(self, root: Path) -> tuple[Path | None, Path | None]:
        entry_path = self._resolve_pbip_entry(root)
        entry_data = _read_json_file(entry_path, root)
        report_dir: Path | None = None
        semantic_dir: Path | None = None

        if isinstance(entry_data, dict) and "artifacts" in entry_data:
            artifacts = entry_data.get("artifacts")
            if not isinstance(artifacts, list):
                raise ValueError("Invalid PBIP manifest: artifacts must be a list")
            report_refs: list[str] = []
            for artifact in artifacts:
                if not isinstance(artifact, dict):
                    continue
                report_entry = artifact.get("report")
                if isinstance(report_entry, dict) and "path" in report_entry:
                    raw_path = report_entry.get("path")
                    if not isinstance(raw_path, str):
                        raise ValueError("Invalid PBIP manifest: report.path must be a string")
                    report_refs.append(raw_path)
            if len(report_refs) > 1:
                raise ValueError("Ambiguous PBIP manifest: multiple report references declared")
            if len(report_refs) == 1:
                report_dir = self._resolve_contained_part(root, root, report_refs[0], "report")

        root_entries = _iter_contained_entries(root, root)
        sibling_reports = [
            entry
            for entry in root_entries
            if _is_contained_dir(entry, root) and entry.name.lower().endswith(".report")
        ]
        sibling_models = [
            entry
            for entry in root_entries
            if _is_contained_dir(entry, root) and entry.name.lower().endswith(".semanticmodel")
        ]

        if report_dir is None:
            if len(sibling_reports) > 1:
                raise ValueError("Ambiguous PBIP project: multiple .Report directories found")
            if len(sibling_reports) == 1:
                report_dir = _ensure_contained(sibling_reports[0], root)

        if report_dir is not None:
            pbir_path = report_dir / "definition.pbir"
            if _is_contained_file(pbir_path, root):
                pbir_data = _read_json_file(pbir_path, root)
                if isinstance(pbir_data, dict):
                    dataset_ref = pbir_data.get("datasetReference")
                    if isinstance(dataset_ref, dict):
                        by_path = dataset_ref.get("byPath")
                        if isinstance(by_path, dict) and "path" in by_path:
                            raw_model_path = by_path.get("path")
                            if not isinstance(raw_model_path, str):
                                raise ValueError(
                                    "Invalid definition.pbir: datasetReference.byPath.path must be a string"
                                )
                            semantic_dir = self._resolve_contained_part(
                                root, report_dir, raw_model_path, "semantic model"
                            )

        if semantic_dir is None:
            if len(sibling_models) > 1:
                raise ValueError("Ambiguous PBIP project: multiple .SemanticModel directories found")
            if len(sibling_models) == 1:
                semantic_dir = _ensure_contained(sibling_models[0], root)

        return semantic_dir, report_dir

    def _relative_artifact_path(self, root: Path) -> str:
        return _sanitize_path(root, self.workspace_root)

    def _parse_semantic_model(self, semantic_dir: Path) -> SourceNode:
        root = self._active_root(semantic_dir)
        semantic_dir = _ensure_contained(semantic_dir, root, allow_root=True)
        name = semantic_dir.name
        node_id = stable_node_id(_PBI_ORIGIN, "semantic_model", name)
        children: list[SourceNode] = []
        counter = 0
        model_format = "tmdl"

        definition = semantic_dir / "definition"
        if not _is_contained_dir(definition, root):
            definition = semantic_dir
        model_tmdl = definition / "model.tmdl"
        relationships_tmdl = definition / "relationships.tmdl"
        if _is_contained_file(model_tmdl, root):
            blocks = parse_tmdl(_read_contained_text(model_tmdl, root))
            model_block = next((b for b in blocks if b.keyword == "model"), None)
            children.extend(
                self._parse_model_tmdl(
                    model_tmdl,
                    model_block,
                    include_relationships=not _is_contained_file(relationships_tmdl, root),
                )
            )
        if _is_contained_file(relationships_tmdl, root):
            for block in parse_tmdl(_read_contained_text(relationships_tmdl, root)):
                if block.keyword == "relationship":
                    children.append(self._relationship_node(block))

        tom_model = next(
            (
                path
                for path in (definition / "database.json", definition / "model.bim")
                if _is_contained_file(path, root)
            ),
            None,
        )
        if tom_model is not None:
            children.extend(self._parse_tom_model_file(tom_model))
            model_format = "tom"

        tables_dir = definition / "tables"
        table_files: list[Path] = []
        if _is_contained_dir(tables_dir, root):
            table_files = [
                entry
                for entry in _iter_contained_entries(tables_dir, root)
                if _is_contained_file(entry, root) and entry.suffix.lower() == ".tmdl"
            ]
            for tmdl_file in table_files:
                children.append(self._parse_table_tmdl(tmdl_file))

        roles_dir = definition / "roles"
        role_files: list[Path] = []
        if _is_contained_dir(roles_dir, root):
            role_files = [
                entry
                for entry in _iter_contained_entries(roles_dir, root)
                if _is_contained_file(entry, root) and entry.suffix.lower() == ".tmdl"
            ]
            for tmdl_file in role_files:
                for block in parse_tmdl(_read_contained_text(tmdl_file, root)):
                    if block.keyword == "role":
                        children.append(self._role_node(block))

        if _is_contained_dir(definition, root, allow_root=True):
            mapped = {"model.tmdl", "relationships.tmdl", "database.json", "model.bim"}
            mapped |= {f"tables/{p.name}" for p in table_files}
            mapped |= {f"roles/{p.name}" for p in role_files}
            for f in _walk_contained_files(definition, root):
                if f.relative_to(definition).as_posix() not in mapped:
                    counter += 1
                    children.append(
                        self._unknown_node(("semantic_model", name, f.name, str(counter)), f)
                    )

        return SourceNode(
            node_id=node_id,
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="semantic_model",
            name=name,
            attributes={"format": model_format},
            children=tuple(children),
        )

    def _parse_tom_model_file(self, path: Path) -> list[SourceNode]:
        root = self._active_root(path.parent)
        data = _read_json_file(path, root)
        model = data.get("model", data) if isinstance(data, dict) else {}
        if not isinstance(model, dict):
            return []
        nodes: list[SourceNode] = []
        nodes.extend(
            self._pbit_table_node(table, idx) for idx, table in enumerate(model.get("tables", []))
        )
        nodes.extend(
            self._pbit_relationship_node(relationship, idx)
            for idx, relationship in enumerate(model.get("relationships", []))
        )
        nodes.extend(
            self._pbit_role_node(role, idx)
            for idx, role in enumerate(model.get("roles", []))
            if isinstance(role, dict)
        )
        nodes.extend(
            self._pbit_expression_node(expression, idx)
            for idx, expression in enumerate(model.get("expressions", []))
        )
        return nodes

    def _parse_model_tmdl(
        self,
        path: Path,
        model_block: TmdlBlock | None,
        *,
        include_relationships: bool = True,
    ) -> list[SourceNode]:
        nodes: list[SourceNode] = []
        if model_block is None:
            return nodes

        for child in model_block.children:
            if child.keyword == "relationship" and include_relationships:
                nodes.append(self._relationship_node(child))
            elif child.keyword == "expression":
                nodes.append(self._expression_node(child, ("model", model_block.name)))
            elif child.keyword == "annotation":
                nodes.append(self._annotation_node(child, ("model", model_block.name)))
            elif child.keyword in _DATA_SOURCE_KEYWORDS:
                nodes.append(self._data_source_block_node(child, ("model", model_block.name)))

        return nodes

    def _parse_table_tmdl(self, path: Path) -> SourceNode:
        root = self._active_root(path.parent)
        blocks = parse_tmdl(_read_contained_text(path, root))
        table_block = next((b for b in blocks if b.keyword == "table"), None)
        table_name = table_block.name if table_block else path.stem
        node_id = stable_node_id(_PBI_ORIGIN, "table", table_name)

        children: list[SourceNode] = []
        if table_block is not None:
            idx = 0
            for child in table_block.children:
                if child.keyword in ("column", "calculatedColumn", "calculatedTableColumn"):
                    idx += 1
                    children.append(self._column_node(table_name, child, idx))
                elif child.keyword == "measure":
                    idx += 1
                    children.append(self._measure_node(table_name, child, idx))
                elif child.keyword == "partition":
                    idx += 1
                    children.append(self._partition_node(table_name, child, idx))
                elif child.keyword == "hierarchy":
                    idx += 1
                    children.append(self._hierarchy_node(table_name, child, idx))
                elif child.keyword == "annotation" and child.name == _PARAMETER_ANNOTATION:
                    idx += 1
                    metadata = _decode_parameter_annotation(child.inline_expr)
                    children.append(
                        SourceNode(
                            node_id=stable_node_id(
                                _PBI_ORIGIN, "table", table_name, "parameter", str(idx)
                            ),
                            kind=NodeKind.PARAMETER,
                            origin_kind=_PBI_ORIGIN,
                            origin_tag="neutral_parameter",
                            name=str(metadata["name"]),
                            attributes=metadata,
                            raw_payload=_block_payload(child),
                        )
                    )
                elif child.keyword == "annotation":
                    idx += 1
                    children.append(
                        self._annotation_node(child, ("table", table_name), suffix=str(idx))
                    )
                else:
                    idx += 1
                    children.append(
                        self._raw_block_node(("table", table_name, child.keyword, str(idx)), child)
                    )

        attributes: dict[str, Any] = {"source_file": path.name}
        if any(child.origin_tag == "neutral_parameter" for child in children):
            attributes["neutral_parameter_table"] = True
        if table_block is not None and table_block.properties:
            attributes["table_properties"] = dict(table_block.properties)

        return SourceNode(
            node_id=node_id,
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="table",
            name=table_name,
            attributes=attributes,
            children=tuple(children),
        )

    def _column_node(self, table: str, block: TmdlBlock, idx: int) -> SourceNode:
        props = block.properties
        tmdl_type = props.get("dataType", "")
        attributes: dict[str, Any] = {
            "data_type_hint": _data_type_hint(tmdl_type),
            "tmdl_data_type": tmdl_type,
            "summarize_by": props.get("summarizeBy", ""),
            "source_column": props.get("sourceColumn", block.name),
        }
        if props.get("isHidden", "").lower() == "true" or block.child("isHidden") is not None:
            attributes["is_hidden"] = True
        if props.get("isKey", "").lower() == "true" or block.child("isKey") is not None:
            attributes["is_key"] = True
        variations = []
        for variation in block.children_of("variation"):
            relationship = [c.name for c in variation.children if c.keyword == "relationship:"]
            variations.append(
                {
                    "name": variation.name,
                    "relationship": relationship[0] if len(relationship) == 1 else None,
                    "default_hierarchy": variation.properties.get("defaultHierarchy"),
                }
            )
        if variations:
            attributes["variations"] = variations
        is_calc = block.keyword in ("calculatedColumn", "calculatedTableColumn") or bool(
            block.expression
        )
        kind = NodeKind.CALCULATION if is_calc else NodeKind.FIELD
        origin_tag = "calculated_column" if is_calc else "column"
        if is_calc and block.expression:
            attributes["expression"] = block.expression
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "table", table, origin_tag, block.name, str(idx)),
            kind=kind,
            origin_kind=_PBI_ORIGIN,
            origin_tag=origin_tag,
            name=block.name,
            attributes=attributes,
            raw_payload=_block_payload(block),
        )

    def _measure_node(self, table: str, block: TmdlBlock, idx: int) -> SourceNode:
        attributes: dict[str, Any] = {
            "expression": block.expression,
            "format_string": block.properties.get("formatString", ""),
            "display_folder": block.properties.get("displayFolder", ""),
        }
        if (
            block.properties.get("isHidden", "").lower() == "true"
            or block.child("isHidden") is not None
        ):
            attributes["is_hidden"] = True
        if "description" in block.properties:
            attributes["description"] = block.properties["description"]
        if any(
            child.keyword == "annotation"
            and child.name == _PARAMETER_MEASURE_ANNOTATION
            and child.inline_expr.strip().lower() == "true"
            for child in block.children
        ):
            attributes["neutral_parameter_measure"] = True
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "table", table, "measure", block.name, str(idx)),
            kind=NodeKind.CALCULATION,
            origin_kind=_PBI_ORIGIN,
            origin_tag="measure",
            name=block.name,
            attributes=attributes,
            raw_payload=_block_payload(block),
        )

    def _partition_node(self, table: str, block: TmdlBlock, idx: int) -> SourceNode:
        source_block = block.child("source")
        m_text = source_block.expression if source_block is not None else ""
        kind_token = block.inline_expr or ""
        diagnosis = classify_partition(
            name=block.name, table=table, source_kind=kind_token, m_text=m_text
        )
        attributes: dict[str, Any] = {
            "mode": block.properties.get("mode", ""),
            "source_kind": kind_token,
            "table": table,
            "source_expression": m_text,
            "source_connection_status": diagnosis["status"],
        }
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "table", table, "partition", block.name, str(idx)),
            kind=NodeKind.RELATIONSHIP,
            origin_kind=_PBI_ORIGIN,
            origin_tag="partition",
            name=block.name,
            attributes=attributes,
            raw_payload=_block_payload(block),
        )

    def _hierarchy_node(self, table: str, block: TmdlBlock, idx: int) -> SourceNode:
        level_blocks = [c for c in block.children if c.keyword == "level"]
        levels = [c.name for c in level_blocks]
        level_columns = []
        for level in level_blocks:
            mapped = [c.name for c in level.children if c.keyword == "column:"]
            level_columns.append(mapped[0] if len(mapped) == 1 and mapped[0] else None)
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "table", table, "hierarchy", block.name, str(idx)),
            kind=NodeKind.LAYOUT_ZONE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="hierarchy",
            name=block.name,
            attributes={"levels": levels, "level_columns": level_columns},
            raw_payload=_block_payload(block),
        )

    def _relationship_node(self, block: TmdlBlock) -> SourceNode:
        from_ref = block.properties.get("fromColumn", "")
        to_ref = block.properties.get("toColumn", "")
        if from_ref and to_ref:
            from_table, from_col = _split_property_ref(from_ref)
            to_table, to_col = _split_property_ref(to_ref)
            from_cols = [from_col] if from_col else []
            to_cols = [to_col] if to_col else []
            rel_name = block.properties.get("name") or block.name or f"{from_table}_{to_table}"
        else:
            from_cols, to_cols, from_table, to_table = _parse_relationship_signature(block.signature)
            rel_name = block.properties.get("name") or f"{from_table}_{to_table}"
        cardinality = _relationship_cardinality(block.properties)
        attributes: dict[str, Any] = {
            "from_table": from_table,
            "from_columns": from_cols,
            "to_table": to_table,
            "to_columns": to_cols,
            "cardinality": cardinality,
            "cross_filter": block.properties.get("crossFilteringBehavior", "single"),
            "is_active": block.properties.get("isActive", "true").lower() != "false",
            **_join_key_attributes(block.properties),
        }
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "relationship", rel_name),
            kind=NodeKind.RELATIONSHIP,
            origin_kind=_PBI_ORIGIN,
            origin_tag="relationship",
            name=rel_name,
            attributes=attributes,
            raw_payload=_block_payload(block),
        )

    def _role_node(self, block: TmdlBlock) -> SourceNode:
        permissions = [
            {
                "table": child.name,
                "filter_expression": child.expression,
            }
            for child in block.children
            if child.keyword == "tablePermission"
        ]
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "security_role", block.name),
            kind=NodeKind.FILTER,
            origin_kind=_PBI_ORIGIN,
            origin_tag="security_role",
            name=block.name,
            attributes={
                "model_permission": block.properties.get("modelPermission", ""),
                "table_permissions": permissions,
                "requires_manual_review": True,
            },
            raw_payload=_block_payload(block),
        )

    def _expression_node(self, block: TmdlBlock, owner: tuple[str, ...]) -> SourceNode:
        kind_token = block.properties.get("kind", "")
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *owner, "expression", block.name),
            kind=NodeKind.PARAMETER,
            origin_kind=_PBI_ORIGIN,
            origin_tag="expression",
            name=block.name,
            attributes={
                "expression": block.expression,
                "kind": kind_token,
            },
            raw_payload=_block_payload(block),
        )

    def _annotation_node(
        self, block: TmdlBlock, owner: tuple[str, ...], suffix: str = "1"
    ) -> SourceNode:
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *owner, "annotation", block.name, suffix),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag="annotation",
            name=block.name,
            attributes={"value": block.inline_expr},
            raw_payload=_block_payload(block),
        )

    def _data_source_block_node(self, block: TmdlBlock, owner: tuple[str, ...]) -> SourceNode:
        tag = {
            "structuredDataSource": "structured_data_source",
            "providerDataSource": "provider_data_source",
            "dataSource": "data_source",
        }.get(block.keyword, "data_source")
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *owner, block.keyword, block.name or "1"),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag=tag,
            name=block.name or block.keyword,
            attributes={"kind": block.keyword},
            raw_payload=_block_payload(block),
        )

    def _raw_block_node(self, path: tuple[str, ...], block: TmdlBlock) -> SourceNode:
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *path),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag=block.keyword or "block",
            name=block.name or block.keyword,
            attributes=dict(block.properties) if block.properties else {},
            raw_payload=_block_payload(block),
        )

    def _unknown_node(self, path: tuple[str, ...], file_path: Path) -> SourceNode:
        root = self._active_root(file_path.parent)
        safe = _ensure_contained(file_path, root)
        try:
            payload: Any = _read_json_file(safe, root)
        except (ValueError, OSError):
            payload = {"text": _read_contained_text(safe, root, errors="replace")}
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *path),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag="file",
            name=safe.name,
            attributes={"source_file": safe.name},
            raw_payload=(payload if isinstance(payload, dict) else {"value": _as_jsonable(payload)}),
        )

    def _unknown_directory_node(self, path: tuple[str, ...], directory: Path) -> SourceNode:
        root = self._active_root(directory)
        safe_dir = _ensure_contained(directory, root, allow_root=True)
        files = []
        for file_path in _walk_contained_files(safe_dir, root):
            raw = _read_contained_bytes(file_path, root)
            digest = hashlib.sha256(raw).hexdigest()
            files.append(
                {
                    "path": file_path.relative_to(safe_dir).as_posix(),
                    "size": len(raw),
                    "sha256": digest,
                }
            )
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, *path),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag="directory",
            name=safe_dir.name,
            attributes={"source_directory": safe_dir.name, "file_count": len(files)},
            raw_payload={"directory": safe_dir.name, "files": files},
        )

    def _parse_report(self, report_dir: Path) -> SourceNode:
        root = self._active_root(report_dir)
        report_dir = _ensure_contained(report_dir, root, allow_root=True)
        name = report_dir.name
        node_id = stable_node_id(_PBI_ORIGIN, "report", name)
        children: list[SourceNode] = []

        definition = report_dir / "definition"
        if not _is_contained_dir(definition, root):
            return self._parse_pbixproj_report(report_dir, name, node_id)
        report_json = definition / "report.json"
        has_report_json = _is_contained_file(report_json, root)
        report_data: dict[str, Any] = _read_json_file(report_json, root) if has_report_json else {}
        if has_report_json:
            children.append(
                SourceNode(
                    node_id=stable_node_id(_PBI_ORIGIN, "report", name, "config"),
                    kind=NodeKind.UNKNOWN,
                    origin_kind=_PBI_ORIGIN,
                    origin_tag="report_config",
                    name="report.json",
                    raw_payload=_as_jsonable(report_data),
                )
            )
            children.extend(
                _pbir_filter_node(
                    report_name=name, scope_parts=("report",), index=idx, payload=flt
                )
                for idx, flt in enumerate(_pbir_filter_items(report_data))
            )

        pages_dir = definition / "pages"
        if _is_contained_dir(pages_dir, root):
            children.extend(self._parse_pages(pages_dir, name))

        return SourceNode(
            node_id=node_id,
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="report",
            name=name,
            attributes={"format": "pbir"},
            children=tuple(children),
        )

    def _parse_pbixproj_report(self, report_dir: Path, name: str, node_id: str) -> SourceNode:
        root = self._active_root(report_dir)
        children: list[SourceNode] = []
        report_json = report_dir / "report.json"
        if _is_contained_file(report_json, root):
            children.append(
                SourceNode(
                    node_id=stable_node_id(_PBI_ORIGIN, "report", name, "config"),
                    kind=NodeKind.UNKNOWN,
                    origin_kind=_PBI_ORIGIN,
                    origin_tag="report_config",
                    name="report.json",
                    raw_payload=_as_jsonable(_read_json_file(report_json, root)),
                )
            )

        sections_dir = report_dir / "sections"
        for section_dir in (
            [p for p in _iter_contained_entries(sections_dir, root) if _is_contained_dir(p, root)]
            if _is_contained_dir(sections_dir, root)
            else []
        ):
            children.append(self._parse_pbixproj_section(section_dir, name))
        return SourceNode(
            node_id=node_id,
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="report",
            name=name,
            attributes={"format": "pbixproj_report"},
            children=tuple(children),
        )

    def _parse_pbixproj_section(self, section_dir: Path, report_name: str) -> SourceNode:
        root = self._active_root(section_dir)
        section_file = section_dir / "section.json"
        data = _read_json_file(section_file, root) if _is_contained_file(section_file, root) else {}
        page_name = data.get("displayName") or section_dir.name
        children: list[SourceNode] = []
        visuals_dir = section_dir / "visualContainers"
        for idx, visual_dir in (
            enumerate(
                p for p in _iter_contained_entries(visuals_dir, root) if _is_contained_dir(p, root)
            )
            if _is_contained_dir(visuals_dir, root)
            else []
        ):
            children.append(
                self._parse_pbixproj_visual(visual_dir, report_name, section_dir.name, idx)
            )

        filters_path = section_dir / "filters.json"
        filters_data: Any = None
        has_filters = _is_contained_file(filters_path, root)
        if has_filters:
            filters_data = _read_json_file(filters_path, root)
            if filters_data not in (None, [], {}):
                children.append(
                    SourceNode(
                        node_id=stable_node_id(
                            _PBI_ORIGIN, "report", report_name, "page", section_dir.name, "filters"
                        ),
                        kind=NodeKind.FILTER,
                        origin_kind=_PBI_ORIGIN,
                        origin_tag="filter",
                        name="filters.json",
                        raw_payload=_as_jsonable(filters_data),
                    )
                )
        raw_payload = dict(data) if isinstance(data, dict) else {"section": data}
        if has_filters:
            raw_payload["filters"] = filters_data
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "report", report_name, "page", section_dir.name),
            kind=NodeKind.PAGE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="page",
            name=page_name,
            attributes={
                "page_id": section_dir.name,
                "width": data.get("width") if isinstance(data, dict) else None,
                "height": data.get("height") if isinstance(data, dict) else None,
            },
            children=tuple(children),
            raw_payload=_as_jsonable(raw_payload),
        )

    def _parse_pbixproj_visual(
        self, visual_dir: Path, report_name: str, page_id: str, idx: int
    ) -> SourceNode:
        root = self._active_root(visual_dir)
        config_path = visual_dir / "config.json"
        config = _read_json_file(config_path, root) if _is_contained_file(config_path, root) else {}
        visual_type = ""
        if isinstance(config, dict):
            visual_type = str(config.get("singleVisual", {}).get("visualType", ""))
        payload: dict[str, Any] = {"config": config}
        for key, filename in (
            ("query", "query.json"),
            ("data_transforms", "dataTransforms.json"),
            ("filters", "filters.json"),
            ("visual_container", "visualContainer.json"),
        ):
            path = visual_dir / filename
            if _is_contained_file(path, root):
                payload[key] = _read_json_file(path, root)
        return SourceNode(
            node_id=stable_node_id(
                _PBI_ORIGIN, "report", report_name, "page", page_id, "visual", visual_dir.name
            ),
            kind=NodeKind.VISUAL,
            origin_kind=_PBI_ORIGIN,
            origin_tag="visual",
            name=visual_type or visual_dir.name,
            attributes={"visual_id": visual_dir.name, "visual_type": visual_type, "index": idx},
            raw_payload=_as_jsonable(payload),
        )

    def _parse_pages(self, pages_dir: Path, report_name: str) -> list[SourceNode]:
        root = self._active_root(pages_dir)
        nodes: list[SourceNode] = []
        pages_json = pages_dir / "pages.json"
        page_order: list[str] = []
        if _is_contained_file(pages_json, root):
            data = _read_json_file(pages_json, root)
            page_order = list(data.get("pageOrder", [])) if isinstance(data, dict) else []
            nodes.append(
                SourceNode(
                    node_id=stable_node_id(_PBI_ORIGIN, "report", report_name, "pages"),
                    kind=NodeKind.UNKNOWN,
                    origin_kind=_PBI_ORIGIN,
                    origin_tag="pages_metadata",
                    name="pages.json",
                    attributes={"page_order": page_order},
                    raw_payload=_as_jsonable(data),
                )
            )

        for page_dir in [
            p for p in _iter_contained_entries(pages_dir, root) if _is_contained_dir(p, root)
        ]:
            nodes.append(self._parse_page(page_dir, report_name))
        return nodes

    def _parse_page(self, page_dir: Path, report_name: str) -> SourceNode:
        root = self._active_root(page_dir)
        page_json = page_dir / "page.json"
        data: dict[str, Any] = _read_json_file(page_json, root) if _is_contained_file(page_json, root) else {}
        page_name = data.get("displayName") or page_dir.name
        node_id = stable_node_id(_PBI_ORIGIN, "report", report_name, "page", page_dir.name)
        children: list[SourceNode] = []

        visuals_dir = page_dir / "visuals"
        if _is_contained_dir(visuals_dir, root):
            for idx, vdir in enumerate(_iter_contained_entries(visuals_dir, root)):
                if _is_contained_dir(vdir, root):
                    children.append(self._parse_visual(vdir, report_name, page_dir.name, idx))

        for idx, flt in enumerate(_pbir_filter_items(data)):
            children.append(
                _pbir_filter_node(
                    report_name=report_name,
                    scope_parts=("page", page_dir.name),
                    index=idx,
                    payload=flt,
                )
            )

        return SourceNode(
            node_id=node_id,
            kind=NodeKind.PAGE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="page",
            name=page_name,
            attributes={
                "page_id": page_dir.name,
                "width": data.get("width"),
                "height": data.get("height"),
            },
            children=tuple(children),
            raw_payload=_as_jsonable(data) if data else None,
        )

    def _parse_visual(self, vdir: Path, report_name: str, page_id: str, idx: int) -> SourceNode:
        root = self._active_root(vdir)
        visual_json = vdir / "visual.json"
        data: dict[str, Any] = _read_json_file(visual_json, root) if _is_contained_file(visual_json, root) else {}
        projection_config = _pbir_projection_config(data)
        if projection_config is not None:
            data = {**data, "config": projection_config}
        visual_type = ""
        if isinstance(data.get("visual", {}), dict):
            visual_type = (
                data["visual"].get("visualType", "") if isinstance(data.get("visual"), dict) else ""
            )
        filter_children = tuple(
            _pbir_filter_node(
                report_name=report_name,
                scope_parts=("page", page_id, "visual", vdir.name),
                index=idx,
                payload=flt,
            )
            for idx, flt in enumerate(_pbir_filter_items(data))
        )
        return SourceNode(
            node_id=stable_node_id(
                _PBI_ORIGIN, "report", report_name, "page", page_id, "visual", vdir.name
            ),
            kind=NodeKind.VISUAL,
            origin_kind=_PBI_ORIGIN,
            origin_tag="visual",
            name=_pbir_visual_title(data) or visual_type or vdir.name,
            attributes={"visual_id": vdir.name, "visual_type": visual_type},
            raw_payload=_as_jsonable(data) if data else None,
            children=filter_children,
        )

    @staticmethod
    def _read_pbit_member(
        zf: zipfile.ZipFile, info: zipfile.ZipInfo, max_bytes: int
    ) -> bytes:
        if info.file_size > max_bytes:
            raise ValueError(f"PBIT archive member exceeds expanded size budget: {info.filename}")
        chunks: list[bytes] = []
        total = 0
        with zf.open(info) as handle:
            while True:
                chunk = handle.read(min(_PBIT_READ_CHUNK_BYTES, max_bytes - total + 1))
                if not chunk:
                    break
                total += len(chunk)
                if total > max_bytes:
                    raise ValueError(
                        f"PBIT archive member exceeds expanded size budget: {info.filename}"
                    )
                chunks.append(chunk)
        return b"".join(chunks)

    def _import_pbit(self) -> SourceAST:
        _check_regular_entry(self.source_path)
        file_bytes = self.source_path.read_bytes()
        provenance = ProvenanceRecord(
            artifact_path=_sanitize_path(self.source_path, self.workspace_root),
            artifact_hash=hashlib.sha256(file_bytes).hexdigest(),
            origin=_PBI_ORIGIN.value,
        )
        children: list[SourceNode] = []
        with zipfile.ZipFile(self.source_path) as zf:
            members = [info for info in zf.infolist() if not info.is_dir()]
            if len(members) > self.max_archive_files:
                raise ValueError("PBIT archive exceeds member count budget")
            declared_bytes = sum(info.file_size for info in members)
            if declared_bytes > self.max_expanded_bytes:
                raise ValueError("PBIT archive exceeds expanded size budget")
            infos_by_lower: dict[str, zipfile.ZipInfo] = {}
            for info in members:
                lower = info.filename.replace("\\", "/").lower()
                if lower in {"datamodelschema", "report/layout"} and lower in infos_by_lower:
                    raise ValueError(f"PBIT archive contains duplicate member: {info.filename}")
                infos_by_lower[lower] = info
            remaining_bytes = self.max_expanded_bytes
            schema_info = infos_by_lower.get("datamodelschema")
            layout_info = infos_by_lower.get("report/layout")
            if schema_info is not None:
                raw_schema = self._read_pbit_member(zf, schema_info, remaining_bytes)
                remaining_bytes -= len(raw_schema)
                children.append(self._parse_pbit_schema_bytes(raw_schema, schema_info.filename))
            if layout_info is not None:
                raw_layout = self._read_pbit_member(zf, layout_info, remaining_bytes)
                children.append(self._parse_pbit_layout_bytes(raw_layout, layout_info.filename))

        name = self.source_path.stem
        doc_node = SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit", name),
            kind=NodeKind.DOCUMENT,
            origin_kind=_PBI_ORIGIN,
            origin_tag="pbit",
            name=name,
            attributes={"format": "pbit"},
            children=tuple(children),
        )
        doc = SourceAST(
            schema_version=SCHEMA_VERSION,
            origin_kind=_PBI_ORIGIN,
            root=doc_node,
            provenance=provenance,
            metadata={"source_name": name},
        )
        return self._finalize_doc(doc)

    def _parse_pbit_schema(self, zf: zipfile.ZipFile, member: str) -> SourceNode:
        raw = self._read_pbit_member(zf, zf.getinfo(member), self.max_expanded_bytes)
        return self._parse_pbit_schema_bytes(raw, member)

    def _parse_pbit_schema_bytes(self, raw: bytes, member: str) -> SourceNode:
        data = _json_loads(raw.decode("utf-8-sig"), member)
        model = data.get("model", data) if isinstance(data, dict) else {}
        return self.tom_model_node(model)

    def tom_model_node(self, model: dict[str, Any]) -> SourceNode:
        children: list[SourceNode] = []

        for idx, tbl in enumerate(model.get("tables", []) if isinstance(model, dict) else []):
            children.append(self._pbit_table_node(tbl, idx))

        for idx, rel in enumerate(
            model.get("relationships", []) if isinstance(model, dict) else []
        ):
            children.append(self._pbit_relationship_node(rel, idx))

        for idx, role in enumerate(model.get("roles", []) if isinstance(model, dict) else []):
            if isinstance(role, dict):
                children.append(self._pbit_role_node(role, idx))

        for idx, expr in enumerate(model.get("expressions", []) if isinstance(model, dict) else []):
            children.append(self._pbit_expression_node(expr, idx))

        name = self.source_path.stem
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, self.source_path.suffix.lower()[1:], name, "data_model"),
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="data_model",
            name="DataModelSchema",
            attributes={"format": "tom"},
            children=tuple(children),
            raw_payload=_as_jsonable(model) if model else None,
        )

    def _parse_pbit_layout(self, zf: zipfile.ZipFile, member: str) -> SourceNode:
        raw = self._read_pbit_member(zf, zf.getinfo(member), self.max_expanded_bytes)
        return self._parse_pbit_layout_bytes(raw, member)

    def _parse_pbit_layout_bytes(self, raw: bytes, member: str) -> SourceNode:
        text, _encoding = _decode_layout_bytes(raw)
        data = _json_loads(text, member)
        children = _layout_pages(data, "pbit_section")
        name = self.source_path.stem
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit", name, "report_layout"),
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="report_layout",
            name="ReportLayout",
            attributes={"format": "layout"},
            children=tuple(children),
            raw_payload=_as_jsonable(data) if data else None,
        )

    def _pbit_table_node(self, tbl: dict[str, Any], idx: int) -> SourceNode:
        tname = tbl.get("name", f"table_{idx}")
        children: list[SourceNode] = []
        for cidx, col in enumerate(tbl.get("columns", [])):
            children.append(self._pbit_column_node(tname, col, cidx))
        for midx, meas in enumerate(tbl.get("measures", [])):
            children.append(self._pbit_measure_node(tname, meas, midx))
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit_table", tname),
            kind=NodeKind.DATASOURCE,
            origin_kind=_PBI_ORIGIN,
            origin_tag="table",
            name=tname,
            attributes={"source": "pbix" if self.source_path.suffix.lower() == _PBIX_EXT else "pbit"},
            children=tuple(children),
            raw_payload=_as_jsonable(tbl),
        )

    def _pbit_column_node(self, table: str, col: dict[str, Any], idx: int) -> SourceNode:
        cname = col.get("name", f"col_{idx}")
        tmdl_type = col.get("dataType", "")
        is_calc = bool(col.get("expression") or col.get("type") == "calculated")
        attributes: dict[str, Any] = {
            "data_type_hint": _data_type_hint(tmdl_type),
            "tmdl_data_type": tmdl_type,
            "summarize_by": col.get("summarizeBy", ""),
            "source_column": col.get("sourceColumn", cname),
        }
        if col.get("isKey"):
            attributes["is_key"] = True
        if col.get("isHidden"):
            attributes["is_hidden"] = True
        if self.source_path.suffix.lower() == _PBIX_EXT:
            attributes["source_column"] = cname
            if col.get("snapshotWholeDays"):
                attributes["snapshot_whole_days"] = True
            if is_calc:
                attributes["materialized_calculation"] = True
                is_calc = False
        kind = NodeKind.CALCULATION if is_calc else NodeKind.FIELD
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit_table", table, "column", cname),
            kind=kind,
            origin_kind=_PBI_ORIGIN,
            origin_tag="calculated_column" if is_calc else "column",
            name=cname,
            attributes=attributes,
            raw_payload=_as_jsonable(col),
        )

    def _pbit_measure_node(self, table: str, meas: dict[str, Any], idx: int) -> SourceNode:
        mname = meas.get("name", f"measure_{idx}")
        attributes: dict[str, Any] = {
            "expression": meas.get("expression", ""),
            "format_string": meas.get("formatString", ""),
        }
        if meas.get("isHidden"):
            attributes["is_hidden"] = True
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit_table", table, "measure", mname),
            kind=NodeKind.CALCULATION,
            origin_kind=_PBI_ORIGIN,
            origin_tag="measure",
            name=mname,
            attributes=attributes,
            raw_payload=_as_jsonable(meas),
        )

    def _pbit_relationship_node(self, rel: dict[str, Any], idx: int) -> SourceNode:
        from_table = rel.get("fromTable", "")
        to_table = rel.get("toTable", "")
        rel_name = rel.get("name", f"{from_table}_{to_table}_{idx}")
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit_relationship", rel_name),
            kind=NodeKind.RELATIONSHIP,
            origin_kind=_PBI_ORIGIN,
            origin_tag="relationship",
            name=rel_name,
            attributes={
                "from_table": from_table,
                "from_columns": [rel.get("fromColumn", "")],
                "to_table": to_table,
                "to_columns": [rel.get("toColumn", "")],
                "cardinality": _normalize_cardinality(_relationship_cardinality(rel)),
                "cross_filter": rel.get("crossFilteringBehavior", "single").lower()
                if isinstance(rel.get("crossFilteringBehavior"), str)
                else "single",
                "is_active": rel.get("isActive", True),
                **_join_key_attributes(rel),
            },
            raw_payload=_as_jsonable(rel),
        )

    def _pbit_role_node(self, role: dict[str, Any], idx: int) -> SourceNode:
        name = str(role.get("name") or f"role_{idx}")
        raw_permissions = role.get("tablePermissions", [])
        permissions = [
            {
                "table": str(permission.get("name") or ""),
                "filter_expression": str(permission.get("filterExpression") or ""),
            }
            for permission in raw_permissions
            if isinstance(permission, dict)
        ]
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "security_role", name),
            kind=NodeKind.FILTER,
            origin_kind=_PBI_ORIGIN,
            origin_tag="security_role",
            name=name,
            attributes={
                "model_permission": str(role.get("modelPermission") or ""),
                "table_permissions": permissions,
                "requires_manual_review": True,
            },
            raw_payload=_as_jsonable(role),
        )

    def _pbit_expression_node(self, expr: dict[str, Any], idx: int) -> SourceNode:
        ename = expr.get("name", f"expr_{idx}")
        return SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbit_expression", ename),
            kind=NodeKind.PARAMETER,
            origin_kind=_PBI_ORIGIN,
            origin_tag="expression",
            name=ename,
            attributes={
                "expression": expr.get("expression", ""),
                "kind": expr.get("kind", ""),
            },
            raw_payload=_as_jsonable(expr),
        )


def _decode_layout_bytes(data: bytes) -> tuple[str, str]:
    if data.startswith((b"\xff\xfe", b"\xfe\xff")):
        return data.decode("utf-16"), "utf-16-bom"
    if data.startswith(b"\xef\xbb\xbf"):
        return data.decode("utf-8-sig"), "utf-8-sig"
    head = data[:2048]
    nulls = head.count(0)
    if nulls * 8 > len(head) and head:
        even = sum(1 for i in range(0, len(head), 2) if head[i] == 0)
        if nulls - even >= even:
            return data.decode("utf-16-le"), "utf-16-le"
        return data.decode("utf-16-be"), "utf-16-be"
    return data.decode("utf-8"), "utf-8"


def _layout_pages(data: Any, prefix: str) -> list[SourceNode]:
    sections = data.get("sections", []) if isinstance(data, dict) else []
    return [_layout_section_node(prefix, sec, idx) for idx, sec in enumerate(sections)]


def _layout_section_node(prefix: str, sec: dict[str, Any], idx: int) -> SourceNode:
    sname = sec.get("displayName") or sec.get("name", f"section_{idx}")
    containers = sec.get("visualContainers", [])
    children = [
        _layout_visual_node(prefix, vc, idx, vidx)
        for vidx, vc in enumerate(containers if isinstance(containers, list) else [])
    ]
    return SourceNode(
        node_id=stable_node_id(_PBI_ORIGIN, prefix, str(idx), sname),
        kind=NodeKind.PAGE,
        origin_kind=_PBI_ORIGIN,
        origin_tag="page",
        name=sname,
        children=tuple(children),
        raw_payload=_as_jsonable(sec),
    )


def _visual_type_of(vc: dict[str, Any]) -> str:
    config = vc.get("config")
    if isinstance(config, str):
        try:
            config = json.loads(config)
        except json.JSONDecodeError:
            return ""
    single = config.get("singleVisual", {}) if isinstance(config, dict) else {}
    return str(single.get("visualType", "")) if isinstance(single, dict) else ""


def _layout_visual_node(prefix: str, vc: dict[str, Any], section_idx: int, vidx: int) -> SourceNode:
    config = vc.get("config") if isinstance(vc.get("config"), str) else ""
    vtype = _visual_type_of(vc)
    return SourceNode(
        node_id=stable_node_id(_PBI_ORIGIN, prefix, str(section_idx), "visual", str(vidx)),
        kind=NodeKind.VISUAL,
        origin_kind=_PBI_ORIGIN,
        origin_tag="visual",
        name=vtype or f"visual_{vidx}",
        attributes={"visual_type": vtype, "config": config} if config else {"visual_type": vtype},
        raw_payload=_as_jsonable(vc),
    )


def _block_payload(block: TmdlBlock) -> dict[str, Any]:
    return {
        "keyword": block.keyword,
        "name": block.name,
        "expression": block.expression,
        "properties": dict(block.properties),
        "children": [
            {
                "keyword": c.keyword,
                "name": c.name,
                "properties": dict(c.properties),
                "expression": c.expression,
            }
            for c in block.children
        ],
        "raw_text": block.raw_text,
    }


def _split_property_ref(ref: str) -> tuple[str, str]:
    text = ref.strip()
    if "." not in text:
        return "", ""
    table, column = text.rsplit(".", 1)
    table = table.strip()
    column = column.strip()
    if len(table) >= 2 and table[0] == table[-1] == "'":
        table = table[1:-1].replace("''", "'")
    if len(column) >= 2 and column[0] == column[-1] == "'":
        column = column[1:-1].replace("''", "'")
    return table, column


def _parse_relationship_signature(signature: str) -> tuple[list[str], list[str], str, str]:
    if " to " not in signature:
        return [], [], "", ""
    left, _, right = signature.partition(" to ")
    ft, fc = _split_ref(left)
    tt, tc = _split_ref(right)
    return [fc], [tc], ft, tt


def _split_ref(ref: str) -> tuple[str, str]:
    text = ref.strip()
    table = ""
    col = ""
    if "[" in text and text.endswith("]"):
        col = text[text.index("[") + 1 : -1]
        table = text[: text.index("[")].strip()
        table = table[1:-1] if table.startswith("'") and table.endswith("'") else table
    return table, col


def _normalize_cardinality(token: str) -> str:
    low = token.lower() if isinstance(token, str) else ""
    mapping = {
        "onetoone": "one_to_one",
        "onetomany": "one_to_many",
        "manytoone": "many_to_one",
        "manytomany": "many_to_many",
    }
    return mapping.get(low, token if isinstance(token, str) else "")


def _join_key_attributes(properties: dict[str, Any]) -> dict[str, str]:
    behavior = properties.get("joinOnDateBehavior")
    if behavior is None or behavior == "dateAndTime":
        return {}
    if behavior == "datePartOnly":
        return {"join_key_mode": "date_part"}
    raise ValueError("Unsupported Power BI relationship joinOnDateBehavior")


def _relationship_cardinality(properties: dict[str, Any]) -> str:
    if "fromCardinality" in properties or "toCardinality" in properties:
        return (
            f"{properties.get('fromCardinality', 'many')}_to_"
            f"{properties.get('toCardinality', 'one')}"
        )
    cardinality = properties.get("cardinality", "")
    return cardinality if isinstance(cardinality, str) else "unsupported"


def _first_key(names: dict[str, str], wanted: str) -> str | None:
    return names.get(wanted)


def _is_pbip_source(importer: PowerBIImporter) -> bool:
    path = importer.source_path
    return not (path.is_file() and path.suffix.lower() in {_PBIT_EXT, _PBIX_EXT}) and not _looks_like_pbixproj(
        path
    )


def _rust_import(importer: PowerBIImporter, binary: Path) -> RustImport:
    workspace = importer.workspace_root or Path.cwd().resolve()
    try:
        result = import_with_rust(binary, importer.source_path, workspace)
    except RustImportFailed as exc:
        if exc.code != "output_limit":
            raise
        return RustImport(document=None, rejection=exc.code)
    document = result.document
    if document is None:
        return result
    try:
        _validate_pbir_projection_identities(document.root)
    except (ValueError, KeyError, TypeError, AttributeError, StopIteration):
        return RustImport(document=None, rejection="python_validation")
    findings: list = []
    _sanitize_tree(document.root, findings=findings, source_prefix=document.root.name)
    _metadata, metadata_report = sanitize_json_value(dict(document.metadata), source="metadata")
    if findings or metadata_report.findings or metadata_report.redactions:
        return RustImport(document=None, rejection="sanitizer_required")
    return result


def _shadow_outcome(importer: PowerBIImporter, authoritative: SourceAST) -> ImportOutcome:
    mode = ImportEngine.SHADOW
    if not binary_configured():
        return ImportOutcome(mode, "python", "skipped", "binary_not_configured")
    try:
        return _shadow_compare(importer, authoritative)
    except (RustImporterUnavailable, RustImportFailed) as exc:
        return ImportOutcome(mode, "python", "error", exc.code)
    except Exception as exc:
        logger.error("powerbi_import_shadow_internal_error type=%s", type(exc).__name__)
        return ImportOutcome(mode, "python", "error", "internal")


def _shadow_compare(importer: PowerBIImporter, authoritative: SourceAST) -> ImportOutcome:
    mode = ImportEngine.SHADOW
    rust = _rust_import(importer, configured_binary())
    if rust.document is None:
        return ImportOutcome(mode, "python", "unsupported", rust.rejection)
    try:
        expected = canonical_json(authoritative)
        actual = canonical_json(rust.document)
    except ValueError:
        return ImportOutcome(mode, "python", "error", "non_canonical_json")
    if expected == actual:
        return ImportOutcome(mode, "python", "match")
    count, paths = redacted_differences(json.loads(expected), json.loads(actual))
    return ImportOutcome(mode, "python", "mismatch", None, max(count, 1), paths)


def import_powerbi_with_outcome(
    source_path: str | Path,
    *,
    workspace_root: str | Path | None = None,
    max_archive_files: int = _MAX_PBIT_ARCHIVE_FILES,
    max_expanded_bytes: int = _MAX_PBIT_EXPANDED_BYTES,
) -> tuple[SourceAST, ImportOutcome]:
    importer = PowerBIImporter(
        source_path,
        workspace_root=workspace_root,
        max_archive_files=max_archive_files,
        max_expanded_bytes=max_expanded_bytes,
    )
    mode = configured_engine()
    if mode is ImportEngine.PYTHON:
        document, outcome = importer.import_ast(), ImportOutcome(mode, "python", "selected")
    elif not _is_pbip_source(importer):
        document = importer.import_ast()
        outcome = ImportOutcome(mode, "python", "unsupported", "format")
    elif mode is ImportEngine.SHADOW:
        document = importer.import_ast()
        outcome = _shadow_outcome(importer, document)
    else:
        rust = _rust_import(importer, configured_binary())
        if rust.document is not None:
            document, outcome = rust.document, ImportOutcome(mode, "rust", "selected")
        elif rust.rejection not in _RUST_FALLBACK_REJECTIONS:
            raise RustImportFailed(rust.rejection or "rejected")
        else:
            document = importer.import_ast()
            outcome = ImportOutcome(mode, "python", "unsupported", rust.rejection)
    logger.info(
        "powerbi_import_engine mode=%s engine=%s status=%s reason=%s differences=%d",
        outcome.mode.value,
        outcome.engine,
        outcome.status,
        outcome.reason,
        outcome.differences,
        extra={"powerbi_import": outcome.as_log()},
    )
    return document, outcome


def import_powerbi(
    source_path: str | Path,
    *,
    workspace_root: str | Path | None = None,
    max_archive_files: int = _MAX_PBIT_ARCHIVE_FILES,
    max_expanded_bytes: int = _MAX_PBIT_EXPANDED_BYTES,
) -> SourceAST:
    return import_powerbi_with_outcome(
        source_path,
        workspace_root=workspace_root,
        max_archive_files=max_archive_files,
        max_expanded_bytes=max_expanded_bytes,
    )[0]


def import_powerbi_with_security(
    source_path: str | Path,
    *,
    workspace_root: str | Path | None = None,
    max_archive_files: int = _MAX_PBIT_ARCHIVE_FILES,
    max_expanded_bytes: int = _MAX_PBIT_EXPANDED_BYTES,
) -> tuple[SourceAST, CredentialScanReport]:
    if Path(source_path).suffix.lower() == _PBIX_EXT and Path(source_path).is_file():
        from core.importers.powerbi.pbix_partial import import_pbix_with_security

        importer = PowerBIImporter(
            source_path, workspace_root, max_archive_files=max_archive_files,
            max_expanded_bytes=max_expanded_bytes,
        )
        doc, report, _ = import_pbix_with_security(importer)
        return doc, report
    raw_report = scan_artifact(source_path)
    doc = import_powerbi(
        source_path,
        workspace_root=workspace_root,
        max_archive_files=max_archive_files,
        max_expanded_bytes=max_expanded_bytes,
    )

    tree_findings: list = []
    sanitized_root = _sanitize_tree(doc.root, findings=tree_findings, source_prefix=doc.root.name)
    tree_report = CredentialScanReport(tuple(tree_findings))
    merged = CredentialScanReport(
        tuple(dict.fromkeys(raw_report.findings + tree_report.findings)),
        scanned_files=raw_report.scanned_files,
        redactions=raw_report.redactions + tree_report.redactions,
        skipped_files=raw_report.skipped_files,
    )
    sanitized_doc = SourceAST(
        schema_version=doc.schema_version,
        origin_kind=doc.origin_kind,
        root=sanitized_root,
        provenance=doc.provenance,
        metadata=dict(doc.metadata),
    )
    sanitized_doc.validate()
    return sanitized_doc, merged

__all__ = [
    "PowerBIImporter",
    "import_powerbi",
    "import_powerbi_with_outcome",
    "import_powerbi_with_security",
]
