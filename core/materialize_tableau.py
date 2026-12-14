
from __future__ import annotations

import csv
import re
import warnings
from collections import Counter
from collections.abc import Collection, Mapping
from decimal import Decimal, InvalidOperation
from pathlib import Path, PurePosixPath
from typing import Any, Literal, cast

import pandas as pd
from tableauhyperapi import (
    Connection,
    CreateMode,
    Date,
    HyperProcess,
    TableName,
    Telemetry,
    TypeTag,
    escape_name,
)

from core.contracts.dataset import Dataset
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.tableau import TableauPackage


class PackagedDataError(ValueError):
    pass


def materialize_tableau_datasets(
    source_ast: SourceAST,
    package: TableauPackage,
    *,
    max_rows: int = 1_000_000,
    max_cells: int | None = None,
    skip_oversized: bool = False,
) -> dict[str, Dataset]:
    if max_rows <= 0:
        raise ValueError("max_rows must be positive")
    if max_cells is not None and max_cells <= 0:
        raise ValueError("max_cells must be positive")
    datasources = [
        ds for ds in source_ast.root.children
        if ds.kind is NodeKind.DATASOURCE and ds.name != "Parameters"
    ]
    selected: list[tuple[SourceNode, Path]] = []
    for datasource in datasources:
        member = _select_member(package.data_root, datasource)
        if member is not None:
            selected.append((datasource, member))
    if skip_oversized and max_cells is not None:
        selected.sort(key=lambda item: item[1].stat().st_size)

    has_hyper = any(member.suffix.lower() == ".hyper" for _, member in selected)
    hyper_process: HyperProcess | None = None
    datasets: dict[str, Dataset] = {}
    used_cells = 0
    try:
        if has_hyper:
            hyper_process = HyperProcess(
                Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU,
                parameters={"log_config": ""},
            )
        for datasource, member in selected:
            federation = datasource.attributes.get("federation")
            if isinstance(federation, Mapping) and federation.get("kind") not in {"table", "join"}:
                raise PackagedDataError("Unsupported federation node")
            remaining_cells = None if max_cells is None else max(0, max_cells - used_cells)
            column_bindings: Mapping[str, str] = {}
            try:
                if member.suffix.lower() == ".hyper":
                    extract_bindings = datasource.attributes.get("extract_column_bindings", {})
                    column_bindings = next(
                        (
                            bindings for filename, bindings in extract_bindings.items()
                            if package.data_root.joinpath(filename).resolve() == member
                        ),
                        {},
                    )
                    graph = next(
                        (
                            node.raw_payload
                            for node in datasource.children
                            if node.origin_tag == "object-graph"
                        ),
                        None,
                    )
                    dataset = _load_hyper(
                        datasource.name,
                        member,
                        federation,
                        max_rows,
                        column_bindings,
                        graph,
                        process=hyper_process,
                        max_cells=remaining_cells,
                    )
                elif member.suffix.lower() in {".xls", ".xlsx"}:
                    dataset = _load_excel(datasource.name, member, federation, max_rows)
                elif member.suffix.lower() == ".csv":
                    dataset = _load_csv(datasource.name, member, max_rows, datasource)
                else:
                    continue
            except PackagedDataError as exc:
                if skip_oversized and ("row limit" in str(exc) or "cell limit" in str(exc)):
                    continue
                raise
            finalized = (
                dataset if column_bindings else _add_logical_aliases(dataset, datasource)
            )
            dataset_cells = len(finalized.rows) * len(finalized.columns)
            if max_cells is not None and used_cells + dataset_cells > max_cells:
                if skip_oversized:
                    continue
                raise PackagedDataError(f"Datasource {datasource.name!r} exceeds the cell limit")
            used_cells += dataset_cells
            datasets[datasource.name] = finalized
    finally:
        if hyper_process is not None:
            hyper_process.close()
    return datasets


def tableau_serving_mode(
    source_ast: SourceAST,
    materialized_datasources: Collection[str] | None = None,
) -> str:
    datasources = {
        datasource.name: bool(datasource.attributes.get("packaged_files"))
        for datasource in source_ast.root.children
        if datasource.kind is NodeKind.DATASOURCE and datasource.name != "Parameters"
    }
    packaged = {name for name, is_packaged in datasources.items() if is_packaged}
    live = set(datasources) - packaged
    if materialized_datasources is None:
        available = packaged
    else:
        available = packaged & set(materialized_datasources)
    unavailable = packaged - available
    if unavailable:
        return "partial" if available else "unavailable"
    if packaged and live:
        return "mixed"
    return "extract" if packaged else "live"


