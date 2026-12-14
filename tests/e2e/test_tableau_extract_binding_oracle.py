
from __future__ import annotations

import hashlib
import re
import xml.etree.ElementTree as ET
import zipfile
from collections import Counter
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

import pytest
from tableauhyperapi import Connection, CreateMode, HyperProcess, TableName, Telemetry, escape_name

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression
from core.importers.tableau import import_tableau, open_tableau_package
from core.materialize_tableau import materialize_tableau_datasets

FIXTURE_DIR = Path(__file__).parents[2] / "Demos" / "tableau_hierarchy_navigator"

WORKBOOK_MEMBERS = (
    pytest.param("hierarchy-navigator-legacy.twbx", id="legacy"),
    pytest.param("hierarchy-navigator-v2.twbx", id="v2"),
)

_PHYSICAL_REF = re.compile(r"\[((?:[^\]]|\]\])*)\]\.\[((?:[^\]]|\]\])*)\]")

_EXPECTED_ORACLE_MEMBERS = frozenset(
    {
        "Data/.~Hierarchy Test__32230.twb Files/federated.hyper",
        "Data/Hierarchy Test.twb Files/federated.hyper",
    }
)

_EXPECTED_SKIPPED = {
    "federated.0szo0lj0xd1e0615mfxzn1xhgqrq (copy)": "extract member absent",
    "federated.0szo0lj0xd1e0615mfxzn1xhgqrq (copy 2)": "extract member absent",
    "federated.1ht8aa21u4okwx1bajcky1634pkm (copy)": "mappings span",
    "Sample - Superstore (copy)": "extract has no column mappings",
}


@dataclass(frozen=True)
class ExtractOracle:

    datasource_name: str
    hyper_member: str
    table_name: str
    bindings: dict[str, str]


def _strip_ns(tag: object) -> str:
    return str(tag).rsplit("}", 1)[-1]


def _parse_extract_maps(twbx: Path) -> list[tuple[str, str, dict[str, str]]]:
    with zipfile.ZipFile(twbx) as archive:
        twb_name = next(name for name in archive.namelist() if name.lower().endswith(".twb"))
        tree = ET.fromstring(archive.read(twb_name).decode("utf-8"))
    found: list[tuple[str, str, dict[str, str]]] = []
    for datasource in tree.iter():
        if _strip_ns(datasource.tag) != "datasource":
            continue
        name = str(datasource.attrib.get("name") or "")
        if name == "Parameters":
            continue
        for extract in datasource:
            if _strip_ns(extract.tag) != "extract":
                continue
            for connection in extract:
                if _strip_ns(connection.tag) != "connection":
                    continue
                member = str(connection.attrib.get("dbname") or "").replace("\\", "/")
                if not member:
                    continue
                mappings: dict[str, str] = {}
                for cols in connection:
                    if _strip_ns(cols.tag) != "cols":
                        continue
                    for mapping in cols:
                        if _strip_ns(mapping.tag) != "map":
                            continue
                        key = str(mapping.attrib.get("key") or "")
                        value = str(mapping.attrib.get("value") or "")
                        if key and value:
                            mappings[key.strip("[]")] = value
                found.append((name, member, mappings))
    return found


def _gold_path(gold_dir: Path, member: str) -> Path:
    digest = hashlib.sha256(member.encode("utf-8")).hexdigest()[:12]
    return gold_dir / f"{PurePosixPath(member).name}-{digest}.hyper"


