from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any

import pytest

from core import rust_static_semantic_audit as bridge
from core import static_semantic_audit
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-static-semantic-audit")
LOGGER = "core.rust_static_semantic_audit"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release static-semantic-audit worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _write_model(
    root: Path,
    tables: dict[str, str],
    extra_tmdl: dict[str, str] | None = None,
    model_name: str = "Demo.SemanticModel",
) -> Path:
    definition = root / model_name / "definition"
    tables_dir = definition / "tables"
    tables_dir.mkdir(parents=True, exist_ok=True)
    for name, content in tables.items():
        (tables_dir / f"{name}.tmdl").write_text(content, encoding="utf-8")
    if extra_tmdl:
        for rel_path, content in extra_tmdl.items():
            target = definition / rel_path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8")
    return root


def _assert_parity(monkeypatch: pytest.MonkeyPatch, migration_root: Path) -> dict[str, Any]:
    expected = static_semantic_audit._audit_static_semantic_model_python(migration_root)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = static_semantic_audit.audit_static_semantic_model(migration_root)
    assert bridge._equal(dispatched, expected), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_parity_semantic_model_counts(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    empty_root = tmp_path / "empty"
    empty_root.mkdir()
    r0 = _assert_parity(monkeypatch, empty_root)
    assert r0["errors"] == [{"code": "SEMANTIC_MODEL_COUNT", "actual": 0}]

    multi_root = tmp_path / "multi"
    (multi_root / "A.SemanticModel").mkdir(parents=True)
    (multi_root / "B.SemanticModel").mkdir(parents=True)
    r2 = _assert_parity(monkeypatch, multi_root)
    assert r2["errors"] == [{"code": "SEMANTIC_MODEL_COUNT", "actual": 2}]

    no_tables = tmp_path / "no_tables"
    (no_tables / "Only.SemanticModel" / "definition").mkdir(parents=True)
    r_empty_def = _assert_parity(monkeypatch, no_tables)
    assert r_empty_def["ok"] is True
    assert r_empty_def["summary"] == {
        "tables": 0,
        "objects": 0,
        "expressionReferences": 0,
        "relationships": 0,
    }


def test_parity_complex_tmdl_syntax_lookbehind_and_cycles(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    root = _write_model(
        tmp_path,
        {
            "01_Quoted": (
                "  table 'Sales Data'  \r\n"
                "\t/// doc comment [Ignored]\r\n"
                "\tcolumn 'Unit Price'\r\n"
                "\t\tdataType: decimal\r\n"
                "\t\tformatString: #,0.00\r\n"
                "\t\tsourceColumn: unit_price\r\n"
                "\t\tsummarizeBy: sum\r\n"
                "\t\tlineageTag: tag-1\r\n"
                "\t\tdisplayFolder: Pricing\r\n"
                "\t\tdescription: [NotARef]\r\n"
                '\tmeasure "Gross Margin" =\r\n'
                "\t\tSUM('Sales Data'[Unit Price]) &\r\n"
                '\t\t"café ""[Fake]"" literal"\r\n'
                "\tpartition 'Sales Data' = m\r\n"
                "\t\tsource = [PartitionIgnored]\r\n"
            ),
            "02_Unicode": (
                "table Metrics_é\n"
                "\tcolumn Amount\n"
                "\tmeasure UniqueCross = [Unit Price]\n"
                "\tmeasure AmbiguousRef = [Shared]\n"
                "\tmeasure LookbehindEdge = 1[[UnresolvedEdge] + 'Sales Data [Fake]'[Unit Price]\n"
                "\tmeasure CycleZ = [CycleA]\n"
                "\tmeasure CycleA = [CycleZ]\n"
            ),
            "03_ExtraA": "table ExtraA\n\tcolumn Shared\n",
            "04_ExtraB": "table ExtraB\n\tcolumn Shared\n",
            "05_InvalidHeader": "not_a_table Foo\n\tcolumn Ignored\n",
        },
        extra_tmdl={
            "relationships.tmdl": (
                "relationship 'rel-1'\n"
                "\tfromTable: 'Sales Data'\n"
                "\tfromColumn: 'Unit Price'\n"
                "\ttoTable: Metrics_é\n"
                "\ttoColumn: Amount\n"
            ),
            "sub/more.tmdl": (
                'relationship "rel-2"\n'
                "\tfromTable: ExtraA\n"
                "\tfromColumn: MissingCol\n"
                "\ttoTable: Ghost\n"
                "\ttoColumn: Shared\n"
            ),
        },
    )
    report = _assert_parity(monkeypatch, root)
    assert report["ok"] is False
    codes = [err["code"] for err in report["errors"]]
    assert "MISSING_UNQUALIFIED_REFERENCE" in codes
    assert "MISSING_QUALIFIED_REFERENCE" in codes
    assert "INVALID_RELATIONSHIP_ENDPOINT" in codes
    assert "DEPENDENCY_CYCLE" in codes


def test_direct_worker_protocol_rejections() -> None:
    cases = [
        b"not json",
        b'{"protocol":"dataviz.static_semantic_audit.v1","protocol":"dataviz.static_semantic_audit.v1"}',
        json.dumps(
            {
                "protocol": "wrong",
                "semantic_model_count": 0,
                "model_path": "",
                "table_files": [],
                "all_tmdl_files": [],
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": bridge.PROTOCOL,
                "semantic_model_count": 0,
                "model_path": "",
                "table_files": [{"path": "x.tmdl", "content": "table X"}],
                "all_tmdl_files": [],
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": bridge.PROTOCOL,
                "semantic_model_count": 1,
                "model_path": "",
                "table_files": [],
                "all_tmdl_files": [],
            }
        ).encode("utf-8"),
    ]
    for payload in cases:
        proc = subprocess.run(
            [str(BINARY)],
            input=payload,
            capture_output=True,
            check=True,
            env={},
            timeout=5,
        )
        parsed = json.loads(proc.stdout.decode("utf-8"))
        assert parsed["protocol"] == bridge.PROTOCOL
        assert parsed["status"] == "rejected"
