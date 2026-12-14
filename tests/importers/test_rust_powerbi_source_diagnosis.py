import logging
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from core.contracts.source_ast import SourceAST
from core.importers.powerbi import import_powerbi, rust_source_diagnosis
from core.importers.powerbi.rust_source_diagnosis import (
    BINARY_ENV,
    MODE_ENV,
    RustDiagnosisFailed,
    RustDiagnosisUnavailable,
    classify_partition_with_rust,
    diagnose_sources_with_rust,
)
from core.importers.powerbi.source_diagnosis import (
    STATUS_PENDING_CREDENTIALS,
    classify_partition,
    diagnose_sources,
)
from core.rust_binary import workspace_binary

REPO_ROOT = Path(__file__).resolve().parents[2]
CRATE_DIR = REPO_ROOT / "rust" / "powerbi-source-diagnosis"
_FIXTURES = REPO_ROOT / "tests" / "fixtures" / "pbi_import" / "synthetic_sales"
_SECRET = "Sup3rS3cretPassword!"

_SHADOW_LOGGER = "core.importers.powerbi.rust_source_diagnosis"


@pytest.fixture(scope="session")
def rust_binary() -> Path:
    if shutil.which("cargo") is None:
        pytest.skip("cargo toolchain not available")
    executable = workspace_binary("dataviz-powerbi-source-diagnosis")
    if not executable.is_file():
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--offline",
                "-j1",
                "--release",
            ],
            cwd=CRATE_DIR,
            check=True,
            capture_output=True,
        )
    return executable


