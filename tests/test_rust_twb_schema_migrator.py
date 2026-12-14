from __future__ import annotations

import logging
import os
import subprocess
from datetime import datetime
from pathlib import Path
from typing import Any

import pytest

from core import rust_bridge
from core import rust_twb_schema_migrator as bridge
from core import twb_schema_migrator as migrator
from core.db_connector import StructureComparisonResult
from core.rust_binary import workspace_binary
from core.twb_schema_migrator import MigrationReport

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-twb-schema-migrator")
LOGGER = "core.rust_twb_schema_migrator"
MODES = ("python", "shadow", "rust")

WORKBOOK = (
    "<?xml version='1.0' encoding='utf-8' ?>\r\n"
    "<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>\r\n"
    "<datasources>"
    "<datasource name='Parameters'><relation type='table' table='[src].[param]'/></datasource>"
    "<datasource name='federated.1' caption='Ventas &amp; Márgenes'>"
    "<connection class='federated'><named-connections>"
    "<named-connection><connection class='redshift' schema='first' server='h1' dbname='d1'/>"
    "</named-connection>"
    "<named-connection><connection class='redshift' schema='src' server='h2' dbname='d2'/>"
    "</named-connection></named-connections>"
    "<relation type='join'>"
    "<relation type='table' name='orders' table='[src].[orders]'/>"
    "<relation type='table' name='lines' table='[src].[lines]'/>"
    "</relation>"
    "<relation type='table' name='by_name_only'/>"
    "<relation type='text' name='custom'>SELECT 1</relation>"
    "<relation type='table' table='[[a].[b].[c]]'/>"
    "<relation type='table' table='[empty_tbl]'/>"
    "</connection></datasource>"
    "<datasource name='other' user:caption='ignored'>"
    "<relation type='table' table='[other].[ghost]'/>"
    "<relation type='table' table='[src].[missing]'/>"
    "<relation type='table' table='[src].[broken]'/>"
    "<relation type='table' table='[src].[nullcount]'/>"
    "<relation type='table' table='[src].[moderate]'/>"
    "<relation type='table' table='[src].[flaky]'/>"
    "<relation type='table' table='[src].[after]'/>"
    "</datasource>"
    "<datasources><datasource name='nested'><relation type='table' table='[n].[t]'/></datasource>"
    "</datasources>"
    "</datasources>"
    "<worksheets><datasources><datasource name='ws_ref'/></datasources></worksheets>"
    "</workbook>"
)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release twb-schema-migrator worker first"
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


class FixedDateTime(datetime):
    @classmethod
    def now(cls, tz: Any = None) -> FixedDateTime:
        return cls(2026, 11, 16, 9, 30, 15)


def _comparison(
    missing: list[str],
    extra: list[str],
    source: int | None,
    target: int | None,
    diff: float | None,
) -> StructureComparisonResult:
    return StructureComparisonResult(
        source_schema="src",
        target_schema="dst",
        table="t",
        columns_match=not missing and not extra,
        source_columns=["id", *missing],
        target_columns=["id", *extra],
        missing_in_target=missing,
        extra_in_target=extra,
        source_row_count=source,
        target_row_count=target,
        row_count_diff_percent=diff,
    )


