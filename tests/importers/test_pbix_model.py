from __future__ import annotations

import errno
import hashlib
import importlib.metadata
import io
import json
import logging
import os
import re
import signal
import sqlite3
import struct
import subprocess
import sys
import time
import tomllib
from contextlib import contextmanager
from datetime import UTC, datetime
from decimal import Decimal
from pathlib import Path
from zipfile import ZIP_STORED, ZipFile

import pytest
from packaging.markers import Marker
from xpress9 import Xpress9

from core.importers.powerbi import pbix_model
from core.importers.powerbi import pbix_model_worker as worker
from core.importers.powerbi.pbix_model import (
    PROTOCOL,
    PbixModelError,
    PbixModelHydration,
    decode_pbix_model,
)
from core.importers.powerbi.pbix_model_worker import (
    PACKAGES,
    _check_security,
    _prepare_schema,
    _sanitize,
)
from core.importers.powerbi.rust_engine import RustImportFailed
from core.materialize_powerbi import PROTOCOL as EMBEDDED_M_PROTOCOL
from core.materialize_powerbi import HydrationLimits, PowerBIHydration
from core.security.credential_safety import CredentialScanReport

_ROOT = Path(__file__).resolve().parents[2]
_PUBLIC = _ROOT / ".cache/test_runs/pbix-linux"
_LOGGER = "core.importers.powerbi.pbix_model"
_PINS = {"pbixray": "0.15.5"}
_TABLE = {"name": "T", "columns": [{"name": "A", "dataType": "int64"}], "partitions": [{}]}
_SCAN = CredentialScanReport(scanned_files=1).to_dict()
_XPRESS9 = "This backup was created using XPress9 compression.\0".encode("utf-16-le")
_MEMORY_CAP_SIZED = 2 * 1024**3 - 16
_SIGXCPU = getattr(signal, "SIGXCPU", 24)


@pytest.mark.parametrize("name", ["Role", "RoleMembership", "TablePermission", "ColumnPermission"])
def test_security_metadata_rejected_even_without_matching_role(name: str) -> None:
    db = sqlite3.connect(":memory:")
    try:
        for table in ("Role", "RoleMembership", "TablePermission", "ColumnPermission"):
            db.execute(f"CREATE TABLE [{table}] (ID INTEGER)")
        _check_security(db)
        db.execute(f"INSERT INTO [{name}] VALUES (1)")
        with pytest.raises(ValueError, match="security"):
            _check_security(db)
    finally:
        db.close()


def test_sanitize_parameter_and_partition(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from core.importers.powerbi.pbix_partial import _verify_model_scan

    model = {
        "expressions": [{"name": "API Key", "expression": '"synthetic_marker"'}],
        "tables": [
            {"partitions": [{"source": {"expression": 'let Password="synthetic_marker" in 0'}}]}
        ],
    }
    safe, report = _sanitize(model)
    assert "synthetic_marker" not in str((safe, report))
    path = _recorded(monkeypatch, tmp_path, [{"tables": [_TABLE]}, [0], report])
    _, hydration = decode_pbix_model(path)
    assert hydration.model_scan.status == "warning"
    assert hydration.model_scan.redactions == 2
    verified, merged = _verify_model_scan(safe, hydration.model_scan)
    assert verified == safe
    assert merged.redactions == 2
    model["expressions"][0] = {"name": "Source", "expression": 'let Password="synthetic_marker" in 0'}
    _, report = _sanitize(model)
    assert report["redaction_count"] == 2


def test_nullable_boolean_and_unsafe_value_encoded_integer() -> None:
    import pandas as pd

    schema = pd.DataFrame([dict(PandasDataType="bool", Dictionary=None, HIDX="x", BaseId=0, Magnitude=1)])
    _prepare_schema(schema)
    values = pd.Series([0, 1, None]).astype(schema.at[0, "PandasDataType"])
    assert values.isna().tolist() == [False, False, True]
    schema.loc[0, ["PandasDataType", "BaseId"]] = ["Int64", 9007199254740993]
    with pytest.raises(ValueError, match="unsupported"):
        _prepare_schema(schema)


def _started(pins: dict[str, str] = _PINS) -> bytes:
    return json.dumps({"protocol": PROTOCOL, "versions": pins}).encode() + b"\n"


def _recorded(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, *lines: object, header: bytes | None = None
) -> Path:
    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))
    body = b"".join(
        (line if isinstance(line, bytes) else json.dumps(line).encode()) + b"\n" for line in lines
    )
    raw = (header if header is not None else _started()) + body

    @contextmanager
    def fake_stream(
        command: list[str], *, input_bytes: bytes, timeout_seconds: float, max_output_bytes: int
    ):
        bounded = pbix_model._BoundedStream(
            io.BytesIO(raw),
            max_output_bytes=max_output_bytes,
            deadline=time.monotonic() + timeout_seconds,
        )
        yield pbix_model._WorkerSession(bounded, lambda: None)

    monkeypatch.setattr(pbix_model, "_stream_worker", fake_stream)
    path = tmp_path / "test.pbix"
    path.touch()
    return path


def _rejection_log(caplog: pytest.LogCaptureFixture) -> logging.LogRecord:
    return next(r for r in caplog.records if r.getMessage().startswith("pbix_model_rejected"))


def _code(reason: str) -> str:
    return "failed" if reason == "pbix_model_worker_failed" else reason.removeprefix("pbix_model_")


def test_corrupt_model_returns_safe_error(tmp_path: Path, caplog: pytest.LogCaptureFixture) -> None:
    path = tmp_path / "synthetic_marker.pbix"
    with ZipFile(path, "w") as archive:
        archive.writestr("DataModel", b"synthetic_marker")
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_invalid"
    assert "synthetic_marker" not in caplog.text
    assert (
        _rejection_log(caplog).getMessage() == "pbix_model_rejected code=invalid error=RuntimeError"
    )


@pytest.mark.parametrize("batch", [[], [True], [1, 2], [[1], [2]], ["synthetic_marker"]])
def test_invalid_rows_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, batch: list
) -> None:
    path = _recorded(monkeypatch, tmp_path, [{"tables": [_TABLE]}, [1], _SCAN], [batch])
    with pytest.raises(PbixModelError, match="^pbix_model_invalid$"):
        decode_pbix_model(path)


@pytest.mark.parametrize(
    "lines",
    [
        ([{"tables": [_TABLE]}, [1], _SCAN],),
        ([{"tables": [_TABLE]}, [1], _SCAN], b"not json"),
        ({"tables": [_TABLE]},),
        ([{"name": "T", "columns": [{}], "partitions": [{}]}, [1]], []),
    ],
)
def test_truncated_or_malformed_stream_is_worker_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, lines: tuple
) -> None:
    path = _recorded(monkeypatch, tmp_path, *lines)
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    record = _rejection_log(caplog)
    assert record.levelno == logging.ERROR
    assert re.search(r"code=failed error=(protocol|[A-Z][A-Za-z]*Error)$", record.getMessage())


@pytest.mark.parametrize(
    ("token", "reason", "level"),
    [
        ({"rejected": "security"}, "pbix_model_security", logging.INFO),
        ({"rejected": "security", "error": "security_role"}, "pbix_model_security", logging.INFO),
        ({"rejected": "unsupported"}, "pbix_model_unsupported", logging.INFO),
        (
            {"rejected": "unsupported", "error": "calculation_group"},
            "pbix_model_unsupported",
            logging.INFO,
        ),
        ({"rejected": "budget", "error": "MemoryError"}, "pbix_model_budget", logging.INFO),
        ({"rejected": "budget", "error": "max_rows"}, "pbix_model_budget", logging.INFO),
        ({"rejected": "invalid", "error": "SQLError"}, "pbix_model_invalid", logging.INFO),
        (
            {"rejected": "failed", "error": "ModuleNotFoundError"},
            "pbix_model_worker_failed",
            logging.ERROR,
        ),
    ],
)
def test_worker_verdicts_map_by_class(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    token: dict,
    reason: str,
    level: int,
) -> None:
    path = _recorded(monkeypatch, tmp_path, token)
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == reason
    assert str(caught.value) == reason
    assert caught.value.detail == token.get("error")
    record = _rejection_log(caplog)
    assert record.getMessage() == (
        f"pbix_model_rejected code={_code(reason)} error={token.get('error', '-')}"
    )
    assert record.levelno == level


