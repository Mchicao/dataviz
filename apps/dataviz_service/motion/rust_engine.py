from __future__ import annotations

import json
import logging
import math
import os
import subprocess
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from core.contracts.analysis import AnalysisSnapshot
from core.contracts.motion import MotionSpec

from .compiler import CompiledMotion, _render_templates, compile_motion_python

PROTOCOL = 1
MAX_INPUT_BYTES = 8 * 1024 * 1024
MAX_OUTPUT_BYTES = 16 * 1024 * 1024
MAX_TEXT_BYTES = 16 * 1024 * 1024
MAX_SCENE_COUNT = 30
MAX_ROW_COUNT = 10_000
MAX_FONT_CHARACTERS = 256
MAX_TEXT_UTF8_BYTES = 1024
FFRAMES_VERSION = "1.2.0"

logger = logging.getLogger(__name__)


class RustMotionError(RuntimeError):
    pass


class RustMotionUnsupported(RustMotionError):
    pass


@dataclass(frozen=True)
class MotionCompileConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = 10.0

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Motion compile mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 60:
            raise ValueError("Motion compile timeout must be within (0, 60] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Motion compile binary must be an absolute server-owned path.")

    @classmethod
    def from_environment(cls) -> MotionCompileConfig:
        binary = os.environ.get("DATAVIZ_MOTION_COMPILE_BINARY")
        return cls(
            mode=os.environ.get("DATAVIZ_MOTION_COMPILE_MODE", "python"),
            binary=Path(binary) if binary else None,
        )


