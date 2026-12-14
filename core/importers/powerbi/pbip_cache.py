from __future__ import annotations

import shutil
import tempfile
import zipfile
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from core.contracts.dataset import Dataset
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode, walk_source_node
from core.importers.powerbi.pbix_model import PbixModelError, decode_pbix_model
from core.materialize_powerbi import HydrationLimits, PowerBIHydration, SourceStatus
from core.security.credential_safety import REDACTED

CACHE_SOURCE = "pbip_model_cache"


def m_layout(text: str) -> str:
    out: list[str] = []
    quoted = space = False
    for char in text:
        if quoted:
            out.append(char)
            quoted = char != '"'
            continue
        if char.isspace():
            space = True
            continue
        if space and out:
            out.append(" ")
        space = False
        out.append(char)
        quoted = char == '"'
    return "".join(out)


def _dax_text(text: str) -> str:
    return "\n".join(line.rstrip() for line in text.strip().splitlines())


def _same_text(declared: Any, cached: Any, *, m: bool = False) -> bool:
    if not isinstance(declared, str) or not isinstance(cached, str):
        return False
    if REDACTED in declared or REDACTED in cached:
        return False
    layout = m_layout if m else _dax_text
    return layout(declared) == layout(cached)


def _same_partitions(table: SourceNode, cached: Mapping[str, Any]) -> bool:
    declared = []
    for partition in table.children:
        if partition.origin_tag != "partition":
            continue
        attributes = partition.attributes
        if attributes.get("mode") != "import" or attributes.get("table") != table.name:
            return False
        declared.append((attributes.get("source_kind"), attributes.get("source_expression")))
    stored = [
        (item["source"]["type"], item["source"]["expression"])
        for item in cached.get("partitions", ())
    ]
    if not declared or len(declared) != len(stored):
        return False
    remaining = list(stored)
    for kind, expression in declared:
        match = next(
            (
                index
                for index, (other_kind, other) in enumerate(remaining)
                if other_kind == kind and _same_text(expression, other, m=kind == "m")
            ),
            None,
        )
        if match is None:
            return False
        remaining.pop(match)
    return True


def _bind(table: SourceNode, cached: Mapping[str, Any], dataset: Dataset) -> Dataset | None:
    stored = {column["name"]: column for column in cached["columns"]}
    nodes = [
        child for child in table.children if child.origin_tag in {"column", "calculated_column"}
    ]
    if {node.name for node in nodes} != set(stored) or len(nodes) != len(stored):
        return None
    bindings: list[tuple[str, str]] = []
    keys: list[str] = []
    for node in nodes:
        column = stored[node.name]
        if node.origin_tag == "calculated_column":
            if column.get("type") != "calculated" or not _same_text(
                node.attributes.get("expression"), column.get("expression")
            ):
                return None
            continue
        source = node.attributes.get("source_column", node.name)
        declared_type = str(node.attributes.get("tmdl_data_type", "")).casefold()
        if (
            node.kind is not NodeKind.FIELD
            or column.get("type") == "calculated"
            or column.get("sourceColumn") != source
            or declared_type != str(column.get("dataType", "")).casefold()
        ):
            return None
        bindings.append((node.name, source))
        if node.attributes.get("is_key") is True:
            keys.append(node.name)
    physical = [source for _, source in bindings]
    names = [name for name, _ in bindings]
    aliases = [(name, source) for name, source in bindings if name != source]
    if (
        not bindings
        or len(set(physical)) != len(physical)
        or any(name in physical for name, _ in aliases)
    ):
        return None
    for key in keys:
        values = [row[key] for row in dataset.rows]
        if None in values or len(set(values)) != len(values):
            return None
    columns = (*physical, *(name for name, _ in aliases))
    origins = (*names, *(name for name, _ in aliases))
    if columns == origins == tuple(dataset.columns):
        return Dataset(name=table.name, columns=columns, rows=dataset.rows)
    rows = tuple(
        {column: row[origin] for column, origin in zip(columns, origins, strict=True)}
        for row in dataset.rows
    )
    return Dataset(name=table.name, columns=columns, rows=rows)


def _decode(
    cache: Path, limits: HydrationLimits
) -> tuple[dict[str, Any], dict[str, Dataset]] | None:
    with tempfile.TemporaryDirectory(prefix="dataviz-pbip-cache-") as scratch:
        archive = Path(scratch) / "model.pbix"
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as target:
            with (
                cache.open("rb") as source,
                target.open("DataModel", "w", force_zip64=True) as member,
            ):
                shutil.copyfileobj(source, member)
        try:
            model, hydration = decode_pbix_model(archive, limits)
        except PbixModelError:
            return None
    return model, hydration.datasets


def hydrate_pbip_model_cache(
    source_ast: SourceAST,
    cache: Path | None,
    hydration: PowerBIHydration,
    limits: HydrationLimits | None = None,
) -> PowerBIHydration:
    pending = {
        name
        for name, status in hydration.sources.items()
        if status.status == "data_unavailable" and status.reason != "table_identity_conflict"
    }
    if cache is None or not pending:
        return hydration
    budget = limits or HydrationLimits()
    decoded = _decode(cache, budget)
    if decoded is None:
        return hydration
    model, cached_rows = decoded
    cached_tables = {table["name"]: table for table in model["tables"]}
    datasets = dict(hydration.datasets)
    sources = dict(hydration.sources)
    for table in walk_source_node(source_ast.root):
        if table.origin_tag != "table" or table.kind is not NodeKind.DATASOURCE:
            continue
        cached = cached_tables.get(table.name)
        rows = cached_rows.get(table.name)
        if table.name not in pending or cached is None or rows is None:
            continue
        if not _same_partitions(table, cached):
            continue
        dataset = _bind(table, cached, rows)
        if dataset is None:
            continue
        datasets[table.name] = dataset
        sources[table.name] = SourceStatus(
            "materialized",
            CACHE_SOURCE,
            rows=len(dataset.rows),
            partitions=sources[table.name].partitions,
        )
    rows_total = sum(len(item.rows) for item in datasets.values())
    cells_total = sum(len(item.rows) * len(item.columns) for item in datasets.values())
    if rows_total > budget.max_rows or cells_total > budget.max_cells:
        return hydration
    return PowerBIHydration(datasets, sources, hydration.decoder_sha256)


__all__ = ["CACHE_SOURCE", "hydrate_pbip_model_cache", "m_layout"]
