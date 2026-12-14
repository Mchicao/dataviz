from __future__ import annotations

import ipaddress
import os
import signal
import subprocess
import sys
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

DEFAULT_TIMEOUT_MS = 10_000
MIN_TIMEOUT_MS = 100
MAX_TIMEOUT_MS = 60_000
DEFAULT_MAX_UPSTREAM_BYTES = 2 * 1024 * 1024
MIN_UPSTREAM_BYTES = 16_384
MAX_UPSTREAM_BYTES = 4 * 1024 * 1024
DEFAULT_HTTP_BIND = "127.0.0.1:8787"
DEFAULT_HTTP_PATH = "/mcp"
DEFAULT_MAX_HTTP_BODY_BYTES = 1_048_576
MIN_HTTP_BODY_BYTES = 1_024
MAX_HTTP_BODY_BYTES = 1_048_576
DEFAULT_MAX_CONCURRENT_REQUESTS = 64
MIN_CONCURRENT_REQUESTS = 1
MAX_CONCURRENT_REQUESTS = 1_024


class RustMCPError(RuntimeError):
    pass


def engine_from_environment(environ: Mapping[str, str] | None = None) -> str:
    env = os.environ if environ is None else environ
    raw = env.get("DATAVIZ_MCP_ENGINE", "python")
    normalized = raw.strip().lower()
    if normalized not in {"python", "rust"}:
        raise ValueError("DATAVIZ_MCP_ENGINE must be python or rust.")
    return normalized


def _validate_service_url(raw: str) -> str:
    trimmed = raw.strip()
    if not trimmed:
        raise ValueError("DATAVIZ_MCP_SERVICE_URL is required.")
    parsed = urlparse(trimmed)
    if parsed.username or parsed.password:
        raise ValueError("DATAVIZ_MCP_SERVICE_URL must not contain credentials.")
    if parsed.query or parsed.fragment:
        raise ValueError("DATAVIZ_MCP_SERVICE_URL must not contain query or fragment.")
    host = (parsed.hostname or "").lower()
    if parsed.scheme == "https":
        if not host:
            raise ValueError("DATAVIZ_MCP_SERVICE_URL must specify a host.")
    elif parsed.scheme == "http":
        if host not in {"127.0.0.1", "localhost", "::1"}:
            raise ValueError(
                "Plain http DATAVIZ_MCP_SERVICE_URL is allowed only for loopback hosts."
            )
    else:
        raise ValueError("DATAVIZ_MCP_SERVICE_URL must use https or loopback http.")
    return trimmed


def _validate_binary_path(binary: Path) -> None:
    if not binary.is_absolute():
        raise RustMCPError("DATAVIZ_MCP_RUST_BINARY must be an absolute path.")
    if not binary.is_file():
        raise RustMCPError("DATAVIZ_MCP_RUST_BINARY is missing.")
    if os.name == "nt" and binary.suffix.lower() != ".exe":
        raise RustMCPError("DATAVIZ_MCP_RUST_BINARY must reference an .exe binary on Windows.")


def _validate_bind_addr(raw: str, *, allow_non_loopback: bool) -> str:
    trimmed = raw.strip()
    if ":" not in trimmed:
        raise RustMCPError("DATAVIZ_MCP_HTTP_BIND must be a valid IP:port socket address.")
    host_part, port_part = trimmed.rsplit(":", 1)
    try:
        port = int(port_part)
    except ValueError as exc:
        raise RustMCPError("DATAVIZ_MCP_HTTP_BIND must be a valid IP:port socket address.") from exc
    if not 0 <= port <= 65_535:
        raise RustMCPError("DATAVIZ_MCP_HTTP_BIND port is out of range.")
    try:
        if host_part.startswith("[") and host_part.endswith("]"):
            ip = ipaddress.IPv6Address(host_part[1:-1])
        else:
            ip = ipaddress.IPv4Address(host_part)
    except ValueError as exc:
        raise RustMCPError("DATAVIZ_MCP_HTTP_BIND must be a valid IP:port socket address.") from exc
    if not allow_non_loopback and not ip.is_loopback:
        raise RustMCPError(
            "DATAVIZ_MCP_HTTP_BIND must use a loopback IP unless DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK=true."
        )
    return trimmed


