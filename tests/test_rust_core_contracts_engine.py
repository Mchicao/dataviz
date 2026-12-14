from __future__ import annotations

import hashlib
import json
import logging
import os
import shutil
import subprocess
import sys
import zipfile
from collections import UserDict
from datetime import date
from pathlib import Path
from types import SimpleNamespace

import pandas as pd
import pytest

from core import analisis_logic as analysis_report
from core import rust_core_contracts_engine as engine
from core.compilers import base
from core.contracts.analysis import analysis_checksum
from core.contracts.capabilities import (
    CapabilityVerdict,
    SourceElementRef,
    SupportLevel,
    support_rank,
)
from core.contracts.connector import (
    AuthSupport,
    ConnectorCapabilityContract,
    CostMetadataSupport,
    ErrorSemantics,
    FreshnessPolicy,
    PaginationSupport,
    PushdownSupport,
    QuerySupport,
    _parse_semver,
)
from core.contracts.permissions import (
    ACTION_PERMISSION,
    AUTHORING_PERMISSIONS,
    AuthoringAction,
    Permission,
    _authoring_permissions,
)
from core.contracts.query_ast import (
    Predicate,
    QueryPolicy,
    QuerySpec,
    SelectItem,
    SortKey,
    resolve_relative_dates,
)
from core.contracts.semantic_ir import Expression
from core.contracts.source_ast import OriginKind, stable_node_id
from core.rust_binary import workspace_binary


@pytest.fixture(scope="module")
def binary():
    if os.environ.get(engine.BINARY_ENV):
        return engine.configured_binary()
    default = workspace_binary("dataviz-core-contracts-engine")
    if default.is_file():
        return default
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.skip("Cargo is required for native differential checks")
    subprocess.run(
        [
            cargo,
            "build",
            "--release",
            "--locked",
            "--offline",
            "-p",
            "dataviz-core-contracts-engine",
        ],
        cwd=default.parents[2],
        check=True,
        capture_output=True,
        timeout=180,
    )
    return default


@pytest.fixture
def differential(binary, monkeypatch):
    monkeypatch.setenv(engine.BINARY_ENV, str(binary))

    def compare(call, op):
        observed = []
        for mode in ("python", "rust"):
            monkeypatch.setenv(engine.MODE_ENV, mode)
            try:
                value = call()
            except (TypeError, ValueError, AttributeError) as exc:
                observed.append((type(exc), exc.args))
            else:
                observed.append((type(value), value))
        assert observed[0] == observed[1]
        return observed[0]

    return compare


@pytest.mark.parametrize(
    "value",
    [
        {
            "z": (-0.0, True, 1e-7, 1e20, 1e-6, 1e16, 123456789012345678901234567890),
            "a": {"😀": 'árbol\n\x1f/\\"', "中": None, "\u2028": "\u2029", "a": 1.0},
        },
        {"$serde_json::private::Number": "999", "\x07": 1},
        {10: "ten", 2: "two"},
        (1.7976931348623157e308, 5e-324, 2.2250738585072014e-308, 1.0000000000000002),
    ],
)
def test_checksum_bytes(differential, value):
    canonical = json.dumps(
        value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False
    )
    assert differential(lambda: analysis_checksum(value), "analysis_checksum") == (
        str,
        hashlib.sha256(canonical.encode()).hexdigest(),
    )


@pytest.mark.parametrize(
    ("value", "error_type"),
    [
        (float("nan"), ValueError),
        (float("inf"), ValueError),
        ({1: "a", "2": "b"}, TypeError),
        (object(), TypeError),
        ("\ud800", UnicodeEncodeError),
    ],
)
def test_checksum_domain_errors(differential, value, error_type):
    assert differential(lambda: analysis_checksum(value), "analysis_checksum")[0] is error_type


def test_checksum_circular_values_raise_the_python_error(differential):
    value = []
    value.append(value)
    assert differential(lambda: analysis_checksum(value), "analysis_checksum") == (
        ValueError,
        ("Circular reference detected",),
    )