class FakeConnector:
    calls: list[tuple[str, ...]] = []
    tables: list[str] = []
    fail_on: str = ""

    def __init__(self, config: Any) -> None:
        self.config = config

    def __enter__(self) -> FakeConnector:
        return self

    def __exit__(self, *_exc: object) -> bool:
        return False

    def get_schema_tables(self, schema: str) -> list[str]:
        FakeConnector.calls.append(("tables", schema))
        if FakeConnector.fail_on == "tables":
            raise ConnectionError("refused")
        return FakeConnector.tables

    def table_has_data(self, schema: str, table: str) -> bool:
        FakeConnector.calls.append(("has_data", table))
        if table == FakeConnector.fail_on:
            raise ConnectionError("socket closed")
        return table != "empty_tbl"

    def compare_table_structure(self, source: str, target: str, table: str) -> Any:
        FakeConnector.calls.append(("compare", table))
        if table == "broken":
            raise RuntimeError("permission denied for relation broken")
        cols = [f"c{i}" for i in range(7)]
        return {
            "orders": _comparison([], [], 1_234_567, 99, -99.99198),
            "lines": _comparison(cols, ["x"], 10, 10, 0.0),
            "nullcount": _comparison([], [], None, 50, 95.0),
            "moderate": _comparison([], [], 1000, 1650, 65.0),
            "empty_tbl": _comparison(["a"], [], 0, 0, None),
            "after": _comparison([], [], 5, 5, 0.25),
        }.get(table, _comparison([], [], None, None, None))


class FakeConfig:
    @staticmethod
    def from_dict(config: dict) -> dict:
        return config


@pytest.fixture
def fake_db(monkeypatch: pytest.MonkeyPatch) -> type[FakeConnector]:
    monkeypatch.setattr(migrator, "DatabaseConnector", FakeConnector)
    monkeypatch.setattr(migrator, "DatabaseConfig", FakeConfig)
    monkeypatch.setattr(migrator, "datetime", FixedDateTime)
    FakeConnector.calls = []
    FakeConnector.tables = ["ORDERS", "LINES", "Empty_Tbl", "broken", "nullcount", "moderate"]
    FakeConnector.tables += ["flaky", "after"]
    FakeConnector.fail_on = ""
    return FakeConnector


def _write(tmp_path: Path, name: str, text: str) -> Path:
    path = tmp_path / name
    path.write_bytes(text.encode("utf-8"))
    return path


def test_extract_tables_matches_elementtree_semantics(tmp_path: Path) -> None:
    twb = _write(tmp_path, "workbook.twb", "﻿" + WORKBOOK)
    expected = migrator._extract_tables_from_twb_python(str(twb))
    assert [(t["schema"], t["table"]) for t in expected] == [
        ("src", "orders"),
        ("src", "lines"),
        ("src", "by_name_only"),
        ("src", "a"),
        ("src", "empty_tbl"),
        ("other", "ghost"),
        ("src", "missing"),
        ("src", "broken"),
        ("src", "nullcount"),
        ("src", "moderate"),
        ("src", "flaky"),
        ("src", "after"),
        ("n", "t"),
    ]
    assert expected[0]["datasource_caption"] == "Ventas & Márgenes"
    assert (expected[0]["server"], expected[0]["database"]) == ("h2", "d2")
    assert expected[5]["datasource_caption"] == "other"
    assert rust_bridge._same(bridge.extract_tables_native(str(twb)), expected, False)
    assert rust_bridge._same(migrator.extract_tables_from_twb(str(twb)), expected, False)

    namespaced = _write(
        tmp_path,
        "ns.twb",
        "<workbook xmlns='urn:x'><datasources><datasource name='d'>"
        "<relation type='table' table='[s].[t]'/></datasource></datasources></workbook>",
    )
    assert bridge.extract_tables_native(str(namespaced)) == []
    assert migrator._extract_tables_from_twb_python(str(namespaced)) == []


