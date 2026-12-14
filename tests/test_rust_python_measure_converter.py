from __future__ import annotations

import json
import logging
import subprocess
import unicodedata
from pathlib import Path
from typing import Any

import pandas as pd
import pytest

from core import python_measure_converter as converter
from core import rust_bridge
from core import rust_python_measure_converter as bridge
from core.python_measure_converter import PythonMeasureSpec
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-python-measure-converter")
LOGGER = "core.rust_python_measure_converter"

FORMULAS = [
    "SUM([Profit]) / SUM([Sales])",
    "COUNTD([Customer ID]) + COUNT([Order]) - MEDIAN([Discount])",
    "avg([Sales]) * MIN([Qty]) / max([Qty])",
    "AVG(3) + AVG(0.0001) + AVG(0.00001) + AVG(-0) + AVG(10000000000000000)",
    "AVG(" + "9" * 400 + ")",
    "AVG(٣.٥)",
    "IF SUM([Sales]) = WINDOW_MAX(SUM([Sales])) THEN SUM([Sales]) ELSE NULL END",
    "IF SUM([Sales]) >= 10 THEN TRUE ELSE FALSE END",
    "IF [A] > 1 THEN [B] ELSEIF [A] < 0 THEN 'neg' ELSE NULL END",
    "IF [A] = 1 THEN 'x' END",
    "IF ISNULL([A]) // explain\nTHEN 0 ELSE [A] END",
    "IF [A] = 1 AND [B] <> 'x' OR CONTAINS([C], 'y') THEN 1 ELSE 0 END",
    "IF [A] = 0 THEN 0 " + "".join(f"ELSEIF [A] = {i} THEN {i} " for i in range(1, 40)) + "END",
    "CASE [Region] WHEN 'East' THEN 1 WHEN 'West' THEN IF [A] > 1 THEN 2 END ELSE 0 END",
    "CASE [Region] WHEN 'East' THEN [Sales] END",
    "case [x] when 1 then 2 end",
    "CASE [WHEN] when 1 THEN 2 END",
    "CASE [Parameters].[Metric] WHEN 1 THEN [Sales] WHEN 'b' THEN [Profit] END",
    "CASE INDEX() WHEN 1 THEN 'one' WHEN 2 THEN \"two\" WHEN 01 THEN 'uno' END",
    "INDEX()",
    "LOOKUP(SUM([Sales]), 0)",
    "{FIXED [Region], [Segment] : SUM([Sales])}",
    "{EXCLUDE [Region] : AVG([Sales])}",
    "{FIXED : COUNTD([Customer])}",
    "{INCLUDE [Region] : MAX([Sales])}",
    "{INCLUDE : MAX([Sales])}",
    "PARAMETER('Rate', 0.5)",
    "[Parameters].[Metric] = [Region]",
    "STR([Year]) <> [Parameters].[Y]",
    "LEN(REGEXP_REPLACE([Parameters].[Levels], '[^\\|]', '')) + 1",
    "'Datos hasta ' + STR(MAX([Fecha])) + DATEPART('day', x) + DATEPART('month', x) "
    "+ DATEPART('year', x)",
    "ZN(SUM([Sales]))",
    "IIF(SUM([Sales]) > 0, 1, 0)",
    "ABS(SUM([Profit])) + ROUND(AVG([Sales]), 2)",
    "LEFT([Name], 3) + UPPER([Name])",
    "SUM([Calculation_2]) + [Calculation_1] + [Calculation_2]",
    "SUM([Sales]) + [Unknown Field]",
    "SCRIPT_REAL('x')",
    "SUM([Sales]) +",
    "İF [A] = 1 THEN 2 END",
    "ıf [A] = 1 THEN 2 END",
    "ſUM([Sales]) + MAX([ñandú])",
    "{FIXED : mın([Sales])}",
    " SUM([Sales])\x1c",
    "SUM([Sales]) // total",
    "",
]


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release python-measure-converter first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _specs() -> list[PythonMeasureSpec]:
    return [
        PythonMeasureSpec(name="Total Sales", formula="SUM([Sales])", table="Orders"),
        PythonMeasureSpec(name="Total  Sales!", formula="SCRIPT_REAL('x')", table="Orders"),
        PythonMeasureSpec(name="2024 Año", formula="PARAMETER('Rate', 0.5)", table="Params"),
        PythonMeasureSpec(name="Nivel", formula="PARAMETER(\"Mode\", 'a|b')", table="Params"),
        PythonMeasureSpec(name="Broken", formula="PARAMETER('Bad', x + )", table="Params"),
        PythonMeasureSpec(name="ﬁnal ß", formula="SUM([Calculation_7])", table="O"),
        PythonMeasureSpec(name="quote's", formula="SUM([Sales]) +", table="O"),
        PythonMeasureSpec(
            name="Region rule",
            formula="IF [Region] = 'East' THEN [Sales] ELSE 0 END",
            table="Orders",
        ),
    ]


