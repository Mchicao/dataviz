import base64
import json
import shutil
import zlib
from pathlib import Path

import pytest

from core.materialize_powerbi import SourceUnavailable, hydrate_powerbi_datasets
from tests.importers.test_materialize_powerbi import _decoder, _document, _table

_NATIVE_QUERY = '''let
    Source = Table.FromRows(Json.Document(Binary.Decompress(Binary.FromText("i45WSlSKjQUA", BinaryEncoding.Base64), Compression.Deflate)), let _t = ((type text) meta [Serialized.Text = true]) in type table [Column1 = _t]),
    #"Changed Type" = Table.TransformColumnTypes(Source,{{"Column1", type text}})
in
    #"Changed Type"'''


def _enter_data(rows: list[list[object]]) -> str:
    return _native_rows(rows, [("Order ID", "Int64.Type"), ("Label", "type text")])


def _native_rows(rows: list[list[object]], columns: list[tuple[str, str]]) -> str:
    compressor = zlib.compressobj(wbits=-15)
    original = json.dumps(rows, ensure_ascii=False, separators=(",", ":")).encode()
    payload = base64.b64encode(compressor.compress(original) + compressor.flush()).decode()
    fields = ", ".join(f'#"{name}" = cellType' for name, _ in columns)
    transforms = ", ".join(f'{{"{name}", {kind}}}' for name, kind in columns)
    return f'''let
    Source = Table.FromRows(Json.Document(Binary.Decompress(Binary.FromText("{payload}", BinaryEncoding.Base64), Compression.Deflate)), let cellType = ((type nullable text) meta [Serialized.Text = true]) in type table [{fields}]),
    #"Changed Type" = Table.TransformColumnTypes(Source, {{{transforms}}})
in
    #"Changed Type"'''


def test_original_desktop_enter_data_payload() -> None:
    decoded, _ = _decoder().decode(_NATIVE_QUERY, timeout_seconds=30, max_output_bytes=4096)
    assert decoded.columns == ("Column1",)
    assert decoded.types == ("text",)
    assert decoded.rows == (("a",),)


@pytest.mark.parametrize(
    "rows",
    [[], [[None, ""], ["0", None]], [["9007199254740992", "雪"], ["-9007199254740992", 'a"b']]],
)
def test_native_enter_data_hydrates_exact_typed_dataset(rows: list[list[object]]) -> None:
    expression = _enter_data(rows)
    document = _document(
        _table(
            "Entered", [("Order ID", "int64", "Order ID"), ("Label", "string", "Label")], expression
        )
    )
    result = hydrate_powerbi_datasets(document, _decoder())
    assert result.sources["Entered"].reason is None
    dataset = result.datasets["Entered"]
    assert dataset.columns == ("Order ID", "Label")
    assert [dict(row) for row in dataset.rows] == [
        {"Order ID": None if row[0] is None else int(row[0]), "Label": row[1]} for row in rows
    ]


@pytest.mark.parametrize(
    "value",
    ["", "4.5", "4.0", "1e2", "9007199254740993", "-9007199254740993", "NaN", "1,000", " 4 "],
)
def test_enter_data_never_guesses_scalar_conversion(value: str) -> None:
    with pytest.raises(SourceUnavailable, match="m_unsupported"):
        _decoder().decode(_enter_data([[value, "x"]]), timeout_seconds=30, max_output_bytes=4096)


def test_enter_data_extra_step_is_not_ignored_and_table_is_all_or_nothing() -> None:
    supported = _enter_data([["7", "x"]])
    unsupported = supported.replace(
        '\nin\n    #"Changed Type"',
        ', Extra = Table.SelectRows(#"Changed Type", each true)\nin\n    Extra',
    )
    document = _document(
        _table("Good", [("Order ID", "int64", "Order ID")], supported),
        _table("Bad", [("Order ID", "int64", "Order ID")], unsupported),
    )
    result = hydrate_powerbi_datasets(document, _decoder())
    assert set(result.datasets) == {"Good"}
    assert result.sources["Bad"].reason == "m_unsupported"


@pytest.mark.parametrize(
    "metadata",
    [
        '[Serialized.Text = File.Contents("x")]',
        '[Serialized.Text = true, Extra = Web.Contents("x")]',
        "[Serialized.Text = each true]",
    ],
)
def test_native_metadata_is_literal_only(metadata: str) -> None:
    expression = _NATIVE_QUERY.replace("[Serialized.Text = true]", metadata)
    with pytest.raises(SourceUnavailable, match="m_unsupported"):
        _decoder().decode(expression, timeout_seconds=30, max_output_bytes=4096)


def test_native_enter_data_uses_configured_handler_without_dataset_injection(
    tmp_path: Path,
) -> None:
    from tests.platform.test_migration_job import (
        _SHOWCASE,
        _run_powerbi,
        _showcase_source_rows,
    )

    project = tmp_path / "native-enter-data"
    shutil.copytree(_SHOWCASE, project)
    original = _showcase_source_rows()
    columns = [
        ("OrderId", "Int64.Type"),
        ("Region", "type text"),
        ("Category", "type text"),
        ("Month", "type text"),
        ("Revenue", "Int64.Type"),
        ("Cost", "Int64.Type"),
        ("Units", "Int64.Type"),
    ]
    native = _native_rows([[str(row[name]) for name, _ in columns] for row in original], columns)
    table = project / "RetailOperations.SemanticModel/definition/tables/Orders.tmdl"
    header, source = table.read_text(encoding="utf-8").split("\t\tsource =\n", 1)
    _, measures = source.split("\n\tmeasure ", 1)
    expression = "\n".join(f"\t\t\t{line}" for line in native.splitlines())
    table.write_text(
        f"{header}\t\tsource =\n{expression}\n\n\tmeasure {measures}", encoding="utf-8"
    )

    completion = _run_powerbi(tmp_path, project, _decoder())

    dataset = completion.materialization["datasets"]["Orders"]
    assert [dict(row) for row in dataset.rows] == original
    assert len(dataset.rows) == 12
    assert completion.result["runtime_materialized"] is True
    states = completion.materialization["runtime_results"]["visuals"].values()
    assert [
        state["measure:TotalRevenue"]
        for state in states
        if isinstance(state.get("measure:TotalRevenue"), int)
    ] == [790]
    assert [
        state["measure:GrossProfit"]
        for state in states
        if isinstance(state.get("measure:GrossProfit"), int)
    ] == [376]
