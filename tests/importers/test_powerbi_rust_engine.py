import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any
from zipfile import ZIP_DEFLATED, ZipFile

import pytest

from apps.dataviz_service.migration_job import PowerBIMigrationHandler
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from core.contracts.source_ast import SourceAST
from core.importers.powerbi import importer
from core.importers.powerbi.rust_engine import (
    BINARY_ENV,
    ENGINE_ENV,
    PROTOCOL,
    RustImport,
    RustImporterUnavailable,
    RustImportFailed,
    parse_envelope,
    redacted_differences,
    run_bounded,
)
from tests.platform.test_migration_job import _job

FIXTURE = Path("tests/fixtures/pbi_import/synthetic_sales")


@pytest.mark.parametrize(
    ("code", "expected"),
    [
        ("import time; time.sleep(30)", "timeout"),
        ("import sys; sys.stdout.buffer.write(b'x'*100000); sys.stdout.flush()", "output_limit"),
        ("import sys; sys.stderr.write('secret'); sys.exit(3)", "exit_status"),
    ],
)
def test_runner_bounds_and_reaps_failures(
    monkeypatch: pytest.MonkeyPatch, code: str, expected: str
) -> None:
    processes: list[subprocess.Popen[Any]] = []
    original = subprocess.Popen

    def capture(*args: Any, **kwargs: Any) -> subprocess.Popen[Any]:
        process = original(*args, **kwargs)
        processes.append(process)
        return process

    monkeypatch.setattr(subprocess, "Popen", capture)
    started = time.monotonic()
    with pytest.raises(RustImportFailed) as error:
        run_bounded(
            [sys.executable, "-c", code],
            timeout_seconds=0.2 if expected == "timeout" else 5,
            max_output_bytes=1024,
        )
    assert error.value.code == expected
    assert "secret" not in str(error.value)
    assert time.monotonic() - started < 10
    assert len(processes) == 1 and processes[0].poll() is not None


@pytest.mark.parametrize(
    ("output", "code"),
    [
        (b"not json", "malformed_output"),
        (json.dumps({"protocol": "other", "status": "ok", "source_ast": {}}).encode(), "protocol"),
        (
            json.dumps({"protocol": PROTOCOL, "status": "unsupported", "code": "C:/x"}).encode(),
            "protocol",
        ),
        (
            json.dumps({"protocol": PROTOCOL, "status": "ok", "source_ast": {"root": {}}}).encode(),
            "invalid_source_ast",
        ),
    ],
)
def test_envelope_rejects_untrusted_or_invalid_output(output: bytes, code: str) -> None:
    with pytest.raises(RustImportFailed) as exc_info:
        parse_envelope(output)
    assert exc_info.value.code == code


def test_selector_modes_and_configuration(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv(BINARY_ENV, raising=False)
    monkeypatch.setenv(ENGINE_ENV, "python")
    assert importer.import_powerbi_with_outcome(FIXTURE)[1].status == "selected"
    monkeypatch.delenv(ENGINE_ENV)
    shadow = importer.import_powerbi_with_outcome(FIXTURE)[1]
    assert (shadow.mode.value, shadow.engine, shadow.status) == ("shadow", "python", "skipped")
    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, "relative/import")
    with pytest.raises(RustImporterUnavailable) as relative:
        importer.import_powerbi(FIXTURE)
    assert relative.value.code == "binary_path_not_absolute"
    monkeypatch.setenv(ENGINE_ENV, "turbo")
    with pytest.raises(ValueError):
        importer.import_powerbi(FIXTURE)


def test_service_handler_dispatches_to_configured_rust_engine(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    archive = tmp_path / "source.zip"
    with ZipFile(archive, "w", ZIP_DEFLATED) as handle:
        for path in sorted(FIXTURE.rglob("*")):
            if path.is_file():
                handle.write(path, path.relative_to(FIXTURE).as_posix())
    backend = InMemoryObjectBackend()
    backend.put_if_absent("tenant-a/uploads/project-a/source.zip", archive.read_bytes())
    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str((tmp_path / "missing-import").resolve()))
    checkpoints: list[object] = []
    with pytest.raises(RustImporterUnavailable) as exc_info:
        PowerBIMigrationHandler(backend)(
            _job(),
            {"source_key": "tenant-a/uploads/project-a/source.zip", "source_name": "source.zip"},
            checkpoints.append,
        )
    assert exc_info.value.code == "binary_missing"
    assert checkpoints == []


def test_shadow_reports_redacted_mismatch_and_gates_sensitive_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    expected = importer.PowerBIImporter(FIXTURE).import_ast()
    payload = expected.to_dict()
    payload["root"]["children"][0]["children"][0]["attributes"]["cardinality"] = "Private Region"
    mismatched = SourceAST.from_dict(payload)
    payload["root"]["children"][0]["children"][0]["attributes"]["password"] = "hunter2"
    sensitive = SourceAST.from_dict(payload)
    monkeypatch.setenv(ENGINE_ENV, "shadow")
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    for document, status in ((mismatched, "mismatch"), (sensitive, "unsupported")):
        monkeypatch.setattr(
            importer, "import_with_rust", lambda *_args, doc=document: RustImport(document=doc)
        )
        result, outcome = importer.import_powerbi_with_outcome(FIXTURE)
        assert outcome.status == status
        assert result.to_dict() == expected.to_dict()
        assert "Private Region" not in json.dumps(outcome.as_log())
        assert "hunter2" not in json.dumps(outcome.as_log())
    assert outcome.reason == "sanitizer_required"


def test_redacted_differences_distinguish_types_without_exposing_keys() -> None:
    count, paths = redacted_differences(
        {"root": {"attributes": {"Customer Name": True, "kept": [1, 2]}}},
        {"root": {"attributes": {"Customer Name": 1, "kept": [1], "Secret Key": "x"}}},
    )
    assert count == 3
    assert paths == (
        "root/attributes/*:extra_in_rust",
        "root/attributes/*:length:2!=1",
        "root/attributes/*:type:bool!=int",
    )