def test_rewrite_matches_text_mode_io_and_writes_once_per_mode(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr(migrator, "datetime", FixedDateTime)
    source = (
        "﻿<c schema='src' a=\"x\"/>\r\n<r schema=\"src\" t='[src].[o]'/>\r"
        "<q>select * from 'src.t' (src) srcx [src]] src</q>\nñ"
    )
    twb = _write(tmp_path, "book.twb", source)
    expected = migrator._rewrite_twb_schema_python(str(twb), "src", "src_dst")
    assert expected == source.replace("\r\n", "\n").replace("\r", "\n").replace(
        "schema='src'", "schema='src_dst'"
    ).replace('schema="src"', 'schema="src_dst"').replace("[src].", "[src_dst].").replace(
        "'src.", "'src_dst."
    ).replace("(src)", "(src_dst)")
    assert bridge.rewrite_twb_schema_native(str(twb), "src", "src_dst") == expected

    outputs = {}
    for mode in MODES:
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        out_dir = tmp_path / mode
        out_dir.mkdir()
        mode_twb = out_dir / "book.twb"
        mode_twb.write_bytes(twb.read_bytes())
        written = migrator.migrate_twb_schema(str(mode_twb), "src", "src_dst")
        assert written == str(out_dir / "book_migrated_20261116_093015.twb")
        assert sorted(p.name for p in out_dir.iterdir()) == [
            "book.twb",
            "book_migrated_20261116_093015.twb",
        ]
        outputs[mode] = Path(written).read_bytes()
    assert outputs["python"] == outputs["shadow"] == outputs["rust"]


def test_validate_migration_probes_db_once_and_reports_identically(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, fake_db: type[FakeConnector]
) -> None:
    twb = _write(tmp_path, "w.twb", WORKBOOK)
    config = {"server": "h"}
    scenarios: list[tuple[str, str, str]] = [
        ("src", "", "complete"),
        ("src", "flaky", "has_data_failure_mid_loop"),
        ("src", "tables", "connection_failure"),
        ("absent", "", "no_source_tables"),
    ]
    for source_schema, fail_on, label in scenarios:
        reports: dict[str, MigrationReport] = {}
        call_logs: dict[str, list[tuple[str, ...]]] = {}
        scenario_modes = MODES if label == "complete" else ("python", "rust")
        for mode in scenario_modes:
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            fake_db.calls = []
            fake_db.fail_on = fail_on
            reports[mode] = migrator.validate_migration(str(twb), source_schema, "dst", config)
            call_logs[mode] = list(fake_db.calls)
        assert call_logs["rust"] == call_logs["python"], label
        assert rust_bridge._same(reports["rust"], reports["python"], False), label
        if "shadow" in reports:
            assert call_logs["shadow"] == call_logs["python"], label
            assert rust_bridge._same(reports["shadow"], reports["python"], False), label
        text = migrator._generate_migration_report_text_python(reports["python"])
        assert bridge.generate_migration_report_text_native(reports["python"]) == text
        if label == "complete":
            report = reports["python"]
            by_table = {t.table: t for t in report.tables}
            assert (report.total_tables, report.tables_blocked) == (11, 3)
            assert report.tables_ready + report.tables_with_warnings == 8
            assert by_table["nullcount"].alerts[0].message == (
                "Error al comparar estructura: "
                "unsupported format string passed to NoneType.__format__"
            )
            assert by_table["orders"].alerts[0].details == "Origen: 1,234,567 | Destino: 99"
            assert (
                by_table["broken"]
                .alerts[0]
                .message.endswith("permission denied for relation broken")
            )
            assert "   Diferencia: -100.0%" in text
            assert "\U0001f7e1 moderate" in text
        if label == "has_data_failure_mid_loop":
            assert [t.table for t in reports["python"].tables][-1] == "moderate"
            assert reports["python"].alerts[0].message == "Error de conexión: socket closed"
        if label == "no_source_tables":
            assert call_logs["python"] == []
            assert reports["python"].total_tables == 0
    monkeypatch.delenv(bridge.MODE_ENV)


def test_report_text_none_row_count_fails_per_mode(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    report = MigrationReport("src", "dst", "w.twb", "t")
    report.tables.append(migrator.TableMigrationStatus("src", "dst", "t", exists_in_target=True))
    report.tables[0].source_row_count = 7
    monkeypatch.setenv(bridge.MODE_ENV, "python")
    with pytest.raises(TypeError):
        migrator.generate_migration_report_text(report)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="report_none_count"):
        migrator.generate_migration_report_text(report)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER), pytest.raises(TypeError):
        migrator.generate_migration_report_text(report)
    assert caplog.messages == ["rust_twb_schema_migrator status=python_error"]

    report.tables[0].row_count_diff_percent = float("nan")
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustTwbSchemaMigratorError):
        migrator.generate_migration_report_text(report)