@pytest.mark.parametrize(
    "token",
    [
        {"rejected": "bogus"},
        {"rejected": "invalid", "error": "value with spaces"},
        {"rejected": "budget", "error": 7},
        {"rejected": "invalid", "error": "X\nforged log line"},
        {"rejected": "budget", "extra": 1},
        {"protocol": PROTOCOL, "versions": _PINS, "extra": None},
        {"rejected": "unsupported", "error": "ClientTableName"},
        {"rejected": "budget", "error": "ClientMetric"},
        {"rejected": "security", "error": "ClientRole"},
        {"rejected": "invalid", "error": "ClientTableName"},
        {"rejected": "failed", "error": "ClientTableName"},
    ],
)
def test_foreign_worker_tokens_are_worker_failures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, token: dict
) -> None:
    path = _recorded(monkeypatch, tmp_path, token)
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    assert caught.value.detail == "protocol"
    assert _rejection_log(caplog).getMessage() == "pbix_model_rejected code=failed error=protocol"


def test_worker_fault_before_the_header_keeps_its_class(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    token = {"rejected": "failed", "error": "ModuleNotFoundError"}
    path = _recorded(monkeypatch, tmp_path, token, header=b"")
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    assert _rejection_log(caplog).getMessage() == (
        "pbix_model_rejected code=failed error=ModuleNotFoundError"
    )


@pytest.mark.parametrize(
    "header",
    [
        b'{"protocol": "dataviz.pbix-model.v1", "versions": {"pbixray": "0.15.5"}}\n',
        b'{"protocol": "dataviz.pbix-model.v3", "versions": {"pbixray": "0.15.5"}}\n',
        b'{"protocol": "dataviz.pbix-model.v4", "versions": {"pbixray": "0.15.4"}}\n',
        b'{"protocol": "dataviz.pbix-model.v4", "versions": {"pbixray": "0.15.5", "pandas": "3.1.0"}}\n',
        b'{"protocol": "dataviz.pbix-model.v4"}\n',
        b"\n",
    ],
)
def test_worker_version_header_must_match_installed_pins(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, header: bytes
) -> None:
    path = _recorded(monkeypatch, tmp_path, [{"tables": [_TABLE]}, [0]], header=header)
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    assert _rejection_log(caplog).getMessage() == ("pbix_model_rejected code=failed error=protocol")


def test_missing_decoder_package_fails_before_spawning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    installed = importlib.metadata.version

    def version(name: str) -> str:
        if name == "pbixray":
            raise importlib.metadata.PackageNotFoundError(name)
        return installed(name)

    def unexpected(*args: object, **kwargs: object) -> bytes:
        raise AssertionError("the worker must not spawn without its decoder stack")

    monkeypatch.setattr(importlib.metadata, "version", version)
    monkeypatch.setattr(pbix_model, "_stream_worker", unexpected)
    path = tmp_path / "test.pbix"
    path.touch()
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    assert (
        _rejection_log(caplog).getMessage()
        == "pbix_model_rejected code=failed error=missing_pbixray"
    )


@pytest.mark.parametrize(
    ("failure", "reason", "level"),
    [
        (RustImportFailed("spawn_failed"), "pbix_model_worker_failed", logging.ERROR),
        (RustImportFailed("timeout"), "pbix_model_budget", logging.INFO),
        (RustImportFailed("output_limit"), "pbix_model_budget", logging.INFO),
        (
            RustImportFailed("exit_status", returncode=1, output=b""),
            "pbix_model_worker_failed",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=-11, output=b"segfault while starting\n"),
            "pbix_model_worker_failed",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=1, output=_started()),
            "pbix_model_worker_failed",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=-24, output=_started()),
            "pbix_model_budget",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=-9, output=_started()),
            "pbix_model_budget",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=-11, output=_started()),
            "pbix_model_invalid",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=-6, output=_started()),
            "pbix_model_invalid",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=0xC0000005, output=_started()),
            "pbix_model_invalid",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=0xC0000017, output=_started()),
            "pbix_model_budget",
            logging.ERROR,
        ),
        (
            RustImportFailed("exit_status", returncode=0xC000012D, output=_started()),
            "pbix_model_budget",
            logging.ERROR,
        ),
    ],
)
def test_exit_status_is_classified_by_phase_and_cause(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    failure: RustImportFailed,
    reason: str,
    level: int,
) -> None:
    def terminate(*args: object, **kwargs: object) -> bytes:
        raise failure

    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))
    monkeypatch.setattr(pbix_model, "_stream_worker", terminate)
    path = tmp_path / "test.pbix"
    path.touch()
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == reason
    detail = failure.code if failure.code != "exit_status" else f"exit_{failure.returncode}"
    record = _rejection_log(caplog)
    assert record.getMessage() == f"pbix_model_rejected code={_code(reason)} error={detail}"
    assert record.levelno == level


_CRASHES = [
    pytest.param(
        f"os.kill(os.getpid(), {_SIGXCPU})",
        "pbix_model_budget",
        marks=pytest.mark.skipif(sys.platform == "win32", reason="POSIX signal exit"),
    ),
    pytest.param(
        f"os.kill(os.getpid(), {signal.SIGSEGV})",
        "pbix_model_invalid",
        marks=pytest.mark.skipif(sys.platform == "win32", reason="POSIX signal exit"),
    ),
    pytest.param(
        "os._exit(0xC0000005 - 2**32)",
        "pbix_model_invalid",
        marks=pytest.mark.skipif(sys.platform != "win32", reason="Windows NTSTATUS exit"),
    ),
    pytest.param(
        "os._exit(0xC000012D - 2**32)",
        "pbix_model_budget",
        marks=pytest.mark.skipif(sys.platform != "win32", reason="Windows NTSTATUS exit"),
    ),
]


@pytest.mark.parametrize(("action", "reason"), _CRASHES)
def test_real_crash_after_start_is_a_file_verdict(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, action: str, reason: str
) -> None:
    script = tmp_path / "fake_worker.py"
    script.write_text(
        "import json, os, sys\n"
        "if sys.platform != 'win32':\n"
        "    import resource\n"
        "    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))\n"
        f"print({json.dumps(json.loads(_started()))!r}, flush=True)\n"
        f"{action}\n"
    )
    monkeypatch.setattr(pbix_model, "_WORKER", script)
    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))
    path = tmp_path / "test.pbix"
    path.touch()
    with pytest.raises(PbixModelError, match=f"^{reason}$"):
        decode_pbix_model(path)


def test_real_worker_dying_before_start_is_a_worker_fault(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    script = tmp_path / "fake_worker.py"
    script.write_text("raise ImportError('pbixray')\n")
    monkeypatch.setattr(pbix_model, "_WORKER", script)
    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))
    path = tmp_path / "test.pbix"
    path.touch()
    with caplog.at_level(logging.INFO, logger=_LOGGER), pytest.raises(PbixModelError) as caught:
        decode_pbix_model(path)
    assert caught.value.reason == "pbix_model_worker_failed"
    assert _rejection_log(caplog).getMessage() == "pbix_model_rejected code=failed error=exit_1"


