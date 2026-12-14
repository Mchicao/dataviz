from __future__ import annotations

import hashlib
import io
import json
import sys
import zipfile
from datetime import UTC, datetime
from pathlib import Path
from unittest.mock import MagicMock

import pandas as pd
import pytest
from openpyxl import Workbook

from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.migration_job import (
    InvalidMigrationInput,
    PowerBIMigrationHandler,
    TableauMigrationHandler,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from core.authoring.presentation_operations import (
    add_visual,
    materialize_presentation,
    remove_visual,
    update_page,
    update_visual,
)
from core.authoring.versioning import init_document, rollback
from core.compilers import rust_tableau_formula
from core.compilers.tableau_formula import parse_tableau_formula, strip_tableau_comments
from core.connectors.excel import LocalExcelConnector
from core.contracts.capabilities import (
    SCHEMA_VERSION as CAP_SCHEMA_VERSION,
)
from core.contracts.capabilities import (
    CapabilityVerdict,
    DestinationProfile,
    EvidenceRef,
    SourceElementRef,
    SupportLevel,
)
from core.contracts.fidelity import FidelityReport
from core.contracts.interaction_ir import (
    InteractionIR,
    NavigationAction,
    NavigationKind,
)
from core.contracts.presentation_ir import (
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Field,
    SemanticModel,
)
from core.importers.powerbi import importer as pbi_importer
from core.importers.powerbi.rust_engine import (
    BINARY_ENV as PBI_BINARY_ENV,
)
from core.importers.powerbi.rust_engine import (
    ENGINE_ENV as PBI_ENGINE_ENV,
)
from core.importers.powerbi.rust_engine import (
    RustImport,
    RustImportFailed,
)
from core.importers.powerbi.tmdl_reader import parse_tmdl
from core.importers.tableau import import_tableau
from core.interfaces.migration_types import MigrationMode, MigrationRequest
from core.materialize_powerbi import DecoderUnavailable, parse_decoder_output
from core.materialize_tableau import (
    PackagedDataError,
    _coerce_csv_value,
    _federate_frames,
    _load_excel,
)
from core.migration_pipeline import SourceSecurityPolicyError, migrate_tableau_to_pbip
from core.pbip_manager import PBIPManager
from core.query_executor import execute_query
from core.security.credential_safety import REDACTED, sanitize_text, scan_artifact
from core.tom_engine import _resolve_hyper_path
from core.validation import fidelity_corpus
from core.validation.corpus_reconciliation import count_visual_ids
from core.validation.fidelity_corpus import validate_fidelity_corpus
from core.validation.fidelity_gate import (
    DegradationEntry,
    DegradationSeverity,
    EvidenceEnvelope,
    GateStatus,
    LivenessPolicy,
    VisualLiveness,
    derive_fidelity_gate,
)
from core.validation.visual_similarity import (
    ComparisonStatus,
    RegionComparison,
    VisualComparison,
)
from core.validation.web_numeric_oracle import evaluate_visual


def _job() -> Job:
    return Job(
        id="job-batch4",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="TABLEAU_COMPILE",
        status=JobStatus.RUNNING,
        idempotency_key="req-batch4",
        created_at=datetime.now(UTC),
    )


def test_credential_safety_scans_twb_twbx_and_marks_skipped_incomplete(tmp_path: Path) -> None:
    twb = tmp_path / "secret.twb"
    twb.write_text(
        "<workbook><datasources><datasource name='D'>"
        "<connection class='postgres' password='pg_password_123'/>"
        "</datasource></datasources></workbook>",
        encoding="utf-8",
    )
    twb_report = scan_artifact(twb)
    assert twb_report.scanned_files == 1
    assert twb_report.has_credential_risk is True
    assert twb_report.status == "warning"

    twbx_secret = tmp_path / "secret.twbx"
    with zipfile.ZipFile(twbx_secret, "w") as archive:
        archive.writestr("book.twb", twb.read_text(encoding="utf-8"))
        archive.writestr("Data/extract.hyper", b"\x00\x01binary")
    twbx_secret_report = scan_artifact(twbx_secret)
    assert twbx_secret_report.scanned_files == 1
    assert twbx_secret_report.skipped_files == 1
    assert twbx_secret_report.has_credential_risk is True
    assert twbx_secret_report.status == "warning"

    twbx_clean = tmp_path / "clean.twbx"
    with zipfile.ZipFile(twbx_clean, "w") as archive:
        archive.writestr("book.twb", "<workbook/>")
        archive.writestr("Data/extract.hyper", b"\x00\x01binary")
    twbx_clean_report = scan_artifact(twbx_clean)
    assert twbx_clean_report.scanned_files == 1
    assert twbx_clean_report.skipped_files == 1
    assert twbx_clean_report.has_credential_risk is False
    assert twbx_clean_report.status == "incomplete"

    opaque = tmp_path / "raw.bin"
    opaque.write_bytes(b"hello")
    opaque_report = scan_artifact(opaque)
    assert opaque_report.scanned_files == 0
    assert opaque_report.skipped_files == 1
    assert opaque_report.status == "incomplete"


def test_credential_safety_expanded_sanitize_text_patterns() -> None:
    samples = [
        ("postgresql://alice:s3cretPass@db.internal:5432/analytics", "s3cretPass"),
        ("api_key: unquoted_api_secret_99", "unquoted_api_secret_99"),
        ("secret_access_key: aws_super_secret_val", "aws_super_secret_val"),
        ("private_key=my_private_key_material", "my_private_key_material"),
        ("signing_key: my_signing_key_value", "my_signing_key_value"),
        ("Authorization: Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
        ('Authorization: Digest username="u", response="deadbeef1234"', "deadbeef1234"),
        (
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAn\n-----END RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEAn",
        ),
        ("aws id AKIAIOSFODNN7EXAMPLE leaked", "AKIAIOSFODNN7EXAMPLE"),
        ("github token ghp_1234567890abcdef1234 leaked", "ghp_1234567890abcdef1234"),
        ("stripe key sk_live_1234567890abcdef leaked", "sk_live_1234567890abcdef"),
    ]
    for raw, secret in samples:
        sanitized, report = sanitize_text(raw, source="unit")
        assert secret not in sanitized, raw
        assert REDACTED in sanitized, raw
        assert report.has_credential_risk is True, raw
        assert report.redactions >= 1, raw

    bearer_safe, bearer_report = sanitize_text("Authorization: Bearer abcdefgh12345")
    assert bearer_safe == "Authorization: Bearer [REDACTED]"
    assert bearer_report.redactions == 1


def test_tableau_importer_and_migration_job_sanitize_credentials(tmp_path: Path) -> None:
    twb_xml = (
        "<workbook><datasources><datasource name='Sales'>"
        "<connection class='postgres' server='db.local' password='top_secret_pw' "
        "secret_access_key='aws_secret_val' url='postgresql://svc:url_secret@db.local/sales' "
        "odbc-connect-string-extras='Password=odbc_secret;Uid=svc'>"
        "<relation type='table' name='Orders' table='[public].[Orders]'/>"
        "</connection>"
        "<connection class='textscan' filename='Data/sales.csv'/>"
        "<column name='[Amount]' datatype='real' role='measure'/>"
        "</datasource></datasources></workbook>"
    )
    twbx = tmp_path / "creds.twbx"
    with zipfile.ZipFile(twbx, "w") as archive:
        archive.writestr("creds.twb", twb_xml)
        archive.writestr("Data/sales.csv", "Amount\n10\n")

    ast_doc = import_tableau(twbx, workspace_root=tmp_path)
    ast_json = ast_doc.to_json()
    for secret in ("top_secret_pw", "aws_secret_val", "url_secret", "odbc_secret"):
        assert secret not in ast_json

    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/creds.twbx"
    backend.put_if_absent(source_key, twbx.read_bytes())
    completion = TableauMigrationHandler(backend)(
        _job(),
        {"source_key": source_key, "source_name": "creds.twbx"},
        lambda _cp: None,
    )
    assert completion.result["credential_scan"]["has_credential_risk"] is True
    assert completion.result["credential_scan"]["scanned_file_count"] >= 1
    ast_key = next(
        key for key in completion.result["artifact_keys"] if key.endswith("neutral/source_ast.json")
    )
    stored_ast = backend.get(ast_key).decode("utf-8")
    for secret in ("top_secret_pw", "aws_secret_val", "url_secret", "odbc_secret"):
        assert secret not in stored_ast


def test_pbit_archive_budget_rejected_at_admission_and_importer(tmp_path: Path) -> None:
    many_pbit = tmp_path / "many.pbit"
    with zipfile.ZipFile(many_pbit, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("DataModelSchema", json.dumps({"model": {"tables": []}}))
        for idx in range(5):
            zf.writestr(f"extra_{idx}.txt", "x")

    with pytest.raises(ValueError, match="member count budget"):
        pbi_importer.PowerBIImporter(many_pbit, max_archive_files=3).import_ast()

    backend = InMemoryObjectBackend()
    backend.put_if_absent("tenant-a/uploads/project-a/many.pbit", many_pbit.read_bytes())
    with pytest.raises(InvalidMigrationInput, match="too many files"):
        PowerBIMigrationHandler(backend, max_archive_files=3)(
            _job(),
            {"source_key": "tenant-a/uploads/project-a/many.pbit", "source_name": "many.pbit"},
            lambda _cp: None,
        )

    big_pbit = tmp_path / "big.pbit"
    big_schema = json.dumps({"model": {"tables": [{"name": "A" * 4096}]}})
    with zipfile.ZipFile(big_pbit, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("DataModelSchema", big_schema)

    with pytest.raises(ValueError, match="expanded size budget"):
        pbi_importer.PowerBIImporter(big_pbit, max_expanded_bytes=512).import_ast()

    backend.put_if_absent("tenant-a/uploads/project-a/big.pbit", big_pbit.read_bytes())
    with pytest.raises(InvalidMigrationInput, match="expands beyond"):
        PowerBIMigrationHandler(backend, max_expanded_bytes=512)(
            _job(),
            {"source_key": "tenant-a/uploads/project-a/big.pbit", "source_name": "big.pbit"},
            lambda _cp: None,
        )


@pytest.mark.parametrize("code", ["input_limit", "output_limit", "unsafe_entry", "invalid_input"])
def test_powerbi_rust_dispatch_fails_closed_without_python_fallback(
    monkeypatch: pytest.MonkeyPatch, code: str
) -> None:
    fixture = Path("tests/fixtures/pbi_import/synthetic_sales")
    monkeypatch.setenv(PBI_ENGINE_ENV, "rust")
    monkeypatch.setenv(PBI_BINARY_ENV, sys.executable)
    monkeypatch.setattr(
        pbi_importer,
        "import_with_rust",
        lambda *_args, **_kwargs: RustImport(document=None, rejection=code),
    )
    monkeypatch.setattr(
        pbi_importer.PowerBIImporter,
        "import_ast",
        lambda _self: pytest.fail("Python fallback must not execute on fail-closed Rust rejection"),
    )
    with pytest.raises(RustImportFailed) as exc_info:
        pbi_importer.import_powerbi_with_outcome(fixture)
    assert exc_info.value.code == code


def test_pbip_locate_parts_resolves_manifest_and_rejects_ambiguous_or_escaping(
    tmp_path: Path,
) -> None:
    proj = tmp_path / "explicit"
    (proj / "Alpha.Report" / "definition").mkdir(parents=True)
    (proj / "Beta.Report" / "definition").mkdir(parents=True)
    (proj / "Alpha.SemanticModel" / "definition").mkdir(parents=True)
    (proj / "Beta.SemanticModel" / "definition").mkdir(parents=True)
    (proj / "Explicit.pbip").write_text(
        json.dumps({"version": "1.0", "artifacts": [{"report": {"path": "Alpha.Report"}}]}),
        encoding="utf-8",
    )
    (proj / "Alpha.Report" / "definition.pbir").write_text(
        json.dumps({"datasetReference": {"byPath": {"path": "../Alpha.SemanticModel"}}}),
        encoding="utf-8",
    )
    imp = pbi_importer.PowerBIImporter(proj)
    sem, rep = imp._locate_pbip_parts(proj)
    assert sem == (proj / "Alpha.SemanticModel").resolve()
    assert rep == (proj / "Alpha.Report").resolve()

    ambiguous = tmp_path / "ambiguous"
    (ambiguous / "First.SemanticModel").mkdir(parents=True)
    (ambiguous / "Second.SemanticModel").mkdir(parents=True)
    (ambiguous / "Ambiguous.pbip").write_text(json.dumps({"version": "1.0"}), encoding="utf-8")
    with pytest.raises(ValueError, match="Ambiguous PBIP project"):
        pbi_importer.PowerBIImporter(ambiguous).import_ast()

    escaping = tmp_path / "escaping"
    escaping.mkdir()
    (tmp_path / "Outside.Report").mkdir()
    (escaping / "Escape.pbip").write_text(
        json.dumps({"version": "1.0", "artifacts": [{"report": {"path": "../Outside.Report"}}]}),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="escapes project root"):
        pbi_importer.PowerBIImporter(escaping).import_ast()


def test_migrate_tableau_to_pbip_rejects_identity_rls_before_export(tmp_path: Path) -> None:
    twb = tmp_path / "rls.twb"
    twb.write_text(
        """<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>
        <datasources><datasource name='Sales'>
          <column name='[Region]' datatype='string' role='dimension'/>
          <group name='[RLS User Filter]' user:ui-builder='identity-set'>
            <groupfilter expression="USERNAME() = 'alice'" function='filter'>
              <groupfilter function='member' level='[Region]' member='&quot;West&quot;'/>
            </groupfilter>
          </group>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )
    out_dir = tmp_path / "pbip_out"
    with pytest.raises(SourceSecurityPolicyError):
        migrate_tableau_to_pbip(twb, out_dir, workspace_root=tmp_path)
    assert not out_dir.exists()


@pytest.mark.parametrize(
    "payload",
    [
        "SELECT * FROM users",
        "DELETE FROM users",
        "DROP TABLE users",
        "TRUNCATE TABLE users",
    ],
)
def test_authoring_sql_guard_blocks_dml_and_ddl_without_middle_identifier(payload: str) -> None:
    with pytest.raises(ValueError, match="executable SQL"):
        VisualPresentation(
            visual_id="v1",
            intent=VisualIntentKind.BAR,
            properties={"note": payload},
        )
    with pytest.raises(ValueError, match="executable SQL"):
        PresentationIR(metadata={"note": payload})
    with pytest.raises(ValueError, match="executable SQL"):
        InteractionIR(metadata={"note": payload})
    with pytest.raises(ValueError, match="executable SQL"):
        NavigationAction(
            action_id="a1",
            trigger_source_id="v1",
            kind=NavigationKind.URL_NAV,
            parameters={"note": payload},
        )


def test_tom_engine_enforces_hyper_extraction_root_containment(tmp_path: Path) -> None:
    extract_root = tmp_path / "extract"
    (extract_root / "Data").mkdir(parents=True)
    twb = extract_root / "book.twb"
    twb.write_text("<workbook/>", encoding="utf-8")
    valid = extract_root / "Data" / "ok.hyper"
    valid.write_bytes(b"ok")
    outside = tmp_path / "secret.hyper"
    outside.write_bytes(b"secret")

    assert _resolve_hyper_path(twb, "Data/ok.hyper") == valid.resolve()
    with pytest.raises(ValueError, match="escapes extraction root"):
        _resolve_hyper_path(twb, "../secret.hyper")
    with pytest.raises(ValueError, match="escapes extraction root"):
        _resolve_hyper_path(twb, str(outside))


def test_query_executor_enforces_readonly_transaction_and_never_commits(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    executed: list[str] = []
    mock_cursor = MagicMock()
    mock_cursor.description = None
    mock_cursor.execute.side_effect = executed.append

    mock_conn = MagicMock()
    mock_conn.cursor.return_value = mock_cursor

    mock_psycopg2 = MagicMock()
    mock_psycopg2.connect.return_value = mock_conn
    monkeypatch.setitem(sys.modules, "psycopg2", mock_psycopg2)

    result = execute_query("SELECT 1", {"server": "localhost"})
    assert result["status"] == "success"
    mock_conn.set_session.assert_called_once_with(readonly=True, autocommit=False)
    assert executed == ["SET TRANSACTION READ ONLY", "SELECT 1"]
    mock_conn.commit.assert_not_called()
    mock_conn.rollback.assert_called_once()


def test_excel_federation_sql_null_join_semantics() -> None:
    frames = {
        "L": pd.DataFrame({"k": [1.0, None, 2.0], "lv": ["a", "l_null", "b"]}),
        "R": pd.DataFrame({"k": [1.0, None, 3.0], "rv": ["x", "r_null", "y"]}),
    }

    def run(join: str) -> list[dict[str, object]]:
        spec = {
            "kind": "join",
            "join": join,
            "left": {"kind": "table", "name": "L"},
            "right": {"kind": "table", "name": "R"},
            "left_table": "L",
            "left_field": "k",
            "right_table": "R",
            "right_field": "k",
        }
        df = _federate_frames(frames, spec)
        df = df.where(pd.notna(df), None)
        return df.to_dict(orient="records")

    inner_rows = run("inner")
    assert len(inner_rows) == 1
    assert inner_rows[0]["lv"] == "a" and inner_rows[0]["rv"] == "x"

    left_rows = run("left")
    assert len(left_rows) == 3
    null_left = [row for row in left_rows if row["lv"] == "l_null"]
    assert len(null_left) == 1 and null_left[0]["rv"] is None

    right_rows = run("right")
    assert len(right_rows) == 3
    null_right = [row for row in right_rows if row["rv"] == "r_null"]
    assert len(null_right) == 1 and null_right[0]["lv"] is None

    full_rows = run("full")
    assert len(full_rows) == 5
    assert sum(1 for row in full_rows if row["lv"] == "l_null" and row["rv"] is None) == 1
    assert sum(1 for row in full_rows if row["rv"] == "r_null" and row["lv"] is None) == 1


def test_excel_selective_sheet_loading_and_pre_merge_row_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "sheets.xlsx"
    wb = Workbook()
    left = wb.active
    left.title = "Left"
    left.append(["k", "lv"])
    for idx in range(10):
        left.append([1, idx])
    right = wb.create_sheet("Right")
    right.append(["k", "rv"])
    for idx in range(10):
        right.append([1, idx])
    unused = wb.create_sheet("Unused")
    unused.append(["u"])
    for idx in range(50):
        unused.append([idx])
    wb.save(path)

    read_sheets: list[object] = []
    real_read_excel = pd.read_excel

    def tracked_read_excel(*args, **kwargs):
        read_sheets.append(kwargs.get("sheet_name"))
        return real_read_excel(*args, **kwargs)

    monkeypatch.setattr(pd, "read_excel", tracked_read_excel)
    ds = _load_excel("Single", path, {"kind": "table", "name": "Left"}, max_rows=20)
    assert len(ds.rows) == 10
    assert read_sheets == ["Left"]

    join_spec = {
        "kind": "join",
        "join": "inner",
        "left": {"kind": "table", "name": "Left"},
        "right": {"kind": "table", "name": "Right"},
        "left_table": "Left",
        "left_field": "k",
        "right_table": "Right",
        "right_field": "k",
    }

    def forbid_merge(*_args, **_kwargs):
        raise AssertionError("DataFrame.merge must not run when predicted join exceeds max_rows")

    monkeypatch.setattr(pd.DataFrame, "merge", forbid_merge)
    with pytest.raises(PackagedDataError, match="row limit"):
        _load_excel("ExplodingJoin", path, join_spec, max_rows=20)


def test_csv_integer_coercion_preserves_precision_above_2_pow_53() -> None:
    exact = 2**53 + 1
    assert _coerce_csv_value(str(exact), "integer") == exact
    assert type(_coerce_csv_value(str(exact), "integer")) is int
    assert _coerce_csv_value("42.0", "int") == 42
    assert _coerce_csv_value("12.5", "integer") == "12.5"


def test_fidelity_corpus_operational_tolerance_and_evidence_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DATAVIZ_FIDELITY_CORPUS_MODE", "python")

    def write_json(path: Path, payload: object) -> str:
        path.parent.mkdir(parents=True, exist_ok=True)
        raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        path.write_bytes(raw)
        return hashlib.sha256(raw).hexdigest()

    src_shas = {}
    for idx, tier in enumerate(("simple", "medium", "complex"), start=1):
        src_shas[idx] = write_json(
            tmp_path / "sources" / f"s{idx}.json",
            {"demo_id": f"d{idx}", "rows": [{"Sales": 10}], "row_count": 1},
        )
    ev1_sha = write_json(
        tmp_path / "evidence" / "e1.json",
        {
            "demo_id": "d1",
            "source_sha256": src_shas[1],
            "observations": {
                "v1": {
                    "visual": {"observed": "ok"},
                    "interactive": {"observed": "ok"},
                    "operational": {"observed": {"ms": 15}},
                }
            },
        },
    )

    def fidelity_fields() -> dict[str, object]:
        return {
            field: {
                "status": "blocked",
                "oracle": "o",
                "tolerance": {"mode": "exact"},
                "cause": "pending",
            }
            for field in fidelity_corpus.REQUIRED_FIDELITY_FIELDS
        }

    def blocked_checks() -> dict[str, object]:
        return {
            dim: {"status": "blocked", "tolerance": {"mode": "exact"}, "cause": "pending"}
            for dim in fidelity_corpus.REQUIRED_DIMENSIONS
        }

    manifest = {
        "schema_version": "2.0.0",
        "corpus_id": "op-cache",
        "scope_complete": False,
        "acceptance": "blocked",
        "acceptance_reason": "test",
        "demos": [
            {
                "id": "d1",
                "complexity": "simple",
                "source": {"kind": "synthetic", "path": "sources/s1.json", "sha256": src_shas[1]},
                "visuals": [
                    {
                        "id": "v1",
                        "status": "blocked",
                        "oracle": "o",
                        "tolerance": {"mode": "exact"},
                        "cause": "test",
                        "fidelity": fidelity_fields(),
                        "checks": {
                            "numeric": {
                                "status": "blocked",
                                "tolerance": {"mode": "exact"},
                                "cause": "p",
                            },
                            "semantic": {
                                "status": "blocked",
                                "tolerance": {"mode": "exact"},
                                "cause": "p",
                            },
                            "visual": {
                                "status": "observed",
                                "expected": "ok",
                                "observed": "ok",
                                "tolerance": {"mode": "exact"},
                                "cause": "ok",
                                "evidence": {"path": "evidence/e1.json", "sha256": ev1_sha},
                            },
                            "interactive": {
                                "status": "observed",
                                "expected": "ok",
                                "observed": "ok",
                                "tolerance": {"mode": "exact"},
                                "cause": "ok",
                                "evidence": {"path": "evidence/e1.json", "sha256": ev1_sha},
                            },
                            "operational": {
                                "status": "observed",
                                "expected": {"ms": 12},
                                "observed": {"ms": 15},
                                "tolerance": {"absolute": 5},
                                "cause": "ok",
                                "evidence": {"path": "evidence/e1.json", "sha256": ev1_sha},
                            },
                        },
                    }
                ],
            },
            {
                "id": "d2",
                "complexity": "medium",
                "source": {"kind": "synthetic", "path": "sources/s2.json", "sha256": src_shas[2]},
                "visuals": [
                    {
                        "id": "v2",
                        "status": "blocked",
                        "oracle": "o",
                        "tolerance": {"mode": "exact"},
                        "cause": "test",
                        "fidelity": fidelity_fields(),
                        "checks": blocked_checks(),
                    }
                ],
            },
            {
                "id": "d3",
                "complexity": "complex",
                "source": {"kind": "synthetic", "path": "sources/s3.json", "sha256": src_shas[3]},
                "visuals": [
                    {
                        "id": "v3",
                        "status": "blocked",
                        "oracle": "o",
                        "tolerance": {"mode": "exact"},
                        "cause": "test",
                        "fidelity": fidelity_fields(),
                        "checks": blocked_checks(),
                    }
                ],
            },
        ],
    }

    evidence_reads = 0
    real_read_bytes = Path.read_bytes

    def counting_read_bytes(self: Path) -> bytes:
        nonlocal evidence_reads
        if self.name == "e1.json":
            evidence_reads += 1
        return real_read_bytes(self)

    monkeypatch.setattr(Path, "read_bytes", counting_read_bytes)
    report = validate_fidelity_corpus(manifest, root=tmp_path)
    assert len(report["observations"]) == 3
    assert evidence_reads == 1

    manifest["demos"][0]["visuals"][0]["checks"]["operational"]["expected"] = {"ms": 1}
    with pytest.raises(ValueError, match="within tolerance"):
        validate_fidelity_corpus(manifest, root=tmp_path)


def test_fidelity_gate_preserves_unwaived_blocker_regardless_of_duplicate_order() -> None:
    hashes = {name: ch * 64 for name, ch in zip(("source", "dataset", "ir", "render_plan"), "abcd")}
    verdict = CapabilityVerdict(
        element=SourceElementRef("visual", "Sales", "v1"),
        destination="dataviz_web",
        support_level=SupportLevel.NATIVE,
        evidence=(EvidenceRef("screenshot", "evidence/sales.png"),),
    )
    report = FidelityReport.from_profile(
        DestinationProfile(
            schema_version=CAP_SCHEMA_VERSION,
            destination="dataviz_web",
            origin="tableau",
            verdicts=(verdict,),
        )
    )
    evidence = EvidenceEnvelope(
        hashes=hashes,
        frontend_build_id="web-1",
        captured_at="2026-08-09T20:00:00Z",
        viewport_width=1280,
        viewport_height=720,
    )
    liveness = (VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 1, 1),)
    comparisons = (
        VisualComparison(
            page_id="Overview",
            status=ComparisonStatus.PASSED,
            regions=(RegionComparison("chart", ComparisonStatus.PASSED, 0.0, 0.0, 0.0),),
        ),
    )
    blocker = DegradationEntry("data", "v1", "missing", severity=DegradationSeverity.BLOCKING)
    waived = DegradationEntry(
        "data", "v1", "missing", severity=DegradationSeverity.BLOCKING, waiver_id="W-1"
    )
    warning = DegradationEntry("data", "v1", "missing", severity=DegradationSeverity.WARNING)

    for pair in ((blocker, warning), (warning, blocker), (blocker, waived), (waived, blocker)):
        decision = derive_fidelity_gate(
            report,
            evidence=evidence,
            expected_hashes=hashes,
            liveness=liveness,
            degradations=pair,
            comparisons=comparisons,
            now=datetime(2026, 8, 10, tzinfo=UTC),
        )
        assert decision.status is GateStatus.BLOCKED
        assert decision.degradation_count == 1
        assert "v1: missing" in decision.blockers


def test_web_numeric_oracle_flags_conflicting_duplicates_and_accepts_identical_repeats() -> None:
    context = {
        "datasets": {"ds": {"rows": [{"region": "A", "amount": 10.0}, {"region": "B", "amount": 20.0}]}},
        "semantic_model": {
            "metrics": [
                {
                    "name": "total",
                    "expression": {
                        "kind": "agg",
                        "name": "sum",
                        "children": [{"kind": "field_ref", "name": "amount"}],
                    },
                }
            ],
            "parameters": [],
            "entities": [{"name": "ds", "fields": []}],
        },
    }
    visual = {
        "name": "v1",
        "page": "p1",
        "kind": "bar",
        "query": {
            "from_datasource": "ds",
            "filters": [],
            "group_by": [{"kind": "field_ref", "name": "region"}],
            "select": [{"alias": "total", "expression": {"kind": "measure_ref", "name": "total"}}],
            "limit": None,
        },
    }
    identical = evaluate_visual(
        visual,
        {"field:region": ["A", "A", "B"], "measure:total": [10.0, 10.0, 20.0]},
        context,
    )
    assert identical.status == "match"

    conflict_first_bad = evaluate_visual(
        visual,
        {"field:region": ["A", "A", "B"], "measure:total": [999.0, 10.0, 20.0]},
        context,
    )
    assert conflict_first_bad.status == "mismatch"
    assert any("conflicting duplicate group" in diff for diff in conflict_first_bad.differences)

    conflict_second_bad = evaluate_visual(
        visual,
        {"field:region": ["A", "A", "B"], "measure:total": [10.0, 999.0, 20.0]},
        context,
    )
    assert conflict_second_bad.status == "mismatch"
    assert any("conflicting duplicate group" in diff for diff in conflict_second_bad.differences)


def test_corpus_reconciliation_detects_duplicates() -> None:
    manifest = {
        "demos": [
            {"id": "d1", "visuals": [{"id": "v1"}, {"id": "v2"}, {"id": "v1"}]},
            {"id": "d2", "visuals": [{"id": "v3"}, {"id": "v2"}]},
        ]
    }
    total, duplicates = count_visual_ids(manifest)
    assert total == 5
    assert duplicates == ["v1", "v2"]


def test_pbip_manager_stages_and_preserves_existing_output_dir_on_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source_file = tmp_path / "Sample.twb"
    source_file.write_text("<workbook/>", encoding="utf-8")
    out_dir = tmp_path / "existing_output"
    out_dir.mkdir()
    sentinel = out_dir / "keep_me.txt"
    sentinel.write_text("do not delete", encoding="utf-8")

    request = MigrationRequest(
        project_name="Sample",
        source_file=source_file,
        output_dir=out_dir,
        mode=MigrationMode.PBIR,
        cleanup_on_failure=True,
    )
    manager = PBIPManager(request)

    def fail_creation(_audit_results, target_dir=None):
        assert target_dir is not None and target_dir != str(out_dir)
        (Path(target_dir) / "partial.tmp").write_text("partial", encoding="utf-8")
        raise RuntimeError("simulated failure")

    monkeypatch.setattr(manager, "_execute_creation", fail_creation)
    with pytest.raises(RuntimeError, match="simulated failure"):
        manager.create_structure()

    assert out_dir.is_dir()
    assert sentinel.read_text(encoding="utf-8") == "do not delete"
    assert not any(p.name.startswith(".Sample.staging-") for p in out_dir.iterdir())


def test_authoring_versioning_snapshots_block_external_mutation() -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[Entity(name="Sales", fields=[Field(name="Amount")])],
    )
    doc = init_document(model, doc_id="doc-1")
    model.entities.clear()
    assert len(doc.version(1).model.entities) == 1

    rolled = rollback(doc, 1)
    rolled.head.model.entities.clear()
    assert len(rolled.version(1).model.entities) == 1


def test_presentation_operations_batch_updates_preserve_order_and_guards() -> None:
    v1 = VisualPresentation(
        visual_id="v1",
        intent=VisualIntentKind.BAR,
        title="One",
        properties={"query_unavailable_reason": "external"},
    )
    v2 = VisualPresentation(visual_id="v2", intent=VisualIntentKind.LINE, title="Two")
    pres = PresentationIR(
        doc_id="d1",
        pages=(PagePresentation(page_id="p1", name="P1", visuals=(v1, v2)),),
    )
    updated = materialize_presentation(
        pres,
        [
            add_visual("p1", VisualPresentation(visual_id="v3", intent=VisualIntentKind.PIE)),
            update_visual(
                "p1", VisualPresentation(visual_id="v1", intent=VisualIntentKind.BAR, title="OneB")
            ),
            remove_visual("p1", "v2"),
            update_page(
                PagePresentation(
                    page_id="p1",
                    name="P1",
                    visuals=(
                        VisualPresentation(
                            visual_id="v1", intent=VisualIntentKind.BAR, title="OneC"
                        ),
                        VisualPresentation(visual_id="v3", intent=VisualIntentKind.PIE),
                    ),
                )
            ),
        ],
    )
    assert [v.visual_id for v in updated.pages[0].visuals] == ["v1", "v3"]
    assert updated.pages[0].visuals[0].properties["query_unavailable_reason"] == "external"


def test_tableau_formula_comment_stripping_preserves_strings_and_fields() -> None:
    assert (
        strip_tableau_comments("'https://example.com/a//b' // trailing")
        == "'https://example.com/a//b' "
    )
    assert strip_tableau_comments("[Rate // Unit] + 1 // note") == "[Rate // Unit] + 1 "
    url_expr = parse_tableau_formula("'https://example.com/a//b' // comment")
    assert url_expr.kind == "literal"
    assert url_expr.value == "https://example.com/a//b"

    field_expr = parse_tableau_formula("[Rate // Unit] + 1 // comment")
    assert field_expr.kind == "binary"
    assert field_expr.children[0].kind == "field_ref"
    assert field_expr.children[0].name == "Rate // Unit"

    rust_tableau_formula._preflight("'https://example.com/a//b' // ok")
    evidence = rust_tableau_formula._source_evidence("[Rate // Unit] + 'http://x' // [ignored]")
    assert "Rate // Unit" in evidence["fields"]
    assert "ignored" not in evidence["fields"]
    assert "http://x" in evidence["strings"]


def test_tmdl_reader_rejects_unterminated_fenced_expressions() -> None:
    with pytest.raises(ValueError, match="Unterminated fenced TMDL expression"):
        parse_tmdl("table Sales\n\tcolumn A = ```\n\t\t\t1 + 2\n\tmeasure B = 3\n")
    with pytest.raises(ValueError, match="Unterminated fenced TMDL expression"):
        parse_tmdl("role Readers\n\ttablePermission Sales = ```\n\t\t[Region] = \"West\"\n")


def test_materialize_powerbi_rejects_unhashable_status() -> None:
    with pytest.raises(DecoderUnavailable) as exc_info:
        parse_decoder_output(b'{"protocol":"dataviz.embedded-m.v1","status":["unsupported"]}')
    assert exc_info.value.reason == "decoder_protocol"


def test_excel_connector_normalizes_headers_consistently_in_iter_source(tmp_path: Path) -> None:
    path = tmp_path / "headers.xlsx"
    wb = Workbook()
    ws = wb.active
    ws.title = "Sheet1"
    ws.append([" region ", 2026])
    ws.append(["North", 100])
    wb.save(path)

    connector = LocalExcelConnector(tmp_path, "headers.xlsx")
    assert connector.sheet_info.columns == ("region", "2026")
    result = connector.materialize(name="headers", columns=["2026", "region"])
    assert result.dataset.columns == ("2026", "region")
    assert result.dataset.rows == ({"2026": 100, "region": "North"},)


def test_comparison_page_cache_key_uses_content_sha256(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setitem(sys.modules, "generate_datasource_mapping", MagicMock())
    monkeypatch.setitem(sys.modules, "streamlit", MagicMock())
    from views.comparison_page import _comparison_cache_key

    class FakeUpload:
        def __init__(self, name: str, data: bytes) -> None:
            self.name = name
            self.size = len(data)
            self._buf = io.BytesIO(data)

        def getbuffer(self) -> memoryview:
            return self._buf.getbuffer()

    a1 = FakeUpload("report.twb", b"<workbook>QA</workbook>")
    a2 = FakeUpload("report.twb", b"<workbook>PR</workbook>")
    b1 = FakeUpload("other.twb", b"<workbook>V1</workbook>")
    b1_copy = FakeUpload("renamed.twb", b"<workbook>V1</workbook>")

    assert _comparison_cache_key(a1, b1) != _comparison_cache_key(a2, b1)
    assert _comparison_cache_key(a1, b1) == _comparison_cache_key(a1, b1_copy)