def test_every_formula_matches_python_oracle_in_one_batch() -> None:
    expected = [converter._convert_tableau_measure_to_python_python(f) for f in FORMULAS]
    actual = converter._convert_many_native(FORMULAS)

    assert len(actual) == len(expected)
    for formula, native, oracle in zip(FORMULAS, actual, expected, strict=True):
        assert rust_bridge._same(native, oracle, True), (formula, native, oracle)
    statuses = {item.status for item in expected}
    reasons = {item.reason.split(":")[0] for item in expected if item.reason}
    assert statuses == {"supported", "unsupported"}
    assert {
        "Dependencia de cálculo no materializada en el DataFrame",
        "Quedaron referencias Tableau sin traducir",
        "La expresión Python no compila",
        "Funciones o identificadores no soportados",
    } <= reasons


def test_rust_unicode_tables_match_interpreter_unicode_version() -> None:
    assert unicodedata.unidata_version == "16.0.0", (
        "Regenerate rust/python-measure-converter/src/tables.rs with generate_tables.py"
    )


def test_supported_native_expressions_execute_like_python() -> None:
    frame = pd.DataFrame({"Profit": [10.0, 20.0], "Sales": [100.0, 50.0]})
    native = converter._convert_many_native(["SUM([Profit]) / SUM([Sales])", "AVG(0.00001)"])

    assert [item.expression for item in native] == [
        "df.get('Profit').sum() / df.get('Sales').sum()",
        "1e-05",
    ]
    assert eval(native[0].expression or "", {"df": frame}) == 0.2


def test_dotted_capital_i_aggregation_raises_identical_key_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    formula = "{FIXED : MİN([Sales])}"
    with pytest.raises(KeyError) as python_error:
        converter.convert_tableau_measure_to_python(formula)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(KeyError) as rust_error:
        converter.convert_tableau_measure_to_python(formula)

    assert rust_error.value.args == python_error.value.args == ("MİN",)


def test_integer_digit_budget_fails_closed_as_value_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    formula = "CASE INDEX() WHEN " + "7" * 5000 + " THEN 'x' END"
    with pytest.raises(ValueError):
        converter.convert_tableau_measure_to_python(formula)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="integer_budget"):
        converter.convert_tableau_measure_to_python(formula)


def test_module_source_and_manifest_match_python_render() -> None:
    specs = _specs()
    python_source, python_manifest = converter._render_python_measure_module_python(specs)
    native_source, native_manifest = converter._render_python_measure_module_native(specs)

    assert native_source == python_source
    assert json.dumps(native_manifest, ensure_ascii=False) == json.dumps(
        python_manifest, ensure_ascii=False
    )
    assert [entry["function"] for entry in native_manifest][:3] == [
        "total_sales",
        "total_sales_2",
        "measure_2024_ano",
    ]
    assert "DEFAULT_PARAMETERS = {'Rate': 0.5, 'Mode': 'a|b'}" in native_source


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_write_module_is_byte_identical_and_executable_in_every_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    reference = tmp_path / "reference" / "measures.py"
    reference_manifest = converter.write_python_measure_module(reference, _specs())
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    destination = tmp_path / mode / "python" / "measures.py"

    manifest = converter.write_python_measure_module(destination, _specs())
    namespace: dict[str, Any] = {}
    exec(destination.read_text(encoding="utf-8"), namespace)
    frame = pd.DataFrame({"Sales": [1.0, 2.0], "Region": ["East", "West"]})

    assert manifest == reference_manifest
    assert destination.read_bytes() == reference.read_bytes()
    assert (destination.parent / "measures.manifest.json").read_bytes() == (
        reference.parent / "measures.manifest.json"
    ).read_bytes()
    assert namespace["total_sales"](frame) == 3.0
    assert namespace["region_rule"](frame).tolist() == [1.0, 0]
    with pytest.raises(NotImplementedError, match="SCRIPT_REAL"):
        namespace["total_sales_2"](frame)