def test_worker_announces_a_broken_stack_before_any_header() -> None:
    limits = json.dumps(
        {
            "max_seconds": 30,
            "max_rows": 1,
            "max_cells": 1,
            "max_decoder_calls": 1,
            "max_output_bytes": 1024,
        }
    )
    script = (
        "import runpy, sys\n"
        "sys.modules['pbixray'] = None\n"
        f"sys.argv = [{str(worker.__file__)!r}, 'model.pbix']\n"
        f"runpy.run_path({str(worker.__file__)!r}, run_name='__main__')\n"
    )
    result = subprocess.run(
        [sys.executable, "-c", script],
        input=limits.encode(),
        capture_output=True,
        check=True,
        env={**os.environ, "PYTHONPATH": str(_ROOT)},
    )
    assert result.stdout.count(b"\n") == 1
    token = json.loads(result.stdout)
    assert token["rejected"] == "failed"
    assert token["error"] in {"ImportError", "ModuleNotFoundError"}


@pytest.mark.parametrize(
    ("error", "token"),
    [
        (worker._Rejected("security"), {"rejected": "security"}),
        (MemoryError(), {"rejected": "budget", "error": "MemoryError"}),
        (
            OSError(errno.EMFILE, "private-model-content"),
            {"rejected": "budget", "error": "OSError"},
        ),
        (OSError(errno.EIO, "private-model-content"), {"rejected": "failed", "error": "OSError"}),
        (
            FileNotFoundError(errno.ENOENT, "private-model-content"),
            {"rejected": "failed", "error": "FileNotFoundError"},
        ),
        (ValueError("private-model-content"), {"rejected": "invalid", "error": "ValueError"}),
    ],
)
def test_worker_classifies_failures_by_origin(
    monkeypatch: pytest.MonkeyPatch, error: BaseException, token: dict
) -> None:
    def decode(*args: object) -> None:
        raise error

    monkeypatch.setattr(worker, "_decode", decode)
    lines: list[bytes] = []
    worker._run(Path("model.pbix"), {}, lambda value: lines.append(json.dumps(value).encode()))
    assert [json.loads(line) for line in lines] == [token]
    assert "private-model-content" not in b"".join(lines).decode()


def test_protocol_channel_excludes_third_party_stdout() -> None:
    script = (
        "import os\n"
        "from core.importers.powerbi.pbix_model_worker import _private_channel\n"
        "emit = _private_channel()\n"
        "os.write(1, b'native noise\\n')\n"
        "print('library noise', flush=True)\n"
        "emit({'rejected': 'invalid'})\n"
    )
    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        check=True,
        env={**os.environ, "PYTHONPATH": str(_ROOT)},
    )
    assert result.stdout == b'{"rejected":"invalid"}\n'


def _public(name: str) -> Path:
    path = _PUBLIC / name
    if not path.is_file():
        pytest.skip("Public PBIX sample unavailable")
    return path


def test_public_revenue() -> None:
    model, hydration = decode_pbix_model(_public("Revenue Opportunities.pbix"))
    assert len(model["expressions"]) == 4
    assert sum(len(t["measures"]) for t in model["tables"]) == 4
    assert sorted(r["isActive"] for r in model["relationships"]) == [False] + [True] * 6
    (inactive,) = (r for r in model["relationships"] if not r["isActive"])
    assert (inactive["fromColumn"], inactive["toColumn"]) == ("Closed Date", "Date")
    assert all(t["partitions"][0]["source"]["type"] == "m" for t in model["tables"])
    assert {k: len(d.rows) for k, d in hydration.datasets.items()} == {
        "Accounts": 357,
        "Dates": 2034,
        "Opportunities": 486,
        "Partners": 101,
        "Products": 25,
        "Sales": 342086,
        "SalesStages": 5,
    }
    sales = hydration.datasets["Sales"].rows
    assert isinstance(sales[0]["Opportunity ID"], int)
    assert isinstance(sales[0]["ProductRevenue"], float)
    assert sum(Decimal(str(row["ProductRevenue"])) for row in sales) == Decimal("10262066391.7299")
    assert min(row["Sales Date"] for row in sales) == "2020-01-01T00:00:00"


def test_public_supply_chain() -> None:
    model, hydration = decode_pbix_model(_public("Supply Chain Sample.pbix"))
    tables = {t["name"]: t for t in model["tables"]}
    assert len(tables) == len(hydration.datasets) == 7
    assert sorted(len(t.rows) for t in hydration.datasets.values()) == [
        1,
        1,
        12,
        24,
        246,
        45222,
        52268,
    ]
    columns = tables["Supply Analytics"]["columns"]
    assert {c["name"] for c in columns if c.get("expression")} == {
        "Manufactured (%)",
        "Manufactured Goods",
    }
    rows = hydration.datasets["Supply Analytics"].rows
    assert sum(row["Manufactured (%)"] == ">125%" for row in rows) == 30768
    assert isinstance(hydration, PbixModelHydration)
    assert hydration.decoder_versions == {
        name: importlib.metadata.version(name) for name in PACKAGES
    }
    assert (
        hydration.decoder_sha256 == hashlib.sha256(Path(worker.__file__).read_bytes()).hexdigest()
    )


@pytest.mark.parametrize(
    ("limit", "maximum", "detail"),
    [
        ("max_rows", 60000, "max_rows"),
        ("max_cells", 700000, "max_cells"),
        ("max_decoder_calls", 6, "max_tables"),
        ("max_output_bytes", 1024, "output_limit"),
    ],
)
def test_budget_is_global(limit: str, maximum: int, detail: str) -> None:
    with pytest.raises(PbixModelError, match="^pbix_model_budget$") as caught:
        decode_pbix_model(_public("Supply Chain Sample.pbix"), HydrationLimits(**{limit: maximum}))
    assert caught.value.detail == detail


def _model(target: Path, chunks: bytes) -> Path:
    with ZipFile(target, "w", ZIP_STORED) as archive:
        archive.writestr("DataModel", _XPRESS9 + chunks)
    return target


@pytest.mark.skipif(sys.platform not in {"linux", "win32"}, reason="no memory cap is enforced")
def test_declared_model_beyond_the_memory_cap_is_budget(tmp_path: Path) -> None:
    path = _model(tmp_path / "declared.pbix", struct.pack("<II", _MEMORY_CAP_SIZED, 8) + bytes(8))
    assert path.stat().st_size < 1024
    with pytest.raises(PbixModelError, match="^pbix_model_budget$"):
        decode_pbix_model(path)


