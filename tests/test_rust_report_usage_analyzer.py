from __future__ import annotations

import json
from hashlib import sha256
from pathlib import Path

import pytest

from core import rust_bridge
from core import rust_report_usage_analyzer as bridge
from core.report_usage_analyzer import ReportUsage, ReportUsageAnalyzer
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-report-usage-analyzer")
LOGGER = "core.rust_report_usage_analyzer"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release report-usage-analyzer worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_usage_parity(monkeypatch: pytest.MonkeyPatch, definition_dir: Path) -> ReportUsage:
    analyzer = ReportUsageAnalyzer(str(definition_dir))
    expected = analyzer._analyze_usage_python()

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = analyzer.analyze_usage()
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)

    for local_only in (False, True):
        expected_dict = expected._to_dict_python(local_only=local_only)
        dispatched_dict = dispatched.to_dict(local_only=local_only)
        assert rust_bridge._same(dispatched_dict, expected_dict, False), (dispatched_dict, expected_dict)

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_worker_rejects_duplicate_keys_trailing_data_and_excess_depth() -> None:
    dup = (
        b'{"protocol":"dataviz.report_usage_analyzer.v1",'
        b'"op":"analyze_usage","files":[],"files":[]}'
    )
    parsed_dup = bridge.parse_response(
        bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_dup == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.report_usage_analyzer.v1","op":"analyze_usage","files":[]}{}'
    parsed_trailing = bridge.parse_response(
        bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    nested = b"[" * 140 + b"]" * 140
    deep = (
        b'{"protocol":"dataviz.report_usage_analyzer.v1","op":"scan_visuals","source_entities":{},"node":'
        + nested
        + b"}"
    )
    parsed_deep = bridge.parse_response(
        bridge._invoke(deep, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_deep == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_depth_budget",
    }


def test_parity_pbir_scanning_aliases_config_report_json_and_redaction(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    def_dir = tmp_path / "definition"
    p1_vis = def_dir / "pages" / "Overview" / "visuals" / "v1"
    p2_dir = def_dir / "pages" / "Detail"
    hidden_dir = def_dir / "pages" / ".hidden"
    p1_vis.mkdir(parents=True)
    p2_dir.mkdir(parents=True)
    hidden_dir.mkdir(parents=True)

    (hidden_dir / "ignored.json").write_text(
        json.dumps({"Entity": "Ignored", "Property": "HiddenCol"}),
        encoding="utf-8",
    )
    (p2_dir / "ignored.txt").write_text("not json", encoding="utf-8")

    visual_payload = {
        "From": [{"Name": "s", "Entity": "Sales"}, {"Name": "d", "Table": "Dates"}],
        "Select": [
            {
                "field": {
                    "Column": {
                        "Expression": {"SourceRef": {"Source": "s"}},
                        "Property": "Region",
                    }
                }
            },
            {
                "field": {
                    "Measure": {
                        "Expression": {"SourceRef": {"Source": "s"}},
                        "Name": "Gross Margin",
                    }
                }
            },
            {
                "field": {
                    "Aggregation": {
                        "Expression": {
                            "Column": {
                                "Expression": {"SourceRef": {"Source": "s"}},
                                "Property": "Profit",
                            }
                        },
                        "Function": 0,
                    }
                }
            },
            {
                "field": {
                    "Aggregation": {
                        "Table": "Budget",
                        "Name": "Allocated",
                    }
                }
            },
            {
                "field": {
                    "Column": {
                        "Entity": "DirectTbl",
                        "Property": "DirectCol",
                    }
                }
            },
        ],
        "Projections": {
            "Category": [{"Table": "Dates", "Column": "Month"}],
            "Values": [{"Table": "Sales", "MeasureName": "Unit Price"}],
        },
        "nestedScope": {
            "From": [{"Name": "s", "Entity": "SubSales"}],
            "inner": {
                "field": {
                    "Column": {
                        "Expression": {"SourceRef": {"Source": "s"}},
                        "Property": "Channel",
                    }
                }
            },
        },
        "siblingAfterNested": {
            "field": {
                "Column": {
                    "Expression": {"SourceRef": {"Source": "s"}},
                    "Property": "Country",
                }
            }
        },
        "config": json.dumps(
            {
                "singleVisual": {
                    "prototypeQuery": {
                        "From": [{"Name": "c", "Table": "Customers"}],
                        "Select": [
                            {
                                "field": {
                                    "Column": {
                                        "Expression": {"SourceRef": {"Source": "c"}},
                                        "Property": "Segment",
                                    }
                                }
                            }
                        ],
                    }
                }
            }
        ),
        "badConfigHolder": {"config": "{not valid json"},
    }
    (p1_vis / "visual.json").write_text(json.dumps(visual_payload), encoding="utf-8")
    (p2_dir / "page.json").write_text(
        json.dumps({"Entity": "Orders", "Property": "OrderID", "Measure": ""}),
        encoding="utf-8",
    )
    report_bytes = json.dumps({"Entity": "ReportMeta", "Measure": "ActiveCount"}).encode("utf-8")
    (def_dir / "report.json").write_bytes(report_bytes)

    usage = _assert_usage_parity(monkeypatch, def_dir)
    assert usage.used_columns == {
        "Sales[Region]",
        "Sales[Profit]",
        "Budget[Allocated]",
        "DirectTbl[DirectCol]",
        "Dates[Month]",
        "SubSales[Channel]",
        "Sales[Country]",
        "Customers[Segment]",
        "Orders[OrderID]",
    }
    assert usage.used_measures == {
        "Sales[Gross Margin]",
        "Sales[Unit Price]",
        "ReportMeta[ActiveCount]",
    }
    assert len(usage.scanned_files) == 3
    assert usage.scanned_files[-1].endswith("report.json")
    assert usage.evidence[-1]["artifact_hash"] == sha256(report_bytes).hexdigest()

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    cols, measures = ReportUsageAnalyzer(str(def_dir))._scan_visuals(
        visual_payload, {"ext": "ExternalTable"}
    )
    assert cols == {
        "Sales[Region]",
        "Sales[Profit]",
        "Budget[Allocated]",
        "DirectTbl[DirectCol]",
        "Dates[Month]",
        "SubSales[Channel]",
        "Sales[Country]",
        "Customers[Segment]",
    }
    assert measures == {"Sales[Gross Margin]", "Sales[Unit Price]"}

    model_bim = tmp_path / "model.bim"
    model_bim.write_text(
        json.dumps(
            {
                "model": {
                    "tables": [
                        {
                            "name": "Sales",
                            "columns": [
                                {"name": "Region"},
                                {"name": "UnusedCol"},
                                {"name": "CalcCol", "type": "calculated"},
                            ],
                            "measures": [{"name": "Gross Margin"}, {"name": "UnusedMeasure"}],
                        }
                    ]
                }
            }
        ),
        encoding="utf-8",
    )
    cross = ReportUsageAnalyzer(str(def_dir)).cross_check_model(str(model_bim), usage)
    assert cross == {
        "unused_columns": ["Sales[UnusedCol]"],
        "unused_measures": ["Sales[UnusedMeasure]"],
    }


def test_malformed_pbir_files_record_errors_without_aborting_valid_files_and_redact_cwd(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    def_dir = tmp_path / "definition"
    p1 = def_dir / "pages" / "P1"
    p2 = def_dir / "pages" / "P2"
    p3 = def_dir / "pages" / "P3"
    p1.mkdir(parents=True)
    p2.mkdir(parents=True)
    p3.mkdir(parents=True)

    bad_json = p1 / "bad.json"
    bad_json.write_text("{corrupt", encoding="utf-8")
    bad_utf8 = p2 / "raw.json"
    bad_utf8.write_bytes(b"\xff\xfe{}")
    good_json = p3 / "good.json"
    good_json.write_text(json.dumps({"Entity": "Sales", "Property": "Amount"}), encoding="utf-8")

    monkeypatch.chdir(tmp_path)
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        usage = ReportUsageAnalyzer(str(def_dir)).analyze_usage()
        assert usage.used_columns == {"Sales[Amount]"}
        assert usage.scanned_files == [str(good_json)]
        assert len(usage.errors) == 2
        assert usage.errors[0].startswith(f"{bad_json}: ")
        assert usage.errors[1].startswith(f"{bad_utf8}: ")

        redacted = usage.to_dict(local_only=False)
        local = usage.to_dict(local_only=True)
        assert redacted["scanned_files"] == ["good.json"]
        assert local["scanned_files"] == [str(good_json)]
        redacted_errors = redacted["errors"]
        local_errors = local["errors"]
        assert isinstance(redacted_errors, list) and isinstance(local_errors, list)
        assert all(str(tmp_path) not in str(err) for err in redacted_errors)
        assert all("[REDACTED_PATH]" in str(err) for err in redacted_errors)
        assert all(str(tmp_path) in str(err) for err in local_errors)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    missing_usage = ReportUsageAnalyzer(str(tmp_path / "does_not_exist")).analyze_usage()
    assert missing_usage.scanned_files == []
    assert missing_usage.errors == []