def test_support_ranking_and_enum_coercion(differential):
    for expected, level in enumerate(SupportLevel):
        assert differential(lambda: support_rank(level), "capabilities_support_rank") == (
            int,
            expected,
        )
    source = SourceElementRef("visual", "Sales")

    def verdict(level, reason_code):
        return CapabilityVerdict(source, "pbip", level, reason_code, "composition")

    cls, value = differential(
        lambda: verdict("extended", "requires_composition"), "capabilities_normalize"
    )
    assert cls is CapabilityVerdict
    assert value.support_level is SupportLevel.EXTENDED
    for level, reason in (("Ωinvalid", "none"), ("native", "Ωinvalid")):
        assert (
            differential(lambda: verdict(level, reason), "capabilities_normalize")[0] is ValueError
        )


@pytest.mark.parametrize(
    ("version", "parts"),
    [
        ("1.2.0", (1, 2, 0)),
        ("1٢.3.47999999999999999999999", (12, 3, 47999999999999999999999)),
        ("1.0.0\n", None),
        ("1.٢.0", None),
        ("1.02.0", None),
        ("1.0.0-beta", None),
        (1, None),
    ],
)
def test_semver(differential, version, parts):
    cls, observed = differential(lambda: _parse_semver(version), "connector_parse_semver")
    if parts is None:
        assert cls is ValueError and observed[0].startswith("schema_version must be SemVer")
    else:
        assert (cls, observed) == (tuple, parts)


def test_connector_validation(differential):
    def contract(**overrides):
        values = {
            "schema_version": "1.0.1",
            "connector_id": "orders\n",
            "supported_types": ("integer",),
            "execution_modes": ("live",),
        }
        return ConnectorCapabilityContract(**(values | overrides))

    cls, value = differential(contract, "connector_validate_capability")
    assert cls is ConnectorCapabilityContract and value.schema_version == "1.2.0"
    for case in (
        lambda: contract(connector_id="bad-name"),
        lambda: contract(supported_types=("UNKNOWN", "UNKNOWN")),
        lambda: contract(supported_types=("integer", "integer")),
        lambda: contract(execution_modes=("extract",)),
        lambda: contract(implementation="unsupported", query=QuerySupport("api", "supported")),
        lambda: AuthSupport(("none", "password_ref")),
        lambda: PushdownSupport(projection=True, dialect="\x1c\t"),
        lambda: QuerySupport("sql", "partial", ""),
        lambda: PaginationSupport("supported", ("cursor", "cursor")),
        lambda: CostMetadataSupport("supported", ("currency", "bad")),
        lambda: ErrorSemantics("partial", ("timeout",), ("source_error",)),
        lambda: FreshnessPolicy(0),
    ):
        assert differential(case, "connector_validate_capability")[0] is ValueError
    assert differential(lambda: FreshnessPolicy(True), "connector_validate_capability")[0] is TypeError


def test_query_validation(differential):
    expr = Expression("literal", 42)
    query = differential(
        lambda: QuerySpec(
            "orders",
            [SelectItem(expr)],
            [Predicate("between", expr, [1, 100])],
            sort_by=[SortKey(expr, "desc")],
            limit=2**100,
        ),
        "query_ast_validate",
    )
    assert query[1].limit == 2**100
    for call, error in (
        (lambda: SelectItem(None), TypeError),
        (lambda: SortKey(None, []), TypeError),
        (lambda: SortKey(expr, "DESC"), ValueError),
        (lambda: Predicate("bogus", expr), ValueError),
        (lambda: Predicate("in", expr), ValueError),
        (lambda: Predicate("is_null", expr, [None]), ValueError),
        (lambda: Predicate("between", expr, [42]), ValueError),
        (lambda: Predicate("eq", expr), ValueError),
        (lambda: QuerySpec("", limit=-1), ValueError),
        (lambda: QuerySpec("x", limit=True), ValueError),
        (lambda: QuerySpec("x", limit=-1), ValueError),
        (lambda: QueryPolicy(max_limit=1.0), ValueError),
    ):
        assert differential(call, "query_ast_validate")[0] is error