@pytest.mark.skipif(sys.platform != "linux", reason="RLIMIT_AS is the enforced memory cap")
def test_small_model_inflating_past_the_memory_cap_is_budget(tmp_path: Path) -> None:
    size = 768 * 1024 * 1024
    block = bytes(size)
    encoder = Xpress9()
    chunks = b""
    for _ in range(3):
        packed = encoder.compress(block, size // 16)
        chunks += struct.pack("<II", size, len(packed)) + packed
    path = _model(tmp_path / "inflated.pbix", chunks)
    del block, encoder
    assert path.stat().st_size < 1024 * 1024
    with pytest.raises(PbixModelError, match="^pbix_model_budget$"):
        decode_pbix_model(path)


def test_serving_evidence_records_decoder_versions() -> None:
    from apps.dataviz_service.migration_job import _powerbi_serving

    results = {"visuals": {}}
    decoded = PbixModelHydration({}, {}, "abc", {"pbixray": "0.15.5"})
    embedded = PowerBIHydration({}, {}, "abc")
    assert _powerbi_serving(decoded, results, vertipaq=True)["decoder"] == {
        "protocol": PROTOCOL,
        "sha256": "abc",
        "versions": {"pbixray": "0.15.5"},
    }
    assert _powerbi_serving(embedded, results)["decoder"] == {
        "protocol": EMBEDDED_M_PROTOCOL,
        "sha256": "abc",
    }


def test_migration_separates_dead_worker_from_unreadable_model(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    from apps.dataviz_service.contracts import Job, JobStatus
    from apps.dataviz_service.migration_job import (
        PBIXExtractionFailed,
        PBIXExtractionUnavailable,
        PowerBIMigrationHandler,
    )
    from apps.dataviz_service.storage.backend import InMemoryObjectBackend

    job = Job(
        id="job-a",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="POWER_BI_IMPORT",
        status=JobStatus.RUNNING,
        idempotency_key="request-a",
        created_at=datetime.now(UTC),
    )
    archive = tmp_path / "native.pbix"
    with (
        ZipFile(_ROOT / "tests/fixtures/pbi_import/synthetic_layout.pbix") as fixture,
        ZipFile(archive, "w") as model,
    ):
        model.writestr("Report/Layout", fixture.read("Report/Layout"))
        model.writestr("DataModel", b"private-model-content")
    store = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/native.pbix"
    store.put_if_absent(key, archive.read_bytes())
    handler = PowerBIMigrationHandler(store)
    payload = {"source_key": key, "source_name": "native.pbix"}

    def terminate(*args: object, **kwargs: object) -> bytes:
        raise RustImportFailed("spawn_failed")

    monkeypatch.setattr(pbix_model, "_stream_worker", terminate)
    with (
        caplog.at_level(logging.INFO, logger=_LOGGER),
        pytest.raises(PBIXExtractionUnavailable) as unavailable,
    ):
        handler(job, payload, lambda _: None)
    assert unavailable.value.status_code == 503
    assert (
        _rejection_log(caplog).getMessage() == "pbix_model_rejected code=failed error=spawn_failed"
    )

    monkeypatch.undo()
    with pytest.raises(PBIXExtractionFailed) as unreadable:
        handler(job, payload, lambda _: None)
    assert unreadable.value.status_code == 422
    assert "private" not in caplog.text
    assert store.list("tenant-a/projects/") == []


@pytest.mark.parametrize(
    ("error", "code", "level"),
    [
        ("PBIXExtractionUnavailable", "PBIX_EXTRACTION_UNAVAILABLE", logging.ERROR),
        ("PBIXExtractionFailed", "PBIX_EXTRACTION_FAILED", logging.WARNING),
    ],
)
def test_job_worker_logs_sanitized_failure_by_code(
    caplog: pytest.LogCaptureFixture, error: str, code: str, level: int
) -> None:
    from apps.dataviz_service.job_worker import ProductionWorker
    from apps.dataviz_service.migration_job import PBIXExtractionFailed, PBIXExtractionUnavailable
    from tests.platform.test_production_worker import FakeStore

    raised = {
        "PBIXExtractionUnavailable": PBIXExtractionUnavailable,
        "PBIXExtractionFailed": PBIXExtractionFailed,
    }[error]()
    store = FakeStore()

    def handler(*args: object) -> None:
        raise raised

    with caplog.at_level(logging.WARNING, logger="dataviz_service.job_worker"):
        ProductionWorker(store, handler, lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    record = next(r for r in caplog.records if r.getMessage().startswith("job_failed_sanitized"))
    assert record.levelno == level
    assert f"error_code={code}" in record.getMessage()
    assert raised.message not in record.getMessage()
    assert store.events[-1] == f"fail:{code}:False"


def test_compose_lock_pins_the_decoder_stack_to_uv_lock() -> None:
    environment = {"python_version": "3.14", "python_full_version": "3.14.7"}
    lock = tomllib.loads((_ROOT / "uv.lock").read_text(encoding="utf-8"))["package"]
    resolved = {
        package["name"]: package["version"]
        for package in lock
        if "resolution-markers" not in package
        or any(Marker(marker).evaluate(environment) for marker in package["resolution-markers"])
    }
    text = (_ROOT / "deploy/compose/requirements.lock").read_text(encoding="utf-8")
    sections = [
        section for section in re.split(r"(?m)^(?=[a-z0-9._-]+==)", text) if "==" in section
    ]
    pinned = {
        section.split("==", 1)[0]: section.split("==", 1)[1].split()[0] for section in sections
    }
    assert {name: pinned[name] for name in PACKAGES} == {name: resolved[name] for name in PACKAGES}
    assert all(section.count("--hash=sha256:") >= 1 for section in sections)


def _metadata_db() -> sqlite3.Connection:
    db = sqlite3.connect(":memory:")
    db.executescript(
        """
        CREATE TABLE Role (ID INTEGER);
        CREATE TABLE RoleMembership (ID INTEGER);
        CREATE TABLE TablePermission (ID INTEGER);
        CREATE TABLE ColumnPermission (ID INTEGER);
        CREATE TABLE Model (DefaultMode INTEGER);
        CREATE TABLE CalculationGroup (ID INTEGER);
        CREATE TABLE [Table] (
            ID INTEGER, Name TEXT, IsHidden INTEGER, IsPrivate INTEGER,
            ShowAsVariationsOnly INTEGER, SystemFlags INTEGER
        );
        CREATE TABLE [Column] (
            ID INTEGER, TableID INTEGER, ExplicitName TEXT, InferredName TEXT, Type INTEGER,
            State INTEGER, ExplicitDataType INTEGER, InferredDataType INTEGER, SourceColumn TEXT,
            Expression TEXT, IsHidden INTEGER, IsKey INTEGER, FormatString TEXT,
            SummarizeBy INTEGER, SortByColumnID INTEGER
        );
        CREATE TABLE Partition (
            ID INTEGER, TableID INTEGER, Name TEXT, Type INTEGER, Mode INTEGER, State INTEGER,
            QueryDefinition TEXT, PartitionStorageID INTEGER
        );
        CREATE TABLE PartitionStorage (ID INTEGER, StoragePosition INTEGER, SegmentMapStorageID INTEGER);
        CREATE TABLE SegmentMapStorage (ID INTEGER, RecordCount INTEGER);
        CREATE TABLE Measure (
            ID INTEGER, TableID INTEGER, Name TEXT, Expression TEXT, FormatString TEXT,
            IsHidden INTEGER, State INTEGER
        );
        CREATE TABLE Expression (ID INTEGER, Name TEXT, Kind INTEGER, Expression TEXT);
        CREATE TABLE Relationship (
            ID INTEGER, Name TEXT, Type INTEGER, State INTEGER, IsActive INTEGER,
            CrossFilteringBehavior INTEGER, FromTableID INTEGER, FromColumnID INTEGER,
            FromCardinality INTEGER, ToTableID INTEGER, ToColumnID INTEGER, ToCardinality INTEGER,
            JoinOnDateBehavior INTEGER
        );
        INSERT INTO Model VALUES (0);
        INSERT INTO [Table] VALUES (1, 'Sales', 0, 0, 0, 0);
        INSERT INTO [Column] VALUES (10, 1, 'Amount', NULL, 1, 1, 6, 19, 'Amount', NULL, 0, 0, '', 3, NULL);
        INSERT INTO SegmentMapStorage VALUES (100, 5);
        INSERT INTO PartitionStorage VALUES (10, 0, 100);
        INSERT INTO Partition VALUES (10, 1, 'Sales', 4, 0, 1, 'let s = 1 in s', 10);
        """
    )
    return db


_DEFAULT_LIMITS = {
    "max_rows": 1000,
    "max_cells": 5000,
    "max_decoder_calls": 10,
    "max_output_bytes": 1024 * 1024,
    "max_seconds": 30.0,
}


@pytest.mark.parametrize(
    ("sql", "code", "detail"),
    [
        ("INSERT INTO Role VALUES (1)", "security", "security_role"),
        ("UPDATE Model SET DefaultMode = 1", "unsupported", "model_mode_direct_query"),
        ("INSERT INTO CalculationGroup VALUES (1)", "unsupported", "calculation_group"),
        ("UPDATE Partition SET Mode = 1", "unsupported", "partition_mode_direct_query"),
        ("UPDATE Partition SET Mode = 4", "unsupported", "partition_mode_dual"),
        ("UPDATE Partition SET Type = 1", "unsupported", "partition_type_query"),
        ("UPDATE [Column] SET ExplicitDataType = 17", "unsupported", "column_data_type_binary"),
        ("UPDATE [Column] SET State = 3", "unsupported", "column_state_no_data"),
        (
            "INSERT INTO Measure VALUES (1, 999, 'Orphan', 'SUM(Sales[Amount])', '', 0, 1)",
            "invalid",
            "measure_unknown_table",
        ),
        (
            "INSERT INTO Measure VALUES (1, 1, '   ', 'SUM(Sales[Amount])', '', 0, 1)",
            "invalid",
            "empty_text",
        ),
        (
            "INSERT INTO Measure VALUES (1, 1, 'Amount', 'SUM(Sales[Amount])', '', 0, 1)",
            "invalid",
            "duplicate_name",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'Other', 0, 0, 0, 0);"
            "INSERT INTO [Column] VALUES (20, 2, 'Item', NULL, 1, 1, 2, 19, 'Item', NULL, 0, 0, '', 2, NULL);"
            "INSERT INTO SegmentMapStorage VALUES (200, 1);"
            "INSERT INTO PartitionStorage VALUES (20, 0, 200);"
            "INSERT INTO Partition VALUES (20, 2, 'Other', 4, 0, 1, 'let o = 1 in o', 20);"
            "INSERT INTO Measure VALUES (1, 1, 'Total', 'SUM(Sales[Amount])', '', 0, 1);"
            "INSERT INTO Measure VALUES (2, 2, 'total', '1', '', 0, 1);",
            "invalid",
            "duplicate_name",
        ),
        (
            "INSERT INTO [Column] VALUES (11, 1, 'Calc', NULL, 2, 1, 6, 19, NULL, '[Broken] + 1', 0, 0, '', 2, NULL);"
            "INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 5);",
            "unsupported",
            "column_state_error",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'Empty', 0, 0, 0, 0);"
            "INSERT INTO Partition VALUES (20, 2, 'Empty', 4, 0, 1, 'let x = 1 in x', NULL);",
            "unsupported",
            "table_no_columns",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'Dates', 0, 0, 0, 0);"
            "INSERT INTO [Column] VALUES (20, 2, 'D', NULL, 1, 1, 9, 19, 'D', NULL, 0, 0, '', 2, NULL);"
            "INSERT INTO SegmentMapStorage VALUES (200, 1);"
            "INSERT INTO PartitionStorage VALUES (20, 0, 200);"
            "INSERT INTO Partition VALUES (20, 2, 'Dates', 4, 0, 1, 'let d = 1 in d', 20);"
            "INSERT INTO Relationship VALUES (1, 'R1', 1, 1, 1, 1, 1, 10, 2, 2, 20, 1, 2);",
            "unsupported",
            "relationship_join_date_part_only",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'LocalDateTable_1', 1, 1, 1, 2);"
            "INSERT INTO [Column] VALUES (20, 2, 'D', NULL, 4, 1, 1, 9, 'D', NULL, 0, 0, '', 2, NULL);"
            "INSERT INTO SegmentMapStorage VALUES (200, 1);"
            "INSERT INTO PartitionStorage VALUES (20, 0, 200);"
            "INSERT INTO Partition VALUES (20, 2, 'LocalDateTable_1', 2, 0, 1, 'CALENDAR(1, 2)', 20);"
            "INSERT INTO Relationship VALUES (1, 'R1', 1, 1, 1, 1, 1, 10, 2, 2, 20, 1, 2);",
            "unsupported",
            "relationship_join_date_part_only",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'Dates', 0, 0, 0, 0);"
            "INSERT INTO [Column] VALUES (20, 2, 'D', NULL, 1, 1, 9, 19, 'D', NULL, 0, 0, '', 2, NULL);"
            "INSERT INTO SegmentMapStorage VALUES (200, 1);"
            "INSERT INTO PartitionStorage VALUES (20, 0, 200);"
            "INSERT INTO Partition VALUES (20, 2, 'Dates', 4, 0, 1, 'let d = 1 in d', 20);"
            "INSERT INTO Relationship VALUES (1, 'R1', 1, 1, 1, 3, 1, 10, 2, 2, 20, 1, 1);",
            "unsupported",
            "relationship_cross_filter_auto",
        ),
    ],
)
def test_worker_metadata_emits_specific_allowlisted_diagnostics(
    sql: str, code: str, detail: str
) -> None:
    db = _metadata_db()
    try:
        db.executescript(sql)
        with pytest.raises(worker._Rejected) as caught:
            worker._metadata(db, _DEFAULT_LIMITS)
        assert caught.value.code == code
        assert caught.value.detail == detail
    finally:
        db.close()