def test_shadow_logs_status_only_and_returns_python_result(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    twb = _write(tmp_path, "secret.twb", WORKBOOK.replace("h2", "secret-host.internal"))
    dtd = _write(tmp_path, "dtd.twb", "<!DOCTYPE w [<!ENTITY e 'v'>]>" + WORKBOOK.split("\n", 1)[1])
    expected_dtd = migrator._extract_tables_from_twb_python(str(dtd))
    assert expected_dtd

    def run(path: Path) -> list[dict]:
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=LOGGER):
            return migrator.extract_tables_from_twb(str(path))

    assert run(twb)[0]["server"] == "secret-host.internal"
    assert caplog.messages == ["rust_twb_schema_migrator status=match"]
    assert "secret" not in caplog.text
    assert run(dtd) == expected_dtd
    assert caplog.messages == ["rust_twb_schema_migrator status=rejected"]
    monkeypatch.setattr(bridge, "extract_tables_native", lambda _p: [])
    assert run(twb)
    assert caplog.messages == ["rust_twb_schema_migrator status=mismatch"]
    with pytest.raises(OSError):
        run(tmp_path / "absent.twb")
    assert caplog.messages == ["rust_twb_schema_migrator status=python_error"]


def test_rust_mode_rejects_unsafe_workbooks(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    bad_inputs: list[Any] = [123, "", "bad\x00.twb", str(tmp_path / "absent.twb"), str(tmp_path)]
    for name, raw in (
        ("dtd.twb", b"<!DOCTYPE w SYSTEM 'file:///etc/passwd'><w/>"),
        ("malformed.twb", b"<workbook><datasources></workbook>"),
        ("latin1.twb", b"<w a='\xe9'/>"),
    ):
        (tmp_path / name).write_bytes(raw)
        bad_inputs.append(str(tmp_path / name))
    for bad in bad_inputs:
        with pytest.raises(bridge.RustTwbSchemaMigratorError):
            migrator.extract_tables_from_twb(bad)
    with pytest.raises(bridge.RustTwbSchemaMigratorError):
        migrator.migrate_twb_schema(str(tmp_path / "latin1.twb"), "a", "b")

    big = _write(tmp_path, "big.twb", WORKBOOK)
    monkeypatch.setattr(bridge, "MAX_XML_BYTES", 64)
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="byte budget"):
        migrator.extract_tables_from_twb(str(big))
    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    outside = tmp_path / "outside"
    outside.mkdir()
    _write(outside, "inner.twb", WORKBOOK)
    link = tmp_path / "link.twb"
    try:
        os.symlink(outside / "inner.twb", link)
        target = link
    except OSError:
        if os.name != "nt":
            pytest.skip("symlinks unavailable in this environment")
        import _winapi

        _winapi.CreateJunction(str(outside), str(tmp_path / "junction"))
        target = tmp_path / "junction" / "inner.twb"
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="non-symlink"):
        migrator.extract_tables_from_twb(str(target))
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="non-symlink"):
        migrator.migrate_twb_schema(str(target), "a", "b", str(tmp_path / "out.twb"))
    assert not (tmp_path / "out.twb").exists()
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="symlink or junction"):
        migrator.migrate_twb_schema(str(big), "src", "dst", str(target))
    assert (outside / "inner.twb").read_bytes() == WORKBOOK.encode("utf-8")


