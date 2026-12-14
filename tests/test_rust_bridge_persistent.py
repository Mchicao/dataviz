from __future__ import annotations

import json
import logging
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import pytest

from core import rust_bridge
from core.rust_binary import workspace_binary
from core.rust_bridge import (
    PERSISTENT_ENV,
    BridgeLimits,
    Failure,
    RustBridge,
    close_persistent_workers,
)

PYTHON = Path(getattr(sys, "_base_executable", None) or sys.executable)
SERVER = "\n".join(
    (
        'import json, os, struct, sys, time',
        'FRAME = struct.Struct(">I")',
        'stdin, stdout = sys.stdin.buffer, sys.stdout.buffer',
        '',
        'def answer(request, count, mode):',
        '    op = request.get("op")',
        '    if op == "sleep":',
        '        time.sleep(30)',
        '    elif op == "slow":',
        '        time.sleep(request["seconds"])',
        '    elif op == "big":',
        '        stdout.write(FRAME.pack(1 << 20))',
        '        stdout.flush()',
        '        time.sleep(30)',
        '    elif op == "truncate":',
        '        stdout.write(FRAME.pack(100) + b"abc")',
        '        stdout.flush()',
        '        sys.exit(0)',
        '    elif op == "exit":',
        '        sys.exit(4)',
        '    elif op == "stderr":',
        '        sys.stderr.buffer.write(b"e" * 200_000)',
        '        sys.stderr.flush()',
        '        time.sleep(30)',
        '    elif op == "empty":',
        '        return b""',
        '    body = {"protocol": "t", "mode": mode, "pid": os.getpid(), "count": count,',
        '            "token": request.get("token")}',
        '    return json.dumps(body).encode()',
        '',
        'if sys.argv[-1] == "--serve":',
        '    count = 0',
        '    while True:',
        '        header = stdin.read(FRAME.size)',
        '        if not header:',
        '            sys.exit(0)',
        '        if len(header) < FRAME.size:',
        '            sys.exit(2)',
        '        (size,) = FRAME.unpack(header)',
        '        count += 1',
        '        response = answer(json.loads(stdin.read(size)), count, "serve")',
        '        stdout.write(FRAME.pack(len(response)) + response)',
        '        stdout.flush()',
        'else:',
        '    stdout.write(answer(json.loads(stdin.read()), 1, "oneshot"))',
    )
)


class BridgeError(RuntimeError):
    pass