def test_worker_scalar_and_schema_specific_diagnostics() -> None:
    import pandas as pd

    with pytest.raises(worker._Rejected) as caught:
        worker._scalar(Decimal("12345678901234567.8901"))
    assert (caught.value.code, caught.value.detail) == ("unsupported", "scalar_decimal_precision")
    with pytest.raises(worker._Rejected) as caught:
        worker._scalar(b"raw")
    assert (caught.value.code, caught.value.detail) == ("unsupported", "scalar_bytes")
    schema = pd.DataFrame(
        [dict(PandasDataType="decimal.Decimal", Dictionary=None, HIDX="x", BaseId=0, Magnitude=10)]
    )
    with pytest.raises(worker._Rejected) as caught:
        _prepare_schema(schema)
    assert (caught.value.code, caught.value.detail) == ("unsupported", "value_encoded_magnitude")


def test_measure_only_table_supported_and_model_without_data_tables_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from core.importers.powerbi.importer import PowerBIImporter
    from core.importers.powerbi.pbix_partial import import_pbix_with_security

    db = _metadata_db()
    try:
        db.executescript(
            """
            INSERT INTO [Table] VALUES (2, '_Measures', 0, 0, 0, 0);
            INSERT INTO Partition VALUES (20, 2, '_Measures', 4, 0, 1, 'let m = 1 in m', NULL);
            INSERT INTO Measure VALUES (1, 2, 'Total Amount', 'SUM(Sales[Amount])', '#,0', 0, 1);
            """
        )
        model, counts = worker._metadata(db, _DEFAULT_LIMITS)
        assert [t["name"] for t in model["tables"]] == ["Sales", "_Measures"]
        assert counts == [5, 0]
        assert model["tables"][1]["columns"] == []
        assert model["tables"][1]["measures"][0]["name"] == "Total Amount"
        db.execute("DELETE FROM [Table] WHERE ID = 1")
        db.execute("DELETE FROM [Column] WHERE TableID = 1")
        db.execute("DELETE FROM Partition WHERE TableID = 1")
        with pytest.raises(worker._Rejected) as caught:
            worker._metadata(db, _DEFAULT_LIMITS)
        assert (caught.value.code, caught.value.detail) == ("unsupported", "model_no_data_tables")
    finally:
        db.close()

    measure_table = {
        "name": "_Measures",
        "isHidden": False,
        "columns": [],
        "measures": [{"name": "Total", "expression": "SUM(T[A])", "formatString": "", "isHidden": False}],
        "partitions": [{"name": "_Measures", "mode": "import", "source": {"type": "m", "expression": "let x = 1 in x"}}],
    }
    path = _recorded(
        monkeypatch,
        tmp_path,
        [{"tables": [_TABLE, measure_table], "relationships": [], "expressions": []}, [1, 0], _SCAN],
        [[7]],
    )
    decoded_model, hydration = decode_pbix_model(path)
    assert [t["name"] for t in decoded_model["tables"]] == ["T", "_Measures"]
    assert list(hydration.datasets) == ["T"]
    assert list(hydration.sources) == ["T"]

    bad_path = _recorded(
        monkeypatch,
        tmp_path,
        [{"tables": [_TABLE, {**measure_table, "measures": []}], "relationships": [], "expressions": []}, [0, 0], _SCAN],
    )
    with pytest.raises(PbixModelError, match="^pbix_model_invalid$") as bad:
        decode_pbix_model(bad_path)
    assert bad.value.detail == "invalid_table_schema"

    archive = tmp_path / "with_measures.pbix"
    with (
        ZipFile(_ROOT / "tests/fixtures/pbi_import/synthetic_layout.pbix") as fixture,
        ZipFile(archive, "w") as out,
    ):
        out.writestr("Report/Layout", fixture.read("Report/Layout"))
        out.writestr("DataModel", b"placeholder")
    monkeypatch.setattr(pbix_model, "decode_pbix_model", lambda *_a, **_k: (decoded_model, hydration))
    doc, _, imported_hydration = import_pbix_with_security(PowerBIImporter(archive, tmp_path))
    assert doc.metadata["mode"] == "vertipaq"
    assert list(imported_hydration.datasets) == ["T"]


