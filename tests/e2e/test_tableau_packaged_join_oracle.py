
from __future__ import annotations

import hashlib
import math
import re
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from collections import Counter
from pathlib import Path

import pytest
from tableauhyperapi import Connection, CreateMode, Date, HyperProcess, Telemetry, escape_name

FIXTURE_DIR = Path(__file__).resolve().parents[2] / "Demos/tableau_hierarchy_navigator"
DATASOURCE = "federated.1ht8aa21u4okwx1bajcky1634pkm (copy)"
HYPER_MEMBER = "Data/Datasources/MySQL Classic Models.hyper"
HYPER_SHA256 = "44d2574718807e6e8fe83e757e23b275f5abc95637a9f773d5d9c5185b585459"
ALIASES = {"employees": "e", "customers": "c", "payments": "p"}
EXPECTED_MAPS = {
    **{
        field: f"[employees].[{field}]"
        for field in "employeeNumber lastName firstName extension email officeCode reportsTo jobTitle".split()
    },
    **{
        field: f"[customers].[{field}]"
        for field in (
            "customerNumber customerName contactLastName contactFirstName phone addressLine1 "
            "addressLine2 city state postalCode country salesRepEmployeeNumber creditLimit"
        ).split()
    },
    **{field: f"[payments].[{field}]" for field in "checkNumber paymentDate amount".split()},
    "customerNumber (payments)": "[payments].[customerNumber]",
}
PHYSICAL_REF = re.compile(r"\[([^]]+)\]\.\[([^]]+)\]")
SOURCE_FROM = '''FROM ("Extract"."employees" AS e
LEFT JOIN "Extract"."customers" AS c
  ON e."employeeNumber" = c."salesRepEmployeeNumber")
LEFT JOIN "Extract"."payments" AS p
  ON c."customerNumber" = p."customerNumber"'''


def _source_shape(node: ET.Element) -> tuple:
    if node.get("type") == "table":
        assert len(node) == 0, "unexpected table relation contents"
        return "table", node.attrib["name"], node.attrib["table"]
    assert node.get("type") == "join", "expected explicit join relation"
    clauses = node.findall("./clause")
    assert len(clauses) == 1 and clauses[0].get("type") == "join"
    assert len(clauses[0]) == 1
    expression = clauses[0][0]
    assert expression.tag == "expression" and expression.get("op") == "="
    assert len(expression) == 2
    assert all(child.tag == "expression" and len(child) == 0 for child in expression)
    children = [child for child in node if child.tag == "relation"]
    assert len(children) == 2 and len(node) == 3
    return (
        node.attrib["join"],
        tuple(child.attrib["op"] for child in expression),
        *(_source_shape(child) for child in children),
    )


def _expected_shape(extract: bool) -> tuple:
    def leaf(table: str) -> tuple:
        return "table", table, f"[Extract].[{table}]" if extract else f"[{table}]"

    return (
        "left",
        ("[customers].[customerNumber]", "[payments].[customerNumber]"),
        (
            "left",
            ("[employees].[employeeNumber]", "[customers].[salesRepEmployeeNumber]"),
            leaf("employees"),
            leaf("customers"),
        ),
        leaf("payments"),
    )


def _read_gold(twbx: Path, tmp_path: Path) -> tuple[tuple[str, ...], list[tuple], tuple]:
    assert twbx.is_file(), f"retained public fixture missing: {twbx}"
    with zipfile.ZipFile(twbx) as archive:
        workbooks = [name for name in archive.namelist() if name.lower().endswith(".twb")]
        assert len(workbooks) == 1, "workbook member absent or ambiguous"
        datasources = [
            node
            for node in ET.fromstring(archive.read(workbooks[0])).findall(
                "./datasources/datasource"
            )
            if node.get("name") == DATASOURCE
        ]
        assert len(datasources) == 1, "joined datasource absent or ambiguous"
        mappings = {}
        for xpath, extract in (("./connection", False), ("./extract/connection", True)):
            connections = datasources[0].findall(xpath)
            assert len(connections) == 1, f"connection absent or ambiguous: {xpath}"
            connection = connections[0]
            roots = [child for child in connection if child.tag.endswith("relation")]
            assert len(roots) == 2
            assert {node.tag for node in roots} == {
                "_.fcp.ObjectModelEncapsulateLegacy.false...relation",
                "_.fcp.ObjectModelEncapsulateLegacy.true...relation",
            }
            assert all(_source_shape(node) == _expected_shape(extract) for node in roots), (
                f"original relation tree changed: {xpath}"
            )
            maps = connection.findall("./cols/map")
            assert len(maps) == 25
            mappings = {node.attrib["key"]: node.attrib["value"] for node in maps}
            assert mappings == {f"[{key}]": value for key, value in EXPECTED_MAPS.items()}, (
                f"original mappings changed, missing or ambiguous: {xpath}"
            )
        member = connection.attrib["dbname"].replace("\\", "/")
        assert member == HYPER_MEMBER and archive.namelist().count(member) == 1
        hyper_bytes = archive.read(member)
    assert (
        hashlib.sha256(hyper_bytes).hexdigest() == HYPER_SHA256
    ), "packaged Hyper member bytes changed"
    copied = tmp_path / "original-source.hyper"
    copied.write_bytes(hyper_bytes)
    logicals = tuple(sorted(key[1:-1] for key in mappings))
    projections = []
    for logical in logicals:
        match = PHYSICAL_REF.fullmatch(mappings[f"[{logical}]"])
        assert match is not None, f"not a direct physical mapping: {logical}"
        table, column = match.groups()
        projections.append(f"{ALIASES[table]}.{escape_name(column)} AS {escape_name(logical)}")

    with HyperProcess(
        Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""}
    ) as process:
        with Connection(process.endpoint, copied, CreateMode.NONE) as connection:
            base_counts = {
                table: connection.execute_scalar_query(
                    f'SELECT COUNT(*) FROM "Extract".{escape_name(table)}'
                )
                for table in ALIASES
            }
            assert base_counts == {"employees": 23, "customers": 122, "payments": 273}
            rows = [
                tuple(value.to_date() if isinstance(value, Date) else value for value in row)
                for row in connection.execute_list_query(
                    f"SELECT {', '.join(projections)} {SOURCE_FROM}"
                )
            ]
            aggregates = tuple(
                connection.execute_list_query(f"""SELECT COUNT(*), COUNT(p."amount"),
                SUM(p."amount"), SUM(p."amount" - c."creditLimit"),
                SUM(CASE WHEN c."customerNumber" IS NULL THEN 1 ELSE 0 END),
                SUM(CASE WHEN c."customerNumber" IS NOT NULL
                         AND p."customerNumber" IS NULL THEN 1 ELSE 0 END),
                COUNT(DISTINCT e."employeeNumber"), COUNT(DISTINCT c."customerNumber"),
                COUNT(DISTINCT p."checkNumber") {SOURCE_FROM}""")[0]
            )
    assert hashlib.sha256(copied.read_bytes()).hexdigest() == HYPER_SHA256
    assert (aggregates[0], aggregates[1], *aggregates[4:]) == (283, 273, 8, 2, 23, 100, 273)
    assert len(rows) == aggregates[0]
    return logicals, rows, aggregates


