import hashlib
import json
import logging
import shutil
import stat
import subprocess
import sys
import time
import zipfile
from collections import UserDict
from pathlib import Path
from types import SimpleNamespace

import pytest

from core import pbi_logic, pbir_logic
from core import rust_core_pbi_analyzers as bridge
from core.bpa_validator import BPAValidator
from core.contracts.capabilities import (
    CapabilityVerdict,
    ReasonCode,
    SourceElementRef,
    SupportLevel,
)
from core.contracts.custom_visual import layer_render_units, referenced_roles, spec_from_properties
from core.contracts.fidelity import compute_summary
from core.contracts.provenance import compute_hash, sanitize_relative_path
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi.pbix_partial import import_powerbi_pbix_partial
from core.migration_pipeline import (
    SourceSecurityPolicyError,
    reject_untranslated_source_security,
    source_security_nodes,
)
from core.rust_binary import workspace_binary
from core.tmdl_manager import TMDLManager
from core.vpax_reader import format_vpax_report, get_high_cardinality_columns, read_vpax

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(scope="module")
def binary():
    executable = workspace_binary("dataviz-core-pbi-analyzers")
    if executable.is_file():
        return executable
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.skip("Cargo is required for native differential checks")
    subprocess.run(
        [cargo, "build", "--release", "--offline", "--locked", "-p", "dataviz-core-pbi-analyzers"],
        cwd=ROOT / "rust", check=True, capture_output=True, timeout=180,
    )
    return executable