def test_date_part_only_relationship_accepts_naive_times_and_rejects_aware_or_malformed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import numpy as np

    db = _metadata_db()
    try:
        db.executescript(
            """
            INSERT INTO [Column] VALUES (11, 1, 'OrderDate', NULL, 1, 1, 9, 19, 'OrderDate', NULL, 0, 0, '', 2, NULL);
            INSERT INTO [Table] VALUES (2, 'LocalDateTable_1', 1, 1, 1, 2);
            INSERT INTO [Column] VALUES (20, 2, 'Date', NULL, 4, 1, 1, 9, 'Date', NULL, 0, 1, '', 2, NULL);
            INSERT INTO SegmentMapStorage VALUES (200, 2);
            INSERT INTO PartitionStorage VALUES (20, 0, 200);
            INSERT INTO Partition VALUES (20, 2, 'LocalDateTable_1', 2, 0, 1, 'Calendar(1, 2)', 20);
            INSERT INTO Relationship VALUES (1, 'AutoDate', 1, 1, 1, 1, 1, 11, 2, 2, 20, 1, 2);
            """
        )
        model, _, checks = worker._extract_metadata(db, _DEFAULT_LIMITS)
        assert model["relationships"][0]["joinOnDateBehavior"] == "datePartOnly"
        assert checks == {("Sales", "OrderDate"), ("LocalDateTable_1", "Date")}
    finally:
        db.close()

    good_batch = np.array(
        [
            [datetime(2024, 3, 15, 0, 0, 0)],
            [datetime(2024, 3, 15, 9, 30, 0)],
            [datetime(2024, 3, 15, 0, 0, 0, 1)],
            [None],
        ],
        dtype=object,
    )
    worker._validate_date_part_batch(good_batch, frozenset({0}))
    for bad_value in (datetime(2024, 3, 15, 0, 0, 0, tzinfo=UTC), "2024-03-15T00:00:00"):
        bad_batch = np.array([[bad_value]], dtype=object)
        with pytest.raises(worker._Rejected) as caught:
            worker._validate_date_part_batch(bad_batch, frozenset({0}))
        assert (caught.value.code, caught.value.detail) == (
            "unsupported",
            "relationship_join_date_part_only",
        )

    fact = {
        "name": "Sales",
        "columns": [{"name": "OrderDate", "dataType": "dateTime"}],
        "partitions": [{}],
    }
    calendar = {
        "name": "LocalDateTable_1",
        "columns": [{"name": "Date", "dataType": "dateTime"}],
        "partitions": [{}],
    }
    rel = {
        "name": "AutoDate",
        "isActive": True,
        "fromTable": "Sales",
        "fromColumn": "OrderDate",
        "toTable": "LocalDateTable_1",
        "toColumn": "Date",
        "fromCardinality": "many",
        "toCardinality": "one",
        "crossFilteringBehavior": "oneDirection",
        "joinOnDateBehavior": "datePartOnly",
    }
    ok_path = _recorded(
        monkeypatch,
        tmp_path,
        [{"tables": [fact, calendar], "relationships": [rel], "expressions": []}, [4, 1], _SCAN],
        [["2024-03-15T00:00:00"], [None], ["2024-02-29T23:59:59.999999"], ["2024-03-15T09:30:00"]],
        [["2024-03-15T00:00:00"]],
    )
    decoded, hydration = decode_pbix_model(ok_path)
    assert decoded["relationships"] == [rel]
    assert [row["OrderDate"] for row in hydration.datasets["Sales"].rows] == [
        "2024-03-15T00:00:00",
        None,
        "2024-02-29T23:59:59.999999",
        "2024-03-15T09:30:00",
    ]
    assert hydration.datasets["Sales"].whole_day_columns == frozenset()

    for bad_value in (
        "2024-03-15T00:00:00+00:00",
        "2024-03-15T00:00:00Z",
        "2023-02-29T00:00:00",
        "2024-03-15 00:00:00",
        "2024-03-15",
        "",
    ):
        bad_time_path = _recorded(
            monkeypatch,
            tmp_path,
            [{"tables": [fact, calendar], "relationships": [rel], "expressions": []}, [1, 1], _SCAN],
            [[bad_value]],
            [["2024-03-15T00:00:00"]],
        )
        with pytest.raises(PbixModelError, match="^pbix_model_unsupported$") as rejected:
            decode_pbix_model(bad_time_path)
        assert rejected.value.detail == "relationship_join_date_part_only"

    bad_behavior_path = _recorded(
        monkeypatch,
        tmp_path,
        [
            {
                "tables": [fact, calendar],
                "relationships": [{**rel, "joinOnDateBehavior": "bogus"}],
                "expressions": [],
            },
            [1, 1],
            _SCAN,
        ],
        [["2024-03-15T00:00:00"]],
        [["2024-03-15T00:00:00"]],
    )
    with pytest.raises(PbixModelError, match="^pbix_model_invalid$") as bad_behavior:
        decode_pbix_model(bad_behavior_path)
    assert bad_behavior.value.detail == "invalid_table_schema"


@pytest.mark.parametrize(
    ("measure_sql", "expected_reason"),
    [
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 3)", "measure_state_no_data"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 4)", "measure_state_calc_needed"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 5)", "measure_state_semantic_error"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 7)", "measure_state_evaluation_error"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 8)", "measure_state_dependency_error"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 10)", "measure_state_syntax_error"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 99)", "measure_state_other"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, NULL)", "measure_state_other"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', '', '', 0, 1)", "measure_invalid_expression"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', '   ', '', 0, 1)", "measure_invalid_expression"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', NULL, '', 0, 1)", "measure_invalid_expression"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', '1' || char(0), '', 0, 1)", "measure_invalid_expression"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', '1', 'fmt' || char(0), 0, 1)", "measure_invalid_format"),
        ("INSERT INTO Measure VALUES (1, 1, 'Broken', '1', '', 2, 1)", "measure_invalid_metadata"),
    ],
)
def test_invalid_measure_metadata_is_neutralized_while_valid_tables_load(
    measure_sql: str, expected_reason: str
) -> None:
    db = _metadata_db()
    try:
        db.executescript(
            """
            INSERT INTO [Table] VALUES (2, 'Products', 0, 0, 0, 0);
            INSERT INTO [Column] VALUES (20, 2, 'Name', NULL, 1, 1, 2, 19, 'Name', NULL, 0, 0, '', 2, NULL);
            INSERT INTO SegmentMapStorage VALUES (200, 3);
            INSERT INTO PartitionStorage VALUES (20, 0, 200);
            INSERT INTO Partition VALUES (20, 2, 'Products', 4, 0, 1, 'let p = 1 in p', 20);
            INSERT INTO Measure VALUES (2, 1, 'Valid Total', 'SUM(Sales[Amount])', '#,0', 0, 1);
            """
        )
        db.executescript(measure_sql)
        model, counts = worker._metadata(db, _DEFAULT_LIMITS)
        assert [t["name"] for t in model["tables"]] == ["Sales", "Products"]
        assert counts == [5, 3]
        measures = {m["name"]: m for m in model["tables"][0]["measures"]}
        assert measures["Valid Total"] == {
            "name": "Valid Total",
            "expression": "SUM(Sales[Amount])",
            "formatString": "#,0",
            "isHidden": False,
        }
        assert measures["Broken"]["invalidReason"] == expected_reason
        assert measures["Broken"]["expression"] == worker.invalid_measure_expression(expected_reason)
    finally:
        db.close()