def _validate_http_path(raw: str) -> str:
    trimmed = raw.strip()
    if not trimmed or len(trimmed) > 256 or not trimmed.startswith("/"):
        raise RustMCPError("DATAVIZ_MCP_HTTP_PATH must be a bounded path starting with '/'.")
    if ".." in trimmed or any(
        ord(ch) <= 0x20 or ord(ch) == 0x7F or ch in "?#\\%" for ch in trimmed
    ):
        raise RustMCPError("DATAVIZ_MCP_HTTP_PATH contains disallowed characters.")
    if len(trimmed) > 1 and trimmed.endswith("/"):
        raise RustMCPError("DATAVIZ_MCP_HTTP_PATH must not have a trailing slash.")
    return trimmed


def _validate_allowed_hosts(hosts: tuple[str, ...]) -> tuple[str, ...]:
    if not hosts:
        raise RustMCPError("DATAVIZ_MCP_ALLOWED_HOSTS must include at least one explicit host.")
    cleaned: list[str] = []
    for raw in hosts:
        host = raw.strip()
        if (
            not host
            or "*" in host
            or "@" in host
            or any(ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in host)
        ):
            raise RustMCPError("DATAVIZ_MCP_ALLOWED_HOSTS entries must be explicit non-wildcard hosts.")
        cleaned.append(host)
    return tuple(cleaned)


def _validate_allowed_origins(origins: tuple[str, ...]) -> tuple[str, ...]:
    cleaned: list[str] = []
    for raw in origins:
        origin = raw.strip()
        if (
            not origin
            or "*" in origin
            or any(ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in origin)
        ):
            raise RustMCPError(
                "DATAVIZ_MCP_ALLOWED_ORIGINS entries must be explicit non-wildcard origins."
            )
        if origin.lower() == "null":
            cleaned.append("null")
            continue
        parsed = urlparse(origin)
        if (
            parsed.scheme not in {"http", "https"}
            or not parsed.hostname
            or parsed.username
            or parsed.password
            or parsed.query
            or parsed.fragment
            or parsed.path not in {"", "/"}
            or origin.endswith("/")
        ):
            raise RustMCPError("DATAVIZ_MCP_ALLOWED_ORIGINS entries must be scheme://host[:port].")
        cleaned.append(origin)
    return tuple(cleaned)


def _split_csv(raw: str, name: str, *, allow_empty: bool) -> tuple[str, ...]:
    trimmed = raw.strip()
    if not trimmed:
        if allow_empty:
            return ()
        raise RustMCPError(f"{name} must not be empty.")
    items: list[str] = []
    for part in trimmed.split(","):
        item = part.strip()
        if not item:
            raise RustMCPError(f"{name} must not contain empty entries.")
        items.append(item)
    return tuple(items)


def _parse_bool(raw: str, name: str) -> bool:
    normalized = raw.strip().lower()
    if normalized in {"", "0", "false"}:
        return False
    if normalized in {"1", "true"}:
        return True
    raise RustMCPError(f"{name} must be true or false.")