def test_shadow_logs_match_and_returns_python_result(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        result = converter.convert_tableau_measure_to_python("SUM([Sales])")

    assert result.expression == "df.get('Sales').sum()"
    assert [r.getMessage() for r in caplog.records] == [
        "rust_python_measure_converter status=match"
    ]


def test_rust_mode_fails_closed_on_untrusted_binary_paths(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    text_file = tmp_path / "worker.txt"
    text_file.write_text("x", encoding="utf-8")
    candidates = ["relative.exe", str(tmp_path / "missing.exe"), str(tmp_path), str(text_file), ""]
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for candidate in candidates:
        monkeypatch.setenv(bridge.BINARY_ENV, candidate)
        with pytest.raises(bridge.RustPythonMeasureConverterError):
            converter.convert_tableau_measure_to_python("SUM([Sales])")
    monkeypatch.setenv(bridge.MODE_ENV, "native")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="mode"):
        converter.convert_tableau_measure_to_python("SUM([Sales])")


def test_symlinked_binary_is_rejected(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    link = tmp_path / "linked.exe"
    try:
        link.symlink_to(BINARY)
    except OSError:
        pytest.skip("symlink creation is not permitted on this host")
    monkeypatch.setenv(bridge.BINARY_ENV, str(link))
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="non-symlink"):
        bridge.convert_candidates_native(["SUM([Sales])"])


def test_binary_behind_directory_junction_is_rejected(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    winapi = pytest.importorskip("_winapi")
    junction = tmp_path / "release-junction"
    try:
        winapi.CreateJunction(str(BINARY.parent), str(junction))
    except OSError:
        pytest.skip("junction creation is not permitted on this host")
    monkeypatch.setenv(bridge.BINARY_ENV, str(junction / BINARY.name))
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="non-symlink"):
        bridge.convert_candidates_native(["SUM([Sales])"])


@pytest.mark.parametrize(
    "raw",
    [
        b'{"protocol":"dataviz.python_measure_converter.v1","status":"ok","status":"ok"}',
        b'{"protocol":"dataviz.python_measure_converter.v1","status":"ok","x":NaN}',
        b'{"protocol":"dataviz.python_measure_converter.v1","status":"ok","x":1e999}',
        b'{"protocol":"dataviz.python_measure_converter.v1","status":"ok"} {}',
        b'{"protocol":"other","status":"ok"}',
        b'{"protocol":"dataviz.python_measure_converter.v1","x":' + b"[" * 9 + b"]" * 9 + b"}",
        b"[" * 4096,
    ],
)
def test_bridge_rejects_malformed_worker_json(raw: bytes) -> None:
    with pytest.raises(bridge.RustPythonMeasureConverterError):
        bridge.parse_response(raw)


@pytest.mark.parametrize(
    ("request_body", "reason"),
    [
        (
            '{"protocol":"dataviz.python_measure_converter.v1","op":"convert",'
            '"formulas":[],"formulas":[]}',
            "json_duplicate_key",
        ),
        (
            '{"protocol":"dataviz.python_measure_converter.v1","op":"convert","formulas":[1e999]}',
            "json_bad_number",
        ),
        (
            '{"protocol":"dataviz.python_measure_converter.v1","op":"convert","formulas":[1]}',
            "bad_formula",
        ),
        ('{"protocol":"dataviz.python_measure_converter.v1","op":"x"}', "unknown_op"),
        ('{"protocol":"dataviz.python_measure_converter.v0","op":"convert"}', "protocol_mismatch"),
        (
            '{"protocol":"dataviz.python_measure_converter.v1","op":"convert",'
            '"formulas":["' + "x" * 70_000 + '"]}',
            "formula_budget",
        ),
        (
            '{"protocol":"dataviz.python_measure_converter.v1","op":"render","specs":[],'
            '"diagnostics":[{"status":"supported","expression":null,"reason":""}]}',
            "bad_diagnostic_expression",
        ),
    ],
    ids=["duplicate", "nonfinite", "type", "op", "protocol", "budget", "diagnostic"],
)
def test_worker_rejects_untrusted_requests(request_body: str, reason: str) -> None:
    completed = subprocess.run(
        [str(BINARY)], input=request_body.encode(), capture_output=True, check=True, timeout=10
    )
    response = bridge.parse_response(completed.stdout)

    assert response == {"protocol": bridge.PROTOCOL, "status": "rejected", "reason": reason}


def test_bridge_budgets_reject_before_spawning(monkeypatch: pytest.MonkeyPatch) -> None:
    def forbidden(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("budget violations must not spawn the worker")

    monkeypatch.setattr(subprocess, "Popen", forbidden)
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="budget"):
        bridge.convert_candidates_native(["x" * (bridge.MAX_FORMULA_CHARS + 1)])
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="budget"):
        bridge.convert_candidates_native(["x"] * (bridge.MAX_ITEMS + 1))
    raw_bytes: Any = b"SUM([Sales])"
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="str"):
        bridge.convert_candidates_native([raw_bytes])


def test_render_response_must_echo_request(monkeypatch: pytest.MonkeyPatch) -> None:
    original = bridge._invoke

    def tampered(payload: bytes, deadline: float) -> bytes:
        response = json.loads(original(payload, deadline))
        if "manifest" in response:
            response["manifest"][0]["reason"] = "forged"
        return json.dumps(response).encode()

    monkeypatch.setattr(bridge, "_invoke", tampered)
    with pytest.raises(bridge.RustPythonMeasureConverterError, match="echo"):
        converter._render_python_measure_module_native(_specs())
