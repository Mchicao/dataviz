import json
import os
import sys
from pathlib import Path

import pytest

from core.contracts.provenance import OriginKind
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi.rust_engine import RustImportFailed, run_bounded
from core.materialize_powerbi import (
    DecoderUnavailable,
    EmbeddedMDecoder,
    HydrationLimits,
    SourceUnavailable,
    hydrate_powerbi_datasets,
    parse_decoder_output,
)
from core.rust_binary import workspace_binary

_OK = {"protocol": "dataviz.embedded-m.v1", "status": "ok"}


def _envelope(columns: list[str], types: list[str], rows: list[list[object]]) -> bytes:
    return json.dumps({**_OK, "table": {"columns": columns, "types": types, "rows": rows}}).encode()


@pytest.mark.parametrize(
    ("output", "reason"),
    [
        (b'{"protocol":"dataviz.embedded-m.v1","status":"budget"}', "m_budget"),
        (
            b'{"protocol":"dataviz.embedded-m.v1","status":"unsupported","code":"x"}',
            "decoder_protocol",
        ),
        (b'{"protocol":"other","status":"ok"}', "decoder_protocol"),
        (
            b'{"protocol":"dataviz.embedded-m.v1","protocol":"dataviz.embedded-m.v1"}',
            "decoder_malformed_output",
        ),
        (b"", "decoder_malformed_output"),
        (_envelope(["A"], ["int64"], [[1.0]]), "decoder_malformed_output"),
        (_envelope(["A"], ["int64"], [[True]]), "decoder_protocol"),
        (_envelope(["A"], ["int64"], [[2**53 + 1]]), "decoder_protocol"),
        (_envelope(["A"], ["text"], [[1]]), "decoder_protocol"),
        (_envelope(["A"], ["int64"], [[1, 2]]), "decoder_protocol"),
        (_envelope(["A", "A"], ["int64", "int64"], []), "decoder_protocol"),
        (_envelope(["A"], ["number"], []), "decoder_protocol"),
        (
            b'{"protocol":"dataviz.embedded-m.v1","status":"ok","table":{"columns":["A"],'
            b'"types":["any"],"rows":[[NaN]]}}',
            "decoder_malformed_output",
        ),
    ],
)
def test_decoder_envelope_is_strict(output: bytes, reason: str) -> None:
    expected = SourceUnavailable if reason.startswith("m_") else DecoderUnavailable
    with pytest.raises(expected) as exc_info:
        parse_decoder_output(output)
    assert exc_info.value.reason == reason


def test_decoder_envelope_preserves_exact_scalars() -> None:
    decoded = parse_decoder_output(
        _envelope(
            ["A", "B", "C"],
            ["int64", "text", "logical"],
            [[-(2**53), "", False], [None, None, None]],
        )
    )
    assert decoded.rows == ((-(2**53), "", False), (None, None, None))


def test_bounded_runner_feeds_stdin_and_enforces_time() -> None:
    echo = [
        sys.executable,
        "-I",
        "-c",
        "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())",
    ]
    assert run_bounded(echo, input_bytes=b"payload", timeout_seconds=30) == b"payload"
    ignore = [sys.executable, "-I", "-c", "print('done')"]
    assert (
        run_bounded(ignore, input_bytes=b"x" * (8 * 1024 * 1024), timeout_seconds=30).strip()
        == b"done"
    )
    sleeper = [sys.executable, "-I", "-c", "import time; time.sleep(30)"]
    with pytest.raises(RustImportFailed) as exc_info:
        run_bounded(sleeper, input_bytes=b"x", timeout_seconds=0.5)
    assert exc_info.value.code == "timeout"


def _decoder() -> EmbeddedMDecoder:
    configured = os.environ.get("DATAVIZ_EMBEDDED_M_DECODER_TEST_BINARY", "").strip()
    binary = Path(configured) if configured else workspace_binary("embedded")
    if not binary.is_file():
        pytest.skip(
            "Rust embedded M decoder is not built; set DATAVIZ_EMBEDDED_M_DECODER_TEST_BINARY"
        )
    return EmbeddedMDecoder.from_path(binary.resolve())


