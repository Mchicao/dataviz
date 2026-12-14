
from __future__ import annotations

import hashlib
import os
import subprocess
import sys
import threading
from collections.abc import Callable
from dataclasses import asdict
from pathlib import Path
from time import monotonic
from typing import Any, BinaryIO

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import canonical_frames
from apps.dataviz_service.tabular import extract_worker as worker
from core.contracts.dataset import Dataset

_SLOTS = threading.BoundedSemaphore(2)
_WORKER = Path(worker.__file__).resolve()
_READY_BYTES = 1024
_END_BYTES = 256
_ERROR_BYTES = 16
_OVERHEAD = _READY_BYTES + worker.MAX_HELLO + _END_BYTES + _ERROR_BYTES + 4 * 5


class ExtractSandboxError(ValueError):
    pass


class _FrameInput:

    def __init__(self, stream: BinaryIO, caps: dict[bytes, int], budget: list[int]) -> None:
        self.stream, self.caps, self.budget = stream, caps, budget
        self.header = True

    def read(self, size: int) -> bytes:
        if self.header:
            self.header = False
            header = worker._read_exact(self.stream, 5)
            length = int.from_bytes(header[1:], "big")
            if header[:1] not in self.caps or length > self.caps[header[:1]]:
                raise ExtractSandboxError("protocol")
            if length + 5 > self.budget[0]:
                raise ExtractSandboxError("budget")
            self.budget[0] -= length + 5
            return header
        return self.stream.read(size)


def _read_extract(
    hello: dict[str, Any],
    schema: tuple[DatasetPhysicalField, ...],
    dataset_name: str,
    supervisor: Path,
    *,
    secret_resolver: Callable[[], str],
    authorize: Callable[[], None],
    validate_metadata: Callable[[dict[str, Any]], None],
    cancel: Callable[[], bool],
) -> Dataset:
    return _run_extract(
        hello, schema, dataset_name, supervisor,
        secret_resolver=secret_resolver, authorize=authorize,
        validate_metadata=validate_metadata, cancel=cancel, entry=_WORKER,
    )


