from __future__ import annotations

import atexit
import json
import logging
import math
import os
import re
import struct
import subprocess
import threading
import time
from collections.abc import Callable, Collection, Mapping, Sequence
from dataclasses import dataclass
from enum import StrEnum
from itertools import accumulate
from pathlib import Path
from typing import IO, Any, NoReturn, TypeVar

_T = TypeVar("_T")

MODES = frozenset({"python", "shadow", "rust"})
_STRING = re.compile(rb'"[^"\\]*+(?:\\[\s\S][^"\\]*+)*+"')
_NOT_BRACKET = bytes(byte for byte in range(256) if byte not in b"[]{}")
_DELTA = tuple(1 if byte in b"[{" else -1 if byte in b"]}" else 0 for byte in range(256))
_REASON = re.compile(r"[a-z0-9_]{1,64}")
_CHUNK = 65_536
_FRAME = struct.Struct(">I")
PERSISTENT_ENV = "DATAVIZ_RUST_PERSISTENT_WORKERS"
_SERVE_FLAG = "--serve"
_MAX_IDLE_PER_KEY = 2
_MAX_WORKERS = 8
_MAX_REQUESTS = 1000
_IDLE_SECONDS = 60.0
_STOP_GRACE_SECONDS = 1.0


class Failure(StrEnum):
    MODE = "mode"
    REQUEST_TOO_LARGE = "request_too_large"
    REQUEST_UNENCODABLE = "request_unencodable"
    SPAWN_FAILED = "spawn_failed"
    NO_PIPES = "no_pipes"
    EXCEEDED_BUDGET = "exceeded_budget"
    TIMED_OUT = "timed_out"
    OUTPUT_LIMIT = "output_limit"
    PIPES_TIMEOUT = "pipes_timeout"
    WORKER_FAILED = "worker_failed"
    RESPONSE_FLOODED = "response_flooded"
    RESPONSE_EMPTY = "response_empty"
    RESPONSE_TOO_LARGE = "response_too_large"
    RESPONSE_NESTING = "response_nesting"
    RESPONSE_MALFORMED = "response_malformed"
    RESPONSE_INVALID = "response_invalid"
    PROTOCOL_MISMATCH = "protocol_mismatch"
    DUPLICATE_KEY = "duplicate_key"
    NONFINITE = "nonfinite"
    WORKER_REJECTED = "worker_rejected"
    RESPONSE_UNSUPPORTED = "response_unsupported"


MESSAGES: Mapping[Failure, str] = {
    Failure.MODE: "{label} mode must be python, shadow or rust.",
    Failure.REQUEST_TOO_LARGE: "{label} request budget exceeded.",
    Failure.REQUEST_UNENCODABLE: "{label} request is not encodable.",
    Failure.SPAWN_FAILED: "{label} process could not start.",
    Failure.NO_PIPES: "{label} process could not start.",
    Failure.EXCEEDED_BUDGET: "{label} worker exceeded its budget.",
    Failure.TIMED_OUT: "{label} worker exceeded its budget.",
    Failure.OUTPUT_LIMIT: "{label} worker exceeded its budget.",
    Failure.PIPES_TIMEOUT: "{label} response exceeded its budget.",
    Failure.WORKER_FAILED: "{label} worker failed.",
    Failure.RESPONSE_FLOODED: "{label} response exceeded its budget.",
    Failure.RESPONSE_EMPTY: "{label} response exceeded its budget.",
    Failure.RESPONSE_TOO_LARGE: "{label} response budget exceeded.",
    Failure.RESPONSE_NESTING: "{label} response nesting budget exceeded.",
    Failure.RESPONSE_MALFORMED: "{label} response is malformed JSON.",
    Failure.RESPONSE_INVALID: "{label} response is invalid JSON.",
    Failure.PROTOCOL_MISMATCH: "{label} response protocol mismatch.",
    Failure.DUPLICATE_KEY: "{label} response contains duplicate keys.",
    Failure.NONFINITE: "{label} response contains non-finite number.",
    Failure.WORKER_REJECTED: "{label} worker rejected the request: {reason}.",
    Failure.RESPONSE_UNSUPPORTED: "{label} worker returned an unsupported response.",
}

