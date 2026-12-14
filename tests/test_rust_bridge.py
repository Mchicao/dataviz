from __future__ import annotations

import logging
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PYTHON = Path(getattr(sys, "_base_executable", None) or sys.executable)
LOGGER = "tests.rust_bridge"
WORKER = """
import os, sys, time
mode = sys.argv[1]
data = sys.stdin.buffer.read()
out = sys.stdout.buffer
if mode == "echo":
    marker = "yes" if "RUST_BRIDGE_MARKER" in os.environ else "no"
    out.write(('{"protocol":"t","size":%d,"marker":"%s"}' % (len(data), marker)).encode())
elif mode == "sleep":
    time.sleep(30)
elif mode == "flood_out":
    out.write(b"x" * 4_000_000)
elif mode == "flood_err":
    sys.stderr.buffer.write(b"e" * 4_000_000)
    sys.stderr.flush()
    out.write(b'{"protocol":"t"}')
elif mode == "fail":
    out.write(b'{"protocol":"t"}')
    sys.exit(3)
"""


class BridgeError(RuntimeError):
    pass


def _bridge(**limits: Any) -> RustBridge:
    budget = BridgeLimits(
        **{
            "timeout_seconds": 10.0,
            "max_request_bytes": 1024,
            "max_response_bytes": 1024,
            "max_response_depth": 4,
            "max_response_nodes": 50,
            **limits,
        }
    )
    return RustBridge(
        "rust_test",
        "Test",
        BridgeError,
        lambda: budget,
        logger=logging.getLogger(LOGGER),
        messages={failure: failure.value for failure in Failure},
    )


@pytest.fixture
def worker(tmp_path: Path) -> Path:
    script = tmp_path / "worker.py"
    script.write_text(WORKER, encoding="utf-8")
    return script


def _run(bridge: RustBridge, worker: Path, mode: str, payload: bytes | None = b"{}", **kw: Any) -> bytes:
    deadline = kw.pop("deadline", time.monotonic() + 10.0)
    return bridge.invoke(payload, deadline, binary=PYTHON, argv=("-I", str(worker), mode), **kw)


def _fails(failure: Failure | set[Failure], call: Any) -> None:
    expected = {failure} if isinstance(failure, Failure) else failure
    with pytest.raises(BridgeError) as caught:
        call()
    assert str(caught.value) in {item.value for item in expected}


def test_invoke_round_trip_scrubs_environment(
    worker: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("RUST_BRIDGE_MARKER", "1")
    bridge = _bridge()
    response = bridge.decode(_run(bridge, worker, "echo", b"12345"), "t")
    assert response == {"protocol": "t", "size": 5, "marker": "no"}

    allowed = RustBridge(
        "rust_test",
        "Test",
        BridgeError,
        bridge.limits,
        logger=bridge.logger,
        env_keys=("RUST_BRIDGE_MARKER",),
    )
    assert allowed.decode(_run(allowed, worker, "echo", None), "t")["marker"] == "yes"


def test_invoke_enforces_deadline_and_kills_worker(worker: Path) -> None:
    started = time.monotonic()
    _fails(
        Failure.TIMED_OUT,
        lambda: _run(_bridge(), worker, "sleep", deadline=time.monotonic() + 0.3),
    )
    assert time.monotonic() - started < 5.0


def test_invoke_caps_stdout_and_stderr(worker: Path) -> None:
    _fails({Failure.OUTPUT_LIMIT, Failure.RESPONSE_FLOODED}, lambda: _run(_bridge(), worker, "flood_out"))
    _fails(
        {Failure.EXCEEDED_BUDGET, Failure.RESPONSE_FLOODED},
        lambda: _run(_bridge(max_stderr_bytes=1024), worker, "flood_err"),
    )
    assert _run(_bridge(max_stderr_bytes=None), worker, "flood_err") == b'{"protocol":"t"}'


def test_invoke_rejects_failure_empty_and_oversized_request(
    worker: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fails(Failure.WORKER_FAILED, lambda: _run(_bridge(), worker, "fail"))
    _fails(Failure.RESPONSE_EMPTY, lambda: _run(_bridge(), worker, "empty"))
    assert _run(_bridge(allow_empty_response=True), worker, "empty") == b""
    _fails(
        Failure.SPAWN_FAILED,
        lambda: _bridge().invoke(b"{}", time.monotonic() + 5, binary=tmp_path / "missing.exe"),
    )

    def forbid(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("oversized requests must not spawn")

    monkeypatch.setattr(subprocess, "Popen", forbid)
    _fails(Failure.REQUEST_TOO_LARGE, lambda: _run(_bridge(), worker, "echo", b"x" * 1025))


def test_mode_and_rejection(monkeypatch: pytest.MonkeyPatch) -> None:
    bridge = _bridge()
    monkeypatch.delenv("RUST_BRIDGE_MODE", raising=False)
    assert bridge.mode("RUST_BRIDGE_MODE") == "python"
    monkeypatch.setenv("RUST_BRIDGE_MODE", " Shadow ")
    _fails(Failure.MODE, lambda: bridge.mode("RUST_BRIDGE_MODE"))
    assert bridge.mode("RUST_BRIDGE_MODE", fold=True) == "shadow"
    with pytest.raises(BridgeError, match="^worker_rejected$"):
        bridge.rejected({"protocol": "t", "status": "rejected", "reason": "bad_input"})
    _fails(
        Failure.RESPONSE_UNSUPPORTED,
        lambda: bridge.rejected({"protocol": "t", "status": "rejected", "reason": "Bad!"}),
    )


def _messages(caplog: pytest.LogCaptureFixture) -> list[str]:
    return [record.getMessage() for record in caplog.records if record.name == LOGGER]


def test_dispatch_modes_and_shadow_outcomes(caplog: pytest.LogCaptureFixture) -> None:
    bridge = _bridge()
    caplog.set_level(logging.INFO, logger=LOGGER)

    def forbid() -> Any:
        raise AssertionError("must not run")

    assert bridge.dispatch("python", lambda: 1, forbid) == 1
    assert bridge.dispatch("rust", forbid, lambda: 2) == 2
    assert _messages(caplog) == []

    cases: list[tuple[Any, Any, str]] = [
        ({"a": 1.0, "b": [1]}, {"a": 1.0, "b": [1]}, "match"),
        (0.0, -0.0, "mismatch"),
        (1, True, "mismatch"),
        ({"a": 1, "b": 2}, {"b": 2, "a": 1}, "mismatch"),
    ]
    for original, native, status in cases:
        caplog.clear()
        assert bridge.dispatch("shadow", lambda o=original: o, lambda n=native: n) is original
        assert _messages(caplog) == [f"rust_test status={status}"]

    caplog.clear()
    unordered = ShadowPolicy(ordered_mapping=False)
    bridge.shadow(lambda: {"a": 1, "b": 2}, lambda: {"b": 2, "a": 1}, policy=unordered, op="x")
    assert _messages(caplog) == ["rust_test op=x status=match"]

    caplog.clear()
    assert bridge.shadow(lambda: 5, lambda: 6, equivalent=lambda _n, _o: True) == 5
    assert _messages(caplog) == ["rust_test status=match"]

    def native_fails() -> Any:
        raise BridgeError("worker")

    caplog.clear()
    assert bridge.shadow(lambda: 7, native_fails) == 7
    assert _messages(caplog) == ["rust_test status=rejected"]
