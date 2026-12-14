from pathlib import Path

import pandas as pd
import pytest

from core.contracts.source_ast import NodeKind, OriginKind, SourceAST, SourceNode
from core.importers.tableau import import_tableau, open_tableau_package
from core.materialize_tableau import (
    PackagedDataError,
    _federate_frames,
    materialize_tableau_datasets,
    tableau_serving_mode,
)


def _source_ast() -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(
            node_id="root",
            kind=NodeKind.DOCUMENT,
            children=(
                SourceNode(
                    node_id="orders",
                    kind=NodeKind.DATASOURCE,
                    name="Orders",
                    attributes={"packaged_files": ["Data/orders.hyper"]},
                ),
                SourceNode(
                    node_id="live",
                    kind=NodeKind.DATASOURCE,
                    name="Live",
                    attributes={},
                ),
            ),
        ),
    )


def _ast_pure_extract() -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(
            node_id="root",
            kind=NodeKind.DOCUMENT,
            children=(
                SourceNode(
                    node_id="orders",
                    kind=NodeKind.DATASOURCE,
                    name="Orders",
                    attributes={"packaged_files": ["Data/orders.hyper"]},
                ),
            ),
        ),
    )


def _ast_pure_live() -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(
            node_id="root",
            kind=NodeKind.DOCUMENT,
            children=(
                SourceNode(
                    node_id="live",
                    kind=NodeKind.DATASOURCE,
                    name="Live",
                    attributes={},
                ),
            ),
        ),
    )


def _ast_partial() -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(
            node_id="root",
            kind=NodeKind.DOCUMENT,
            children=(
                SourceNode(
                    node_id="orders",
                    kind=NodeKind.DATASOURCE,
                    name="Orders",
                    attributes={"packaged_files": ["Data/orders.hyper"]},
                ),
                SourceNode(
                    node_id="extra",
                    kind=NodeKind.DATASOURCE,
                    name="Extra",
                    attributes={"packaged_files": ["Data/extra.hyper"]},
                ),
            ),
        ),
    )


def test_serving_mode_does_not_claim_extract_before_materialization() -> None:
    source_ast = _source_ast()

    assert tableau_serving_mode(source_ast, set()) == "unavailable"
    assert tableau_serving_mode(source_ast, {"Orders"}) == "mixed"


def test_serving_mode_pure_extract_after_materialization() -> None:
    assert tableau_serving_mode(_ast_pure_extract(), {"Orders"}) == "extract"


def test_serving_mode_pure_live() -> None:
    assert tableau_serving_mode(_ast_pure_live()) == "live"
    assert tableau_serving_mode(_ast_pure_live(), set()) == "live"


def test_serving_mode_partial_when_some_packaged_fail() -> None:
    assert tableau_serving_mode(_ast_partial(), {"Orders"}) == "partial"


def test_serving_mode_partial_when_none_materialized() -> None:
    assert tableau_serving_mode(_ast_partial(), set()) == "unavailable"


def test_simple_federation_preserves_duplicate_right_key_with_source_label() -> None:
    frames = {
        "Orders": pd.DataFrame({"CustomerId": [1, 2], "Amount": [10, 20]}),
        "Customers": pd.DataFrame({"CustomerId": [1, 2], "Region": ["West", "East"]}),
    }
    spec = {
        "kind": "join",
        "join": "left",
        "left": {"kind": "table", "name": "Orders"},
        "right": {"kind": "table", "name": "Customers"},
        "left_table": "Orders",
        "left_field": "CustomerId",
        "right_table": "Customers",
        "right_field": "CustomerId",
    }

    result = _federate_frames(frames, spec)

    assert list(result.columns) == ["CustomerId", "Amount", "CustomerId (Customers)", "Region"]
    assert result.to_dict(orient="records") == [
        {"CustomerId": 1, "Amount": 10, "CustomerId (Customers)": 1, "Region": "West"},
        {"CustomerId": 2, "Amount": 20, "CustomerId (Customers)": 2, "Region": "East"},
    ]