def _resolve_oracles(twbx: Path, gold_dir: Path) -> tuple[list[ExtractOracle], dict[str, str]]:
    gold_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(twbx) as archive:
        members = set(archive.namelist())
        pending: list[tuple[str, str, Path, dict[str, str]]] = []
        skipped: dict[str, str] = {}
        for datasource, member, mappings in _parse_extract_maps(twbx):
            if datasource in skipped or any(o[0] == datasource for o in pending):
                continue
            if member not in members:
                skipped[datasource] = f"extract member absent from package: {member}"
                continue
            if not mappings:
                skipped[datasource] = "extract has no column mappings"
                continue
            unqualified = next(
                (value for value in mappings.values() if not _PHYSICAL_REF.fullmatch(value)), None
            )
            if unqualified is not None:
                skipped[datasource] = f"mapping is not a direct physical reference: {unqualified!r}"
                continue
            hyper_path = _gold_path(gold_dir, member)
            hyper_path.write_bytes(archive.read(member))
            pending.append((datasource, member, hyper_path, mappings))

        oracles: list[ExtractOracle] = []
        with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU) as process:
            for datasource, member, hyper_path, mappings in pending:
                with Connection(process.endpoint, str(hyper_path), CreateMode.NONE) as connection:
                    tables: dict[str, TableName] = {
                        table.name.unescaped.casefold(): table
                        for schema in connection.catalog.get_schema_names()
                        for table in connection.catalog.get_table_names(schema)
                    }
                    resolved: dict[str, str] = {}
                    resolved_tables: dict[str, str] = {}
                    reason = ""
                    for logical, value in mappings.items():
                        match = _PHYSICAL_REF.fullmatch(value)
                        assert match is not None
                        table_name = match.group(1).replace("]]", "]")
                        column_name = match.group(2).replace("]]", "]")
                        candidates = [
                            table
                            for key, table in tables.items()
                            if key == table_name.casefold()
                        ]
                        columns = [
                            column.name.unescaped
                            for candidate in candidates
                            for column in connection.catalog.get_table_definition(candidate).columns
                            if column.name.unescaped.casefold() == column_name.casefold()
                        ]
                        if len(candidates) != 1 or len(columns) != 1:
                            reason = f"referenced table or column is absent or ambiguous: {value!r}"
                            break
                        resolved[logical] = columns[0]
                        resolved_tables[logical] = candidates[0].name.unescaped
                if reason:
                    skipped[datasource] = reason
                elif len(set(resolved_tables.values())) != 1:
                    skipped[datasource] = (
                        f"mappings span {len(set(resolved_tables.values()))} physical tables; "
                        "federation join grain is not re-derived by the oracle"
                    )
                else:
                    oracles.append(
                        ExtractOracle(
                            datasource_name=datasource,
                            hyper_member=member,
                            table_name=next(iter(set(resolved_tables.values()))),
                            bindings=resolved,
                        )
                    )
        return oracles, skipped


def _read_physical_source(
    hyper_path: Path, table_name: str, physical_columns: tuple[str, ...]
) -> tuple[int, dict[str, Counter], Counter]:
    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU) as process:
        with Connection(process.endpoint, str(hyper_path), CreateMode.NONE) as connection:
            table = next(
                candidate
                for schema in connection.catalog.get_schema_names()
                for candidate in connection.catalog.get_table_names(schema)
                if candidate.name.unescaped.casefold() == table_name.casefold()
            )
            row_count = int(connection.execute_scalar_query(f"SELECT COUNT(*) FROM {table}"))
            projections = ", ".join(escape_name(column) for column in physical_columns)
            rows = [tuple(row) for row in connection.execute_query(f"SELECT {projections} FROM {table}")]
            counters = {column: Counter(row[index] for row in rows)
                        for index, column in enumerate(physical_columns)}
            return row_count, counters, Counter(rows)


def _materialize_target(twbx: Path) -> dict:
    with open_tableau_package(twbx) as package:
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        return materialize_tableau_datasets(ast, package)


@dataclass(frozen=True)
class ExtractCase:
    workbook: str
    oracles: list[ExtractOracle]
    skipped: dict[str, str]
    by_member: dict[str, ExtractOracle]
    sources: dict[str, tuple[int, dict[str, Counter], Counter]]
    datasets: dict


@pytest.fixture(scope="module", params=WORKBOOK_MEMBERS)
def extract_case(request: pytest.FixtureRequest, tmp_path_factory: pytest.TempPathFactory) -> ExtractCase:
    workbook = request.param
    twbx = FIXTURE_DIR / workbook
    assert twbx.is_file(), f"retained public fixture missing: {twbx}"
    workdir = tmp_path_factory.mktemp("extract_oracle")
    gold_dir = workdir / "gold_source"
    with pytest.MonkeyPatch.context() as patch:
        patch.chdir(workdir)
        oracles, skipped = _resolve_oracles(twbx, gold_dir)
        by_member = {oracle.hyper_member: oracle for oracle in oracles}
        assert set(by_member) == _EXPECTED_ORACLE_MEMBERS, (
            f"unexpected single-table oracle coverage: {sorted(by_member)}"
        )
        sources = {
            member: _read_physical_source(
                _gold_path(gold_dir, member), oracle.table_name,
                tuple(oracle.bindings[logical] for logical in sorted(oracle.bindings)),
            )
            for member, oracle in by_member.items()
        }
        datasets = _materialize_target(twbx)
    return ExtractCase(workbook, oracles, skipped, by_member, sources, datasets)


