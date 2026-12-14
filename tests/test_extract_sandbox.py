
from __future__ import annotations

import hashlib
import io
import os
import shutil
import subprocess
import sys
import threading
import time
import traceback
from dataclasses import asdict
from datetime import date
from decimal import Decimal
from pathlib import Path

import pytest

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import canonical_frames
from apps.dataviz_service.tabular import extract_worker as worker
from apps.dataviz_service.tabular import sandbox
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[1]
SCRATCH = ROOT / ".cache/test_runs/extract_sandbox"
FIXTURE = ROOT / "tests/fixtures/extract_sandbox/entry.py"
SCHEMA = (
    DatasetPhysicalField("amount", "decimal", False, precision=5, scale=2),
    DatasetPhysicalField("day", "date", False),
    DatasetPhysicalField("note", "string", True),
)


def hello(**changes):
    return {
        "protocol_version": 1, "site_packages": [str(Path(sys.prefix).resolve())],
        "expected_limits": {"os": "windows", "active_processes": 1,
                            "job_memory_bytes": 64 * 1024 * 1024,
                            "kill_on_close": True, "die_on_unhandled": True},
        "deadline_ms": 10_000, "max_rows": 100, "max_bytes": worker.MAX_FRAME,
        "fetch_size": 256,
        "connection": {"host": "synthetic.invalid", "port": 5432, "dbname": "synthetic",
                       "user": "synthetic", "sslmode": "verify-full", "connect_timeout": 1,
                       "passfile": os.devnull},
        "relation": ["public", "synthetic"], "column_limit": 128,
        "sql": 'SELECT "amount", "day", "note" FROM "public"."synthetic"',
        "params": [], "projection": [asdict(field) for field in SCHEMA], **changes,
    }


@pytest.fixture(scope="module")
def cli():
    if sys.platform != "win32":
        pytest.skip("Actual containment proof requires Windows Job Objects")
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.skip("Cargo unavailable; real CLI proof not run")
    executable = workspace_binary("process-sandbox")
    if not executable.is_file():
        result = subprocess.run(
            [cargo, "build", "--release", "--locked", "--offline", "-p", "process-sandbox"],
            cwd=ROOT / "rust", capture_output=True, timeout=120,
        )
        assert result.returncode == 0, result.stderr.decode(errors="replace")
    assert executable.is_file()
    return executable


def entry(mode):
    if mode == "positive":
        return FIXTURE
    SCRATCH.mkdir(parents=True, exist_ok=True)
    path = SCRATCH / f"leaf_{mode}.py"
    path.write_text(
        f"import runpy\nrunpy.run_path({str(FIXTURE)!r}, init_globals={{'MODE': {mode!r}}})\n",
        encoding="utf-8",
    )
    return path


def run(cli, mode="positive", **options):
    defaults = dict(secret_resolver=lambda: "synthetic-only", authorize=lambda: None,
                    validate_metadata=lambda value: None, cancel=lambda: False)
    defaults.update(options)
    leaf = entry(mode)
    try:
        return sandbox._run_extract(
            defaults.pop("hello", hello()), defaults.pop("schema", SCHEMA), "synthetic", cli,
            entry=leaf, **defaults,
        )
    finally:
        if leaf != FIXTURE:
            leaf.unlink(missing_ok=True)


def pid_alive(pid):
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    handle = kernel.OpenProcess(0x1000, False, pid)
    if not handle:
        return False
    try:
        code = wintypes.DWORD()
        assert kernel.GetExitCodeProcess(handle, ctypes.byref(code))
        return code.value == 259
    finally:
        kernel.CloseHandle(handle)


def assert_gone(pids):
    deadline = time.monotonic() + 3
    while any(pid_alive(pid) for pid in pids) and time.monotonic() < deadline:
        time.sleep(0.01)
    assert all(not pid_alive(pid) for pid in pids)


def test_actual_job_ready_decimal_date_null_and_independent_hash(cli):
    phases, pids = [], []

    def metadata(value):
        phases.append("metadata")
        pids.append(value["columns"][0][3])

    def secret():
        phases.append("secret")
        return "synthetic-only"

    result = run(cli, secret_resolver=secret, validate_metadata=metadata,
                 authorize=lambda: phases.append("authorize"))
    assert phases == ["authorize", "secret", "metadata", "authorize", "authorize"]
    assert result.columns == ("amount", "day", "note")
    assert result.rows == (
        {"amount": Decimal("-999.99"), "day": date.min, "note": None},
        {"amount": Decimal("0.00"), "day": date.max, "note": "😀\x00"},
    )
    projection = worker.validate_projection([asdict(f) for f in SCHEMA])
    oracle = b"".join(canonical_frames(SCHEMA, iter(result.rows)))
    portable = worker.schema_frames(projection) + b"".join(
        worker.encode_row(projection, tuple(row[f.name] for f in SCHEMA)) for row in result.rows
    )
    assert hashlib.sha256(portable).digest() == hashlib.sha256(oracle).digest()
    assert len(result.rows) == 2
    assert_gone(pids)