def _table(name: str, columns: list[tuple[str, str, str]], expression: str) -> SourceNode:
    children = [
        SourceNode(
            node_id=f"{name}-{field}",
            kind=NodeKind.FIELD,
            origin_kind=OriginKind.POWER_BI,
            origin_tag="column",
            name=field,
            attributes={"tmdl_data_type": data_type, "source_column": source},
        )
        for field, data_type, source in columns
    ]
    children.append(
        SourceNode(
            node_id=f"{name}-partition",
            kind=NodeKind.RELATIONSHIP,
            origin_kind=OriginKind.POWER_BI,
            origin_tag="partition",
            name=name,
            attributes={
                "mode": "import",
                "source_kind": "m",
                "table": name,
                "source_expression": expression,
            },
        )
    )
    return SourceNode(
        node_id=name,
        kind=NodeKind.DATASOURCE,
        origin_kind=OriginKind.POWER_BI,
        origin_tag="table",
        name=name,
        children=tuple(children),
    )


def _document(*tables: SourceNode) -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.POWER_BI,
        root=SourceNode(
            node_id="root", kind=NodeKind.DOCUMENT, origin_kind=OriginKind.POWER_BI, children=tables
        ),
    )


_TWO_ROWS = 'Table.TransformColumnTypes(#table({"A", "B"}, {{1, "x"}, {2, "y"}}), {{"A", Int64.Type}, {"B", type text}})'


def test_hydration_binds_exact_source_identity_and_types() -> None:
    decoder = _decoder()
    document = _document(
        _table("Aliased", [("Key", "int64", "A"), ("Label", "string", "B")], _TWO_ROWS),
        _table("Missing", [("A", "int64", "A"), ("C", "string", "C")], _TWO_ROWS),
        _table("Mismatch", [("A", "string", "A")], _TWO_ROWS),
        _table(
            "Swapped", [("A", "int64", "A"), ("B", "string", "B"), ("Z", "string", "B")], _TWO_ROWS
        ),
        _table("Crossed", [("B", "int64", "A"), ("A", "string", "B")], _TWO_ROWS),
        _table("Untyped", [("A", "int64", "A")], '#table({"A"}, {{1}})'),
        _table("Double", [("A", "double", "A")], _TWO_ROWS),
    )

    hydration = hydrate_powerbi_datasets(document, decoder)

    assert {name: status.reason for name, status in hydration.sources.items()} == {
        "Aliased": None,
        "Missing": "source_column_missing",
        "Mismatch": "column_type_mismatch",
        "Swapped": "field_identity_conflict",
        "Crossed": "field_identity_conflict",
        "Untyped": "column_type_mismatch",
        "Double": "column_type_unsupported",
    }
    aliased = hydration.datasets["Aliased"]
    assert aliased.columns == ("A", "B", "Key", "Label")
    assert [dict(row) for row in aliased.rows] == [
        {"A": 1, "B": "x", "Key": 1, "Label": "x"},
        {"A": 2, "B": "y", "Key": 2, "Label": "y"},
    ]


def test_hydration_budgets_are_cumulative_and_unconfigured_decoder_is_metadata_only() -> None:
    decoder = _decoder()
    document = _document(
        _table("First", [("A", "int64", "A")], _TWO_ROWS),
        _table("Second", [("A", "int64", "A")], _TWO_ROWS),
    )

    by_rows = hydrate_powerbi_datasets(document, decoder, HydrationLimits(max_rows=3))
    by_calls = hydrate_powerbi_datasets(document, decoder, HydrationLimits(max_decoder_calls=1))
    unconfigured = hydrate_powerbi_datasets(document, None)

    for hydration in (by_rows, by_calls):
        assert set(hydration.datasets) == {"First"}
        assert hydration.sources["Second"].reason == "hydration_budget"
    assert unconfigured.datasets == {}
    assert {status.reason for status in unconfigured.sources.values()} == {"decoder_not_configured"}