@pytest.fixture
def differential(binary, monkeypatch):
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))

    def compare(call, op):
        results = []
        for mode in ("python", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            try:
                results.append(("ok", call()))
            except (TypeError, ValueError, AttributeError) as exc:
                results.append((type(exc), exc.args))
        assert results[0] == results[1]
        return results[0][1]

    return compare


def archive(path, members):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as output:
        for name, value in members:
            output.writestr(name, value)
    return path


def test_bpa_differential(differential):
    validator = BPAValidator()
    text = " MÁRKS "
    obj = {"columns": [{"type": "Text"}, {"type": "Date"}], "value": text, "alias": text,
           "num": 9007199254740993, "tuple": (1, 2), "list": [1, 2], "nan": float("nan")}
    cases = {
        "any(c.type == 'Date' for c in object.columns)": True,
        "any(c.missing for c in object.columns)": False,
        "object.get('missing', -3) <= -3 < +4": True,
        "object.value.strip().lower().startswith(('no', 'már'))": True,
        "object.value.strip().upper().endswith(('RKS', 2))": True,
        "object.value.strip().startswith((10, 'M'))": False,
        "object['value'][-2] == 'S' and len(object.value) == 7": True,
        "object.value is object.alias and object.get('missing') is None": True,
        "object.num != 9007199254740992.0 and object.num > 9007199254740992.0": True,
        "object.tuple == (True, 2) and object.tuple != [1, 2]": True,
        "'list' in object and object.get(5, True) == 1": True,
        "(False and object.missing) or [('x', 1)] < [('x', 2)]": True,
        "object.value[True]": False,
        "True or object.missing": True,
        "object.get([]) is None": False,
        "object.nan in [object.nan] and object.nan != object.nan and not object.nan < 1": True,
        "object.num < 1e999": True,
    }
    for expression, expected in cases.items():
        assert differential(lambda: validator._evaluate_rule(obj, expression), "bpa_evaluate") is expected


def test_bpa_rule_and_model_budgets_are_shared(binary, monkeypatch):
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    validator = BPAValidator()
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for expression in ("object.__class__", "sum(object)", "[0, " + "0, " * 130 + "0]"):
            with pytest.raises(ValueError):
                validator._evaluate_rule({}, expression)
        with pytest.raises(ValueError, match="evaluation budget"):
            validator._evaluate_rule({"items": list(range(10_000))}, "True")
        with pytest.raises(TypeError, match="field names must be strings"):
            validator._evaluate_rule({1: "id"}, "True")


def test_vpax_differential(tmp_path, differential):
    columns = [
        {"ColumnName": {"Name": f"Col {i}"}, "TotalSize": size, "ColumnCardinality": card}
        for i, (size, card) in enumerate([(1_245_184, 1_013), (1_245_184, 625), (50, 499),
                                           (300, 999), (20, 1), (2, 5)])
    ]
    content = {"ModelName": {"Name": "Vértices"}, "CompatibilityLevel": 1601, "Culture": "es-ES",
               "Tables": [{"TableName": "Small", "RowsCount": 0, "Columns": []},
                          {"TableName": {"Name": "Main"}, "RowsCount": 1250, "Columns": columns}]}
    path = archive(tmp_path / "memory.vpax", [("DaxModel.json", json.dumps(content))])
    model = differential(lambda: read_vpax(str(path)), "vpax_parse_model")
    assert model.tables[1].columns[0].data_type == "String"
    report = differential(lambda: format_vpax_report(model), "vpax_format_report")
    assert "1,250" in report and report.index("### Main") < report.index("### Small")
    assert "`Col 5`" not in report
    high = differential(lambda: get_high_cardinality_columns(model), "vpax_high_cardinality")
    assert [row[1] for row in high] == ["Col 0", "Col 1", "Col 3"]
    empty = archive(tmp_path / "defaults.vpax", [("DaxModel.json", "{}")])
    model = differential(lambda: read_vpax(str(empty)), "vpax_parse_model")
    assert differential(lambda: format_vpax_report(model), "vpax_format_report").endswith("tamaño)\n")
    assert differential(lambda: get_high_cardinality_columns(model), "vpax_high_cardinality") == []
    malformed = archive(tmp_path / "bad.vpax", [("DaxModel.json", '{"Tables": [{"Columns": null}]}')])
    assert differential(lambda: read_vpax(str(malformed)), "vpax_parse_model") == ("'NoneType' object is not iterable",)


@pytest.mark.parametrize("layout", ["good", "missing", "invalid", "bad_section", "bad_zip"])
def test_pbix_partial_differential(tmp_path, differential, monkeypatch, layout):
    path = tmp_path / ("token=example-only.pbix" if layout == "good" else "Report.pbix")
    execute = bridge.execute

    def inspect_payload(op, payload):
        if op == "pbix_partial_build_ast":
            assert "example-only" not in json.dumps(payload)
        return execute(op, payload)

    monkeypatch.setattr(bridge, "execute", inspect_payload)
    if layout == "bad_zip":
        path.write_bytes(b"not a ZIP")
    else:
        members = [("DataModel", b"opaque")]
        data = {"sections": [{"displayName": "token=example-only", "visualContainers": [
            {"config": json.dumps({"singleVisual": {"visualType": "barChart"}, "password": "example-only"})},
            {"config": {"singleVisual": {"visualType": None}}},
            {"config": "bad-json"},
        ]}]}
        if layout != "missing":
            document = {"good": data, "invalid": [], "bad_section": {"sections": [{"name": ""}]}}[layout]
            members.append(("Report/Layout", json.dumps(document).encode("utf-16")))
        archive(path, members)
    doc = differential(lambda: import_powerbi_pbix_partial(path, workspace_root=tmp_path), "pbix_partial_build_ast")
    assert doc.provenance.artifact_hash == hashlib.sha256(path.read_bytes()).hexdigest()
    if layout == "good":
        layout_node, _ = doc.root.children
        assert [node.name for node in layout_node.children[0].children] == ["barChart", "None", "visual_2"]
        assert "example-only" not in doc.to_json()
        assert doc.metadata["layout"] == {"member_present": True, "encoding": "utf-16-bom", "pages": 1, "visuals": 3}
    else:
        assert len(doc.root.children) == 1
        assert doc.metadata["unsupported_elements"][0]["element"] == "report_layout"


def test_tmdl_roundtrip_preserves_boundaries(tmp_path, differential):
    tables = tmp_path / "definition" / "tables"
    tables.mkdir(parents=True)
    path = tables / "Sales.tmdl"
    manager = TMDLManager(str(tmp_path))
    before = b"table Sales\r\n    measure Regular = 1\r\n    column Name\r\n        dataType: string\r\n"

    def inject():
        path.write_bytes(before)
        assert manager.inject_measures("Sales", [
            {"name": "Alerta_Sales", "expression": "SUM(Sales[Value])\n+ 1", "folder": "Alerts"},
        ])
        return path.read_bytes()

    updated = differential(inject, "tmdl_manager_inject_alert")
    assert b"        displayFolder: Alerts" in updated and b"        + 1" in updated

    def remove():
        path.write_bytes(before + b"    measure 'Alerta_Past''Due' = ```\r\n"
                         b"    expression at declaration indent\r\n\r\n    ```\r\n"
                         b"        formatString: 0\r\n    hierarchy Kept\r\n")
        assert manager.remove_measures("Sales")
        return path.read_bytes()

    assert differential(remove, "tmdl_manager_remove_alert") == before + b"    hierarchy Kept\r\n"


def test_migration_rejects_security_in_preorder(differential):
    def node(name, tag="", attrs=None, children=()):
        return SourceNode(name, NodeKind.DOCUMENT, origin_tag=tag, attributes=attrs or {}, children=children)

    first = node("role", "security_role", children=(node("policy", attrs={"security_policy": [0]}),))
    empty = node("empty", attrs={"security_policy": {}})
    third = node("another", "security_role")
    ast = SourceAST(root=node("root", children=(first, empty, third)))
    selected = differential(lambda: source_security_nodes(ast), "migration_pipeline_security_nodes")
    assert selected == (first, first.children[0], third)
    with pytest.raises(SourceSecurityPolicyError, match="manual review"):
        reject_untranslated_source_security(ast)


def test_migration_rejects_incomplete_worker_selection(monkeypatch):
    ast = SourceAST(root=SourceNode("root", NodeKind.DOCUMENT, origin_tag="security_role"))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setattr(bridge, "execute", lambda *_: [])
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="security node selection"):
        reject_untranslated_source_security(ast)