def test_nested_federation_resolves_parent_key_by_source_table() -> None:
    frames = {
        "A": pd.DataFrame({"id": [1, 2], "b_id": [10, 20], "a_value": ["a1", "a2"]}),
        "B": pd.DataFrame({"id": [10, 20], "b_value": ["b10", "b20"]}),
        "C": pd.DataFrame({"id": [10, 999], "c_value": ["c10", "c999"]}),
    }
    ab = {
        "kind": "join",
        "join": "inner",
        "left": {"kind": "table", "name": "A"},
        "right": {"kind": "table", "name": "B"},
        "left_table": "A",
        "left_field": "b_id",
        "right_table": "B",
        "right_field": "id",
    }
    spec = {
        "kind": "join",
        "join": "inner",
        "left": ab,
        "right": {"kind": "table", "name": "C"},
        "left_table": "B",
        "left_field": "id",
        "right_table": "C",
        "right_field": "id",
    }

    result = _federate_frames(frames, spec)

    assert result.to_dict(orient="records") == [
        {
            "id": 1,
            "b_id": 10,
            "a_value": "a1",
            "id (B)": 10,
            "b_value": "b10",
            "id (C)": 10,
            "c_value": "c10",
        }
    ]


def test_full_outer_federation_preserves_both_source_keys() -> None:
    frames = {
        "A": pd.DataFrame({"id": [1, 2], "a_value": ["a1", "a2"]}),
        "B": pd.DataFrame({"id": [2, 3], "b_value": ["b2", "b3"]}),
    }
    spec = {
        "kind": "join",
        "join": "full",
        "left": {"kind": "table", "name": "A"},
        "right": {"kind": "table", "name": "B"},
        "left_table": "A",
        "left_field": "id",
        "right_table": "B",
        "right_field": "id",
    }

    result = _federate_frames(frames, spec)

    assert list(result.columns) == ["id", "a_value", "id (B)", "b_value"]
    assert len(result.index) == 3
    rows = result.sort_values(["id", "id (B)"], na_position="last").to_dict(orient="records")
    assert rows[0]["id"] == 1 and pd.isna(rows[0]["id (B)"])
    assert rows[1]["id"] == 2 and rows[1]["id (B)"] == 2
    unmatched_right = next(row for row in rows if row["b_value"] == "b3")
    assert pd.isna(unmatched_right["id"])
    assert unmatched_right["id (B)"] == 3


def test_missing_table_alias_fails_closed_when_multiple_physical_sheets_exist() -> None:
    frames = {
        "A": pd.DataFrame({"id": [1]}),
        "B": pd.DataFrame({"id": [1]}),
    }

    with pytest.raises(PackagedDataError, match="alias is absent"):
        _federate_frames(frames, {"kind": "table", "name": "MissingAlias"})


def test_real_hierarchy_package_materializes_nested_hyper_federations() -> None:
    source = Path("Demos/tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx")

    with open_tableau_package(source) as package:
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        datasets = materialize_tableau_datasets(ast, package)

    nested = [
        datasource
        for datasource in ast.root.children
        if isinstance(datasource.attributes.get("federation"), dict)
        and datasource.attributes["federation"].get("kind") == "join"
        and isinstance(datasource.attributes["federation"].get("left"), dict)
        and datasource.attributes["federation"]["left"].get("kind") == "join"
    ]
    assert len(nested) >= 2
    row_counts = sorted(len(datasets[datasource.name].rows) for datasource in nested)
    assert 23 in row_counts
    assert 283 in row_counts