@dataclass(frozen=True)
class RustMCPConfig:
    binary: Path
    service_url: str
    oidc_token: str | None = field(default=None, repr=False)
    oidc_token_file: Path | None = None
    timeout_ms: int = DEFAULT_TIMEOUT_MS
    max_upstream_bytes: int = DEFAULT_MAX_UPSTREAM_BYTES

    def __post_init__(self) -> None:
        _validate_binary_path(self.binary)
        _validate_service_url(self.service_url)
        has_token = bool(self.oidc_token and self.oidc_token.strip())
        has_file = self.oidc_token_file is not None
        if has_token == has_file:
            raise RustMCPError(
                "Set exactly one of DATAVIZ_MCP_OIDC_TOKEN or DATAVIZ_MCP_OIDC_TOKEN_FILE."
            )
        if self.oidc_token_file is not None and not self.oidc_token_file.is_file():
            raise RustMCPError("DATAVIZ_MCP_OIDC_TOKEN_FILE must exist and be a regular file.")
        if not MIN_TIMEOUT_MS <= self.timeout_ms <= MAX_TIMEOUT_MS:
            raise RustMCPError("DATAVIZ_MCP_TIMEOUT_MS is out of bounds.")
        if not MIN_UPSTREAM_BYTES <= self.max_upstream_bytes <= MAX_UPSTREAM_BYTES:
            raise RustMCPError("DATAVIZ_MCP_MAX_UPSTREAM_BYTES is out of bounds.")

    @classmethod
    def from_environment(cls, environ: Mapping[str, str] | None = None) -> RustMCPConfig:
        env = os.environ if environ is None else environ
        raw_binary = env.get("DATAVIZ_MCP_RUST_BINARY", "").strip()
        if not raw_binary:
            raise RustMCPError("DATAVIZ_MCP_RUST_BINARY is required when DATAVIZ_MCP_ENGINE=rust.")
        raw_url = env.get("DATAVIZ_MCP_SERVICE_URL", "").strip()
        if not raw_url:
            raise RustMCPError("DATAVIZ_MCP_SERVICE_URL is required when DATAVIZ_MCP_ENGINE=rust.")
        raw_token = env.get("DATAVIZ_MCP_OIDC_TOKEN")
        raw_token_file = env.get("DATAVIZ_MCP_OIDC_TOKEN_FILE", "").strip()
        raw_timeout = env.get("DATAVIZ_MCP_TIMEOUT_MS", "").strip()
        raw_max_bytes = env.get("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", "").strip()
        try:
            timeout_ms = int(raw_timeout) if raw_timeout else DEFAULT_TIMEOUT_MS
            max_upstream_bytes = (
                int(raw_max_bytes) if raw_max_bytes else DEFAULT_MAX_UPSTREAM_BYTES
            )
        except ValueError as exc:
            raise RustMCPError("Numeric Rust MCP environment setting is invalid.") from exc
        return cls(
            binary=Path(raw_binary),
            service_url=_validate_service_url(raw_url),
            oidc_token=raw_token.strip() if raw_token and raw_token.strip() else None,
            oidc_token_file=Path(raw_token_file) if raw_token_file else None,
            timeout_ms=timeout_ms,
            max_upstream_bytes=max_upstream_bytes,
        )