def test_pbir_entry_points(tmp_path, differential, monkeypatch):
    monkeypatch.setattr("secrets.token_hex", lambda _: "0123456789abcdefabcd")
    name = "\x1fÉcole K\u037e \u0300台\x1c"
    assert differential(lambda: pbir_logic._normalizar_nombre(name), "pbir_logic_normalize_and_build") == "ecole k;"

    def build():
        report = tmp_path / "Report"
        pages = report / "definition" / "pages"
        metadata = pages / "pages.json"
        identifier = pbir_logic.crear_pagina_pbir(str(report), "École")
        assert identifier
        visual_file = pages / identifier / "visuals" / identifier / "visual.json"
        page_file = pages / identifier / "page.json"
        pbir_logic._actualizar_pages_metadata(str(pages), ["first", identifier, "first"])
        result = tuple(item.read_text(encoding="utf-8") for item in (page_file, visual_file, metadata))
        for item in (page_file, visual_file, metadata):
            item.unlink()
        return result

    page, visual, metadata = differential(build, "pbir_logic_normalize_and_build")
    assert json.loads(page)["displayName"] == "École"
    assert "Página migrada desde Tableau: École" in visual
    assert json.loads(metadata)["pageOrder"] == ["first", "0123456789abcdefabcd"]


@pytest.mark.parametrize(("dax", "name", "expected"), [
    ("  ```dax\n'Gross [Sales]' =  SUM(Sales[Net])\n``` ", "Gross [Sales]", "SUM(Sales[Net])"),
    ("\x1f\"DOTA I\"\x1c=\x1fBLANK()", "dota ı", "BLANK()"),
    ("```DAX\nSales=1\n```", "Sales", "DAX\nSales=1"),
    ("Other = 3", "Sales", "Other = 3"),
])
def test_dax_cleaning(differential, dax, name, expected):
    assert differential(lambda: pbi_logic.limpiar_dax_ia(dax, name), "pbi_logic_clean_dax") == expected