def test_real_related_hyper_extract_preserves_order_totals_and_lookup_keys() -> None:
    from datetime import date
    from math import fsum

    with open_tableau_package(Path("Demos/Sample Superstore Dashboard.twbx")) as package:
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        dataset, = materialize_tableau_datasets(ast, package).values()

    rows = dataset.rows
    assert len(rows) == 9994
    assert min(row["Order Date"] for row in rows) == date(2017, 1, 3)
    assert fsum(row["Sales"] for row in rows) == pytest.approx(2297200.8603, abs=1e-7)
    assert fsum(row["Profit"] for row in rows) == pytest.approx(286397.0217, abs=1e-7)
    assert sum(row["Quantity"] for row in rows) == 37873
    assert all(row["Person"] and row["Region (People)"] == row["Region"] for row in rows)
    returned = [row for row in rows if row["Returned"] == "Yes"]
    assert len(returned) == 800
    assert len({row["Order ID"] for row in returned}) == 296
    assert all(row["Order ID (Returns)"] == row["Order ID"] for row in returned)


def test_packaged_csv_coerces_values_to_declared_twb_datatypes(tmp_path: Path) -> None:
    import zipfile

    twbx = tmp_path / "typed.twbx"
    twb = (
        "<workbook version='18.1'>"
        "<datasources><datasource name='Orders' inline='true' version='18.1'>"
        "<connection class='csvf' filename='Data/orders.csv' />"
        "<column datatype='integer' name='[OrderID]' role='dimension' />"
        "<column datatype='string' name='[Region]' role='dimension' />"
        "<column datatype='real' name='[Sales]' role='measure' />"
        "</datasource></datasources></workbook>"
    )
    with zipfile.ZipFile(twbx, "w") as archive:
        archive.writestr("typed.twb", twb)
        archive.writestr("Data/orders.csv", "OrderID,Region,Sales\n1,West,120.5\n2,East,80\n")

    with open_tableau_package(twbx) as package:
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        datasets = materialize_tableau_datasets(ast, package)

    rows = datasets["Orders"].rows
    assert rows[0]["OrderID"] == 1 and isinstance(rows[0]["OrderID"], int)
    assert rows[0]["Sales"] == 120.5 and isinstance(rows[0]["Sales"], float)
    assert rows[1]["Region"] == "East"
    assert sum(row["Sales"] for row in rows) == 200.5


@pytest.mark.parametrize("namespace", ["", " xmlns='urn:tableau:test'"])
@pytest.mark.parametrize("physical_reference", ["[Extract].[id1]", "[WrongTable].[id1]", "[Extract].[missing]"])
def test_extract_bindings_project_from_original_physical_values(
    tmp_path: Path, namespace: str, physical_reference: str,
) -> None:
    from collections import Counter

    from tableauhyperapi import Connection, CreateMode, HyperProcess, Telemetry

    data = tmp_path / "Data"
    data.mkdir()
    source_rows = [(11, None, 101), (None, 22, 102), (13, 23, 103)]
    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""}) as process:
        with Connection(process.endpoint, str(data / "bound.hyper"), CreateMode.CREATE_AND_REPLACE) as connection:
            connection.execute_command('CREATE SCHEMA "Extract"')
            connection.execute_command('CREATE TABLE "Extract"."Extract" ("id" BIGINT, "id1" BIGINT, "id2" BIGINT)')
            connection.execute_command('INSERT INTO "Extract"."Extract" VALUES (11, NULL, 101), (NULL, 22, 102), (13, 23, 103)')
    workbook = tmp_path / "bound.twb"
    workbook.write_text(
        f"<workbook{namespace}><datasources><datasource name='People'>"
        "<extract><connection class='hyper' dbname='Data/bound.hyper'><cols>"
        f"<map key='[id]' value='{physical_reference}' />"
        "<map key='[id1]' value='[Extract].[id2]' />"
        "<map key='[id2]' value='[Extract].[id]' />"
        "<map key='[id (table7)]' value='[Extract].[id]' />"
        "</cols></connection></extract>"
        "<column name='[id]' datatype='integer' /><column name='[id1]' datatype='integer' />"
        "<column name='[id2]' datatype='integer' /><column name='[id (table7)]' datatype='integer' />"
        "</datasource></datasources></workbook>", encoding="utf-8",
    )

    with open_tableau_package(workbook) as package:
        ast = import_tableau(package.workbook_path, workspace_root=package.data_root)
        if physical_reference != "[Extract].[id1]":
            with pytest.raises(PackagedDataError, match="mapping is absent or ambiguous"):
                materialize_tableau_datasets(ast, package)
            return
        result = materialize_tableau_datasets(ast, package)["People"]

    assert len(result.rows) == len(source_rows)
    assert result.columns == ("id", "id1", "id2", "id (table7)")
    for logical, physical_index in (("id", 1), ("id1", 2), ("id2", 0), ("id (table7)", 0)):
        assert Counter(row[logical] for row in result.rows) == Counter(row[physical_index] for row in source_rows)
        assert sum(row[logical] is not None for row in result.rows) == sum(row[physical_index] is not None for row in source_rows)