PROCESS_MESSAGES: Mapping[Failure, str] = {
    Failure.EXCEEDED_BUDGET: "{label} process exceeded its budget.",
    Failure.TIMED_OUT: "{label} process exceeded its budget.",
    Failure.OUTPUT_LIMIT: "{label} process exceeded its budget.",
    Failure.WORKER_FAILED: "{label} process failed.",
    Failure.RESPONSE_NESTING: "{label} response structural budget exceeded.",
    Failure.RESPONSE_MALFORMED: "{label} malformed response.",
    Failure.RESPONSE_INVALID: "{label} invalid JSON response.",
    Failure.DUPLICATE_KEY: "{label} duplicate JSON key.",
    Failure.NONFINITE: "{label} nonfinite JSON number.",
}


@dataclass(frozen=True, slots=True)
class BridgeLimits:
    timeout_seconds: float
    max_request_bytes: int
    max_response_bytes: int
    max_response_depth: int = 96
    max_response_nodes: int | None = 500_000
    max_stderr_bytes: int | None = 64 * 1024
    allow_empty_response: bool = False


@dataclass(frozen=True, slots=True)
class ShadowPolicy:
    compared_errors: tuple[type[BaseException], ...] | None = ()
    error_attrs: tuple[str, ...] = ("__class__", "args")
    text_errors: bool = False
    ordered_mapping: bool = True
    report_python_error: bool = True
    report_outcome: bool = False

    def compares(self, error: BaseException) -> bool:
        return self.compared_errors is None or isinstance(error, self.compared_errors)

    def same_error(self, left: BaseException, right: BaseException) -> bool:
        if self.text_errors and str(left) != str(right):
            return False
        return all(getattr(left, attr, None) == getattr(right, attr, None) for attr in self.error_attrs)


class _Reject(Exception):
    def __init__(self, failure: Failure) -> None:
        super().__init__(failure)
        self.failure = failure


def _unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise _Reject(Failure.DUPLICATE_KEY)
        result[key] = value
    return result


def _constant(_token: str) -> NoReturn:
    raise _Reject(Failure.NONFINITE)