@pytest.mark.parametrize("mode", ["attest", "attest_bool", "protocol_bool", "header", "oversize"])
def test_invalid_ready_never_resolves_secret(cli, mode):
    resolved = []
    with pytest.raises(sandbox.ExtractSandboxError):
        run(cli, mode, secret_resolver=lambda: resolved.append(True))
    assert not resolved


@pytest.mark.parametrize("mode", ["missing", "trailing", "nonzero", "hash", "count", "oom"])
def test_any_failed_completion_returns_no_dataset(cli, mode):
    pids = []
    with pytest.raises(sandbox.ExtractSandboxError):
        run(cli, mode, validate_metadata=lambda value: pids.append(value["columns"][0][3]))
    assert pids
    assert_gone(pids)


@pytest.mark.parametrize("phase", [1, 2, 3])
def test_revocation_before_secret_proceed_and_return(cli, phase):
    calls, resolved = [], []

    def authorize():
        calls.append(True)
        if len(calls) == phase:
            raise RuntimeError("private-secret-host")

    with pytest.raises(sandbox.ExtractSandboxError) as error:
        run(cli, authorize=authorize,
            secret_resolver=lambda: resolved.append(True) or "synthetic-only")
    assert len(calls) == phase
    assert len(resolved) == (0 if phase == 1 else 1)
    assert "private-secret-host" not in str(error.value)


@pytest.mark.parametrize("mode", ["timeout", "cancel"])
def test_deadline_cancel_reaps_leaf_and_supervisor(cli, mode, monkeypatch):
    pids, supervisors = [], []
    original = sandbox.subprocess.Popen

    def spawn(*args, **kwargs):
        result = original(*args, **kwargs)
        supervisors.append(result.pid)
        return result

    monkeypatch.setattr(sandbox.subprocess, "Popen", spawn)
    cancelled = threading.Event()

    def metadata(value):
        pids.append(value["columns"][0][3])
        if mode == "cancel":
            cancelled.set()

    started = time.monotonic()
    with pytest.raises(sandbox.ExtractSandboxError):
        run(cli, mode, hello=hello(deadline_ms=1500),
            validate_metadata=metadata, cancel=cancelled.is_set)
    assert time.monotonic() - started < 6
    assert pids and supervisors
    assert_gone(pids + supervisors)


def test_stderr_flood_is_not_a_pipe_or_output_budget(cli):
    assert len(run(cli, "stderr").rows) == 2


def test_semaphore_fails_busy_without_starting_process(monkeypatch):
    monkeypatch.setattr(sandbox.sys, "platform", "win32")
    assert sandbox._SLOTS.acquire(blocking=False)
    assert sandbox._SLOTS.acquire(blocking=False)
    try:
        with pytest.raises(sandbox.ExtractSandboxError, match="busy"):
            run(Path("unused"))
    finally:
        sandbox._SLOTS.release()
        sandbox._SLOTS.release()


def test_non_windows_is_explicitly_unsupported(monkeypatch):
    monkeypatch.setattr(sandbox.sys, "platform", "linux")
    with pytest.raises(sandbox.ExtractSandboxError, match="unsupported"):
        run(Path("unused"))


def test_frame_caps_reject_before_payload_allocation():
    class HeaderOnly(io.BytesIO):
        def read(self, size=-1):
            assert self.tell() < 5, "payload read before cap check"
            return super().read(size)

    for header in (b"R\xff\xff\xff\xff", b"?\x00\x00\x00\x00"):
        with pytest.raises(sandbox.ExtractSandboxError):
            worker.read_frame(sandbox._FrameInput(HeaderOnly(header), {b"R": 1024}, [2048]))
    with pytest.raises(sandbox.ExtractSandboxError, match="budget"):
        worker.read_frame(sandbox._FrameInput(HeaderOnly(b"R\x00\x00\x00\x10"),
                                             {b"R": 1024}, [20]))


def test_managed_tls_cannot_be_weakened(cli):
    config = hello()
    config["connection"]["sslmode"] = "require"
    with pytest.raises(sandbox.ExtractSandboxError):
        run(cli, hello=config)