@pytest.fixture(autouse=True)
def _isolated_pool(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    monkeypatch.delenv(PERSISTENT_ENV, raising=False)
    close_persistent_workers()
    yield
    close_persistent_workers()


@pytest.fixture
def server(tmp_path: Path) -> Path:
    script = tmp_path / "server.py"
    script.write_text(SERVER, encoding="utf-8")
    return script


def _bridge(persistent: bool | None = True, **limits: Any) -> RustBridge:
    budget = BridgeLimits(
        **{
            "timeout_seconds": 10.0,
            "max_request_bytes": 1024,
            "max_response_bytes": 1024,
            **limits,
        }
    )
    return RustBridge(
        "rust_test",
        "Test",
        BridgeError,
        lambda: budget,
        logger=logging.getLogger("tests.rust_bridge_persistent"),
        messages={failure: failure.value for failure in Failure},
        persistent=persistent,
    )


def _call(
    bridge: RustBridge, server: Path, timeout: float = 10.0, *extra: str, **request: Any
) -> dict[str, Any]:
    raw = bridge.invoke(
        json.dumps(request).encode(),
        time.monotonic() + timeout,
        binary=PYTHON,
        argv=("-I", str(server), *extra),
    )
    return json.loads(raw)


def _fails(failure: Failure, call: Any) -> None:
    with pytest.raises(BridgeError) as caught:
        call()
    assert str(caught.value) == failure.value


def _processes() -> list[subprocess.Popen[bytes]]:
    return [worker.process for worker in rust_bridge._POOL.workers]


def _single_process() -> subprocess.Popen[bytes]:
    processes = _processes()
    assert len(processes) == 1
    return processes[0]


def test_default_mode_spawns_one_process_per_call(server: Path) -> None:
    bridge = _bridge(persistent=None)
    first = _call(bridge, server, op="echo")
    second = _call(bridge, server, op="echo")
    assert first["mode"] == second["mode"] == "oneshot"
    assert first["pid"] != second["pid"]
    assert not rust_bridge._POOL.workers


def test_env_opt_in_reuses_one_worker_across_requests(
    server: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(PERSISTENT_ENV, "1")
    bridge = _bridge(persistent=None)
    responses = [_call(bridge, server, op="echo", token=index) for index in range(3)]
    assert {response["mode"] for response in responses} == {"serve"}
    assert len({response["pid"] for response in responses}) == 1
    assert [response["count"] for response in responses] == [1, 2, 3]
    assert [response["token"] for response in responses] == [0, 1, 2]
    assert _single_process().poll() is None


def test_explicit_false_overrides_env_opt_in(
    server: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(PERSISTENT_ENV, "1")
    assert _call(_bridge(persistent=False), server, op="echo")["mode"] == "oneshot"
    assert not rust_bridge._POOL.workers


def test_request_budget_is_enforced_before_any_worker_starts(server: Path) -> None:
    bridge = _bridge(max_request_bytes=64)
    _fails(Failure.REQUEST_TOO_LARGE, lambda: _call(bridge, server, op="echo", token="x" * 100))
    assert not rust_bridge._POOL.workers


def test_oversized_response_frame_kills_and_evicts_worker(server: Path) -> None:
    bridge = _bridge()
    first = _call(bridge, server, op="echo")
    process = _single_process()
    _fails(Failure.OUTPUT_LIMIT, lambda: _call(bridge, server, op="big"))
    assert process.poll() is not None
    assert not rust_bridge._POOL.workers
    assert _call(bridge, server, op="echo")["pid"] != first["pid"]


def test_timeout_kills_and_evicts_worker(server: Path) -> None:
    bridge = _bridge()
    first = _call(bridge, server, op="echo")
    process = _single_process()
    started = time.monotonic()
    _fails(Failure.TIMED_OUT, lambda: _call(bridge, server, 0.5, op="sleep"))
    assert time.monotonic() - started < 5.0
    assert process.poll() is not None
    assert not rust_bridge._POOL.workers
    assert _call(bridge, server, op="echo")["pid"] != first["pid"]


def test_truncated_response_frame_fails_closed(server: Path) -> None:
    bridge = _bridge()
    _call(bridge, server, op="echo")
    process = _single_process()
    _fails(Failure.WORKER_FAILED, lambda: _call(bridge, server, op="truncate"))
    assert process.poll() is not None
    assert not rust_bridge._POOL.workers


def test_worker_exit_fails_closed(server: Path) -> None:
    bridge = _bridge()
    _call(bridge, server, op="echo")
    _fails(Failure.WORKER_FAILED, lambda: _call(bridge, server, op="exit"))
    assert not rust_bridge._POOL.workers


def test_stderr_overflow_kills_and_evicts_worker(server: Path) -> None:
    bridge = _bridge(max_stderr_bytes=1024)
    _call(bridge, server, op="echo")
    process = _single_process()
    _fails(Failure.EXCEEDED_BUDGET, lambda: _call(bridge, server, op="stderr"))
    assert process.poll() is not None
    assert not rust_bridge._POOL.workers


def test_empty_response_is_rejected_and_evicted(server: Path) -> None:
    bridge = _bridge()
    _fails(Failure.RESPONSE_EMPTY, lambda: _call(bridge, server, op="empty"))
    assert not rust_bridge._POOL.workers


def test_max_requests_recycles_worker(server: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(rust_bridge, "_MAX_REQUESTS", 2)
    bridge = _bridge()
    first, second, third = (_call(bridge, server, op="echo") for _ in range(3))
    assert first["pid"] == second["pid"] != third["pid"]
    assert third["count"] == 1


def test_idle_ttl_retires_worker(server: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(rust_bridge, "_IDLE_SECONDS", 0.0)
    bridge = _bridge()
    first = _call(bridge, server, op="echo")
    process = _single_process()
    assert _call(bridge, server, op="echo")["pid"] != first["pid"]
    assert process.poll() is not None


def test_concurrent_calls_never_interleave_frames(server: Path) -> None:
    bridge = _bridge()

    def call(token: int) -> dict[str, Any]:
        return _call(bridge, server, op="echo", token=token)

    with ThreadPoolExecutor(max_workers=6) as executor:
        responses = list(executor.map(call, range(90)))
    assert [response["token"] for response in responses] == list(range(90))
    assert {response["mode"] for response in responses} == {"serve"}
    for pid in {response["pid"] for response in responses}:
        counts = sorted(response["count"] for response in responses if response["pid"] == pid)
        assert counts == list(range(1, len(counts) + 1))
    assert len(rust_bridge._POOL.workers) <= rust_bridge._MAX_IDLE_PER_KEY


def test_saturated_pool_falls_back_to_one_shot(
    server: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(rust_bridge, "_MAX_WORKERS", 1)
    bridge = _bridge()
    busy = threading.Thread(target=_call, args=(bridge, server), kwargs={"op": "slow", "seconds": 2})
    busy.start()
    try:
        deadline = time.monotonic() + 5.0
        while not rust_bridge._POOL.workers and time.monotonic() < deadline:
            time.sleep(0.01)
        assert _call(bridge, server, op="echo")["mode"] == "oneshot"
    finally:
        busy.join()
    assert len(rust_bridge._POOL.workers) == 1


def test_close_terminates_every_pooled_process(server: Path) -> None:
    bridge = _bridge()
    _call(bridge, server, op="echo")
    _call(bridge, server, 10.0, "other", op="echo")
    processes = _processes()
    assert len(processes) == 2
    close_persistent_workers()
    assert all(process.poll() is not None for process in processes)
    assert not rust_bridge._POOL.workers
    assert not rust_bridge._POOL.idle
    assert _call(bridge, server, op="echo")["count"] == 1


NATIVE = workspace_binary("dataviz-dax-formatter")
NATIVE_PROTOCOL = "dataviz.dax_formatter.v1"


@pytest.mark.skipif(not NATIVE.is_file(), reason="dataviz-dax-formatter release binary not built")
def test_native_serve_mode_matches_one_shot() -> None:
    requests = [
        {"protocol": NATIVE_PROTOCOL, "op": "format_dax_local", "dax_code": "SUM(Sales[Amount])"},
        {"protocol": NATIVE_PROTOCOL, "op": "validate_dax_syntax", "dax_code": "CALCULATE("},
        {"protocol": NATIVE_PROTOCOL, "op": "unsupported"},
        {"protocol": "other"},
    ]
    limits = {"max_request_bytes": 1 << 20, "max_response_bytes": 1 << 20}
    one_shot, persistent = _bridge(False, **limits), _bridge(True, timeout_seconds=5.0, **limits)

    def run(bridge: RustBridge, request: dict[str, Any]) -> bytes:
        return bridge.invoke(bridge.encode(request), time.monotonic() + 5.0, binary=NATIVE)

    expected = [run(one_shot, request) for request in requests]
    assert [run(persistent, request) for request in requests] == expected
    assert _single_process().poll() is None