def _finite(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise _Reject(Failure.NONFINITE)
    return value


def _same(left: Any, right: Any, ordered_mapping: bool) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if (list(a) != list(b)) if ordered_mapping else (a.keys() != b.keys()):
                return False
            pending.extend((a[key], b[key]) for key in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            pending.extend((getattr(a, name), getattr(b, name)) for name in a.__dataclass_fields__)
        elif a != b:
            return False
    return True


def _drain(stream: IO[bytes], sink: bytearray, limit: int, flooded: threading.Event) -> None:
    try:
        while chunk := stream.read(min(_CHUNK, limit + 1 - len(sink))):
            sink.extend(chunk)
            if len(sink) > limit:
                flooded.set()
                break
    except (OSError, ValueError):
        pass


def _feed(stream: IO[bytes], payload: bytes) -> None:
    try:
        pending = memoryview(payload)
        while pending:
            count = stream.write(pending)
            if count is None or count <= 0:
                break
            pending = pending[count:]
    except (OSError, ValueError):
        pass
    finally:
        try:
            stream.close()
        except OSError:
            pass


class _Worker:
    def __init__(
        self,
        process: subprocess.Popen[bytes],
        key: tuple[object, ...],
        stderr_limit: int | None,
    ) -> None:
        self.process = process
        self.key = key
        self.requests = 0
        self.idle_since = time.monotonic()
        self.flooded = threading.Event()
        self.guard = threading.Lock()
        self.stderr_bytes = 0
        self.watcher: threading.Thread | None = None
        if process.stderr is not None and stderr_limit is not None:
            self.watcher = threading.Thread(
                target=self._watch_stderr, args=(process.stderr, stderr_limit), daemon=True
            )
            self.watcher.start()

    def _watch_stderr(self, stream: IO[bytes], limit: int) -> None:
        try:
            while chunk := stream.read(_CHUNK):
                with self.guard:
                    self.stderr_bytes += len(chunk)
                    over = self.stderr_bytes > limit
                if over:
                    self.flooded.set()
                    self.kill()
                    return
        except (OSError, ValueError):
            pass

    def begin(self) -> None:
        with self.guard:
            self.stderr_bytes = 0

    def usable(self) -> bool:
        return self.process.poll() is None and not self.flooded.is_set()

    def kill(self) -> None:
        try:
            self.process.kill()
        except OSError:
            pass

    def stop(self) -> None:
        process = self.process
        if process.stdin is not None:
            try:
                process.stdin.close()
            except OSError:
                pass
        try:
            process.wait(timeout=_STOP_GRACE_SECONDS)
        except subprocess.TimeoutExpired:
            self.kill()
            process.wait()
        if self.watcher is not None:
            self.watcher.join(timeout=1.0)
        self.close_streams()

    def close_streams(self) -> None:
        for stream in (self.process.stdin, self.process.stdout, self.process.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass


class _Pool:
    def __init__(self) -> None:
        self._reset()

    def _reset(self) -> None:
        self.pid = os.getpid()
        self.lock = threading.Lock()
        self.idle: dict[tuple[object, ...], list[_Worker]] = {}
        self.workers: set[_Worker] = set()
        self.reserved = 0

    def _after_fork(self) -> None:
        for worker in self.workers:
            worker.close_streams()
        self._reset()

    def _take_stale(self, now: float) -> list[_Worker]:
        stale: list[_Worker] = []
        for key, bucket in list(self.idle.items()):
            fresh = [w for w in bucket if w.usable() and now - w.idle_since < _IDLE_SECONDS]
            stale.extend(w for w in bucket if w not in fresh)
            if fresh:
                self.idle[key] = fresh
            else:
                del self.idle[key]
        self.workers.difference_update(stale)
        return stale

    def _take_oldest_idle(self) -> _Worker | None:
        candidates = [bucket[0] for bucket in self.idle.values() if bucket]
        if not candidates:
            return None
        oldest = min(candidates, key=lambda worker: worker.idle_since)
        self.idle[oldest.key].remove(oldest)
        self.workers.discard(oldest)
        return oldest

    def acquire(self, key: tuple[object, ...], spawn: Callable[[], _Worker]) -> _Worker | None:
        if self.pid != os.getpid():
            self._after_fork()
        worker: _Worker | None = None
        saturated = False
        with self.lock:
            stale = self._take_stale(time.monotonic())
            bucket = self.idle.get(key)
            if bucket:
                worker = bucket.pop()
            elif len(self.workers) + self.reserved >= _MAX_WORKERS:
                victim = self._take_oldest_idle()
                if victim is None:
                    saturated = True
                else:
                    stale.append(victim)
            if worker is None and not saturated:
                self.reserved += 1
        for old in stale:
            old.stop()
        if worker is not None or saturated:
            return worker
        try:
            worker = spawn()
        finally:
            with self.lock:
                self.reserved -= 1
                if worker is not None:
                    self.workers.add(worker)
        return worker

    def release(self, worker: _Worker, reusable: bool) -> None:
        with self.lock:
            bucket = self.idle.setdefault(worker.key, [])
            if (
                reusable
                and worker in self.workers
                and worker.requests < _MAX_REQUESTS
                and len(bucket) < _MAX_IDLE_PER_KEY
                and worker.usable()
            ):
                worker.idle_since = time.monotonic()
                bucket.append(worker)
                return
            if not bucket:
                del self.idle[worker.key]
            self.workers.discard(worker)
        worker.stop()

    def close(self) -> None:
        if self.pid != os.getpid():
            self._after_fork()
            return
        with self.lock:
            workers = list(self.workers)
            self.workers.clear()
            self.idle.clear()
        for worker in workers:
            worker.stop()


_POOL = _Pool()


def close_persistent_workers() -> None:
    _POOL.close()


atexit.register(close_persistent_workers)


def _read_exact(stream: IO[bytes], size: int) -> bytes | None:
    buffer = bytearray(size)
    view = memoryview(buffer)
    filled = 0
    while filled < size:
        count = stream.readinto(view[filled:])
        if not count:
            return None
        filled += count
    return bytes(buffer)


def _write_all(stream: IO[bytes], data: bytes) -> None:
    pending = memoryview(data)
    while pending:
        count = stream.write(pending)
        if count is None or count <= 0:
            raise BrokenPipeError
        pending = pending[count:]


def _exchange(worker: _Worker, payload: bytes, limit: int, outcome: list[bytes | Failure]) -> None:
    stdin, stdout = worker.process.stdin, worker.process.stdout
    try:
        if stdin is None or stdout is None:
            raise BrokenPipeError
        _write_all(stdin, _FRAME.pack(len(payload)))
        _write_all(stdin, payload)
        stdin.flush()
        header = _read_exact(stdout, _FRAME.size)
        if header is None:
            outcome.append(Failure.WORKER_FAILED)
            return
        (size,) = _FRAME.unpack(header)
        if size > limit:
            outcome.append(Failure.OUTPUT_LIMIT)
            return
        body = _read_exact(stdout, size)
        outcome.append(Failure.WORKER_FAILED if body is None else body)
    except (OSError, ValueError):
        outcome.append(Failure.WORKER_FAILED)


class RustBridge:
    def __init__(
        self,
        name: str,
        label: str,
        error: type[Exception],
        limits: Callable[[], BridgeLimits],
        *,
        logger: logging.Logger,
        env_keys: Collection[str] = (),
        messages: Mapping[Failure, str] | None = None,
        persistent: bool | None = None,
    ) -> None:
        self.name = name
        self.label = label
        self.error = error
        self.limits = limits
        self.logger = logger
        self.env_keys = tuple(env_keys)
        self.messages = {**MESSAGES, **(messages or {})}
        self.persistent = persistent

    def fail(self, failure: Failure, **detail: object) -> Exception:
        return self.error(self.messages[failure].format(label=self.label, **detail))

    def mode(
        self,
        env: str,
        *,
        default: str = "python",
        fold: bool = False,
        choices: Collection[str] = MODES,
    ) -> str:
        value = os.environ.get(env, default)
        if fold:
            value = value.strip().lower()
        if value not in choices:
            raise self.fail(Failure.MODE)
        return value

    def encode(self, value: Any, *, limits: BridgeLimits | None = None) -> bytes:
        cap = (limits or self.limits()).max_request_bytes
        encoded = bytearray()
        try:
            for part in json.JSONEncoder(
                ensure_ascii=False, allow_nan=False, separators=(",", ":")
            ).iterencode(value):
                chunk = part.encode("utf-8")
                if len(encoded) + len(chunk) > cap:
                    raise _Reject(Failure.REQUEST_TOO_LARGE)
                encoded.extend(chunk)
        except _Reject as reject:
            raise self.fail(reject.failure) from None
        except (TypeError, ValueError, RecursionError):
            raise self.fail(Failure.REQUEST_UNENCODABLE) from None
        return bytes(encoded)

    def invoke(
        self,
        payload: bytes | None,
        deadline: float,
        *,
        binary: Path,
        argv: Sequence[str] = (),
        limits: BridgeLimits | None = None,
    ) -> bytes:
        budget = limits or self.limits()
        if payload is not None and len(payload) > budget.max_request_bytes:
            raise self.fail(Failure.REQUEST_TOO_LARGE)
        if payload and self._pooled():
            response = self._invoke_pooled(payload, deadline, binary, argv, budget)
            if response is not None:
                return response
        capture_stderr = budget.max_stderr_bytes is not None
        try:
            process = self._spawn([str(binary), *argv], payload is not None, capture_stderr)
        except OSError:
            raise self.fail(Failure.SPAWN_FAILED) from None
        stdin, stdout, stderr = process.stdin, process.stdout, process.stderr
        streams = [stream for stream in (stdin, stdout, stderr) if stream is not None]
        output = bytearray()
        errors = bytearray()
        out_flood = threading.Event()
        err_flood = threading.Event()
        threads: list[threading.Thread] = []
        try:
            if (
                stdout is None
                or (payload is not None and stdin is None)
                or (capture_stderr and stderr is None)
            ):
                raise self.fail(Failure.NO_PIPES)
            if stdin is not None and payload is not None:
                threads.append(threading.Thread(target=_feed, args=(stdin, payload), daemon=True))
            threads.append(
                threading.Thread(
                    target=_drain,
                    args=(stdout, output, budget.max_response_bytes, out_flood),
                    daemon=True,
                )
            )
            if stderr is not None and budget.max_stderr_bytes is not None:
                threads.append(
                    threading.Thread(
                        target=_drain,
                        args=(stderr, errors, budget.max_stderr_bytes, err_flood),
                        daemon=True,
                    )
                )
            for thread in threads:
                thread.start()
            while process.poll() is None:
                if out_flood.is_set():
                    raise self.fail(Failure.OUTPUT_LIMIT)
                if err_flood.is_set():
                    raise self.fail(Failure.EXCEEDED_BUDGET)
                if time.monotonic() > deadline:
                    raise self.fail(Failure.TIMED_OUT)
                try:
                    process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
                except subprocess.TimeoutExpired:
                    pass
            if process.returncode:
                raise self.fail(Failure.WORKER_FAILED)
        finally:
            if process.poll() is None:
                process.kill()
            process.wait()
            for thread in threads:
                thread.join(timeout=1.0)
            for stream in streams:
                try:
                    stream.close()
                except OSError:
                    pass
        if out_flood.is_set() or err_flood.is_set():
            raise self.fail(Failure.RESPONSE_FLOODED)
        if any(thread.is_alive() for thread in threads):
            raise self.fail(Failure.PIPES_TIMEOUT)
        if not output and not budget.allow_empty_response:
            raise self.fail(Failure.RESPONSE_EMPTY)
        return bytes(output)

    def _env(self) -> dict[str, str]:
        return {key: os.environ[key] for key in self.env_keys if key in os.environ}

    def _spawn(
        self, command: list[str], piped_stdin: bool, capture_stderr: bool
    ) -> subprocess.Popen[bytes]:
        return subprocess.Popen(
            command,
            stdin=subprocess.PIPE if piped_stdin else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE if capture_stderr else subprocess.DEVNULL,
            shell=False,
            close_fds=True,
            env=self._env(),
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )

    def _pooled(self) -> bool:
        if self.persistent is not None:
            return self.persistent
        return os.environ.get(PERSISTENT_ENV) == "1"

    def _start_worker(
        self, command: list[str], key: tuple[object, ...], stderr_limit: int | None
    ) -> _Worker:
        try:
            process = self._spawn(command, True, stderr_limit is not None)
        except OSError:
            raise self.fail(Failure.SPAWN_FAILED) from None
        worker = _Worker(process, key, stderr_limit)
        if process.stdin is None or process.stdout is None or (
            stderr_limit is not None and process.stderr is None
        ):
            worker.kill()
            worker.stop()
            raise self.fail(Failure.NO_PIPES)
        return worker

    def _invoke_pooled(
        self,
        payload: bytes,
        deadline: float,
        binary: Path,
        argv: Sequence[str],
        budget: BridgeLimits,
    ) -> bytes | None:
        if len(payload) > 0xFFFF_FFFF:
            raise self.fail(Failure.REQUEST_TOO_LARGE)
        command = [str(Path(binary).resolve()), *argv, _SERVE_FLAG]
        stderr_limit = budget.max_stderr_bytes
        key = (tuple(command), tuple(sorted(self._env().items())), stderr_limit)
        worker = _POOL.acquire(key, lambda: self._start_worker(command, key, stderr_limit))
        if worker is None:
            return None
        failure: Failure | None = None
        outcome: list[bytes | Failure] = []
        try:
            worker.begin()
            exchange = threading.Thread(
                target=_exchange,
                args=(worker, payload, budget.max_response_bytes, outcome),
                daemon=True,
            )
            exchange.start()
            exchange.join(max(0.0, deadline - time.monotonic()))
            if exchange.is_alive():
                worker.kill()
                exchange.join(timeout=1.0)
                failure = Failure.TIMED_OUT
            elif worker.flooded.is_set():
                failure = Failure.EXCEEDED_BUDGET
            elif not outcome:
                failure = Failure.WORKER_FAILED
            elif isinstance(outcome[0], Failure):
                failure = outcome[0]
            elif not outcome[0] and not budget.allow_empty_response:
                failure = Failure.RESPONSE_EMPTY
        except BaseException:
            worker.kill()
            _POOL.release(worker, False)
            raise
        worker.requests += 1
        response = outcome[0] if failure is None else None
        if not isinstance(response, bytes):
            worker.kill()
            _POOL.release(worker, False)
            raise self.fail(failure or Failure.WORKER_FAILED)
        _POOL.release(worker, True)
        return response

    def decode(
        self, raw: bytes, protocol: object, *, limits: BridgeLimits | None = None
    ) -> dict[str, Any]:
        budget = limits or self.limits()
        if not raw or len(raw) > budget.max_response_bytes:
            raise self.fail(Failure.RESPONSE_TOO_LARGE)
        skeleton = _STRING.sub(b"", raw)
        quote = skeleton.find(b'"')
        if quote >= 0:
            skeleton = skeleton[:quote]
        brackets = skeleton.translate(None, _NOT_BRACKET)
        if brackets and (
            min(accumulate(map(_DELTA.__getitem__, brackets))) < 0
            or max(accumulate(map(_DELTA.__getitem__, brackets))) > budget.max_response_depth
        ):
            raise self.fail(Failure.RESPONSE_NESTING)
        opened = brackets.count(b"[") + brackets.count(b"{")
        nodes = 1 + opened + skeleton.count(b",") + skeleton.count(b":")
        if budget.max_response_nodes is not None and nodes > budget.max_response_nodes:
            raise self.fail(Failure.RESPONSE_NESTING)
        if quote >= 0 or 2 * opened != len(brackets):
            raise self.fail(Failure.RESPONSE_MALFORMED)
        try:
            result = json.loads(
                raw.decode("utf-8"),
                object_pairs_hook=_unique,
                parse_constant=_constant,
                parse_float=_finite,
            )
        except _Reject as reject:
            raise self.fail(reject.failure) from None
        except (ValueError, UnicodeError, RecursionError):
            raise self.fail(Failure.RESPONSE_INVALID) from None
        if not isinstance(result, dict) or result.get("protocol") != protocol:
            raise self.fail(Failure.PROTOCOL_MISMATCH)
        return result

    def rejected(self, response: Mapping[str, Any]) -> NoReturn:
        reason = response.get("reason")
        if (
            response.get("status") == "rejected"
            and set(response) == {"protocol", "status", "reason"}
            and isinstance(reason, str)
            and _REASON.fullmatch(reason)
        ):
            raise self.fail(Failure.WORKER_REJECTED, reason=reason)
        raise self.fail(Failure.RESPONSE_UNSUPPORTED)

    def dispatch(
        self,
        mode: str,
        oracle: Callable[[], _T],
        native: Callable[[], _T],
        *,
        shadow_native: Callable[[], _T] | None = None,
        op: str | None = None,
        policy: ShadowPolicy = ShadowPolicy(),
        equivalent: Callable[[_T, _T], bool] | None = None,
    ) -> _T:
        if mode == "python":
            return oracle()
        if mode == "rust":
            return native()
        return self.shadow(
            oracle, shadow_native or native, op=op, policy=policy, equivalent=equivalent
        )

    def shadow(
        self,
        oracle: Callable[[], _T],
        native: Callable[[], _T],
        *,
        op: str | None = None,
        policy: ShadowPolicy = ShadowPolicy(),
        equivalent: Callable[[_T, _T], bool] | None = None,
    ) -> _T:
        try:
            original = oracle()
        except Exception as python_error:
            if not policy.compares(python_error):
                if policy.report_python_error:
                    self._report(op, "python_error", "error", policy)
                raise
            try:
                native()
            except Exception as native_error:
                status = (
                    ("match" if policy.same_error(python_error, native_error) else "mismatch")
                    if policy.compares(native_error)
                    else "rejected"
                )
            else:
                status = "mismatch"
            self._report(op, status, "error", policy)
            raise
        try:
            result = native()
            same = (
                equivalent(result, original)
                if equivalent is not None
                else _same(result, original, policy.ordered_mapping)
            )
            status = "match" if same else "mismatch"
        except Exception as native_error:
            status = "mismatch" if policy.compares(native_error) else "rejected"
        self._report(op, status, "value", policy)
        return original

    def _report(self, op: str | None, status: str, outcome: str, policy: ShadowPolicy) -> None:
        fields = [self.name]
        args: list[str] = []
        if op is not None:
            fields.append("op=%s")
            args.append(op)
        fields.append("status=%s")
        args.append(status)
        if policy.report_outcome:
            fields.append("outcome=%s")
            args.append(outcome)
        self.logger.info(" ".join(fields), *args)


__all__ = [
    "MESSAGES",
    "MODES",
    "PROCESS_MESSAGES",
    "BridgeLimits",
    "Failure",
    "RustBridge",
    "PERSISTENT_ENV",
    "ShadowPolicy",
    "close_persistent_workers",
]