def test_extract_mapping_is_not_applied_to_packaged_live_csv(tmp_path: Path) -> None:
    (tmp_path / "live.csv").write_text("id,id1\n11,22\n", encoding="utf-8")
    workbook = tmp_path / "live.twb"
    workbook.write_text(
        "<workbook><datasources><datasource name='People'>"
        "<connection class='textscan' filename='live.csv' />"
        "<extract><connection class='hyper' dbname='missing.hyper'><cols>"
        "<map key='[id]' value='[Extract].[id1]' />"
        "</cols></connection></extract><column name='[id]' datatype='integer' />"
        "</datasource></datasources></workbook>", encoding="utf-8",
    )

    with open_tableau_package(workbook) as package:
        result = materialize_tableau_datasets(import_tableau(workbook), package)["People"]

    assert result.rows[0]["id"] == 11


def test_extract_bindings_preserve_qualified_join_columns(tmp_path: Path) -> None:
    from tableauhyperapi import Connection, CreateMode, HyperProcess, Telemetry

    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""}) as process:
        with Connection(process.endpoint, str(tmp_path / "joined.hyper"), CreateMode.CREATE_AND_REPLACE) as connection:
            connection.execute_command('CREATE SCHEMA "Extract"')
            for table, scores in (("Left", (10, 20)), ("Right", (100, 200))):
                connection.execute_command(f'CREATE TABLE "Extract"."{table}" ("id" BIGINT, "score" BIGINT)')
                connection.execute_command(f'INSERT INTO "Extract"."{table}" VALUES (1, {scores[0]}), (2, {scores[1]})')
    workbook = tmp_path / "joined.twb"
    workbook.write_text(
        "<workbook><datasources><datasource name='Joined'>"
        "<extract><connection class='hyper' dbname='joined.hyper'>"
        "<relation type='join' join='inner'><clause><expression op='='>"
        "<expression op='[Left].[id]' /><expression op='[Right].[id]' />"
        "</expression></clause><relation type='table' name='Left' />"
        "<relation type='table' name='Right' /></relation><cols>"
        "<map key='[score]' value='[Right].[score]' />"
        "<map key='[score (Right)]' value='[Left].[score]' />"
        "</cols></connection></extract>"
        "<column name='[score]' /><column name='[score (Right)]' />"
        "</datasource></datasources></workbook>", encoding="utf-8",
    )

    with open_tableau_package(workbook) as package:
        result = materialize_tableau_datasets(import_tableau(workbook), package)["Joined"]

    assert [(row["score"], row["score (Right)"]) for row in result.rows] == [(100, 10), (200, 20)]


