from __future__ import annotations

import json
import logging
import os
from pathlib import Path
from typing import Any

import pytest

from core import rust_semantic_oracle as bridge
from core import semantic_oracle
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-semantic-oracle")
LOGGER = "core.rust_semantic_oracle"
NAME = "Profit (Ratio)+"
DAX = "SUM('Orders'[Profit]) / SUM('Orders'[Sales])"

MEASURES_PY = (
    "import pandas as pd\n"
    "def profit_ratio(df: pd.DataFrame, parameters=None):\n"
    "    return df['Profit'].sum() / df['Sales'].sum()\n"
    "def total_sales(df: pd.DataFrame, parameters=None):\n"
    "    return df['Sales'].sum()\n"
)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release semantic-oracle first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _project(
    root: Path,
    oracle: dict[str, Any] | str,
    tmdl: dict[str, bytes] | None = None,
    manifest: list[dict[str, Any]] | None = None,
) -> Path:
    data = root / "Demo.SemanticModel" / "Data"
    data.mkdir(parents=True)
    (data / "Orders.csv").write_bytes(b"Sales,Profit,Region\n100,20,East\n50,10,West\n")
    tables = root / "Demo.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    for name, content in (tmdl or {"Orders.tmdl": f"measure '{NAME}' = {DAX}\n".encode()}).items():
        (tables / name).write_bytes(content)
    measures = root / "PythonMeasures"
    measures.mkdir()
    (measures / "measures.py").write_text(MEASURES_PY, encoding="utf-8")
    entries = manifest or [
        {"name": NAME, "table": "Orders", "function": "profit_ratio", "status": "supported"},
        {"name": "Sales", "table": "Orders", "function": "total_sales", "status": "supported"},
        {"name": "Blocked", "table": "Orders", "status": "unsupported", "reason": "LOD"},
    ]
    (measures / "measures.manifest.json").write_text(json.dumps(entries), encoding="utf-8")
    path = root / "oracle.json"
    path.write_text(oracle if isinstance(oracle, str) else json.dumps(oracle), encoding="utf-8")
    return path


def _measure(**extra: Any) -> dict[str, Any]:
    return {"name": NAME, "csv": "Orders.csv", "expected": 0.2, "expectedDax": DAX, **extra}


def _run(monkeypatch: pytest.MonkeyPatch, mode: str, call: Any) -> Any:
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    return call()


def _parity(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    call: Any,
    *,
    check_shadow: bool = False,
) -> Any:
    expected = _run(monkeypatch, "python", call)
    native = _run(monkeypatch, "rust", call)
    assert bridge._same(native, expected)
    if check_shadow:
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=LOGGER):
            shadow = _run(monkeypatch, "shadow", call)
        assert bridge._same(shadow, expected)
        assert [record.getMessage() for record in caplog.records] == [
            "rust_semantic_oracle status=match"
        ]
    return expected


@pytest.mark.parametrize(
    ("tmdl", "dax", "expected_dax"),
    [
        (
            {"Orders.tmdl": f"table Orders\r\n\tmeasure '{NAME}' =\r\n\t\t{DAX}  \r\n".encode()},
            DAX,
            DAX,
        ),
        ({"Orders.tmdl": f'\x1cmeasure "{NAME}"=  {DAX}\rmeasure x = 1\r'.encode()}, DAX, DAX),
        (
            {
                "A.tmdl": f"measure {NAME} = SUM('Orders'[Sales])\n".encode(),
                "Orders.tmdl": f"measure '{NAME}' = {DAX}\n".encode(),
            },
            DAX,
            DAX,
        ),
        (
            {"Orders.tmdl": f"measure '{NAME}' = IF(1, \"it's\u200b\")\n".encode()},
            'IF(1, "it\'s\u200b")',
            DAX,
        ),
        ({"Other.tmdl": f"measure '{NAME} 2' = {DAX}\n".encode()}, None, DAX),
        ({"Orders.tmdl": f"measure '{NAME}' = {DAX}\n".encode()}, DAX, [1.5e-05, None, "x'y"]),
    ],
)
def test_tmdl_measure_extraction_and_dax_equivalence_match_python(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    tmdl: dict[str, bytes],
    dax: str | None,
    expected_dax: Any,
) -> None:
    oracle = _project(
        tmp_path, {"schemaVersion": 2, "measures": [_measure(expectedDax=expected_dax)]}, tmdl
    )

    report = _parity(
        monkeypatch, caplog, lambda: semantic_oracle.validate_semantic_oracle(oracle, tmp_path)
    )

    measure = report["measures"][NAME]
    assert measure["dax"] == dax
    assert (not measure["errors"]) is (dax == DAX and expected_dax == DAX)