def test_custom_visual_validation_and_cost(differential):
    layer = UserDict(mark="area", x_role="x_axis", y_role="value", show_points=True, color="#Aa1234")
    point = {"mark": "point", "x_role": "row", "y_role": "value", "show_points": True}
    valid = {"schema_version": "1.0.0", "max_data_points": 7, "layers": [layer, point]}
    op = "custom_visual_validate_and_cost"
    spec = differential(lambda: spec_from_properties(UserDict(custom_visual_spec=valid)), op)
    assert differential(lambda: referenced_roles(spec), op) == {"x_axis", "value", "row"}
    assert differential(lambda: [layer_render_units(layer) for layer in spec.layers], op) == [2, 1]
    for invalid in (valid | {"unknown": 1}, valid | {"max_data_points": True},
                    valid | {"layers": (layer,)}, valid | {"layers": [dict(layer, color="no")]},
                    valid | {"layers": [dict(layer, y_role="bad")]},
                    valid | {"layers": [dict(layer, mark="'bad'")]}, valid | {"layers": []}):
        assert differential(lambda: spec_from_properties({"custom_visual_spec": invalid}), op)


def test_fidelity_keeps_reason_order_and_exact_confidence(differential):
    element = SourceElementRef("visual", "Test")
    verdicts = [CapabilityVerdict(element, "web", SupportLevel.NATIVE, confidence=0.1) for _ in range(31)]
    reason = next(code for code in ReasonCode if code is not ReasonCode.NONE)
    verdicts.insert(0, CapabilityVerdict(element, "web", SupportLevel.UNSUPPORTED, reason, "test", -0.0, True))
    summary = differential(lambda: compute_summary(verdicts), "fidelity_compute_summary")
    assert summary.total == 32 and summary.unsupported == summary.manual_review == 1
    assert list(summary.reason_code_counts) == [reason.value, "none"]
    assert summary.min_confidence.hex().startswith("-")
    assert differential(lambda: compute_summary([]), "fidelity_compute_summary").total == 0


def test_provenance_binary_and_path_cases(differential):
    op = "provenance_hash_and_sanitize"
    value = bytearray(range(256))
    assert differential(lambda: compute_hash(value), op) == hashlib.sha256(value).hexdigest()
    assert differential(lambda: sanitize_relative_path(r"books\temp\..\École.pbix"), op) == "books/École.pbix"
    for path in (None, "", r"C:\Report.pbix", r"\\server\Report.pbix", "/absolute", "a/../../up", "a/..", "a/user:fake@host"):
        assert differential(lambda: sanitize_relative_path(path), op)


def test_shadow_returns_python_on_mismatch_and_rejection(binary, monkeypatch, caplog):
    caplog.set_level(logging.INFO, logger=bridge.__name__)
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert pbi_logic.limpiar_dax_ia("A = 1", "A") == "1"
    assert "op=pbi_logic_clean_dax status=match" in caplog.text
    monkeypatch.setattr(bridge, "execute", lambda *_: "wrong")
    assert pbi_logic.limpiar_dax_ia("A = 1", "A") == "1"
    assert "op=pbi_logic_clean_dax status=mismatch" in caplog.text
    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    monkeypatch.setenv(bridge.BINARY_ENV, "bad.exe")
    assert pbi_logic.limpiar_dax_ia("A = 1", "A") == "1"
    assert "op=pbi_logic_clean_dax status=rejected" in caplog.text
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="absolute"):
        pbi_logic.limpiar_dax_ia("A = 1", "A")
    monkeypatch.setenv(bridge.MODE_ENV, "invalid")
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="mode"):
        pbi_logic.limpiar_dax_ia("A = 1", "A")


def test_path_must_be_absolute_regular_executable(tmp_path, monkeypatch, binary):
    for path in ("relative.exe", str(binary.parent / ".." / binary.name), str(binary.parent), ""):
        monkeypatch.setenv(bridge.BINARY_ENV, path)
        with pytest.raises(bridge.RustCorePbiAnalyzersError):
            bridge.configured_binary()
    with monkeypatch.context() as patch:
        patch.setattr(bridge.os, "environ", {bridge.BINARY_ENV: "x\x00.exe"})
        with pytest.raises(bridge.RustCorePbiAnalyzersError, match="invalid"):
            bridge.configured_binary()
    bad_file = tmp_path / "plain.txt"
    bad_file.write_text("not an executable", encoding="utf-8")
    monkeypatch.setenv(bridge.BINARY_ENV, str(bad_file))
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="regular executable"):
        bridge.configured_binary()