def _request_bytes(spec: MotionSpec, snapshot: AnalysisSnapshot, font_family: str) -> bytes:
    characters = len(font_family)
    if (
        characters == 0
        or characters > MAX_FONT_CHARACTERS
        or len(font_family.encode("utf-8")) > MAX_TEXT_UTF8_BYTES
    ):
        raise RustMotionUnsupported("Motion compiler font family budget exceeded.")
    if len(spec.scenes) > MAX_SCENE_COUNT or len(snapshot.rows) > MAX_ROW_COUNT:
        raise RustMotionUnsupported("Motion compiler input budget exceeded.")
    snapshot_json = snapshot.model_dump_json()
    request = {
        "protocol": PROTOCOL,
        "font_family": font_family,
        "spec": json.loads(spec.model_dump_json()),
        "snapshot_json": snapshot_json,
    }
    try:
        payload = json.dumps(
            request, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode("utf-8")
    except (TypeError, ValueError, UnicodeError) as exc:
        raise RustMotionUnsupported("Motion compiler input is unsupported.") from exc
    if len(payload) > MAX_INPUT_BYTES:
        raise RustMotionUnsupported("Motion compiler input byte budget exceeded.")
    return payload


def _invoke(payload: bytes, config: MotionCompileConfig) -> bytes:
    binary = config.binary
    if (
        binary is None
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustMotionError("Motion compiler server binary is unavailable.")
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    output: list[bytes] = []
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            shell=False,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise RustMotionError("Motion compiler could not start.") from exc
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout

    def write_input() -> None:
        try:
            remaining = memoryview(payload)
            while remaining:
                written = stdin.write(remaining)
                if written is None or written <= 0:
                    break
                remaining = remaining[written:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, MAX_OUTPUT_BYTES + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > MAX_OUTPUT_BYTES:
                    process.kill()
                    break
        except (OSError, ValueError):
            pass
        finally:
            output.append(bytes(buffer))

    writer = threading.Thread(target=write_input, daemon=True)
    reader = threading.Thread(target=read_output, daemon=True)
    writer.start()
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=config.timeout_seconds)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustMotionError("Motion compiler deadline exceeded.")
    if not output or len(output[0]) > MAX_OUTPUT_BYTES:
        raise RustMotionError("Motion compiler output byte budget exceeded.")
    if process.returncode != 0:
        raise RustMotionError("Motion compiler failed.")
    return output[0]


def _response_text(value: Any) -> str:
    if (
        not isinstance(value, str)
        or len(value) > MAX_TEXT_BYTES
        or len(value.encode("utf-8")) > MAX_TEXT_BYTES
    ):
        raise RustMotionError("Motion compiler returned an invalid text value.")
    return value


def _reject_constant(token: str) -> None:
    raise ValueError(token)


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise ValueError("Nonfinite JSON number")
    return value


def _strict_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate JSON key")
        result[key] = value
    return result


def _parse_response(response: bytes) -> CompiledMotion:
    if len(response) > MAX_OUTPUT_BYTES:
        raise RustMotionError("Motion compiler output byte budget exceeded.")
    try:
        result = json.loads(
            response,
            object_pairs_hook=_strict_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
        if (
            not isinstance(result, dict)
            or type(result.get("protocol")) is not int
            or result["protocol"] != PROTOCOL
            or type(result.get("status")) is not str
        ):
            raise ValueError
        status = result["status"]
        if status in {"unsupported", "bounds", "invalid"}:
            if set(result) != {"protocol", "status"}:
                raise ValueError
            if status == "unsupported":
                raise RustMotionUnsupported("Rust motion compiler does not support this motion.")
            raise RustMotionError("Rust motion compiler rejected the request.")
        ok_keys = {"protocol", "status", "cargo_toml", "rust_source", "captions_vtt", "manifest"}
        if status != "ok" or set(result) != ok_keys:
            raise ValueError
        manifest = result["manifest"]
        if not isinstance(manifest, dict):
            raise ValueError
        return CompiledMotion(
            cargo_toml=_response_text(result["cargo_toml"]),
            rust_source=_response_text(result["rust_source"]),
            captions_vtt=_response_text(result["captions_vtt"]),
            manifest=manifest,
        )
    except RustMotionUnsupported:
        raise
    except RustMotionError:
        raise
    except (KeyError, TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustMotionError("Motion compiler returned an invalid response.") from exc


def _canonical_manifest(manifest: dict[str, object]) -> str:
    return json.dumps(manifest, allow_nan=False, separators=(",", ":"), sort_keys=True)


def _validate_compiled(
    spec: MotionSpec,
    snapshot: AnalysisSnapshot,
    compiled: CompiledMotion,
    font_family: str = "Inter",
    *,
    oracle: CompiledMotion | None = None,
) -> None:
    expected = (
        oracle if oracle is not None else _render_templates(spec, snapshot, font_family=font_family)
    )
    if (
        compiled.cargo_toml != expected.cargo_toml
        or compiled.rust_source != expected.rust_source
        or compiled.captions_vtt != expected.captions_vtt
    ):
        raise RustMotionError("Motion compiler templates do not match the authorized scaffold.")
    try:
        received = _canonical_manifest(compiled.manifest)
        authorized = _canonical_manifest(expected.manifest)
    except (TypeError, ValueError) as exc:
        raise RustMotionError("Motion compiler manifest is not a closed JSON object.") from exc
    if received != authorized:
        raise RustMotionError("Motion compiler manifest does not match authorized provenance.")


def compile_motion_native(
    spec: MotionSpec,
    snapshot: AnalysisSnapshot,
    *,
    font_family: str,
    config: MotionCompileConfig,
    _oracle: CompiledMotion | None = None,
) -> CompiledMotion:
    payload = _request_bytes(spec, snapshot, font_family)
    compiled = _parse_response(_invoke(payload, config))
    _validate_compiled(spec, snapshot, compiled, font_family=font_family, oracle=_oracle)
    return compiled


def _log_shadow_status(status: dict[str, object]) -> None:
    logger.info(
        "motion_shadow_compile_status",
        extra={"status": status.get("status"), "identical": status.get("identical")},
    )


def shadow_compile_status(
    spec: MotionSpec,
    snapshot: AnalysisSnapshot,
    *,
    font_family: str,
    config: MotionCompileConfig,
    oracle: CompiledMotion | None = None,
) -> dict[str, object]:
    try:
        if oracle is None:
            oracle = compile_motion_python(spec, snapshot, font_family=font_family)
        native = compile_motion_native(
            spec,
            snapshot,
            font_family=font_family,
            config=config,
            _oracle=oracle,
        )
        identical = (
            native.cargo_toml == oracle.cargo_toml
            and native.rust_source == oracle.rust_source
            and native.captions_vtt == oracle.captions_vtt
            and native.manifest == oracle.manifest
        )
        status: dict[str, object] = {"status": "ok", "identical": identical}
    except (RustMotionError, ValueError, TypeError) as error:
        status = {"status": "failed", "error_kind": type(error).__name__}
    _log_shadow_status(status)
    return status