RELATIVE_WINDOWS = [
    ("2024-07-20", ["last", 2, "month", True], "2024-05-21", "2024-07-21"),
    ("2024-07-20", ["last", 2, "calendar_month", False], "2024-05-01", "2024-07-01"),
    ("2024-07-20", ["next", 2, "month", False], "2024-07-21", "2024-09-21"),
    ("2024-07-20", ["this", 1, "calendar_week", True], "2024-07-14", "2024-07-21"),
    ("2024-07-21", ["this", 1, "calendar_week", True], "2024-07-21", "2024-07-28"),
    ("2024-07-20", ["next", 1, "calendar_year", False], "2025-01-01", "2026-01-01"),
    ("2024-03-01", ["last", 2, "day", True], "2024-02-29", "2024-03-02"),
    ("2024-03-01", ["last", 2, "day", False], "2024-02-28", "2024-03-01"),
    ("2024-03-01", ["last", 1, "calendar_month", False], "2024-02-01", "2024-03-01"),
    ("2024-03-02", ["last", 2, "day", True], "2024-03-01", "2024-03-03"),
    ("2024-02-29", ["last", 1, "year", False], "2023-02-28", "2024-02-29"),
    ("2024-03-31", ["next", 1, "month", True], "2024-03-31", "2024-04-30"),
    ("2023-12-31", ["next", 3, "week", False], "2024-01-01", "2024-01-22"),
]


def test_relative_date_windows_match_the_fixed_clock_oracle(differential, binary, monkeypatch):
    for anchor, spec, start, end in RELATIVE_WINDOWS:
        assert differential(
            lambda anchor=anchor, spec=spec: resolve_relative_dates([spec], date.fromisoformat(anchor)),
            "relative_date_resolve",
        ) == (list, [(date.fromisoformat(start), date.fromisoformat(end))])
    batch = differential(
        lambda: resolve_relative_dates([spec for _, spec, _, _ in RELATIVE_WINDOWS], date(2024, 3, 1)),
        "relative_date_resolve",
    )
    assert len(batch[1]) == len(RELATIVE_WINDOWS)
    expr = Expression("field_ref", name="Day", entity="Calendar")
    for spec in (
        ["this", 2, "day", True],
        ["this", 1, "month", True],
        ["last", 1, "calendar_week", True],
        ["last", True, "day", True],
        ["last", 1.0, "day", True],
        ["last", 1001, "day", True],
        ["previous", 1, "day", True],
        ["last", 1, "day"],
    ):
        assert differential(lambda spec=spec: Predicate("relative_date", expr, spec), "query_ast_validate")[0] is ValueError
    for anchor, spec in (
        (date(9999, 12, 31), ["last", 1, "day", True]),
        (date(1, 1, 3), ["last", 1, "week", False]),
        (date(9000, 1, 1), ["next", 1000, "year", False]),
    ):
        assert differential(
            lambda anchor=anchor, spec=spec: resolve_relative_dates([spec], anchor), "relative_date_resolve",
        ) == (ValueError, ("relative_date window is out of range",))
    monkeypatch.setenv(engine.MODE_ENV, "rust")
    for payload in (
        {"anchor": "2024-03-01", "specs": [["this", 2, "day", True]]},
        {"anchor": "2024-03-01", "specs": [["last", True, "day", True]]},
        {"anchor": "2024-3-01", "specs": [["last", 1, "day", True]]},
        {"anchor": "2024-03-01", "specs": [["last", 1, "day", True]] * 4097},
    ):
        with pytest.raises(engine.RustCoreContractsEngineError):
            engine.execute("relative_date_resolve", payload)


def test_stable_source_identifiers(differential):
    origin, path = OriginKind.TABLEAU, ("订单", "Chart\x1fA", "😀")
    digest = hashlib.sha256("\x1f".join((origin, *path)).encode()).hexdigest()[:16]
    assert differential(lambda: stable_node_id(origin, *path), "source_ast_stable_node_id") == (
        str,
        f"sn_{digest}",
    )
    for invalid in ((), ("a", ""), ("a", 7)):
        assert (
            differential(lambda: stable_node_id("unknown", *invalid), "source_ast_stable_node_id")[
                0
            ]
            is ValueError
        )