def test_contexts_kinds_and_visual_coverage_gaps_match_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    contexts = [
        {"name": "east", "filters": [{"column": "Region", "values": ["East"]}], "expected": 0.2},
        {"name": "east", "selections": [{"column": "Region", "equals": "East"}], "expected": 0.2},
        {"name": "bad", "filters": [{"column": "Missing", "equals": 1}], "expected": 0.2},
        {
            "name": "by_region",
            "groupBy": ["Region"],
            "expectedRows": [
                {"group": {"Region": "West"}, "expected": 0.2},
                {"group": {"Region": "East"}, "expected": 0.2},
            ],
        },
    ]
    oracle = _project(
        tmp_path,
        {
            "schemaVersion": 3,
            "measures": [
                _measure(contexts=contexts),
                {"name": "Sales", "csv": "Orders.csv", "expected": 150},
                {"name": "Blocked", "expected": 1},
                {"name": "Ghost", "expected": 1},
            ],
            "visuals": [
                {
                    "worksheet": "",
                    "name": "Sheet",
                    "calculatedMeasures": ["Sales"],
                    "filters": "e",
                    "groupings": ["by_region"],
                },
                {
                    "worksheet": "Kinds",
                    "calculatedMeasures": ["Sales", "Blocked"],
                    "filters": ["east"],
                    "groupings": ["east"],
                },
                {"calculatedMeasures": [], "filters": ["bad"], "groupings": {"by_region": 1}},
            ],
        },
    )

    report = _parity(
        monkeypatch, caplog, lambda: semantic_oracle.validate_semantic_oracle(oracle, tmp_path)
    )

    errors = report["measures"][NAME]["errors"]
    assert "contexto bad: columna de filtro ausente: Missing" in errors
    assert not any(error.startswith("contexto by_region") for error in errors)
    assert report["measures"]["Blocked"]["errors"] == ["medida no ejecutable: LOD"]
    assert report["measures"]["Ghost"]["errors"] == ["medida ausente en el manifiesto generado"]
    kinds = report["visualCoverage"]["Kinds"]
    assert kinds["calculatedMeasures"]["missing"] == ["Blocked"]
    assert kinds["filters"]["missing"] == kinds["groupings"]["missing"] == ["east"]
    assert report["visualCoverage"]["Sheet"]["groupings"]["covered"] is True
    assert report["visualCoverage"]["Sheet"]["filters"]["references"] == ["e"]
    assert {"worksheet": "", "category": "calculatedMeasures"} in report["visualCoverageGaps"]
    assert report["success"] is False


def test_error_precedence_and_rejections_match_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    oracle = _project(tmp_path, {"schemaVersion": 7, "measures": []})
    (tmp_path / "PythonMeasures" / "measures.manifest.json").unlink()
    for mode in ("python", "rust"):
        with pytest.raises(ValueError, match="schemaVersion de oracle"):
            _run(
                monkeypatch,
                mode,
                lambda: semantic_oracle.validate_semantic_oracle(oracle, tmp_path),
            )

    oracle.write_text(json.dumps({"schemaVersion": True, "measures": []}), encoding="utf-8")
    for mode in ("python", "rust"):
        with pytest.raises(FileNotFoundError):
            _run(
                monkeypatch,
                mode,
                lambda: semantic_oracle.validate_semantic_oracle(oracle, tmp_path),
            )

    oracle.write_text('{"schemaVersion": 1, "schemaVersion": 2, "measures": []}', encoding="utf-8")
    with pytest.raises(bridge.RustSemanticOracleError, match="oracle_json"):
        _run(
            monkeypatch, "rust", lambda: semantic_oracle.validate_semantic_oracle(oracle, tmp_path)
        )


def test_rust_mode_fails_closed_on_input_links_escapes_and_budgets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    oracle = _project(
        project, {"schemaVersion": 2, "measures": [_measure(csv="../../oracle.json")]}
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustSemanticOracleError, match="escapes"):
        semantic_oracle.validate_semantic_oracle(oracle, project)

    oracle.write_text(json.dumps({"schemaVersion": 2, "measures": [_measure()]}), encoding="utf-8")
    link = tmp_path / "link"
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(str(project), str(link))
    else:
        link.symlink_to(project, target_is_directory=True)
    with pytest.raises(bridge.RustSemanticOracleError, match="links"):
        semantic_oracle.validate_semantic_oracle(link / "oracle.json", project)
    with pytest.raises(bridge.RustSemanticOracleError, match="links"):
        semantic_oracle.validate_semantic_oracle(oracle, link)

    monkeypatch.setattr(bridge, "MAX_FILE_BYTES", 16)
    with pytest.raises(bridge.RustSemanticOracleError, match="file budget"):
        semantic_oracle.validate_semantic_oracle(oracle, project)