def test_binary_symlink_is_rejected(tmp_path, monkeypatch, binary):
    link = tmp_path / binary.name
    try:
        link.symlink_to(binary)
    except OSError:
        pytest.skip("Creating symbolic links is unavailable")
    monkeypatch.setenv(bridge.BINARY_ENV, str(link))
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="link"):
        bridge.configured_binary()


@pytest.mark.parametrize("override", [False, True])
def test_binary_parent_reparse_point_is_rejected(monkeypatch, binary, override):
    lstat = Path.lstat

    def reparse_point(path):
        if path == binary.parent:
            return SimpleNamespace(st_mode=0, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        return lstat(path)

    if override:
        monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    else:
        monkeypatch.delenv(bridge.BINARY_ENV, raising=False)
    monkeypatch.setattr(Path, "lstat", reparse_point)
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="contains a link"):
        bridge.configured_binary()


@pytest.mark.parametrize("raw", [
    b'{"protocol":"invalid"}', b'\x80', b'{}{}',
    b'{"protocol":"dataviz.core_pbi_analyzers.v1","status":"ok","result":NaN}',
    b'{"protocol":"dataviz.core_pbi_analyzers.v1","status":"ok","result":1e9999}',
    b'{"protocol":"dataviz.core_pbi_analyzers.v1","protocol":"dataviz.core_pbi_analyzers.v1"}',
    b"[" * 100 + b"]" * 100,
])
def test_response_validation(raw):
    with pytest.raises(bridge.RustCorePbiAnalyzersError):
        bridge.parse_response(raw)


def test_request_budgets_before_worker_start(monkeypatch):
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="not JSON encodable"):
        bridge.encode_request("test", {"bad": float("nan")})
    cycle = []
    cycle.append(cycle)
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="depth or node"):
        bridge.encode_request("test", {"cycle": cycle})
    monkeypatch.setattr(bridge, "MAX_NODES", 16)
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="node budget"):
        bridge.encode_request("test", {"values": list(range(20))})
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 80)
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="byte budget"):
        bridge.encode_request("test", {"text": "x" * 100})


@pytest.mark.parametrize(("code", "error"), [
    ("import time; time.sleep(10)", "timed out"),
    ("import os; os.write(1, b'x' * 100000)", "output budget"),
    ("import os; os.write(2, b'x' * 100000)", "output budget"),
    ("raise SystemExit(2)", "process failed"),
])
def test_process_time_and_output_budgets(monkeypatch, code, error):
    popen = subprocess.Popen
    monkeypatch.setattr(bridge, "configured_binary", lambda: Path(sys.executable))
    monkeypatch.setattr(bridge, "MAX_RESPONSE_BYTES", 1024)
    monkeypatch.setattr(bridge, "MAX_STDERR_BYTES", 1024)

    def child(_command, **kwargs):
        return popen([sys.executable, "-I", "-c", code], **kwargs)

    monkeypatch.setattr(bridge.subprocess, "Popen", child)
    start = time.monotonic()
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match=error):
        bridge._invoke(b"{}", start + 0.3)
    assert time.monotonic() - start < 4


def test_rust_protocol_rejects_bad_envelopes_and_payloads(binary, monkeypatch):
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="unknown_operation"):
        bridge.execute("unknown", {})
    with pytest.raises(bridge.RustCorePbiAnalyzersError, match="invalid_payload"):
        bridge.execute("migration_pipeline_security_nodes", {"nodes": [{"tag": "", "policy": False, "children": [0]}]})
    payload = b'{"protocol":"dataviz.core_pbi_analyzers.v1","op":"bpa_evaluate","payload":{},"payload":{}}'
    response = bridge.parse_response(bridge._invoke(payload, time.monotonic() + 4))
    assert response["reason"] == "invalid_request"
    payload = b"[" * 100 + b"]" * 100
    assert bridge.parse_response(bridge._invoke(payload, time.monotonic() + 4))["reason"] == "budget_exceeded"