def test_dependent_measures_are_transitively_neutralized_without_false_positives() -> None:
    db = _metadata_db()
    try:
        db.executescript(
            """
            INSERT INTO [Column] VALUES (11, 1, 'CalcLocal', NULL, 2, 1, 6, 19, NULL, '[Amount] * 2', 0, 0, '', 2, NULL);
            INSERT INTO [Table] VALUES (2, '_Measures', 0, 0, 0, 0);
            INSERT INTO Partition VALUES (20, 2, '_Measures', 4, 0, 1, 'let m = 1 in m', NULL);
            INSERT INTO [Table] VALUES (3, 'O''Brien', 0, 0, 0, 0);
            INSERT INTO Partition VALUES (30, 3, 'O''Brien', 4, 0, 1, 'let m = 1 in m', NULL);
            INSERT INTO Measure VALUES (1, 2, 'Amount', 'SUM(Sales[Amount])', '', 0, 5);
            INSERT INTO Measure VALUES (2, 3, 'Bad]Metric', '1 + 1', '', 0, 10);
            INSERT INTO Measure VALUES (3, 1, 'DirectDep', '[Amount]', '', 0, 1);
            INSERT INTO Measure VALUES (4, 1, 'TransitiveDep', 'IFERROR([DirectDep], 0)', '', 0, 1);
            INSERT INTO Measure VALUES (5, 1, 'QualifiedDep', '''O''''Brien''[Bad]]Metric] + 1', '', 0, 1);
            INSERT INTO Measure VALUES (6, 1, 'VarReturnDep', 'VAR x = 1 RETURN [Bad]]Metric]', '', 0, 1);
            INSERT INTO Measure VALUES (7, 1, 'UnclosedDax', '1 + "unterminated', '', 0, 1);
            INSERT INTO Measure VALUES (8, 1, 'CycleA', '[CycleB] + [Amount]', '', 0, 1);
            INSERT INTO Measure VALUES (9, 1, 'CycleB', '[CycleA]', '', 0, 1);
            INSERT INTO Measure VALUES (10, 1, 'ValidColumnSum', 'SUM(Sales[Amount])', '', 0, 1);
            INSERT INTO Measure VALUES (11, 1, 'ValidStringAndComment', '-- [Amount]
/* [Bad]]Metric] */ "[Amount]"', '', 0, 1);
            """
        )
        model, counts = worker._metadata(db, _DEFAULT_LIMITS)
        assert [t["name"] for t in model["tables"]] == ["Sales", "_Measures", "O'Brien"]
        assert counts == [5, 0, 0]
        by_name = {
            m["name"]: m
            for table in model["tables"]
            for m in table["measures"]
        }
        assert by_name["Amount"]["invalidReason"] == "measure_state_semantic_error"
        assert by_name["Bad]Metric"]["invalidReason"] == "measure_state_syntax_error"
        for dep in ("DirectDep", "TransitiveDep", "QualifiedDep", "VarReturnDep", "UnclosedDax", "CycleA", "CycleB"):
            assert by_name[dep]["invalidReason"] == "measure_state_dependency_error"
            assert by_name[dep]["expression"] == worker.invalid_measure_expression(
                "measure_state_dependency_error"
            )
        assert "invalidReason" not in by_name["ValidColumnSum"]
        assert by_name["ValidColumnSum"]["expression"] == "SUM(Sales[Amount])"
        assert "invalidReason" not in by_name["ValidStringAndComment"]
    finally:
        db.close()


def test_host_verifies_invalid_measure_contract_and_logs_without_leaking_names(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    broken_expr = worker.invalid_measure_expression("measure_state_semantic_error")
    dep_expr = worker.invalid_measure_expression("measure_state_dependency_error")
    valid_model = {
        "tables": [
            {
                "name": "SecretTable",
                "columns": [{"name": "Amount", "dataType": "int64"}],
                "measures": [
                    {
                        "name": "SecretBroken",
                        "expression": broken_expr,
                        "formatString": "",
                        "isHidden": False,
                        "invalidReason": "measure_state_semantic_error",
                    },
                    {
                        "name": "SecretDependent",
                        "expression": dep_expr,
                        "formatString": "",
                        "isHidden": False,
                        "invalidReason": "measure_state_dependency_error",
                    },
                    {
                        "name": "ValidTotal",
                        "expression": "SUM(SecretTable[Amount])",
                        "formatString": "",
                        "isHidden": False,
                    },
                ],
                "partitions": [{}],
            }
        ],
        "relationships": [],
        "expressions": [],
    }
    ok_path = _recorded(monkeypatch, tmp_path, [valid_model, [1], _SCAN], [[42]])
    with caplog.at_level(logging.INFO, logger=_LOGGER):
        decoded, hydration = decode_pbix_model(ok_path)
    assert hydration.datasets["SecretTable"].rows == ({"Amount": 42},)
    assert len(decoded["tables"][0]["measures"]) == 3
    summary = next(r for r in caplog.records if r.getMessage().startswith("pbix_model_invalid_measures"))
    assert summary.getMessage() == (
        "pbix_model_invalid_measures count=2 "
        "reasons=measure_state_dependency_error,measure_state_semantic_error"
    )
    assert "SecretTable" not in caplog.text
    assert "SecretBroken" not in caplog.text
    assert "SecretDependent" not in caplog.text

    tampered_cases = [
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "Empty",
                            "expression": "",
                            "formatString": "",
                            "isHidden": False,
                        }
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "Sneaky",
                            "expression": "SUM(T[A])",
                            "formatString": "",
                            "isHidden": False,
                            "invalidReason": "measure_state_semantic_error",
                        }
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "BadReason",
                            "expression": broken_expr,
                            "formatString": "",
                            "isHidden": False,
                            "invalidReason": "ClientMetric",
                        }
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "Broken",
                            "expression": broken_expr,
                            "formatString": "",
                            "isHidden": False,
                            "invalidReason": "measure_state_semantic_error",
                        },
                        {
                            "name": "UntaintedDep",
                            "expression": "[Broken]",
                            "formatString": "",
                            "isHidden": False,
                        },
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "A",
                            "expression": "1",
                            "formatString": "",
                            "isHidden": False,
                        }
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
        {
            "tables": [
                {
                    **_TABLE,
                    "measures": [
                        {
                            "name": "M",
                            "expression": "1",
                            "formatString": "",
                            "isHidden": False,
                            "extra": True,
                        }
                    ],
                }
            ],
            "relationships": [],
            "expressions": [],
        },
    ]
    for payload in tampered_cases:
        bad_path = _recorded(monkeypatch, tmp_path, [payload, [0], _SCAN])
        with pytest.raises(PbixModelError, match="^pbix_model_invalid$") as caught:
            decode_pbix_model(bad_path)
        assert caught.value.detail == "invalid_measure_metadata"

    stale_calc_payload = {
        "tables": [
            {
                "name": "T",
                "columns": [
                    {"name": "A", "dataType": "int64"},
                    {"name": "C", "dataType": "int64", "type": "calculated", "expression": "[Broken] + 1"},
                ],
                "measures": [
                    {
                        "name": "Broken",
                        "expression": broken_expr,
                        "formatString": "",
                        "isHidden": False,
                        "invalidReason": "measure_state_semantic_error",
                    }
                ],
                "partitions": [{}],
            }
        ],
        "relationships": [],
        "expressions": [],
    }
    stale_calc_path = _recorded(monkeypatch, tmp_path, [stale_calc_payload, [0], _SCAN])
    with pytest.raises(PbixModelError, match="^pbix_model_unsupported$") as stale:
        decode_pbix_model(stale_calc_path)
    assert stale.value.detail == "column_state_error"


