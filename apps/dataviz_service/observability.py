
from __future__ import annotations

import threading
import time
from collections.abc import Mapping
from typing import Any

from starlette.types import ASGIApp, Receive, Scope, Send

from apps.dataviz_service.rust_ops_engine import dispatch, result_as, text

HTTP_REQUESTS_TOTAL = "dataviz_http_requests_total"
HTTP_REQUEST_LATENCY_SECONDS = "dataviz_http_request_latency_seconds"

METRICS_PATH = "/metrics"

UNMATCHED_ROUTE = "unmatched"
UNKNOWN_STATUS_CLASS = "unknown"


def status_class(status_code: int) -> str:
    return text("status_class", lambda: f"{status_code // 100}xx", code=status_code)


def _normalize_method(method: str) -> str:
    def normalize() -> str:
        normalized = method.upper()
        return normalized if normalized in {"GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"} else "OTHER"

    return text("method", normalize, method=method)


class MetricsRegistry:

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._metric_types: dict[str, str] = {}
        self._samples: dict[str, dict[tuple[tuple[str, str], ...], float]] = {}

    def inc(
        self, name: str, *, labels: Mapping[str, str] | None = None, value: float = 1.0
    ) -> None:
        if value < 0:
            raise ValueError("counter values must be non-negative")
        with self._lock:
            self._metric_types.setdefault(name, "counter")
            key = tuple(sorted((labels or {}).items()))
            samples = self._samples.setdefault(name, {})
            samples[key] = samples.get(key, 0.0) + value

    def set_gauge(
        self, name: str, value: float, *, labels: Mapping[str, str] | None = None
    ) -> None:
        with self._lock:
            self._metric_types.setdefault(name, "gauge")
            key = tuple(sorted((labels or {}).items()))
            self._samples.setdefault(name, {})[key] = value

    def render(self) -> str:
        with self._lock:
            metrics = [
                (name, kind, tuple(self._samples.get(name, {}).items()))
                for name, kind in self._metric_types.items()
            ]

        def render() -> str:
            return _render_metrics(metrics)

        return dispatch(
            "render_metrics",
            lambda: {"metrics": [
                (name, kind, [(labels, repr(value)) for labels, value in samples])
                for name, kind, samples in metrics
            ]},
            render,
            lambda value: result_as(value, str),
        )


def _render_metrics(
    metrics: list[tuple[str, str, tuple[tuple[tuple[tuple[str, str], ...], float], ...]]],
) -> str:
    lines: list[str] = []
    for name, kind, samples in sorted(metrics):
        if not samples:
            continue
        lines.append(f"# TYPE {name} {kind}")
        for key, value in sorted(samples):
            lines.append(f"{name}{_python_format_labels(key)} {_python_format_value(value)}")
    return "".join(line + "\n" for line in lines)


class HttpMetricsMiddleware:

    def __init__(self, app: ASGIApp, registry: MetricsRegistry) -> None:
        self.app = app
        self.registry = registry

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http" or scope.get("path") == METRICS_PATH:
            await self.app(scope, receive, send)
            return
        method = _normalize_method(str(scope.get("method", "")))
        started = time.perf_counter()
        observed_status: int | None = None

        async def send_capture(message: Mapping[str, Any]) -> None:
            nonlocal observed_status
            if message["type"] == "http.response.start":
                observed_status = int(message["status"])
            await send(message)

        try:
            await self.app(scope, receive, send_capture)
        finally:
            template = getattr(scope.get("route"), "path", UNMATCHED_ROUTE)
            response_class = (
                status_class(observed_status) if observed_status is not None else UNKNOWN_STATUS_CLASS
            )
            self.registry.inc(
                HTTP_REQUESTS_TOTAL,
                labels={"method": method, "route": template, "status_class": response_class},
            )
            latency_labels = {"method": method, "route": template}
            self.registry.inc(
                f"{HTTP_REQUEST_LATENCY_SECONDS}_count", labels=latency_labels
            )
            self.registry.inc(
                f"{HTTP_REQUEST_LATENCY_SECONDS}_sum",
                labels=latency_labels,
                value=time.perf_counter() - started,
            )


def _format_labels(key: tuple[tuple[str, str], ...]) -> str:
    return text("format_labels", lambda: _python_format_labels(key), labels=key)


def _python_format_labels(key: tuple[tuple[str, str], ...]) -> str:
    if not key:
        return ""
    pairs = ",".join(f'{name}="{_python_escape_label_value(value)}"' for name, value in key)
    return "{" + pairs + "}"


def _escape_label_value(value: str) -> str:
    return text("escape_label", lambda: _python_escape_label_value(value), value=value)


def _python_escape_label_value(value: str) -> str:
    return value.replace("\\", "\\\\").replace("\n", "\\n").replace('"', '\\"')


def _format_value(value: float) -> str:
    return dispatch(
        "format_value", lambda: {"value": repr(value)}, lambda: _python_format_value(value),
        lambda result: result_as(result, str),
    )


def _python_format_value(value: float) -> str:
    if value.is_integer() and abs(value) < 2**53:
        return str(int(value))
    return repr(value)