def test_hyper_relationships_preserve_primary_grain_and_reject_conflicting_values(tmp_path: Path) -> None:
    from tableauhyperapi import Connection, CreateMode, HyperProcess, Telemetry

    path = tmp_path / "related.hyper"
    workbook = tmp_path / "related.twb"
    workbook.write_text(
        "<workbook><datasources><datasource name='Related'>"
        "<connection><relation type='table' name='Lines'/></connection>"
        "<extract><connection class='hyper' dbname='related.hyper'><cols>"
        "<map key='[Invoice]' value='[Lines_A].[id]'/><map key='[Amount]' value='[Lines_A].[value]'/>"
        "<map key='[Ref]' value='[Flags_B].[id]'/><map key='[Flag]' value='[Flags_B].[value]'/>"
        "</cols></connection></extract>"
        "<object-graph><relationships><relationship><expression op='='>"
        "<expression op='[Invoice]'/><expression op='[Ref]'/></expression>"
        "<first-end-point object-id='Lines_A'/><second-end-point object-id='Flags_B'/>"
        "</relationship></relationships></object-graph></datasource></datasources></workbook>",
        encoding="utf-8",
    )
    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""}) as process:
        with Connection(process.endpoint, str(path), CreateMode.CREATE_AND_REPLACE) as connection:
            connection.execute_command('CREATE TABLE "Lines_A" (id BIGINT, value BIGINT)')
            connection.execute_command('CREATE TABLE "Flags_B" (id BIGINT, value BIGINT)')
            connection.execute_command('INSERT INTO "Lines_A" VALUES (1, 10), (1, 10), (2, 30)')
            connection.execute_command('INSERT INTO "Flags_B" VALUES (1, 42), (1, 42)')
        with open_tableau_package(workbook) as package:
            ast = import_tableau(workbook)
            dataset = materialize_tableau_datasets(ast, package, max_rows=3)["Related"]
            assert sorted((row["Invoice"], row["Amount"], row["Ref"], row["Flag"]) for row in dataset.rows) == [
                (1, 10, 1, 42), (1, 10, 1, 42), (2, 30, None, None),
            ]
            with Connection(process.endpoint, str(path), CreateMode.NONE) as connection:
                connection.execute_command('INSERT INTO "Flags_B" VALUES (1, 43)')
            with pytest.raises(PackagedDataError, match="relationship"):
                materialize_tableau_datasets(ast, package)


def test_materialize_tableau_skip_oversized_and_max_cells(tmp_path: Path) -> None:
    from tableauhyperapi import Connection, CreateMode, HyperProcess, Telemetry

    small_hyper = tmp_path / "small.hyper"
    large_hyper = tmp_path / "large.hyper"
    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters={"log_config": ""}) as process:
        with Connection(process.endpoint, str(small_hyper), CreateMode.CREATE_AND_REPLACE) as conn:
            conn.execute_command('CREATE TABLE "Extract" (id BIGINT, v BIGINT)')
            conn.execute_command('INSERT INTO "Extract" VALUES (1, 10), (2, 20)')
        with Connection(process.endpoint, str(large_hyper), CreateMode.CREATE_AND_REPLACE) as conn:
            conn.execute_command('CREATE TABLE "Extract" (id BIGINT, v BIGINT)')
            conn.execute_command(
                'INSERT INTO "Extract" VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5)'
            )

    workbook = tmp_path / "multi.twb"
    workbook.write_text(
        "<workbook><datasources>"
        "<datasource name='Small'><extract><connection class='hyper' dbname='small.hyper'/></extract>"
        "<column name='[id]' datatype='integer'/><column name='[v]' datatype='integer'/></datasource>"
        "<datasource name='Large'><extract><connection class='hyper' dbname='large.hyper'/></extract>"
        "<column name='[id]' datatype='integer'/><column name='[v]' datatype='integer'/></datasource>"
        "</datasources></workbook>",
        encoding="utf-8",
    )
    with open_tableau_package(workbook) as package:
        ast = import_tableau(workbook)
        with pytest.raises(PackagedDataError, match="row limit"):
            materialize_tableau_datasets(ast, package, max_rows=3)
        partial = materialize_tableau_datasets(
            ast, package, max_rows=3, max_cells=10, skip_oversized=True
        )
        assert list(partial) == ["Small"]
        assert len(partial["Small"].rows) == 2
        assert tableau_serving_mode(ast, partial) == "partial"