@dataclass(frozen=True)
class RustMCPHttpConfig:
    binary: Path
    service_url: str
    bind_addr: str = DEFAULT_HTTP_BIND
    allow_non_loopback: bool = False
    path: str = DEFAULT_HTTP_PATH
    allowed_hosts: tuple[str, ...] = ()
    allowed_origins: tuple[str, ...] = ()
    timeout_ms: int = DEFAULT_TIMEOUT_MS
    max_upstream_bytes: int = DEFAULT_MAX_UPSTREAM_BYTES
    max_http_body_bytes: int = DEFAULT_MAX_HTTP_BODY_BYTES
    max_concurrent_requests: int = DEFAULT_MAX_CONCURRENT_REQUESTS

    def __post_init__(self) -> None:
        _validate_binary_path(self.binary)
        _validate_service_url(self.service_url)
        clean_bind = _validate_bind_addr(self.bind_addr, allow_non_loopback=self.allow_non_loopback)
        object.__setattr__(self, "bind_addr", clean_bind)
        clean_path = _validate_http_path(self.path)
        object.__setattr__(self, "path", clean_path)
        clean_hosts = _validate_allowed_hosts(self.allowed_hosts)
        object.__setattr__(self, "allowed_hosts", clean_hosts)
        clean_origins = _validate_allowed_origins(self.allowed_origins)
        object.__setattr__(self, "allowed_origins", clean_origins)
        if not MIN_TIMEOUT_MS <= self.timeout_ms <= MAX_TIMEOUT_MS:
            raise RustMCPError("DATAVIZ_MCP_TIMEOUT_MS is out of bounds.")
        if not MIN_UPSTREAM_BYTES <= self.max_upstream_bytes <= MAX_UPSTREAM_BYTES:
            raise RustMCPError("DATAVIZ_MCP_MAX_UPSTREAM_BYTES is out of bounds.")
        if not MIN_HTTP_BODY_BYTES <= self.max_http_body_bytes <= MAX_HTTP_BODY_BYTES:
            raise RustMCPError("DATAVIZ_MCP_MAX_HTTP_BODY_BYTES is out of bounds.")
        if not MIN_CONCURRENT_REQUESTS <= self.max_concurrent_requests <= MAX_CONCURRENT_REQUESTS:
            raise RustMCPError("DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS is out of bounds.")

    @classmethod
    def from_environment(cls, environ: Mapping[str, str] | None = None) -> RustMCPHttpConfig:
        env = os.environ if environ is None else environ
        if env.get("DATAVIZ_MCP_OIDC_TOKEN", "").strip() or env.get(
            "DATAVIZ_MCP_OIDC_TOKEN_FILE", ""
        ).strip():
            raise RustMCPError(
                "Static OIDC token environment variables are forbidden in --http mode."
            )
        raw_binary = env.get("DATAVIZ_MCP_RUST_BINARY", "").strip()
        if not raw_binary:
            raise RustMCPError("DATAVIZ_MCP_RUST_BINARY is required when DATAVIZ_MCP_ENGINE=rust.")
        raw_url = env.get("DATAVIZ_MCP_SERVICE_URL", "").strip()
        if not raw_url:
            raise RustMCPError("DATAVIZ_MCP_SERVICE_URL is required when DATAVIZ_MCP_ENGINE=rust.")
        raw_hosts = env.get("DATAVIZ_MCP_ALLOWED_HOSTS", "")
        allowed_hosts = _split_csv(raw_hosts, "DATAVIZ_MCP_ALLOWED_HOSTS", allow_empty=False)
        raw_origins = env.get("DATAVIZ_MCP_ALLOWED_ORIGINS", "")
        allowed_origins = _split_csv(raw_origins, "DATAVIZ_MCP_ALLOWED_ORIGINS", allow_empty=True)
        bind_addr = env.get("DATAVIZ_MCP_HTTP_BIND", "").strip() or DEFAULT_HTTP_BIND
        allow_non_loopback = _parse_bool(
            env.get("DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK", ""),
            "DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK",
        )
        path = env.get("DATAVIZ_MCP_HTTP_PATH", "").strip() or DEFAULT_HTTP_PATH
        raw_timeout = env.get("DATAVIZ_MCP_TIMEOUT_MS", "").strip()
        raw_max_bytes = env.get("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", "").strip()
        raw_max_body = env.get("DATAVIZ_MCP_MAX_HTTP_BODY_BYTES", "").strip()
        raw_max_conc = env.get("DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS", "").strip()
        try:
            timeout_ms = int(raw_timeout) if raw_timeout else DEFAULT_TIMEOUT_MS
            max_upstream_bytes = (
                int(raw_max_bytes) if raw_max_bytes else DEFAULT_MAX_UPSTREAM_BYTES
            )
            max_http_body_bytes = (
                int(raw_max_body) if raw_max_body else DEFAULT_MAX_HTTP_BODY_BYTES
            )
            max_concurrent_requests = (
                int(raw_max_conc) if raw_max_conc else DEFAULT_MAX_CONCURRENT_REQUESTS
            )
        except ValueError as exc:
            raise RustMCPError("Numeric Rust MCP environment setting is invalid.") from exc
        return cls(
            binary=Path(raw_binary),
            service_url=_validate_service_url(raw_url),
            bind_addr=bind_addr,
            allow_non_loopback=allow_non_loopback,
            path=path,
            allowed_hosts=allowed_hosts,
            allowed_origins=allowed_origins,
            timeout_ms=timeout_ms,
            max_upstream_bytes=max_upstream_bytes,
            max_http_body_bytes=max_http_body_bytes,
            max_concurrent_requests=max_concurrent_requests,
        )