def _add_logical_aliases(dataset: Dataset, datasource: SourceNode) -> Dataset:
    aliases: dict[str, str] = {}
    physical = set(dataset.columns)
    for child in datasource.children:
        if child.kind is not NodeKind.FIELD:
            continue
        desired = child.name.strip("[]")
        if desired in physical:
            continue
        match = re.fullmatch(r"(.+) \([^)]*?(\d+)\)", desired)
        candidate = f"{match.group(1)}{match.group(2)}" if match else ""
        if candidate in physical:
            aliases[desired] = candidate
    if not aliases:
        return dataset
    return _project_aliases(dataset, aliases)


def _project_aliases(dataset: Dataset, aliases: Mapping[str, str]) -> Dataset:
    columns = tuple(dict.fromkeys((*dataset.columns, *aliases)))
    rows = tuple(
        {**row, **{logical: row.get(source) for logical, source in aliases.items()}}
        for row in dataset.rows
    )
    return Dataset(name=dataset.name, columns=columns, rows=rows)


def _select_member(root: Path, datasource: SourceNode) -> Path | None:
    candidates = datasource.attributes.get("packaged_files", ())
    if not isinstance(candidates, list):
        return None
    allowed = {".csv", ".hyper", ".xls", ".xlsx"}
    existing: list[Path] = []
    for value in candidates:
        path = PurePosixPath(str(value))
        if path.is_absolute() or ".." in path.parts or path.suffix.lower() not in allowed:
            raise PackagedDataError("Unsafe packaged datasource path")
        resolved = root.joinpath(*path.parts).resolve()
        if root.resolve() not in resolved.parents:
            raise PackagedDataError("Packaged datasource escapes the extraction root")
        if resolved.is_file():
            existing.append(resolved)
    hyper = next((path for path in existing if path.suffix.lower() == ".hyper"), None)
    return hyper or (existing[0] if existing else None)


def _load_csv(name: str, path: Path, max_rows: int, datasource: SourceNode | None = None) -> Dataset:
    datatypes = _column_datatypes(datasource)
    with path.open("r", encoding="utf-8-sig", newline="") as handle:
        reader = csv.DictReader(handle)
        records = []
        for index, row in enumerate(reader):
            if index >= max_rows:
                raise PackagedDataError(f"Datasource {name!r} exceeds the row limit")
            record = dict(row)
            for column, kind in datatypes.items():
                if column in record:
                    record[column] = _coerce_csv_value(record[column], kind)
            records.append(record)
    return Dataset.from_records(name, records, columns=reader.fieldnames or ())


def _column_datatypes(datasource: SourceNode | None) -> dict[str, str]:
    if datasource is None:
        return {}
    types: dict[str, str] = {}
    for child in datasource.children:
        if child.kind is not NodeKind.FIELD:
            continue
        raw = str(child.attributes.get("datatype") or "").lower()
        if raw:
            types.setdefault(child.name.strip("[]"), raw)
    return types


def _coerce_csv_value(value: object, tableau_datatype: str):
    text = str(value).strip() if value is not None else ""
    if not text:
        return None
    try:
        if tableau_datatype in {"real", "float", "decimal"}:
            return float(text)
        if tableau_datatype in {"integer", "int", "long"}:
            try:
                return int(text)
            except ValueError:
                parsed = Decimal(text)
                if not parsed.is_finite() or parsed != parsed.to_integral_value():
                    return value
                return int(parsed)
        if tableau_datatype == "boolean":
            return text.lower() in {"true", "1", "yes"}
    except (InvalidOperation, TypeError, ValueError):
        return value
    return value


def _referenced_excel_sheets(available_sheets: list[str], federation: object) -> list[str]:
    if not available_sheets:
        raise PackagedDataError("The workbook contains no data tables")
    if not isinstance(federation, Mapping):
        return [available_sheets[0]]
    if federation.get("kind") not in {"table", "join"}:
        raise PackagedDataError("Unsupported federation node")
    leaves = _relation_leaves(federation)
    if not leaves:
        return [available_sheets[0]]
    by_norm = {sheet.rstrip("$").casefold(): sheet for sheet in available_sheets}
    selected: list[str] = []
    for leaf in leaves:
        match = by_norm.get(leaf.rstrip("$").casefold())
        if match is not None:
            if match not in selected:
                selected.append(match)
        elif len(available_sheets) == 1:
            if available_sheets[0] not in selected:
                selected.append(available_sheets[0])
        else:
            raise PackagedDataError("Federation table alias is absent from a multi-sheet workbook")
    return selected