def test_permission_mapping(differential, binary, monkeypatch):
    assert differential(_authoring_permissions, "permissions_evaluate") == (dict, ACTION_PERMISSION)
    assert set(ACTION_PERMISSION) == set(AuthoringAction)
    assert all(
        type(k) is AuthoringAction and type(v) is Permission for k, v in ACTION_PERMISSION.items()
    )
    assert AUTHORING_PERMISSIONS == frozenset(ACTION_PERMISSION.values())
    monkeypatch.setenv(engine.BINARY_ENV, str(binary))
    assert engine.execute(
        "permissions_evaluate", {"actions": ["delete", "publish", "read", "author"]}
    ) == {
        "publish": "publish",
        "author": "author",
    }


def test_destination_plan_validation_and_import_inspection(differential, monkeypatch):
    def plan(**overrides):
        fields = {
            "schema_version": "1.0.0",
            "destination": "custom",
            "origin": "tableau",
            "source_model": "Orders",
            "source_schema_version": "1",
            "body": UserDict({"x": (1, 2)}),
        }
        return base.DestinationPlan(**(fields | overrides))

    cls, valid = differential(plan, "compilers_base_plan_checks")
    assert cls is base.DestinationPlan and type(valid.body) is dict and valid.body["x"] == (1, 2)
    for bad in (
        {"schema_version": "2.0.0"},
        {"destination": "\x1f"},
        {"origin": "odbc"},
        {"source_model": "\t"},
        {"source_schema_version": ""},
        {"body": {"x": object()}},
    ):
        assert differential(lambda: plan(**bad), "compilers_base_plan_checks")[0] is ValueError
    assert differential(lambda: plan(body=[]), "compilers_base_plan_checks")[0] is TypeError
    import inspect

    source = (
        "import json as js, os.path\nfrom . import relative\n"
        "if True:\n    import nested\n    from ..somewhere import x\n"
        "from another import y\nvalue = 'import bogus'\n"
    )
    monkeypatch.setattr(inspect, "getsource", lambda module: source)
    assert differential(lambda: base._module_imports(None), "compilers_base_plan_checks") == (
        list,
        ["json", "os.path", "another", "nested", "somewhere"],
    )


@pytest.mark.parametrize(
    ("encoding", "packed"), [("utf-8", False), ("utf-16", True), ("iso-8859-1", True)]
)
def test_tableau_connection_extraction(tmp_path, differential, encoding, packed):
    xml = (
        f'<?xml version="1.0" encoding="{encoding}"?>'
        '<workbook xmlns:ns="urn:test">'
        '<ns:datasource name="skip"/><datasource name="Parameters"/>'
        '<datasource caption="Vértices" name="d1"><connection ns:server="ignored" server="" host="local" '
        'dbname="" database="demo" schema="old"><relation type="table" table="[public].[sales]"/>'
        '</connection><connection server="ignore"/></datasource>'
        '<datasource name="d2"><connection><relation type="text">  SELECT <![CDATA[a & b]]>'
        "<!-- comment --> FROM orders <nested/> SKIP </relation></connection></datasource>"
        '<datasource name="fallback_name"/><datasource name="d3"><connection><relation name="small"/>'
        "</connection></datasource></workbook>"
    ).encode(encoding)
    path = tmp_path / ("tableau.twbx" if packed else "tableau.twb")
    if packed:
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("Demo/first.twb", xml)
            archive.writestr("Demo/second.twb", "<workbook/>")
    else:
        path.write_bytes(xml)
    cls, rows = differential(
        lambda: analysis_report.obtener_conexiones_tableau(str(path)),
        "analisis_extract_connections",
    )
    assert cls is list
    assert [row["Nombre_Tabla_Redshift"] for row in rows] == [
        "public.sales",
        "CUSTOM SQL",
        "fallback_name",
        "small",
    ]
    assert (
        rows[0]["Schema"] == "public"
        and rows[0]["Database"] == "demo"
        and rows[0]["Server"] == "local"
    )
    assert rows[1]["Query_SQL_Completa"] == "SELECT a & b FROM orders"
    assert rows[3]["Tipo"] is None