def build_subprocess_env(
    config: RustMCPConfig, *, base_environ: Mapping[str, str] | None = None
) -> dict[str, str]:
    source = os.environ if base_environ is None else base_environ
    env = {
        key: source[key]
        for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
        if key in source
    }
    env["DATAVIZ_MCP_SERVICE_URL"] = config.service_url
    env["DATAVIZ_MCP_TIMEOUT_MS"] = str(config.timeout_ms)
    env["DATAVIZ_MCP_MAX_UPSTREAM_BYTES"] = str(config.max_upstream_bytes)
    if config.oidc_token is not None:
        env["DATAVIZ_MCP_OIDC_TOKEN"] = config.oidc_token
    elif config.oidc_token_file is not None:
        env["DATAVIZ_MCP_OIDC_TOKEN_FILE"] = str(config.oidc_token_file)
    return env


def build_http_subprocess_env(
    config: RustMCPHttpConfig, *, base_environ: Mapping[str, str] | None = None
) -> dict[str, str]:
    source = os.environ if base_environ is None else base_environ
    env = {
        key: source[key]
        for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
        if key in source
    }
    env["DATAVIZ_MCP_SERVICE_URL"] = config.service_url
    env["DATAVIZ_MCP_HTTP_BIND"] = config.bind_addr
    env["DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK"] = (
        "true" if config.allow_non_loopback else "false"
    )
    env["DATAVIZ_MCP_HTTP_PATH"] = config.path
    env["DATAVIZ_MCP_ALLOWED_HOSTS"] = ",".join(config.allowed_hosts)
    if config.allowed_origins:
        env["DATAVIZ_MCP_ALLOWED_ORIGINS"] = ",".join(config.allowed_origins)
    env["DATAVIZ_MCP_TIMEOUT_MS"] = str(config.timeout_ms)
    env["DATAVIZ_MCP_MAX_UPSTREAM_BYTES"] = str(config.max_upstream_bytes)
    env["DATAVIZ_MCP_MAX_HTTP_BODY_BYTES"] = str(config.max_http_body_bytes)
    env["DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS"] = str(config.max_concurrent_requests)
    return env


def launch_stdio(config: RustMCPConfig) -> int:
    env = build_subprocess_env(config)
    try:
        completed = subprocess.run(
            [str(config.binary), "--service"],
            stdin=sys.stdin.buffer,
            stdout=sys.stdout.buffer,
            stderr=sys.stderr.buffer,
            env=env,
            shell=False,
            check=False,
        )
    except OSError as exc:
        raise RustMCPError("Rust MCP binary could not start.") from exc
    return completed.returncode


def launch_from_environment(environ: Mapping[str, str] | None = None) -> int:
    config = RustMCPConfig.from_environment(environ)
    return launch_stdio(config)


def launch_http(config: RustMCPHttpConfig) -> int:
    env = build_http_subprocess_env(config)
    try:
        proc = subprocess.Popen(
            [str(config.binary), "--http"],
            stdin=subprocess.DEVNULL,
            stdout=sys.stdout.buffer,
            stderr=sys.stderr.buffer,
            env=env,
            shell=False,
        )
    except OSError as exc:
        raise RustMCPError("Rust MCP binary could not start.") from exc

    previous_handlers: dict[int, Any] = {}

    def _forward_signal(signum: int, _frame: object) -> None:
        if proc.poll() is None:
            proc.terminate()

    for sig_name in ("SIGINT", "SIGTERM"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                previous_handlers[sig] = signal.getsignal(sig)
                signal.signal(sig, _forward_signal)
            except ValueError:
                pass

    try:
        return proc.wait()
    finally:
        for sig, handler in previous_handlers.items():
            try:
                signal.signal(sig, handler)
            except ValueError:
                pass
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def launch_http_from_environment(environ: Mapping[str, str] | None = None) -> int:
    config = RustMCPHttpConfig.from_environment(environ)
    return launch_http(config)


__all__ = [
    "RustMCPConfig",
    "RustMCPError",
    "RustMCPHttpConfig",
    "build_http_subprocess_env",
    "build_subprocess_env",
    "engine_from_environment",
    "launch_from_environment",
    "launch_http",
    "launch_http_from_environment",
    "launch_stdio",
]