def test_invalid_measures_end_to_end_never_silently_produce_values(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from apps.dataviz_service.migration_job import _hydrated_powerbi_runtime
    from apps.dataviz_service.runtime import (
        OpaqueDAXExecutionUnavailableError,
        QueryExecutor,
    )
    from core.compilers.powerbi import compile_powerbi_render_plan
    from core.contracts.query_ast import QuerySpec, SelectItem
    from core.contracts.semantic_ir import Expression
    from core.importers.powerbi.importer import PowerBIImporter
    from core.importers.powerbi.pbix_partial import import_pbix_with_security

    db = _metadata_db()
    try:
        db.executescript(
            """
            UPDATE SegmentMapStorage SET RecordCount = 2 WHERE ID = 100;
            INSERT INTO [Table] VALUES (2, 'Products', 0, 0, 0, 0);
            INSERT INTO [Column] VALUES (20, 2, 'Item', NULL, 1, 1, 2, 19, 'Item', NULL, 0, 0, '', 2, NULL);
            INSERT INTO SegmentMapStorage VALUES (200, 2);
            INSERT INTO PartitionStorage VALUES (20, 0, 200);
            INSERT INTO Partition VALUES (20, 2, 'Products', 4, 0, 1, 'let p = 1 in p', 20);
            INSERT INTO [Table] VALUES (3, '_Measures', 0, 0, 0, 0);
            INSERT INTO Partition VALUES (30, 3, '_Measures', 4, 0, 1, 'let m = 1 in m', NULL);
            INSERT INTO Measure VALUES (1, 1, 'ValidTotal', 'SUM(Sales[Amount])', '#,0', 0, 1);
            INSERT INTO Measure VALUES (2, 1, 'BrokenSemantic', 'SUM(Sales[Amount])', '#,0', 0, 5);
            INSERT INTO Measure VALUES (3, 1, 'BrokenEmpty', '', '', 0, 1);
            INSERT INTO Measure VALUES (4, 1, 'DependentOnBroken', '[BrokenSemantic]', '', 0, 1);
            INSERT INTO Measure VALUES (5, 3, 'Amount', 'SUM(Sales[Amount])', '', 0, 5);
            """
        )
        extracted_model, counts = worker._metadata(db, _DEFAULT_LIMITS)
    finally:
        db.close()

    path = _recorded(
        monkeypatch,
        tmp_path,
        [extracted_model, counts, _SCAN],
        [[10], [25]],
        [["Widget"], ["Gadget"]],
    )
    decoded_model, hydration = decode_pbix_model(path)

    def visual_card(name: str, entity: str, prop: str, kind: str) -> dict[str, str]:
        single = {
            "visualType": "card" if kind == "Measure" else "tableEx",
            "projections": {"Values": [{"queryRef": "v"}]},
            "prototypeQuery": {
                "From": [{"Name": "s", "Entity": entity, "Type": 0}],
                "Select": [
                    {"Name": "v", kind: {"Expression": {"SourceRef": {"Source": "s"}}, "Property": prop}}
                ],
            },
        }
        return {"config": json.dumps({"name": name, "singleVisual": single})}

    layout = {
        "sections": [
            {
                "displayName": "Summary",
                "visualContainers": [
                    visual_card("v_products", "Products", "Item", "Column"),
                    visual_card("v_valid", "Sales", "ValidTotal", "Measure"),
                    visual_card("v_broken", "Sales", "BrokenSemantic", "Measure"),
                    visual_card("v_empty", "Sales", "BrokenEmpty", "Measure"),
                    visual_card("v_dep", "Sales", "DependentOnBroken", "Measure"),
                    visual_card("v_shadow", "_Measures", "Amount", "Measure"),
                ],
            }
        ]
    }
    archive = tmp_path / "synthetic_invalid_measures.pbix"
    with ZipFile(archive, "w") as out:
        out.writestr("Report/Layout", json.dumps(layout).encode("utf-16-le"))
        out.writestr("DataModel", b"placeholder")

    monkeypatch.setattr(pbix_model, "decode_pbix_model", lambda *_a, **_k: (decoded_model, hydration))
    doc, _, imported_hydration = import_pbix_with_security(PowerBIImporter(archive, tmp_path))
    assert doc.metadata["mode"] == "vertipaq"
    assert sorted(imported_hydration.datasets) == ["Products", "Sales"]
    assert doc.metadata["invalid_measures"] == [
        {"table": "Sales", "name": "BrokenSemantic", "reason": "measure_state_semantic_error"},
        {"table": "Sales", "name": "BrokenEmpty", "reason": "measure_invalid_expression"},
        {"table": "Sales", "name": "DependentOnBroken", "reason": "measure_state_dependency_error"},
        {"table": "_Measures", "name": "Amount", "reason": "measure_state_semantic_error"},
    ]

    compilation = compile_powerbi_render_plan(doc)
    metrics = {m.name: m for m in compilation.semantic_model.metrics}
    assert metrics["ValidTotal"].expression.kind == "agg"
    for blocked in ("BrokenSemantic", "BrokenEmpty", "DependentOnBroken", "Amount"):
        assert metrics[blocked].expression.kind == "opaque"

    _, runtime = _hydrated_powerbi_runtime(compilation, imported_hydration)
    by_suffix = {key.split("::", 1)[1]: val for key, val in runtime["visuals"].items()}
    assert by_suffix["v_products"] == {"field:Item": ["Widget", "Gadget"]}
    assert by_suffix["v_valid"] == {"measure:ValidTotal": 35}
    for blocked_visual in ("v_broken", "v_empty", "v_dep", "v_shadow"):
        assert by_suffix[blocked_visual] == {
            "status": "data_unavailable",
            "reason": "opaque_dax_execution_unavailable",
            "required_capabilities": ["dax_execution"],
        }

    executor = QueryExecutor(model=compilation.semantic_model)
    for blocked in ("BrokenSemantic", "BrokenEmpty", "DependentOnBroken", "Amount"):
        query = QuerySpec(
            from_datasource="Sales",
            select=[SelectItem(Expression(kind="measure_ref", name=blocked), alias=blocked)],
        )
        with pytest.raises(OpaqueDAXExecutionUnavailableError):
            executor.execute(query, imported_hydration.datasets["Sales"])


def test_row_and_cell_limits_still_enforced_with_invalid_measures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    db = _metadata_db()
    try:
        db.executescript(
            "INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 5);"
        )
        with pytest.raises(worker._Rejected) as row_cap:
            worker._metadata(db, {**_DEFAULT_LIMITS, "max_rows": 4})
        assert (row_cap.value.code, row_cap.value.detail) == ("budget", "max_rows")
        with pytest.raises(worker._Rejected) as cell_cap:
            worker._metadata(db, {**_DEFAULT_LIMITS, "max_cells": 4})
        assert (cell_cap.value.code, cell_cap.value.detail) == ("budget", "max_cells")
    finally:
        db.close()

    broken_model = {
        "tables": [
            {
                **_TABLE,
                "measures": [
                    {
                        "name": "Broken",
                        "expression": worker.invalid_measure_expression("measure_state_semantic_error"),
                        "formatString": "",
                        "isHidden": False,
                        "invalidReason": "measure_state_semantic_error",
                    }
                ],
            }
        ],
        "relationships": [],
        "expressions": [],
    }
    over_rows = _recorded(monkeypatch, tmp_path, [broken_model, [5], _SCAN])
    with pytest.raises(PbixModelError, match="^pbix_model_budget$") as caught:
        decode_pbix_model(over_rows, HydrationLimits(max_rows=4))
    assert caught.value.detail == "max_rows"