def _assert_rows_match(logicals: tuple[str, ...], gold: list[tuple], target: list[tuple]) -> None:
    assert len(target) == len(gold), "joined row count differs"
    for index, logical in enumerate(logicals):
        assert Counter(row[index] for row in target) == Counter(row[index] for row in gold), (
            f"logical field {logical!r} multiset differs"
        )
    assert Counter(target) == Counter(gold), "complete-row associations differ"


def _diagnostic_sums(logicals: tuple[str, ...], rows: list[tuple]) -> tuple[float, float]:
    amount, credit = logicals.index("amount"), logicals.index("creditLimit")
    return (
        math.fsum(row[amount] for row in rows if row[amount] is not None),
        math.fsum(
            row[amount] - row[credit]
            for row in rows
            if row[amount] is not None and row[credit] is not None
        ),
    )


@pytest.mark.parametrize("variant", ("legacy", "v2"))
def test_packaged_left_join_matches_independent_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, variant: str
) -> None:
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path))
    twbx = FIXTURE_DIR / f"hierarchy-navigator-{variant}.twbx"
    logicals, gold, aggregates = _read_gold(twbx, tmp_path)

    from core.importers.tableau import import_tableau, open_tableau_package
    from core.materialize_tableau import materialize_tableau_datasets

    with open_tableau_package(twbx) as package:
        assert tmp_path in package.data_root.parents
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        dataset = materialize_tableau_datasets(ast, package)[DATASOURCE]
    target = [tuple(row[logical] for logical in logicals) for row in dataset.rows]
    _assert_rows_match(logicals, gold, target)
    customer, payment = (
        logicals.index("customerNumber"),
        logicals.index("customerNumber (payments)"),
    )
    assert Counter((row[customer] is None, row[payment] is None) for row in target) == {
        (True, True): aggregates[4],
        (False, True): aggregates[5],
        (False, False): aggregates[0] - aggregates[4] - aggregates[5],
    }
    for actual, expected in zip(_diagnostic_sums(logicals, target), aggregates[2:4], strict=True):
        assert math.isclose(actual, expected, rel_tol=0, abs_tol=1e-6)

    for logical, wrong, changed in (
        ("customerNumber (payments)", "customerNumber", 2),
        ("employeeNumber", "salesRepEmployeeNumber", 8),
    ):
        index, wrong_index = logicals.index(logical), logicals.index(wrong)
        mutated = [
            tuple(row[wrong_index] if i == index else value for i, value in enumerate(row))
            for row in target
        ]
        assert sum((Counter(gold) - Counter(mutated)).values()) == changed
        with pytest.raises(AssertionError, match="logical field .* multiset differs"):
            _assert_rows_match(logicals, gold, mutated)

    amount, check, credit = (
        logicals.index(field) for field in ("amount", "checkNumber", "creditLimit")
    )
    first = next(
        i for i, row in enumerate(target) if row[amount] is not None and row[credit] is not None
    )
    other = next(
        i
        for i, row in enumerate(target)
        if row[amount] is not None
        and row[credit] is not None
        and row[amount] != target[first][amount]
        and row[check] != target[first][check]
    )
    shifted = [list(row) for row in target]
    shifted[first][amount], shifted[other][amount] = shifted[other][amount], shifted[first][amount]
    swapped = [tuple(row) for row in shifted]
    assert all(
        Counter(row[i] for row in swapped) == Counter(row[i] for row in gold)
        for i in range(len(logicals))
    )
    for actual, expected in zip(
        _diagnostic_sums(logicals, swapped), _diagnostic_sums(logicals, target), strict=True
    ):
        assert math.isclose(actual, expected, rel_tol=0, abs_tol=1e-6)
    with pytest.raises(AssertionError, match="complete-row associations differ"):
        _assert_rows_match(logicals, gold, swapped)