def test_oracle_rejects_unresolvable_extracts_with_explicit_reasons(extract_case: ExtractCase) -> None:
    oracles, skipped = extract_case.oracles, extract_case.skipped
    assert {o.datasource_name for o in oracles} == {
        "federated.0szo0lj0xd1e0615mfxzn1xhgqrq",
        "federated.0i1ez841l53o5y15yy65d1ojyjq4",
    }
    assert set(skipped) == set(_EXPECTED_SKIPPED), f"unaccounted extracts: {skipped}"
    for datasource, prefix in _EXPECTED_SKIPPED.items():
        assert skipped[datasource].startswith(prefix), (
            f"{extract_case.workbook}: {datasource} skipped as: {skipped[datasource]!r}"
        )
    bindings = {logical for oracle in oracles for logical in oracle.bindings}
    assert {"EmployeeId", "employeeNumber"} <= bindings
    assert sum(len(oracle.bindings) for oracle in oracles) >= 3


def test_extract_binding_multiset_matches_independent_physical_source(extract_case: ExtractCase) -> None:
    by_member, sources, datasets = extract_case.by_member, extract_case.sources, extract_case.datasets

    compared = 0
    for member, oracle in by_member.items():
        row_count, counters, source_rows = sources[member]
        dataset = datasets[oracle.datasource_name]
        assert len(dataset.rows) == row_count, (
            f"{oracle.datasource_name}: target rows {len(dataset.rows)} != source rows {row_count}"
        )
        for logical, physical in oracle.bindings.items():
            assert Counter(row[logical] for row in dataset.rows) == counters[physical], (
                f"{oracle.datasource_name}: logical {logical!r} != physical {physical!r} multiset"
            )
            compared += 1
        logical_columns = sorted(oracle.bindings)
        target_rows = [tuple(row[logical] for logical in logical_columns) for row in dataset.rows]
        assert Counter(target_rows) == source_rows, (
            f"{oracle.datasource_name}: mapped row associations differ from the physical source"
        )

        other = next((index for index, row in enumerate(target_rows)
                      if row[0] != target_rows[0][0] and row[1:] != target_rows[0][1:]), None)
        assert other is not None, "fixture cannot distinguish cross-row field associations"
        shifted = list(target_rows)
        shifted[0] = (target_rows[other][0], *target_rows[0][1:])
        shifted[other] = (target_rows[0][0], *target_rows[other][1:])
        assert all(Counter(row[index] for row in shifted) == Counter(row[index] for row in target_rows)
                   for index in range(len(logical_columns)))
        assert Counter(shifted) != source_rows, "fixture cannot detect a column swapped across rows"

    hierarchy = "Data/.~Hierarchy Test__32230.twb Files/federated.hyper"
    rls = "Data/Hierarchy Test.twb Files/federated.hyper"
    hierarchy_counters, rls_counters = sources[hierarchy][1], sources[rls][1]
    assert hierarchy_counters["EmployeeId1"] != hierarchy_counters["EmployeeId"], (
        "oracle lost discriminating power: Hierarchy self-join sides are indistinguishable"
    )
    assert rls_counters["employeeNumber2"] != rls_counters["employeeNumber"], (
        "oracle lost discriminating power: employees self-join sides are indistinguishable"
    )

    rows = ", ".join(
        f"{by_member[member].datasource_name}: {sources[member][0]} rows" for member in sorted(by_member)
    )
    print(f"[{extract_case.workbook}] verified {compared} logical->physical multisets and mapped row associations ({rows})")


def test_extract_binding_distinct_counts_via_typed_query_executor(extract_case: ExtractCase) -> None:
    by_member, sources, datasets = extract_case.by_member, extract_case.sources, extract_case.datasets

    executor = QueryExecutor()
    checked = 0
    for member, oracle in by_member.items():
        _row_count, counters, _source_rows = sources[member]
        dataset = datasets[oracle.datasource_name]
        for logical in list(oracle.bindings)[:3]:
            result = executor.execute(
                QuerySpec(
                    from_datasource=dataset.name,
                    select=[
                        SelectItem(
                            Expression(
                                kind="agg",
                                name="count_distinct",
                                children=(Expression(kind="field_ref", name=logical),),
                            ),
                            alias="distinct_values",
                        )
                    ],
                ),
                dataset,
            )
            physical = oracle.bindings[logical]
            expected = len({value for value in counters[physical] if value is not None})
            assert result.rows[0]["distinct_values"] == expected, (
                f"{oracle.datasource_name}: count_distinct({logical!r}) "
                f"!= independent source count of {physical!r}"
            )
            checked += 1
    assert checked >= 3
    print(f"[{extract_case.workbook}] verified {checked} typed count_distinct queries against independent source")