def _run_extract(
    hello: dict[str, Any],
    schema: tuple[DatasetPhysicalField, ...],
    dataset_name: str,
    supervisor: Path,
    *,
    secret_resolver: Callable[[], str],
    authorize: Callable[[], None],
    validate_metadata: Callable[[dict[str, Any]], None],
    cancel: Callable[[], bool],
    entry: Path,
) -> Dataset:
    started = monotonic()
    if sys.platform != "win32":
        raise ExtractSandboxError("unsupported")
    if not _SLOTS.acquire(blocking=False):
        raise ExtractSandboxError("busy")
    process: subprocess.Popen[bytes] | None = None
    watchdog: threading.Thread | None = None
    done, failed = threading.Event(), threading.Event()
    try:
        body = worker.canonical_json(hello)
        if len(body) > worker.MAX_HELLO:
            raise ExtractSandboxError("budget")
        config = worker.validate_hello(worker._json(body))
        if config["connection"]["sslmode"] != "verify-full":
            raise ExtractSandboxError("tls")
        if config["projection"] != worker.validate_projection([asdict(f) for f in schema]):
            raise ExtractSandboxError("schema")
        if not dataset_name or not supervisor.is_absolute() or not entry.is_absolute():
            raise ExtractSandboxError("config")
        deadline = started + config["deadline_ms"] / 1000
        validator = worker.RowValidator(
            config["projection"], max_rows=config["max_rows"], max_bytes=config["max_bytes"]
        )
        output_bytes = config["max_bytes"] + 5 * config["max_rows"] + _OVERHEAD
        budget = [output_bytes]

        def check() -> None:
            if failed.is_set() or monotonic() >= deadline:
                raise ExtractSandboxError("cancelled or deadline")

        check()
        process = subprocess.Popen(
            [str(supervisor), "--memory-bytes", str(config["expected_limits"]["job_memory_bytes"]),
             "--timeout-ms", str(config["deadline_ms"]), "--max-output-bytes", str(output_bytes),
             "--", str(Path(sys.base_prefix) / "python.exe"), "-I", "-S", str(entry)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            env={"SYSTEMROOT": os.environ["SYSTEMROOT"]},
            creationflags=subprocess.CREATE_NO_WINDOW, bufsize=0,
        )

        def watch() -> None:
            try:
                while not done.is_set():
                    if cancel() or monotonic() >= deadline:
                        failed.set()
                        process.kill()
                        return
                    done.wait(0.01)
            except Exception:
                failed.set()
                if process.poll() is None:
                    process.kill()

        watchdog = threading.Thread(target=watch, name="extract-sandbox-watchdog", daemon=True)
        watchdog.start()
        assert process.stdin is not None and process.stdout is not None

        def receive(caps: dict[bytes, int]) -> tuple[bytes, bytes]:
            check()
            kind, payload = worker.read_frame(
                _FrameInput(process.stdout, {**caps, b"X": _ERROR_BYTES}, budget)
            )
            check()
            if kind == b"X":
                raise ExtractSandboxError("worker failed")
            return kind, payload

        worker.write_frame(process.stdin, b"H", body, max_payload=worker.MAX_HELLO)
        _, payload = receive({b"R": _READY_BYTES})
        ready = worker._json(payload)
        expected_ready = {"protocol_version": 1, "observed_limits": config["expected_limits"]}
        if worker.canonical_json(ready) != worker.canonical_json(expected_ready):
            raise ExtractSandboxError("attest")
        authorize()
        check()
        secret = ""
        payload = b""
        try:
            secret = secret_resolver()
            check()
            if (type(secret) is not str or not secret or "\x00" in secret
                    or len(secret) > worker.MAX_SECRET):
                raise ExtractSandboxError("secret")
            payload = worker.canonical_json({"password": secret})
            worker.write_frame(process.stdin, b"S", payload, max_payload=worker.MAX_SECRET)
        finally:
            secret = ""
            payload = b""
        _, payload = receive({b"M": worker.MAX_HELLO})
        metadata = worker._json(payload)
        if type(metadata) is not dict or set(metadata) != {"columns"}:
            raise ExtractSandboxError("metadata")
        validate_metadata(metadata)
        check()
        authorize()
        check()
        worker.write_frame(process.stdin, b"P", b"", max_payload=0)
        process.stdin.close()
        names = tuple(field.name for field in schema)
        rows = []
        while True:
            kind, payload = receive({b"W": min(worker.MAX_FRAME, config["max_bytes"] - validator.bytes),
                                     b"E": _END_BYTES})
            if kind == b"E":
                validator.finish(payload, process.stdout)
                break
            row = validator.admit(payload)
            rows.append(dict(zip(names, row, strict=True)))
        check()
        if process.wait(timeout=max(0.001, deadline - monotonic())) != 0:
            raise ExtractSandboxError("supervisor failed")
        digest, byte_count, frame_count = hashlib.sha256(), 0, 0
        for frame in canonical_frames(schema, iter(rows)):
            check()
            digest.update(frame)
            byte_count += len(frame)
            frame_count += 1
        if (digest.digest() != validator.digest.digest() or byte_count != validator.bytes
                or frame_count - 2 != validator.rows):
            raise ExtractSandboxError("canonical mismatch")
        authorize()
        check()
        result = Dataset(dataset_name, names, tuple(rows))
        check()
        return result
    except Exception:
        pass
    finally:
        try:
            if process is not None:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
        finally:
            done.set()
            if watchdog is not None:
                watchdog.join(timeout=1)
            try:
                if process is not None:
                    for stream in (process.stdin, process.stdout):
                        if stream is not None:
                            stream.close()
            finally:
                _SLOTS.release()
    raise ExtractSandboxError("extract failed") from None