def test_rust_mode_fails_closed_on_missing_or_linked_binary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    case = {"source": {"worksheetNames": ["S"]}, "target": {}}
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    with pytest.raises(bridge.RustSemanticOracleError, match="does not exist"):
        semantic_oracle.derive_minimum_set_per_visual(case)

    folder = tmp_path / "bin"
    folder.mkdir()
    (folder / BINARY.name).write_bytes(BINARY.read_bytes())
    link = tmp_path / "linked"
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(str(folder), str(link))
    else:
        link.symlink_to(folder, target_is_directory=True)
    monkeypatch.setenv(bridge.BINARY_ENV, str(link / BINARY.name))
    with pytest.raises(bridge.RustSemanticOracleError, match="non-link"):
        semantic_oracle.derive_minimum_set_per_visual(case)

    monkeypatch.setenv(bridge.MODE_ENV, "python")
    assert semantic_oracle.derive_minimum_set_per_visual(case)["visuals"][0]["worksheet"] == "S"


def test_gate0_derivations_match_python_including_loose_inputs(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    matrix = {
        "cases": [
            {
                "sourceFile": 3,
                "source": {
                    "worksheetNames": ["Sales", None, "KPI"],
                    "filterOccurrences": [
                        {"worksheet": "Sales", "field": "[Category]"},
                        {"worksheet": None},
                        {"field": 1.0},
                    ],
                },
                "target": {
                    "calculationStatuses": [
                        {"name": "Zeta", "status": "supported"},
                        {"name": "Alpha", "status": "supported"},
                        {"name": "Zeta", "status": "unsupported"},
                        {"name": 5, "status": "supported"},
                        "skip",
                    ]
                },
            },
            {"source": {"worksheetNames": "AB"}, "target": {"calculationStatuses": "xy"}},
        ]
    }

    artifact = _parity(
        monkeypatch,
        caplog,
        lambda: semantic_oracle.build_semantic_oracle_per_visual(matrix),
        check_shadow=True,
    )

    first = artifact["cases"][0]["visuals"]
    assert first[0]["filters"]["occurrences"] == ["[Category]"]
    assert first[1]["worksheet"] == "None"
    assert first[1]["filters"]["occurrences"] == [""]
    assert first[0]["calculatedMeasures"]["workbookSupportedSet"] == ["Alpha"]
    assert [visual["worksheet"] for visual in artifact["cases"][1]["visuals"]] == ["A", "B"]

    for mode in ("python", "rust"):
        with pytest.raises(KeyError, match="target"):
            _run(
                monkeypatch,
                mode,
                lambda: semantic_oracle.derive_minimum_set_per_visual({"source": {}}),
            )


def test_bridge_rejects_non_plain_inputs_and_malformed_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for case in (
        {"source": {"worksheetNames": ("S",)}, "target": {}},
        {"source": {1: []}, "target": {}},
        {"source": {"x": float("nan")}, "target": {}},
        {"source": {"x": 2**70}, "target": {}},
    ):
        with pytest.raises(bridge.RustSemanticOracleError):
            semantic_oracle.derive_minimum_set_per_visual(case)

    for raw in (
        b'{"protocol":"dataviz.semantic_oracle.v1","status":"ok","status":"ok"}',
        b'{"protocol":"dataviz.semantic_oracle.v1","status":"ok","x":NaN}',
        b'{"protocol":"dataviz.semantic_oracle.v1","status":"ok"} []',
        b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1),
    ):
        with pytest.raises(bridge.RustSemanticOracleError):
            bridge.parse_response(raw)

    duplicate = b'{"protocol":"dataviz.semantic_oracle.v1","op":"build","matrix":{},"matrix":{}}'
    response = bridge.parse_response(
        bridge._invoke(duplicate, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert response == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }


def test_shadow_logs_status_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    secret = "token-0123456789"
    case = {"sourceFile": secret, "source": {"worksheetNames": [secret]}, "target": {}}
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert semantic_oracle.derive_minimum_set_per_visual(case)["sourceFile"] == secret
        with pytest.raises(KeyError):
            semantic_oracle.derive_minimum_set_per_visual({"target": {}})
    assert [record.getMessage() for record in caplog.records] == [
        "rust_semantic_oracle status=rejected",
        "rust_semantic_oracle status=python_error",
    ]
    assert secret not in caplog.text

    monkeypatch.setattr(bridge, "configured_binary", lambda: pytest.fail("python mode spawned"))
    monkeypatch.setenv(bridge.MODE_ENV, "python")
    assert semantic_oracle.derive_minimum_set_per_visual(case)["sourceFile"] == secret