def _load_excel(
    name: str,
    path: Path,
    federation: object,
    max_rows: int,
) -> Dataset:
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", message="The xlrd engine is deprecated")
        with pd.ExcelFile(path) as workbook:
            sheet_names = _referenced_excel_sheets(list(workbook.sheet_names), federation)
            sheets: dict[str, pd.DataFrame] = {}
            for sheet_name in sheet_names:
                sheet_frame = pd.read_excel(workbook, sheet_name=sheet_name, nrows=max_rows + 1)
                if len(sheet_frame.index) > max_rows:
                    raise PackagedDataError(f"Datasource {name!r} exceeds the row limit")
                sheets[sheet_name] = sheet_frame
    frame = _federate_frames(sheets, federation, max_rows=max_rows)
    if len(frame.index) > max_rows:
        raise PackagedDataError(f"Datasource {name!r} exceeds the row limit")
    frame = frame.astype(object).where(pd.notna(frame), None)
    return Dataset.from_records(name, frame.to_dict(orient="records"), columns=list(frame.columns))


def _normalized_relation_name(value: object) -> str:
    return str(value or "").rstrip("$").casefold()


def _resolve_federation_column(
    references: Mapping[tuple[str, str], str],
    table: object,
    field: object,
) -> str | None:
    wanted_table = _normalized_relation_name(table)
    wanted_field = str(field or "").casefold()
    matches = [
        column
        for (source_table, source_field), column in references.items()
        if _normalized_relation_name(source_table) == wanted_table
        and source_field.casefold() == wanted_field
    ]
    if len(matches) == 1:
        return matches[0]
    return None


def _column_origin_label(
    references: Mapping[tuple[str, str], str], column: str
) -> str:
    labels = [
        str(table).rstrip("$")
        for (table, _field), mapped in references.items()
        if mapped == column
    ]
    return labels[0] if len(set(labels)) == 1 and labels else "right"


def _unique_join_column_name(base: str, label: str, occupied: Collection[str]) -> str:
    candidate = f"{base} ({label})"
    suffix = 2
    while candidate in occupied:
        candidate = f"{base} ({label}) {suffix}"
        suffix += 1
    return candidate


def _estimate_join_rows(
    left_valid: pd.DataFrame,
    right_valid: pd.DataFrame,
    left_null_count: int,
    right_null_count: int,
    left_key: str,
    right_key: str,
    how: str,
) -> int:
    left_counts = Counter(left_valid[left_key].tolist())
    right_counts = Counter(right_valid[right_key].tolist())
    matched = sum(
        count * right_counts[key]
        for key, count in left_counts.items()
        if key in right_counts
    )
    total = matched
    if how in ("left", "outer"):
        unmatched_left = sum(
            count for key, count in left_counts.items() if key not in right_counts
        )
        total += unmatched_left + left_null_count
    if how in ("right", "outer"):
        unmatched_right = sum(
            count for key, count in right_counts.items() if key not in left_counts
        )
        total += unmatched_right + right_null_count
    return total