@pytest.fixture(autouse=True)
def python_mode(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(MODE_ENV, "python")
    monkeypatch.delenv(BINARY_ENV, raising=False)


@pytest.fixture(scope="module")
def fixture_document() -> SourceAST:
    return import_powerbi(_FIXTURES / "SyntheticSales.pbip", workspace_root=_FIXTURES)


def test_rust_mode_requires_absolute_regular_executable(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.delenv(BINARY_ENV, raising=False)
    with pytest.raises(RustDiagnosisUnavailable) as missing:
        classify_partition(name="P", table="T", source_kind="m", m_text="")
    assert missing.value.code == "binary_not_configured"
    monkeypatch.setenv(BINARY_ENV, "relative/import.exe")
    with pytest.raises(RustDiagnosisUnavailable) as relative:
        classify_partition(name="P", table="T", source_kind="m", m_text="")
    assert relative.value.code == "binary_path_not_absolute"
    script = tmp_path / "fake.txt"
    script.write_text("x", encoding="utf-8")
    if os.name == "nt":
        monkeypatch.setenv(BINARY_ENV, str(script.resolve()))
        with pytest.raises(RustDiagnosisUnavailable) as suffix:
            classify_partition(name="P", table="T", source_kind="m", m_text="")
        assert suffix.value.code == "binary_not_executable"
    monkeypatch.setenv(BINARY_ENV, str((tmp_path / "missing.exe").resolve()))
    with pytest.raises(RustDiagnosisUnavailable) as absent:
        classify_partition(name="P", table="T", source_kind="m", m_text="")
    assert absent.value.code == "binary_missing"


def test_rust_mode_fails_closed_without_silent_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setattr(
        "core.importers.powerbi.source_diagnosis._classify_partition_python",
        lambda **_kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    with pytest.raises(RustDiagnosisFailed) as failed:
        classify_partition(name="P", table="T", source_kind="m", m_text='Sql.Database("s", "d")')
    assert failed.value.code in {"malformed_output", "protocol", "exit_status"}


_RUST_PARITY_CASES = [
    ("m", 'Sql.Database("srv", "db")'),
    ("m", f'Sql.Database("srv", "db", [Password="{_SECRET}"])'),
    ("m", f'Web.Contents("https://api.example/data?apikey={_SECRET}")'),
    ("m", 'Web.Contents("https://user:secret@api.example:8443/v1/data?token=t&page=2")'),
    ("m", 'Web.Contents("https://user:secret@api.example:invalid/data?token=t")'),
    ("m", 'Web.Contents("https://user:secret@[2001:db8::1]:8443/data?token=t")'),
    ("m", 'Web.Contents("https://user:secret@[broken/data?token=t")'),
    ("m", 'Snowflake.Databases("acct", "wh")'),
    ("m", 'let Source = Sql.Databases("synthetic-server.example") in Source'),
    ("m", 'File.Contents("data/sales.csv")'),
    ("m", 'File.Contents("archive/sales.Parquet")'),
    ("sql", ""),
    ("m", 'let\n  Source = Weird.UnknownFn("host")\nin\n  Source'),
    ("m", '// Sql.Database("unused", "unused")\n#table({"x"}, {{1}})'),
]


@pytest.mark.parametrize(("source_kind", "m_text"), _RUST_PARITY_CASES)
def test_rust_mode_matches_python_without_python_oracle(
    monkeypatch: pytest.MonkeyPatch, rust_binary: Path, source_kind: str, m_text: str
) -> None:
    expected = classify_partition(name="P", table="T", source_kind=source_kind, m_text=m_text)
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    monkeypatch.setattr(
        "core.importers.powerbi.source_diagnosis._classify_partition_python",
        lambda **_kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    verdict = classify_partition(name="P", table="T", source_kind=source_kind, m_text=m_text)
    assert verdict == expected
    assert _SECRET not in repr(verdict)


def test_rust_diagnose_sources_matches_python_oracle(
    monkeypatch: pytest.MonkeyPatch, rust_binary: Path, fixture_document: SourceAST
) -> None:
    expected = diagnose_sources(fixture_document.root)
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    monkeypatch.setattr(
        "core.importers.powerbi.source_diagnosis._diagnose_sources_python",
        lambda *_args, **_kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    entries = diagnose_sources(fixture_document.root)
    assert entries == expected
    sales = next(entry for entry in entries if entry["datasource"] == "Sales/Sales")
    assert sales["status"] == STATUS_PENDING_CREDENTIALS
    assert sales["connection_ref"] == {
        "server": "synthetic-server.example",
        "database": "SyntheticDB",
    }


def test_rust_diagnosis_rejects_entries_with_unknown_identity() -> None:
    forged = classify_partition(
        name="Real", table="T", source_kind="m", m_text='Sql.Database("srv", "db")'
    )
    forged["datasource"] = "T/Forged"
    with pytest.raises(RustDiagnosisFailed) as mismatch:
        rust_source_diagnosis._verify_entries([forged], {("partition", "T/Real")})
    assert mismatch.value.code == "identity_mismatch"


def test_rust_diagnosis_rejects_entries_with_sensitive_output() -> None:
    leaking = classify_partition(
        name="P", table="T", source_kind="m", m_text='Sql.Database("srv", "db")'
    )
    leaking["connection_ref"] = {"url": "https://api.example/data?apikey=abcd1234SECRET"}
    with pytest.raises(RustDiagnosisFailed) as sensitive:
        rust_source_diagnosis._verify_no_sensitive_tokens([leaking], {"abcd1234SECRET"})
    assert sensitive.value.code == "sensitive_output"


def test_shadow_mode_propagates_python_error_and_logs_it(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(MODE_ENV, "shadow")

    def broken(**_kwargs: object) -> dict[str, object]:
        raise ValueError("oracle failure")

    monkeypatch.setattr(
        "core.importers.powerbi.source_diagnosis._classify_partition_python", broken
    )
    with caplog.at_level(logging.INFO, logger=_SHADOW_LOGGER):
        with pytest.raises(ValueError, match="oracle failure"):
            classify_partition(name="P", table="T", source_kind="m", m_text="")
    assert "status=python_error" in caplog.text


def test_shadow_mode_matches_real_binary_for_fixture(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    rust_binary: Path,
    fixture_document: SourceAST,
) -> None:
    expected = diagnose_sources(fixture_document.root)
    monkeypatch.setenv(MODE_ENV, "shadow")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    with caplog.at_level(logging.INFO, logger=_SHADOW_LOGGER):
        entries = diagnose_sources(fixture_document.root)
    assert entries == expected
    assert "scope=diagnose_sources status=match" in caplog.text


def test_rust_entry_helpers_require_configured_binary(fixture_document: SourceAST) -> None:
    with pytest.raises(RustDiagnosisUnavailable):
        classify_partition_with_rust(name="P", table="T", source_kind="m", m_text="")
    with pytest.raises(RustDiagnosisUnavailable):
        diagnose_sources_with_rust(fixture_document.root)
