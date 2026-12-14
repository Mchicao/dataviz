from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any

import pytest

from core import dax_formatter
from core import rust_dax_formatter as bridge
from core.dax_formatter import (
    _format_dax_local,
    format_dax,
    format_measure,
    validate_dax_syntax,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = (
    workspace_binary("dataviz-dax-formatter")
)
LOGGER = "core.rust_dax_formatter"


def _offline_post(*_args: Any, **_kwargs: Any) -> Any:
    raise OSError("remote DAX formatter disabled in unit tests")


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-formatter worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    if hasattr(dax_formatter, "requests"):
        monkeypatch.setattr(dax_formatter.requests, "post", _offline_post)


def _assert_local_parity(monkeypatch: pytest.MonkeyPatch, dax_code: str) -> str:
    expected = dax_formatter._format_dax_local_python(dax_code)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert _format_dax_local(dax_code) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_format_dax_parity(
    monkeypatch: pytest.MonkeyPatch, dax_code: str, timeout: int = 10
) -> str:
    expected = dax_formatter._format_dax_python(dax_code, timeout=timeout)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert format_dax(dax_code, timeout=timeout) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_measure_parity(
    monkeypatch: pytest.MonkeyPatch, measure_name: str, expression: str
) -> str:
    expected = dax_formatter._format_measure_python(measure_name, expression)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert format_measure(measure_name, expression) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_validate_parity(
    monkeypatch: pytest.MonkeyPatch, dax_code: str
) -> tuple[bool, str]:
    expected = dax_formatter._validate_dax_syntax_python(dax_code)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert validate_dax_syntax(dax_code) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_formatting_rules_keywords_commas_nested_calls_and_preservation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cases = [
        (
            "CALCULATE(SUM(Sales[Amount]),FILTER(ALL(Date),Date[Year]=YEAR(TODAY())),Products[Category]=\"Electronics\",Sales[Qty]>0)",
            "CALCULATE(SUM(Sales[Amount]),\n    FILTER(ALL(Date),\n    Date[Year]=YEAR(TODAY())),\n    Products[Category]=\"Electronics\",\n    Sales[Qty]>0)",
        ),
        (
            "DEFINE MEASURE 'Sales Table'[Total] = VAR _base = SUM('Sales Table'[Amount]) COLUMN 'Sales Table'[Flag] = 1 EVALUATE 'Sales Table' RETURN _base",
            "DEFINE \nMEASURE 'Sales Table'[Total] = \nVAR _base = SUM('Sales Table'[Amount]) \nCOLUMN 'Sales Table'[Flag] = 1 \nEVALUATE 'Sales Table' \nRETURN _base",
        ),
        (
            "DEF\u0130NE MEA\u017fURE Sales[M] = DEF\u0131NE_X",
            "DEF\u0130NE \nMEA\u017fURE Sales[M] = DEF\u0131NE_X",
        ),
        (
            "\x2f\x2f line comment\nSUM('Order Details'[Net Amount]) + \x2f\x2a block comment \x2a\x2f \"literal \"\"text\"\"\"",
            "\x2f\x2f line comment SUM('Order Details'[Net Amount]) + \x2f\x2a block comment \x2a\x2f \"literal \"\"text\"\"\"",
        ),
        (
            "  SUM(Sales[Amount])\t\r\n\x1c\x1d\x1e\x1f\u0085\u00a0\u1680\u2000\u2028\u2029\u202f\u205f\u3000+ 1  ",
            "SUM(Sales[Amount]) + 1",
        ),
    ]
    for sample, expected in cases:
        assert _assert_local_parity(monkeypatch, sample) == expected
        assert _assert_format_dax_parity(monkeypatch, sample) == expected
    assert _assert_measure_parity(monkeypatch, "Measure Name", cases[0][0]) == f"Measure Name = \n{cases[0][1]}"
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert _format_dax_local(cases[0][0]) == cases[0][1]


def test_edge_inputs_empty_whitespace_and_requests_available_modes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for ws in ("", "\x1c\u00a0\u3000"):
        monkeypatch.setattr(dax_formatter, "REQUESTS_AVAILABLE", True)
        assert _assert_local_parity(monkeypatch, ws) == ""
        assert _assert_format_dax_parity(monkeypatch, ws) == ws
        assert _assert_measure_parity(monkeypatch, "M", ws) == f"M = \n{ws}"

        monkeypatch.setattr(dax_formatter, "REQUESTS_AVAILABLE", False)
        assert _assert_format_dax_parity(monkeypatch, ws) == ""
        assert _assert_measure_parity(monkeypatch, "M", ws) == "M = \n"


def test_format_dax_remote_outcomes_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(dax_formatter, "REQUESTS_AVAILABLE", True)
    sample = "VAR x = 1 RETURN x"

    class _FakeResponse:
        def __init__(self, status_code: int, payload: dict[str, Any]) -> None:
            self.status_code = status_code
            self._payload = payload

        def json(self) -> dict[str, Any]:
            return self._payload

    monkeypatch.setattr(
        dax_formatter.requests,
        "post",
        lambda *_a, **_k: _FakeResponse(
            200, {"formatted": "VAR x = 1\nRETURN\n    x", "errors": []}
        ),
    )
    assert _assert_format_dax_parity(monkeypatch, sample, timeout=5) == "VAR x = 1\nRETURN\n    x"
    assert (
        _assert_measure_parity(monkeypatch, "M", sample)
        == "M = \nVAR x = 1\nRETURN\n    x"
    )

    monkeypatch.setattr(
        dax_formatter.requests,
        "post",
        lambda *_a, **_k: _FakeResponse(
            200, {"formatted": "IGNORED", "errors": ["line 1 syntax error"]}
        ),
    )
    assert _assert_format_dax_parity(monkeypatch, sample) == sample

    monkeypatch.setattr(
        dax_formatter.requests,
        "post",
        lambda *_a, **_k: _FakeResponse(503, {}),
    )
    assert _assert_format_dax_parity(monkeypatch, sample) == sample


def test_validate_dax_syntax_parity_all_branches(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cases = [
        ("", (False, "Código DAX vacío")),
        ("   \t\n\x1c\u00a0 ", (False, "Código DAX vacío")),
        (
            "CALCULATE(SUM(Sales[Amount])",
            (False, "Paréntesis desbalanceados: 2 abiertos, 1 cerrados"),
        ),
        (
            "SUM(Sales[Amount])))",
            (False, "Paréntesis desbalanceados: 1 abiertos, 3 cerrados"),
        ),
        (
            'CALCULATE(SUM(Sales[Amount]), Products[Category] = "Electronics)',
            (False, "Comillas desbalanceadas"),
        ),
        (
            "CALCULATE(SUM(Sales[Amount]), Products[Category = \"Electronics\")",
            (False, "Corchetes desbalanceados: 2 abiertos, 1 cerrados"),
        ),
        (
            "SUM(SalesAmount]))",
            (False, "Paréntesis desbalanceados: 1 abiertos, 2 cerrados"),
        ),
        (
            'SUM(Sales[Amount) + "unclosed',
            (False, "Comillas desbalanceadas"),
        ),
        (
            'CALCULATE(SUM(\'Sales\'[Amount]), \'Sales\'[Category] = "A""B")',
            (True, ""),
        ),
    ]
    for code, expected in cases:
        assert _assert_validate_parity(monkeypatch, code) == expected


def test_rust_mode_rejects_non_str_and_invalid_arguments(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for bad_input in (None, 123, ["SUM(A[B])"], {"dax": "SUM(A[B])"}, True):
        bad: Any = bad_input
        with pytest.raises(bridge.RustDaxFormatterError):
            _format_dax_local(bad)
        with pytest.raises(bridge.RustDaxFormatterError):
            format_dax(bad)
        with pytest.raises(bridge.RustDaxFormatterError):
            format_measure(bad, "SUM(A[B])")
        with pytest.raises(bridge.RustDaxFormatterError):
            format_measure("Measure", bad)
        with pytest.raises(bridge.RustDaxFormatterError):
            validate_dax_syntax(bad)

    for bad_timeout in (True, False, "10", None, 0, -5, float("nan"), float("inf")):
        bt: Any = bad_timeout
        with pytest.raises(bridge.RustDaxFormatterError):
            format_dax("SUM(A[B])", timeout=bt)

    with pytest.raises(bridge.RustDaxFormatterError):
        _format_dax_local("\ud800")


def test_rust_mode_rejects_corrupt_oversized_and_budget_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","formatted":"a","formatted":"b"}',
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","num":NaN}',
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","num":1e9999}',
        b'{"protocol":"wrong","status":"ok","formatted":"a"}',
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","formatted":123}',
        b'{"protocol":"dataviz.dax_formatter.v1","status":"rejected","reason":"bad_request"}',
        b"[" * (bridge.MAX_RESPONSE_DEPTH + 2) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 2),
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustDaxFormatterError):
            _format_dax_local("SUM(A[B])")

    oversized = (
        b'{"protocol":"dataviz.dax_formatter.v1","status":"ok","formatted":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline: oversized)
    with pytest.raises(bridge.RustDaxFormatterError):
        _format_dax_local("SUM(A[B])")

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 16)
    with pytest.raises(bridge.RustDaxFormatterError):
        _format_dax_local("SUM(Sales[Amount])")


def test_rust_worker_direct_protocol_and_budget_rejections() -> None:
    dup = (
        b'{"protocol":"dataviz.dax_formatter.v1","op":"format_dax_local",'
        b'"dax_code":"SUM(A[B])","dax_code":"SUM(A[C])"}'
    )
    raw_dup = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_dup) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = (
        b'{"protocol":"dataviz.dax_formatter.v1","op":"format_dax_local",'
        b'"dax_code":"SUM(A[B])"}{}'
    )
    raw_trailing = bridge._invoke(
        trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS
    )
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    unknown_op = json.dumps(
        {"protocol": bridge.PROTOCOL, "op": "unknown_op"}
    ).encode("utf-8")
    raw_op = bridge._invoke(unknown_op, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_op) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }

    oversized = b"{" + b" " * (bridge.MAX_REQUEST_BYTES + 8) + b"}"
    proc = subprocess.run(
        [str(BINARY)],
        input=oversized,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert bridge.parse_response(proc.stdout) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "input_budget",
    }