def test_tableau_parse_errors(tmp_path, binary, monkeypatch, caplog):
    monkeypatch.setenv(engine.BINARY_ENV, str(binary))
    workbook = tmp_path / "invalid.twb"
    workbook.write_text("<workbook><datasource>", encoding="utf-8")
    archive_path = tmp_path / "no-twb.twbx"
    with zipfile.ZipFile(archive_path, "w") as archive:
        archive.writestr("entirely.txt", "there is no workbook")
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(engine.MODE_ENV, mode)
        assert analysis_report.obtener_conexiones_tableau(str(workbook)) == []
        assert analysis_report.obtener_conexiones_tableau(str(archive_path)) == []
    assert sum("Error obteniendo conexiones" in r.getMessage() for r in caplog.records) == 3


def test_excel_comparison_preserves_rows_and_totals(tmp_path, differential, monkeypatch):
    monkeypatch.setattr(analysis_report.config, "PROJECT_ROOT", tmp_path)
    model = {"Orders": [], "  ORDERS ": [], "ος": [], "οσ": [], "strasse": []}
    monkeypatch.setitem(
        sys.modules, "smart_mapping", SimpleNamespace(escanear_modelo_pbi=lambda folder: model)
    )
    path = tmp_path / "inventory.xlsx"
    pd.DataFrame(
        {
            "Fuente_Datos_Tableau": ["A", "B", "C", "D", "E", "F"],
            "Nombre_Tabla_Redshift": [
                " orders ",
                "\u00a0ORDERS\u00a0",
                "ΟΣ",
                None,
                "Straße",
                "missing",
            ],
            "Query_SQL_Completa": ["q1", "q2", "q3", "q4", "q5", "q6"],
        }
    ).to_excel(path, index=False)

    def compare():
        message = analysis_report.comparar_modelos(str(path), str(tmp_path))
        output = tmp_path / "Reporte_GAP_Tableau_vs_PBI.xlsx"
        return message, pd.read_excel(output).fillna("").to_dict("records")

    _, (message, rows) = differential(compare, "analisis_compare_models")
    assert "Migradas: 5" in message and "Faltantes: 3" in message
    assert [row["Fuente_Datos_Tableau"] for row in rows] == ["A", "A", "B", "B", "C", "D", "E", "F"]
    sigma_key = pd.Series(["ΟΣ"]).astype(str).str.lower().iloc[0]
    assert [row["Nombre_Tabla_PBI"] for row in rows[:5]] == [
        "Orders",
        "  ORDERS ",
        "Orders",
        "  ORDERS ",
        sigma_key,
    ]


def test_shadow_surfaces_mismatch_and_transport_rejection(binary, monkeypatch, caplog):
    monkeypatch.delenv(engine.MODE_ENV, raising=False)
    monkeypatch.setenv(engine.BINARY_ENV, str(binary))
    monkeypatch.setenv(engine.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=engine.__name__)
    assert support_rank(SupportLevel.NATIVE) == 0
    assert caplog.messages[-1].endswith("op=capabilities_support_rank status=match")
    monkeypatch.delenv(engine.MODE_ENV, raising=False)
    monkeypatch.setenv(engine.BINARY_ENV, "relative.exe")
    assert support_rank(SupportLevel.NATIVE) == 0
    monkeypatch.setenv(engine.MODE_ENV, "shadow")
    assert support_rank(SupportLevel.NATIVE) == 0
    assert caplog.messages[-1].endswith("status=rejected")
    monkeypatch.setenv(engine.MODE_ENV, "rust")
    with pytest.raises(engine.RustCoreContractsEngineError, match="must be absolute"):
        support_rank(SupportLevel.NATIVE)
    monkeypatch.setenv(engine.MODE_ENV, "shadow")
    monkeypatch.setattr(engine, "execute", lambda op, payload: 3)
    assert support_rank(SupportLevel.NATIVE) == 0
    assert caplog.messages[-1].endswith("status=mismatch")
    monkeypatch.setenv(engine.MODE_ENV, "rust")
    assert support_rank(SupportLevel.NATIVE) == 3
    monkeypatch.setenv(engine.MODE_ENV, "wrong")
    with pytest.raises(engine.RustCoreContractsEngineError, match="mode must be"):
        support_rank(SupportLevel.NATIVE)


