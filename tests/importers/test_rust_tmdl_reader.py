from __future__ import annotations

import json
import logging
from pathlib import Path
from typing import Any

import pytest

from core.importers.powerbi import rust_tmdl_reader as bridge
from core.importers.powerbi.tmdl_reader import TmdlBlock, _parse_tmdl_python, parse_tmdl
from core.rust_binary import workspace_binary
from core.rust_bridge import _same

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-tmdl-reader")
LOGGER = "core.importers.powerbi.rust_tmdl_reader"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release tmdl-reader worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_parity(monkeypatch: pytest.MonkeyPatch, text: str) -> list[TmdlBlock]:
    expected = _parse_tmdl_python(text)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = parse_tmdl(text)
    assert _same(dispatched, expected, ordered_mapping=True)
    return dispatched


@pytest.mark.parametrize(
    "text",
    [
        "table Facts\n\tcolumn Seg = ```\n\t\t\t1 + 2\n",
        "role Readers\n\ttablePermission Facts = ```\n\t\t[Region] = \"West\"\n",
    ],
)
def test_unterminated_fences_match_python_error(monkeypatch: pytest.MonkeyPatch, text: str) -> None:
    with pytest.raises(ValueError, match="^Unterminated fenced TMDL expression$") as expected:
        _parse_tmdl_python(text)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(ValueError) as actual:
        parse_tmdl(text)
    assert actual.type is expected.type
    assert actual.value.args == expected.value.args


def test_tables_columns_measures_and_calculated_columns_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    text = (
        "table Sales\n"
        "\tlineageTag: 11111111-1111-1111-1111-111111111111\n"
        "\tdataCategory: Regular\n"
        "\tcolumn Amount\n"
        "\t\tdataType: double\n"
        "\t\tsummarizeBy: sum\n"
        "\t\tsourceColumn: Amount\n"
        "\tcalculatedColumn Bucket = IF(Sales[Amount] > 10, \"High\", \"Low\")\n"
        "\t\tdataType: string\n"
        "\tcolumn Segment =\n"
        "\t\t\tSWITCH(\n"
        "\t\t\t\tTRUE(),\n"
        "\t\t\t\tISBLANK(Sales[Amount]), \"Missing\",\n"
        "\t\t\t\t\"Present\"\n"
        "\t\t\t)\n"
        "\t\tdataType: string\n"
        "\t\tannotation Retained = source = let x = 1 in x\n"
        "\tmeasure 'Gross Margin %' = DIVIDE(SUM(Sales[Profit]), SUM(Sales[Amount]))\n"
        "\t\tformatString: 0.00%\n"
    )
    blocks = _assert_parity(monkeypatch, text)
    assert len(blocks) == 1
    table = blocks[0]
    assert list(table.properties.keys()) == ["lineageTag", "dataCategory"]
    assert table.children[1].keyword == "calculatedColumn"
    assert table.children[2].expression.startswith("SWITCH(")
    assert table.children[3].name == "Gross Margin %"


def test_property_insertion_order_and_update_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    text = (
        "table Sales\n"
        "\tzKey: first\n"
        "\taKey: second\n"
        "\tmKey: third\n"
        "\tzKey: updated\n"
    )
    blocks = _assert_parity(monkeypatch, text)
    assert list(blocks[0].properties.items()) == [
        ("zKey", "updated"),
        ("aKey", "second"),
        ("mKey", "third"),
    ]


def test_escaped_single_quoted_names_and_equals_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    text = (
        "table 'Owner''s = Sales'\n"
        "\tcolumn 'It''s = Group' = 'Owner''s = Sales'[Amount]\n"
        "\t\tdataType: double\n"
        "\tmeasure 'A''B = C' =\n"
        "\t\t\t'O''Brien = Model'[annotation = value]]name]\n"
    )
    blocks = _assert_parity(monkeypatch, text)
    assert blocks[0].name == "Owner's = Sales"
    assert blocks[0].children[0].name == "It's = Group"
    assert blocks[0].children[0].expression == "'Owner''s = Sales'[Amount]"
    assert blocks[0].children[1].name == "A'B = C"


def test_fenced_and_non_fenced_m_partitions_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    text = (
        "table Sales\n"
        "\tpartition P1 = m\n"
        "\t\tmode: import\n"
        "\t\tsource =\n"
        "\t\t\tlet\n"
        "\t\t\t\tInner = let\n"
        "\t\t\t\t\t\"quoted\" = \"dataType: string\",\n"
        "\t\t\t\t\tValue = \"first\n"
        "\t\t\t\t\tannotation Trap = 1\n"
        "\t\t\t\t\tlast\"\n"
        "\t\t\t\t\tin Inner\n"
        "\n"
        "\t\t\tin Inner\n"
        "\t\tannotation Retained = x = y\n"
        "\tpartition P2 = m\n"
        "\t\tmode: import\n"
        "\t\tsource = ```\n"
        "\t\t\tlet\n"
        "\t\t\t\tSource = Sql.Database(\"srv\", \"db\")\n"
        "\t\t\tin Source  \n"
        "\n"
        "\t\t\t```\n"
        "\t\tannotation FencedNote = ok\n"
    )
    blocks = _assert_parity(monkeypatch, text)
    p1, p2 = blocks[0].children
    assert p1.child("source") is not None
    p2_source = p2.child("source")
    assert p2_source is not None
    assert p2_source.expression.endswith("in Source  \n")