def _federate_frame_state(
    frames: Mapping[str, pd.DataFrame],
    federation: object,
    *,
    max_rows: int | None = None,
) -> tuple[pd.DataFrame, dict[tuple[str, str], str]]:
    if not frames:
        raise PackagedDataError("The workbook contains no data tables")
    if not isinstance(federation, Mapping):
        name, frame = next(iter(frames.items()))
        if max_rows is not None and len(frame.index) > max_rows:
            raise PackagedDataError("Datasource exceeds the row limit")
        copied = frame.copy()
        refs = {(name, str(column)): str(column) for column in copied.columns}
        return copied, refs

    kind = federation.get("kind")
    if kind == "table":
        requested = str(federation.get("name", "")).rstrip("$")
        for name, frame in frames.items():
            if name.rstrip("$").casefold() == requested.casefold():
                if max_rows is not None and len(frame.index) > max_rows:
                    raise PackagedDataError("Datasource exceeds the row limit")
                copied = frame.copy()
                refs = {(requested, str(column)): str(column) for column in copied.columns}
                return copied, refs
        if len(frames) != 1:
            raise PackagedDataError("Federation table alias is absent from a multi-sheet workbook")
        frame = next(iter(frames.values()))
        if max_rows is not None and len(frame.index) > max_rows:
            raise PackagedDataError("Datasource exceeds the row limit")
        copied = frame.copy()
        refs = {(requested, str(column)): str(column) for column in copied.columns}
        return copied, refs
    if kind != "join":
        raise PackagedDataError("Unsupported federation node")

    left, left_refs = _federate_frame_state(frames, federation["left"], max_rows=max_rows)
    right, right_refs = _federate_frame_state(frames, federation["right"], max_rows=max_rows)
    left_key = _resolve_federation_column(
        left_refs, federation.get("left_table"), federation.get("left_field")
    )
    right_key = _resolve_federation_column(
        right_refs, federation.get("right_table"), federation.get("right_field")
    )
    if left_key is None or right_key is None:
        raise PackagedDataError("Federation join key is absent or ambiguous in packaged data")

    occupied = {str(column) for column in left.columns}
    rename_right: dict[str, str] = {}
    for column in (str(value) for value in right.columns):
        target = column
        if target in occupied:
            target = _unique_join_column_name(
                column, _column_origin_label(right_refs, column), occupied
            )
        rename_right[column] = target
        occupied.add(target)
    right = right.rename(columns=rename_right)
    right_refs = {key: rename_right.get(column, column) for key, column in right_refs.items()}
    right_key = rename_right.get(right_key, right_key)

    join = str(federation.get("join", "inner"))
    how = {"inner": "inner", "left": "left", "right": "right", "full": "outer"}.get(join)
    if how is None:
        raise PackagedDataError(f"Unsupported federation join: {join!r}")
    overlap = set(map(str, left.columns)) & set(map(str, right.columns))
    if overlap:
        raise PackagedDataError("Federation join produced ambiguous output columns")

    left_null_mask = left[left_key].isna()
    right_null_mask = right[right_key].isna()
    left_valid = left.loc[~left_null_mask]
    left_nulls = left.loc[left_null_mask]
    right_valid = right.loc[~right_null_mask]
    right_nulls = right.loc[right_null_mask]

    if max_rows is not None:
        predicted = _estimate_join_rows(
            left_valid,
            right_valid,
            len(left_nulls.index),
            len(right_nulls.index),
            left_key,
            right_key,
            how,
        )
        if predicted > max_rows:
            raise PackagedDataError("Federation join exceeds the row limit")

    merged_valid = left_valid.merge(
        right_valid,
        how=cast(Literal["inner", "left", "right", "outer"], how),
        left_on=left_key,
        right_on=right_key,
    )
    all_columns = list(left.columns) + list(right.columns)
    parts: list[pd.DataFrame] = []
    if not merged_valid.empty:
        parts.append(merged_valid)
    if how in ("left", "outer") and not left_nulls.empty:
        parts.append(left_nulls.reindex(columns=all_columns))
    if how in ("right", "outer") and not right_nulls.empty:
        parts.append(right_nulls.reindex(columns=all_columns))
    if not parts:
        merged = merged_valid
    elif len(parts) == 1:
        merged = parts[0].reset_index(drop=True)
    else:
        merged = pd.concat(parts, ignore_index=True)
    if max_rows is not None and len(merged.index) > max_rows:
        raise PackagedDataError("Federation join exceeds the row limit")

    references = dict(left_refs)
    for key, column in right_refs.items():
        if key in references and references[key] != column:
            raise PackagedDataError("Federation relation reference is ambiguous")
        references[key] = column
    return merged, references


def _federate_frames(
    frames: Mapping[str, pd.DataFrame],
    federation: object,
    *,
    max_rows: int | None = None,
) -> pd.DataFrame:
    frame, _references = _federate_frame_state(frames, federation, max_rows=max_rows)
    return frame


def _hyper_bindings(column_bindings: Mapping[str, str]) -> dict[str, tuple[str, str]]:
    bindings = {}
    for logical, physical in column_bindings.items():
        match = re.fullmatch(r"\[((?:[^\]]|\]\])*)\]\.\[((?:[^\]]|\]\])*)\]", physical)
        if not match:
            raise PackagedDataError(f"Extract column mapping is absent or ambiguous: {logical!r}")
        bindings[logical] = (match.group(1).replace("]]", "]"), match.group(2).replace("]]", "]"))
    return bindings