def test_exact_bytes_and_fetch_boundary_are_complete_or_fail(cli):
    rows = iter([{"amount": Decimal("1.23"), "day": date(2000, 2, 29), "note": None}] * 257)
    exact = sum(len(frame) for frame in canonical_frames(SCHEMA, rows))
    result = run(cli, "boundary", hello=hello(max_rows=257, max_bytes=exact))
    assert len(result.rows) == 257
    for limits in ({"max_rows": 256, "max_bytes": exact},
                   {"max_rows": 257, "max_bytes": exact - 1}):
        with pytest.raises(sandbox.ExtractSandboxError):
            run(cli, "boundary", hello=hello(**limits))


def test_blocked_hello_write_deadline_reaps_both_processes(cli, monkeypatch):
    processes = []
    original = sandbox.subprocess.Popen

    def spawn(command, **kwargs):
        if command[0] != str(cli):
            return original(command, **kwargs)
        assert command[-4:] == [str(Path(sys.base_prefix) / "python.exe"), "-I", "-S",
                                str(entry("blocked_stdin"))]
        assert "synthetic-only" not in repr(command)
        assert kwargs["env"] == {"SYSTEMROOT": os.environ["SYSTEMROOT"]}
        assert kwargs["stderr"] == subprocess.DEVNULL
        result = original(command, **kwargs)
        processes.append(result.pid)
        return result

    monkeypatch.setattr(sandbox.subprocess, "Popen", spawn)
    marker = SCRATCH / "blocked_stdin.pid"
    started = time.monotonic()
    try:
        with pytest.raises(sandbox.ExtractSandboxError):
            run(cli, "blocked_stdin", hello=hello(deadline_ms=1500, params=["a" * 4096] * 20))
        assert time.monotonic() - started < 6
        assert marker.is_file(), "real leaf never started"
        assert_gone([*processes, int(marker.read_text(encoding="ascii"))])
    finally:
        marker.unlink(missing_ok=True)


@pytest.mark.parametrize("callback", ["secret_resolver", "validate_metadata", "cancel"])
def test_callback_errors_are_redacted_and_release_slot(cli, callback):
    def fail(*args):
        raise RuntimeError("synthetic-only private-host")

    with pytest.raises(sandbox.ExtractSandboxError) as error:
        run(cli, **{callback: fail})
    assert "synthetic-only" not in str(error.value)
    assert sandbox._SLOTS.acquire(blocking=False)
    assert sandbox._SLOTS.acquire(blocking=False)
    sandbox._SLOTS.release()
    sandbox._SLOTS.release()


@pytest.mark.parametrize("failure", ["invalid_secret", "secret_write"])
def test_secret_failures_remove_traceback_locals_and_exception_context(cli, monkeypatch, failure):
    marker = "synthetic-traceback-secret"
    original = worker.write_frame

    def write_frame(stream, kind, payload, **kwargs):
        if kind == b"S":
            raise OSError("synthetic broken pipe")
        return original(stream, kind, payload, **kwargs)

    if failure == "secret_write":
        monkeypatch.setattr(worker, "write_frame", write_frame)

    def resolve():
        return marker + ("\x00" if failure == "invalid_secret" else "")

    with pytest.raises(sandbox.ExtractSandboxError) as caught:
        run(cli, secret_resolver=resolve)
    error = caught.value
    assert error.__context__ is None
    assert error.__cause__ is None
    current = error.__traceback__
    while current is not None and current.tb_frame.f_globals.get("__name__") != sandbox.__name__:
        current = current.tb_next
    assert current is not None, "controller traceback was not inspected"
    rendered = "".join(traceback.TracebackException(
        type(error), error, current, capture_locals=True,
    ).format())
    assert marker not in rendered
    while current is not None:
        assert marker not in repr(current.tb_frame.f_locals)
        current = current.tb_next


def test_deadline_includes_parent_metadata_callback(cli):
    pids = []

    def metadata(value):
        pids.append(value["columns"][0][3])
        time.sleep(1.7)

    with pytest.raises(sandbox.ExtractSandboxError):
        run(cli, hello=hello(deadline_ms=1500), validate_metadata=metadata)
    assert_gone(pids)


def test_production_leaf_path_is_fixed(cli, monkeypatch):
    entries = []

    def record(*args, **kwargs):
        entries.append(kwargs["entry"])

    monkeypatch.setattr(sandbox, "_run_extract", record)
    sandbox._read_extract(hello(), SCHEMA, "synthetic", cli, secret_resolver=lambda: "unused",
                          authorize=lambda: None, validate_metadata=lambda value: None,
                          cancel=lambda: False)
    assert entries == [Path(worker.__file__).resolve()]