@pytest.mark.parametrize(
    "snippet",
    [
        "",
        "   \n\t\n",
        "table Facts\n\tcolumn Seg = ```\n\t\t\t```\n\t\tdataType: string\n",
        "table Facts\n\tcolumn Seg = SUM(Facts[A])\n\t\t\t+ 1\n\t\tdataType: double\n",
        "table Facts\n\tcolumn Seg =\n\t\t\tSUM(Facts[A])\n\t\t+ 1\n\t\tdataType: double\n",
        "table Facts\n\tcolumn Seg =\n\t\t\tSUM(Facts[A])\n\t\tvar x = 1\n",
        "table Facts\n\tcolumn Seg =\n\t\tdataType: string\n",
        "table Facts\n\tcolumn Seg = ```\n\t\t\t1 + 2\n\t\t\t\t```\n",
        "table Facts\n\tcolumn Seg =\n\n\t\t\t1 +\n\t\t\t  \n\t\t\t2  \n\n\t\tdataType: int64\n",
        "table Facts\n\tcolumn Seg =\n\t\t\tVAR annotation = 1\n\t\t\tRETURN annotation\n",
        "table Facts\r\n\tcolumn C\r\n\t\tdataType: string\r\n",
        "table Facts\u2028\tcolumn C\x0c\t\tdataType: string\x85",
        "table 'Caf\u00e9'\n\tcolumn 'M\u00e9trica' = 1\n\t\tformatString: \u20ac#,0.00\n",
    ],
)
def test_edge_cases_and_line_endings_parity(
    monkeypatch: pytest.MonkeyPatch, snippet: str
) -> None:
    _assert_parity(monkeypatch, snippet)


def test_legacy_role_and_table_permission_indentation_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    text = (
        "role 'West Readers'\n"
        "\tmodelPermission: read\n"
        "\ttablePermission Facts =\n"
        "\t\t[Category] = \"A\"\n"
        "\n"
        "\t\t\t&& [Other] = \"B\"\n"
        "\ttablePermission Sales = [Region] = \"West\"\n"
        "\tannotation Note = preserved\n"
        "table AfterRole\n"
        "\tcolumn Id\n"
    )
    blocks = _assert_parity(monkeypatch, text)
    role, table = blocks
    assert role.name == "West Readers"
    assert role.properties == {"modelPermission": "read"}
    assert role.raw_text == "role 'West Readers'\n\tmodelPermission: read"
    assert role.children[0].expression == '[Category] = "A"\n&& [Other] = "B"'
    assert role.children[1].expression == '[Region] = "West"'
    assert role.children[2].expression == "preserved"
    assert table.name == "AfterRole"


def test_shadow_mode_logs_match_mismatch_rejected_and_python_error(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)

    text = "table Sales\n\tcolumn Amount\n\t\tdataType: double\n"
    result = parse_tmdl(text)
    assert len(result) == 1
    assert "rust_tmdl_reader status=match" in caplog.text

    caplog.clear()
    monkeypatch.setattr(
        bridge,
        "parse_tmdl_native",
        lambda _text: [TmdlBlock(keyword="table", signature="Other", name="Other")],
    )
    result2 = parse_tmdl(text)
    assert result2 == result
    assert "rust_tmdl_reader status=mismatch" in caplog.text

    caplog.clear()

    def raise_native(_text: str) -> list[TmdlBlock]:
        raise bridge.RustTmdlReaderError("worker failed")

    monkeypatch.setattr(bridge, "parse_tmdl_native", raise_native)
    result3 = parse_tmdl(text)
    assert result3 == result
    assert "rust_tmdl_reader status=rejected" in caplog.text

    caplog.clear()

    def broken_oracle(_text: str) -> list[TmdlBlock]:
        raise RuntimeError("oracle boom")

    with pytest.raises(RuntimeError, match="oracle boom"):
        bridge.dispatch_parse_tmdl(text, broken_oracle)
    assert "rust_tmdl_reader status=python_error" in caplog.text


def test_rust_mode_fails_closed_without_fallback(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(ROOT / "rust/tmdl-reader/missing.exe"))
    with pytest.raises(bridge.RustTmdlReaderError):
        parse_tmdl("table Sales\n")


def test_native_rejects_oversized_text_and_non_str() -> None:
    bad_input: Any = 123
    with pytest.raises(bridge.RustTmdlReaderError):
        bridge.parse_tmdl_native(bad_input)
    oversized = "a" * (bridge.MAX_TEXT_BYTES + 1)
    with pytest.raises(bridge.RustTmdlReaderError, match="budget"):
        bridge.parse_tmdl_native(oversized)


def test_native_rejects_invalid_block_shape(monkeypatch: pytest.MonkeyPatch) -> None:
    bad_payload: dict[str, Any] = {
        "protocol": bridge.PROTOCOL,
        "status": "ok",
        "blocks": [{"keyword": "table"}],
    }
    monkeypatch.setattr(
        bridge, "_invoke", lambda _p, _d: json.dumps(bad_payload).encode("utf-8")
    )
    with pytest.raises(bridge.RustTmdlReaderError):
        bridge.parse_tmdl_native("table Sales\n")