def test_rust_mode_rejects_bad_binaries_without_fallback(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    twb = _write(tmp_path, "w.twb", WORKBOOK)
    outside = tmp_path / "bin"
    outside.mkdir()
    (outside / "worker.exe").write_bytes(BINARY.read_bytes())
    (tmp_path / "worker.bat").write_text("@echo off\n", encoding="ascii")
    candidates = [
        "",
        "relative/worker.exe",
        str(tmp_path / "missing.exe"),
        str(tmp_path / "worker.bat"),
    ]
    try:
        os.symlink(outside / "worker.exe", tmp_path / "link.exe")
        candidates.append(str(tmp_path / "link.exe"))
    except OSError:
        if os.name == "nt":
            import _winapi

            _winapi.CreateJunction(str(outside), str(tmp_path / "jbin"))
            candidates.append(str(tmp_path / "jbin" / "worker.exe"))
    assert len(candidates) == 5
    for candidate in candidates:
        monkeypatch.setenv(bridge.BINARY_ENV, candidate)
        with pytest.raises(bridge.RustTwbSchemaMigratorError):
            migrator.extract_tables_from_twb(str(twb))
    monkeypatch.setenv(bridge.BINARY_ENV, str(outside / "worker.exe"))
    assert migrator.extract_tables_from_twb(str(twb))

    def blocked(*_args: Any, **_kwargs: Any) -> Any:
        raise OSError("spawn blocked")

    monkeypatch.setattr(subprocess, "Popen", blocked)
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="could not start"):
        migrator.extract_tables_from_twb(str(twb))


def test_bridge_rejects_hostile_responses_and_requests(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    twb = _write(tmp_path, "w.twb", "<w/>")
    prefix = b'{"protocol":"dataviz.twb_schema_migrator.v1",'
    for raw in (
        b"",
        b"[]",
        prefix + b'"status":"ok","tables":[],"tables":[]}',
        prefix + b'"status":"ok","tables":[NaN]}',
        prefix + b'"status":"ok","tables":[1e999]}',
        prefix + b'"status":"ok","tables":[]} {}',
        prefix + b'"status":"ok","tables":' + b"[" * 40 + b"]" * 40 + b"}",
        b'{"protocol":"other","status":"ok","tables":[]}',
        prefix + b'"status":"ok","tables":[],"extra":1}',
        prefix + b'"status":"ok","tables":[{"table":"t"}]}',
        prefix + b'"status":"rejected","reason":"Bad Reason!"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _p, _d, r=raw: r)
        with pytest.raises(bridge.RustTwbSchemaMigratorError):
            migrator.extract_tables_from_twb(str(twb))
    monkeypatch.undo()
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    deadline = bridge.time.monotonic() + bridge.TIMEOUT_SECONDS
    for raw, reason in (
        (prefix + b'"op":"extract_tables","xml":"<w/>","xml":"<w/>"}', "json_duplicate_key"),
        (prefix + b'"op":"extract_tables","xml":"<w/>"}{}', "json_trailing_data"),
        (prefix + b'"op":"x","x":' + b"[" * 30 + b"]" * 30 + b"}", "json_depth_budget"),
        (prefix + b'"op":"extract_tables","xml":"<w/>","n":NaN}', "json_unexpected_token"),
        (prefix + b'"op":"extract_tables","xml":"<w/>","n":1}', "bad_request_keys"),
        (prefix + b'"op":"drop_tables"}', "unsupported_op"),
    ):
        assert bridge.parse_response(bridge._invoke(raw, deadline)) == {
            "protocol": bridge.PROTOCOL,
            "status": "rejected",
            "reason": reason,
        }

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="request budget"):
        bridge.rewrite_twb_schema_native(str(twb), "a" * 64, "b")
    fact = {
        "table": "t",
        "exists_in_target": True,
        "has_data_in_target": 1,
        "comparison": None,
        "compare_error": "e",
    }
    with pytest.raises(bridge.RustTwbSchemaMigratorError, match="bool"):
        bridge.build_migration_report_native("w", "s", "d", "t", [], [fact], None)