def _hyper_lookup_keys(
    graph: Mapping[str, Any], root: str, bindings: Mapping[str, tuple[str, str]],
) -> dict[str, tuple[str, str]]:
    lookups: dict[str, tuple[str, str]] = {}
    relationships = (
        edge for section in graph.get("children", ()) if section["tag"] == "relationships"
        for edge in section.get("children", ()) if edge["tag"] == "relationship"
    )
    for edge in relationships:
        parts = {part["tag"]: part for part in edge.get("children", ())}
        expression = parts.get("expression", {})
        operands = expression.get("children", ())
        if (len(edge.get("children", ())) != 3 or expression.get("attrib", {}).get("op") != "="
                or len(operands) != 2):
            raise PackagedDataError("Unsupported Hyper relationship expression")
        keys: list[tuple[str, str]] = []
        for endpoint, operand in zip(("first-end-point", "second-end-point"), operands, strict=True):
            table = parts.get(endpoint, {}).get("attrib", {}).get("object-id")
            key = operand.get("attrib", {}).get("op", "")
            binding = bindings.get(key[1:-1])
            if (operand["tag"] != "expression" or operand.get("children") or not key.startswith("[")
                    or not key.endswith("]") or not binding or binding[0] != table):
                raise PackagedDataError("Invalid Hyper relationship key")
            keys.append((binding[0], key[1:-1]))
        left, right = keys
        if right[0] == root:
            left, right = right, left
        if left[0] != root or right[0] == root or right[0] in lookups:
            raise PackagedDataError("Unsupported or ambiguous Hyper relationship")
        lookups[right[0]] = (left[1], right[1])
    return lookups