def test_protocol_rejects_invalid_requests(binary, monkeypatch):
    monkeypatch.setenv(engine.BINARY_ENV, str(binary))
    for operation, payload, reason in (
        ("unknown", {}, "unknown_operation"),
        (
            "analisis_compare_models",
            {"tableau_keys": ["x"] * 500, "power_bi_keys": ["x"] * 500},
            "budget_exceeded",
        ),
        ("query_ast_validate", {"kind": "unknown"}, "invalid_payload"),
    ):
        with pytest.raises(engine.RustCoreContractsEngineError, match=reason):
            engine.execute(operation, payload)

    def raw(payload):
        return engine.parse_response(
            subprocess.run(
                [str(binary)],
                input=payload,
                capture_output=True,
                check=True,
                timeout=10,
            ).stdout
        )

    request = b'{"protocol":"' + engine.PROTOCOL.encode() + b'","op":"analysis_checksum","payload":'
    assert raw(request + b'{"value":1,"value":2}}')["reason"] == "invalid_request"
    assert raw(request + b'{"value":1e400}}')["reason"] == "invalid_request"
    assert (
        raw(request + b'{"value":' + b"[" * 100 + b"0" + b"]" * 100 + b"}}")["reason"]
        == "budget_exceeded"
    )


def test_bridge_input_and_output_budgets(monkeypatch):
    monkeypatch.setattr(engine, "MAX_REQUEST_BYTES", 150)
    with pytest.raises(engine.RustCoreContractsEngineError, match="byte budget"):
        engine.encode_request("op", {"value": "は" * 150})
    monkeypatch.setattr(engine, "MAX_NODES", 14)
    with pytest.raises(engine.RustCoreContractsEngineError, match="depth or node"):
        engine.encode_request("op", {"value": [0] * 6})
    monkeypatch.setattr(engine, "MAX_DEPTH", 3)
    with pytest.raises(engine.RustCoreContractsEngineError, match="depth or node"):
        engine.encode_request("op", {"value": [[0]]})
    monkeypatch.setattr(engine, "MAX_RESPONSE_BYTES", 16)
    with pytest.raises(engine.RustCoreContractsEngineError, match="response byte budget"):
        engine.parse_response(b" " * 17)


@pytest.mark.parametrize(
    "raw", [b'{"protocol":"wrong"}', b'{"a":1,"a":2}', b'{"value":1e400}', b"\xff"]
)
def test_bridge_rejects_bad_response(raw):
    with pytest.raises(engine.RustCoreContractsEngineError):
        engine.parse_response(raw)


@pytest.mark.parametrize(
    ("child", "error"),
    [
        ("import os; os.write(1, b'x' * 8192)", "output budget"),
        ("import os; os.write(2, b'x' * 8192)", "output budget"),
        ("import time; time.sleep(10)", "timed out"),
        ("raise SystemExit(3)", "process failed"),
    ],
)
def test_bridge_pipe_limits_and_timeout(monkeypatch, child, error):
    popen = subprocess.Popen
    monkeypatch.setattr(engine, "configured_binary", lambda: Path(sys.executable))
    monkeypatch.setattr(engine, "MAX_RESPONSE_BYTES", 1024)
    monkeypatch.setattr(engine, "MAX_STDERR_BYTES", 1024)
    monkeypatch.setattr(engine, "TIMEOUT_SECONDS", 0.3 if error == "timed out" else 10.0)
    monkeypatch.setattr(
        subprocess, "Popen", lambda args, **kwargs: popen([args[0], "-c", child], **kwargs)
    )
    with pytest.raises(engine.RustCoreContractsEngineError, match=error):
        engine.execute("op", {})