def _load_hyper(
    name: str,
    path: Path,
    federation: object,
    max_rows: int,
    column_bindings: Mapping[str, str] | None = None,
    graph: Mapping[str, Any] | None = None,
    *,
    process: HyperProcess | None = None,
    max_cells: int | None = None,
) -> Dataset:
    bindings = _hyper_bindings(column_bindings or {})
    owned_process = process is None
    active_process = (
        HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""})
        if owned_process
        else process
    )
    assert active_process is not None
    try:
        with Connection(active_process.endpoint, str(path), CreateMode.NONE) as connection:
            tables = [
                table
                for schema in connection.catalog.get_schema_names()
                for table in connection.catalog.get_table_names(schema)
            ]
            if not tables:
                raise PackagedDataError("The Hyper extract contains no tables")
            physical_tables = {table.name.unescaped.casefold(): table for table in tables}
            if len(physical_tables) != len(tables):
                raise PackagedDataError("Ambiguous Hyper table names")
            if isinstance(federation, Mapping) and federation.get("kind") not in {"table", "join"}:
                raise PackagedDataError("Unsupported federation node")
            leaves = _relation_leaves(federation)
            table_by_name: dict[str, TableName] = {}
            for leaf in leaves:
                key = leaf.casefold()
                matches = [
                    table
                    for physical_name, table in physical_tables.items()
                    if physical_name == key or physical_name.startswith(f"{key}_")
                ]
                if len(matches) == 1:
                    table_by_name[key] = matches[0]
            if not leaves or any(leaf.casefold() not in table_by_name for leaf in leaves):
                if len(tables) != 1:
                    raise PackagedDataError("Federation tables do not match the Hyper extract")
                leaves = [tables[0].name.unescaped]
                federation = {"kind": "table", "name": leaves[0]}
                table_by_name = {leaves[0].casefold(): tables[0]}
            root = table_by_name[leaves[0].casefold()]
            lookups: dict[str, tuple[str, str]] = {}
            if graph and len(leaves) == 1 and len({table for table, _ in bindings.values()}) > 1:
                lookups = _hyper_lookup_keys(graph, root.name.unescaped, bindings)
                for lookup in lookups:
                    if lookup.casefold() not in physical_tables or lookup.casefold() in table_by_name:
                        raise PackagedDataError("Missing or ambiguous Hyper relationship table")
                    table_by_name[lookup.casefold()] = physical_tables[lookup.casefold()]
                    leaves.append(lookup)
            aliases = {leaf: f"t{index}" for index, leaf in enumerate(leaves)}
            projections: dict[str, str] = {}
            references: dict[tuple[str, str], str] = {}
            date_sources: set[str] = set()
            for leaf in leaves:
                table = table_by_name[leaf.casefold()]
                definition = connection.catalog.get_table_definition(table)
                for column in definition.columns:
                    source_name = column.name.unescaped
                    source = f"{escape_name(aliases[leaf])}.{escape_name(source_name)}"
                    if column.type.tag == TypeTag.DATE:
                        date_sources.add(source)
                    references[leaf, source_name] = source
                    if _normalized_relation_name(leaf) != _normalized_relation_name(table.name.unescaped):
                        references[table.name.unescaped, source_name] = source
                    if leaf not in lookups:
                        output_name = source_name
                        if output_name in projections:
                            output_name = _unique_join_column_name(source_name, leaf, projections)
                        projections[output_name] = source
            for logical, (table_name, field) in bindings.items():
                source = _resolve_federation_column(references, table_name, field)
                if source is None:
                    raise PackagedDataError(f"Extract column mapping is absent or ambiguous: {logical!r}")
                projections[logical] = source
            relation = _hyper_relation_sql(federation, table_by_name, aliases)
            for lookup, (left_key, right_key) in lookups.items():
                table = table_by_name[lookup.casefold()]
                relation += (
                    f" LEFT JOIN (SELECT DISTINCT * FROM {table}) AS {escape_name(aliases[lookup])}"
                    f" ON {projections[left_key]} = {projections[right_key]}"
                )
            row_count = int(connection.execute_scalar_query(f"SELECT COUNT(*) FROM {relation}"))
            if lookups and row_count != int(connection.execute_scalar_query(f"SELECT COUNT(*) FROM {root}")):
                raise PackagedDataError("Hyper relationship would duplicate primary rows")
            if row_count > max_rows:
                raise PackagedDataError(f"Datasource {name!r} exceeds the row limit")
            if max_cells is not None and row_count * len(projections) > max_cells:
                raise PackagedDataError(f"Datasource {name!r} exceeds the cell limit")
            sql = f"SELECT {', '.join(projections.values())} FROM {relation} LIMIT {max_rows + 1}"
            records: tuple[dict[str, object], ...] = tuple(
                dict(zip(projections, row, strict=True)) for row in connection.execute_query(sql)
            )
            if len(records) > max_rows:
                raise PackagedDataError(f"Datasource {name!r} exceeds the row limit")
            for column_name, source in projections.items():
                if source in date_sources:
                    for record in records:
                        value = record[column_name]
                        if isinstance(value, Date):
                            record[column_name] = value.to_date()
            return Dataset(name=name, columns=tuple(projections), rows=records)
    finally:
        if owned_process:
            active_process.close()


def _relation_leaves(spec: object) -> list[str]:
    if not isinstance(spec, Mapping):
        return []
    if spec.get("kind") == "table":
        return [str(spec.get("name", ""))]
    if spec.get("kind") == "join":
        return _relation_leaves(spec.get("left")) + _relation_leaves(spec.get("right"))
    return []


def _hyper_relation_sql(
    spec: object,
    tables: Mapping[str, Any],
    aliases: Mapping[str, str],
) -> str:
    if not isinstance(spec, Mapping):
        raise PackagedDataError("Missing federation")
    if spec.get("kind") == "table":
        name = str(spec["name"])
        return f"{tables[name.casefold()]} AS {escape_name(aliases[name])}"
    if spec.get("kind") != "join":
        raise PackagedDataError("Unsupported federation node")
    join = str(spec.get("join", "inner"))
    keyword = {"inner": "INNER", "left": "LEFT", "right": "RIGHT", "full": "FULL"}.get(join)
    if keyword is None:
        raise PackagedDataError(f"Unsupported federation join: {join!r}")
    left = _hyper_relation_sql(spec["left"], tables, aliases)
    right = _hyper_relation_sql(spec["right"], tables, aliases)
    left_alias = aliases[str(spec["left_table"])]
    right_alias = aliases[str(spec["right_table"])]
    condition = (
        f"{escape_name(left_alias)}.{escape_name(str(spec['left_field']))} = "
        f"{escape_name(right_alias)}.{escape_name(str(spec['right_field']))}"
    )
    return f"({left} {keyword} JOIN {right} ON {condition})"

__all__ = ["PackagedDataError", "materialize_tableau_datasets", "tableau_serving_mode"]
