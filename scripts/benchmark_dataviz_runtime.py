
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import platform
import socket
import statistics
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, TypedDict
from urllib.parse import urlsplit


class RequestResult(TypedDict):
    row_count: int
    response_bytes: int
    cache_status: str | None


class CdpError(RuntimeError):
    pass


def _unavailable(reason: str) -> dict[str, Any]:
    return {"status": "unavailable", "reason": reason}


class _CdpClient:

    def __init__(self, websocket_url: str, timeout: float) -> None:
        parts = urlsplit(websocket_url)
        if parts.scheme not in {"ws", "wss"} or not parts.hostname:
            raise CdpError("invalid CDP websocket URL")
        if parts.scheme == "wss":
            raise CdpError("wss CDP endpoints are not supported by stdlib instrumentation")
        self._socket = socket.create_connection((parts.hostname, parts.port or 80), timeout=timeout)
        self._socket.settimeout(timeout)
        self._next_id = 0
        self._events: list[dict[str, Any]] = []
        self._handshake(parts)

    def _handshake(self, parts: Any) -> None:
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        path = parts.path or "/"
        if parts.query:
            path += f"?{parts.query}"
        host = parts.netloc
        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self._socket.sendall(request.encode("ascii"))
        response = self._read_until(b"\r\n\r\n").decode("latin1")
        accept = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
        ).decode("ascii")
        if " 101 " not in response or f"Sec-WebSocket-Accept: {accept}" not in response:
            raise CdpError("CDP websocket handshake failed")

    def _read_until(self, marker: bytes) -> bytes:
        data = b""
        while marker not in data:
            chunk = self._socket.recv(4096)
            if not chunk:
                raise CdpError("CDP websocket closed during handshake")
            data += chunk
        return data

    def _read_exact(self, size: int) -> bytes:
        data = bytearray()
        while len(data) < size:
            chunk = self._socket.recv(size - len(data))
            if not chunk:
                raise CdpError("CDP websocket closed")
            data.extend(chunk)
        return bytes(data)

    def _receive(self) -> dict[str, Any]:
        first, second = self._read_exact(2)
        opcode = first & 0x0F
        if first & 0x80 == 0:
            raise CdpError("fragmented CDP websocket frames are unsupported")
        length = second & 0x7F
        if length == 126:
            length = int.from_bytes(self._read_exact(2), "big")
        elif length == 127:
            length = int.from_bytes(self._read_exact(8), "big")
        mask = self._read_exact(4) if second & 0x80 else None
        payload = bytearray(self._read_exact(length))
        if mask:
            for index in range(length):
                payload[index] ^= mask[index % 4]
        if opcode == 0x8:
            raise CdpError("CDP websocket closed")
        if opcode == 0x9:
            self._send_frame(bytes(payload), opcode=0xA)
            return self._receive()
        if opcode != 0x1:
            return self._receive()
        message = json.loads(payload.decode("utf-8"))
        if not isinstance(message, dict):
            raise CdpError("invalid CDP message")
        return message

    def _send_frame(self, payload: bytes, opcode: int = 0x1) -> None:
        mask = os.urandom(4)
        length = len(payload)
        if length < 126:
            header = bytes([0x80 | opcode, 0x80 | length])
        elif length <= 0xFFFF:
            header = bytes([0x80 | opcode, 0x80 | 126]) + length.to_bytes(2, "big")
        else:
            header = bytes([0x80 | opcode, 0x80 | 127]) + length.to_bytes(8, "big")
        masked = bytes(value ^ mask[index % 4] for index, value in enumerate(payload))
        self._socket.sendall(header + mask + masked)

    def command(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self._next_id += 1
        message_id = self._next_id
        message: dict[str, Any] = {"id": message_id, "method": method}
        if params:
            message["params"] = params
        self._send_frame(json.dumps(message).encode("utf-8"))
        while True:
            response = self._receive()
            if "id" not in response:
                self._events.append(response)
                continue
            if response.get("id") != message_id:
                continue
            if "error" in response:
                raise CdpError(f"CDP command failed: {method}")
            result = response.get("result", {})
            return result if isinstance(result, dict) else {}

    def wait_for_event(self, method: str, timeout: float) -> list[dict[str, Any]]:
        deadline = time.monotonic() + timeout
        events = self._events
        self._events = []
        while True:
            for event in events:
                if event.get("method") == method:
                    return events
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return events
            self._socket.settimeout(remaining)
            try:
                event = self._receive()
            except TimeoutError:
                return events
            if "id" not in event:
                events.append(event)

    def close(self) -> None:
        self._socket.close()


def percentile(values: list[float], percent: float) -> float:

    ordered = sorted(values)
    position = (len(ordered) - 1) * percent
    lower = int(position)
    upper = min(lower + 1, len(ordered) - 1)
    return ordered[lower] + (ordered[upper] - ordered[lower]) * (position - lower)


def timing_summary(durations: list[float]) -> dict[str, float | int]:

    return {
        "sample_count": len(durations),
        "p50_ms": round(statistics.median(durations), 3),
        "p95_ms": round(percentile(durations, 0.95), 3),
        "max_ms": round(max(durations), 3),
    }


def _post(endpoint: str, query: dict[str, Any], cache_header: str) -> RequestResult:
    request = urllib.request.Request(
        endpoint,
        data=json.dumps(query).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        raw = response.read()
        payload = json.loads(raw)
        cache_status = response.headers.get(cache_header)
    return {
        "row_count": len(payload.get("rows", [])),
        "response_bytes": len(raw),
        "cache_status": cache_status,
    }


def _get(endpoint: str) -> int:
    request = urllib.request.Request(endpoint, method="GET")
    with urllib.request.urlopen(request, timeout=30) as response:
        return len(response.read())


def _runtime_endpoint(query_endpoint: str) -> str | None:
    marker = "/query"
    if not query_endpoint.rstrip("/").endswith(marker):
        return None
    return query_endpoint.rstrip("/")[: -len(marker)] + "/runtime"


def _cache_metric(states: list[str | None], header: str) -> dict[str, Any]:
    observed = [state.strip().upper() for state in states if state]
    hits = sum(state in {"HIT", "TRUE", "1"} for state in observed)
    misses = sum(state in {"MISS", "FALSE", "0"} for state in observed)
    if not observed or hits + misses != len(observed):
        return {
            "status": "unavailable",
            "reason": f"no recognized {header} response header was observed",
        }
    return {
        "status": "measured",
        "header": header,
        "samples": len(observed),
        "hits": hits,
        "misses": misses,
        "hit_rate": round(hits / len(observed), 3),
    }


def _cache_metric_from_cdp(events: list[dict[str, Any]], endpoints: set[str]) -> dict[str, Any]:
    request_urls: dict[str, str] = {}
    served_from_cache: set[str] = set()
    states: list[str] = []
    for event in events:
        params = event.get("params")
        if not isinstance(params, dict):
            continue
        request_id = params.get("requestId")
        if not isinstance(request_id, str):
            request_id = ""
        request = params.get("request")
        if (
            event.get("method") == "Network.requestWillBeSent"
            and isinstance(request, dict)
            and isinstance(request.get("url"), str)
            and request_id
        ):
            request_urls[request_id] = request["url"]
        if event.get("method") == "Network.requestServedFromCache" and request_id:
            served_from_cache.add(request_id)
            continue
        response = params.get("response")
        if not isinstance(response, dict):
            continue
        response_url = response.get("url") or request_urls.get(request_id)
        if response_url not in endpoints:
            continue
        if request_id in served_from_cache:
            states.append("HIT")
            continue
        cache_fields = ("fromDiskCache", "fromServiceWorker", "fromPrefetchCache")
        if any(response.get(field) is True for field in cache_fields):
            states.append("HIT")
        elif all(field in response for field in cache_fields):
            states.append("MISS")
    if not states:
        return _unavailable("CDP Network exposed no explicit cache signal for the runtime")
    return {
        "status": "measured",
        "source": "Chrome DevTools Protocol Network",
        "samples": len(states),
        "hits": states.count("HIT"),
        "misses": states.count("MISS"),
        "hit_rate": round(states.count("HIT") / len(states), 3),
    }


def _browser_page_websocket_url(cdp_url: str, page_url: str | None) -> str:
    if cdp_url.startswith(("ws://", "wss://")):
        return cdp_url
    endpoint = cdp_url.rstrip("/") + "/json/list"
    with urllib.request.urlopen(endpoint, timeout=5) as response:
        pages = json.load(response)
    if not isinstance(pages, list):
        raise CdpError("CDP page list is invalid")
    candidates = [
        page
        for page in pages
        if isinstance(page, dict)
        and page.get("type") == "page"
        and isinstance(page.get("webSocketDebuggerUrl"), str)
    ]
    if page_url:
        candidates = [page for page in candidates if page.get("url") == page_url]
    if len(candidates) != 1:
        raise CdpError("CDP page selection is ambiguous or unavailable")
    return str(candidates[0]["webSocketDebuggerUrl"])


def _browser_metrics(
    cdp_url: str | None,
    page_url: str | None,
    query_endpoint: str,
    reload_page: bool,
    timeout: float,
) -> dict[str, dict[str, Any]]:
    unavailable = _unavailable(
        "browser CDP endpoint was not configured; local browser metrics were not exposed"
    )
    if not cdp_url:
        return {name: unavailable.copy() for name in ("render", "dom", "cpu", "heap", "cache")}
    client: _CdpClient | None = None
    try:
        websocket_url = _browser_page_websocket_url(cdp_url, page_url)
        client = _CdpClient(websocket_url, timeout)
        client.command("Performance.enable")
        events: list[dict[str, Any]] = []
        if reload_page:
            client.command("Network.enable")
            client.command("Page.enable")
            client.command("Page.reload", {"ignoreCache": False})
            events = client.wait_for_event("Page.loadEventFired", timeout)
        metrics = client.command("Performance.getMetrics").get("metrics", [])
        if not isinstance(metrics, list):
            raise CdpError("CDP Performance metrics list is invalid")
        metric_values = {
            item.get("name"): item.get("value")
            for item in metrics
            if isinstance(item, dict) and isinstance(item.get("name"), str)
        }
        query_literal = json.dumps(query_endpoint)
        runtime_literal = json.dumps(_runtime_endpoint(query_endpoint))
        expression = f"""
        (() => {{
          const paints = performance.getEntriesByType('paint').map((entry) => ({{
            name: entry.name,
            startTime: entry.startTime,
          }}));
          const resources = performance.getEntriesByType('resource')
            .filter((entry) => entry.name === {query_literal} || entry.name === {runtime_literal})
            .map((entry) => ({{name: entry.name, transferSize: entry.transferSize}}));
          return {{
            paints,
            domNodes: document.querySelectorAll('*').length,
            resources,
          }};
        }})()
        """
        evaluated = client.command(
            "Runtime.evaluate", {"expression": expression, "returnByValue": True}
        )
        value = evaluated.get("result", {}).get("value", {})
        if not isinstance(value, dict):
            raise CdpError("browser metric evaluation returned no object")
        paints = [paint for paint in value.get("paints", []) if isinstance(paint, dict)]
        render = (
            {
                "status": "measured",
                "source": "PerformancePaintTiming",
                "entries": paints,
                "first_paint_ms": round(
                    min(
                        float(entry["startTime"])
                        for entry in paints
                        if entry.get("name") == "first-paint"
                    ),
                    3,
                )
                if any(entry.get("name") == "first-paint" for entry in paints)
                else None,
                "first_contentful_paint_ms": round(
                    min(
                        float(entry["startTime"])
                        for entry in paints
                        if entry.get("name") == "first-contentful-paint"
                    ),
                    3,
                )
                if any(entry.get("name") == "first-contentful-paint" for entry in paints)
                else None,
            }
            if isinstance(paints, list) and paints
            else _unavailable("Performance Paint Timing exposed no paint entries")
        )
        dom_nodes = value.get("domNodes")
        dom = (
            {"status": "measured", "source": "Runtime.evaluate", "node_count": dom_nodes}
            if isinstance(dom_nodes, int)
            else _unavailable("Runtime.evaluate exposed no DOM node count")
        )
        cpu_fields = {
            name: metric_values[name]
            for name in ("TaskDuration", "ScriptDuration")
            if isinstance(metric_values.get(name), (int, float))
        }
        cpu = (
            {"status": "measured", "source": "CDP Performance.getMetrics", **cpu_fields}
            if cpu_fields
            else _unavailable("CDP Performance exposed no CPU duration metric")
        )
        heap_fields = {
            name: metric_values[name]
            for name in ("JSHeapUsedSize", "JSHeapTotalSize")
            if isinstance(metric_values.get(name), (int, float))
        }
        heap = (
            {"status": "measured", "source": "CDP Performance.getMetrics", **heap_fields}
            if heap_fields
            else _unavailable("CDP Performance exposed no JavaScript heap metric")
        )
        cache = _cache_metric_from_cdp(
            events,
            {
                endpoint
                for endpoint in (query_endpoint, _runtime_endpoint(query_endpoint))
                if endpoint
            },
        )
        return {"render": render, "dom": dom, "cpu": cpu, "heap": heap, "cache": cache}
    except (
        CdpError,
        OSError,
        TimeoutError,
        urllib.error.URLError,
        ValueError,
        json.JSONDecodeError,
    ) as exc:
        reason = f"browser CDP instrumentation unavailable: {type(exc).__name__}"
        return {name: _unavailable(reason) for name in ("render", "dom", "cpu", "heap", "cache")}
    finally:
        if client:
            client.close()


def _timed_post(
    endpoint: str, query: dict[str, Any], cache_header: str
) -> tuple[float, RequestResult]:
    started = time.perf_counter()
    result = _post(endpoint, query, cache_header)
    return (time.perf_counter() - started) * 1000, result


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--payload", type=Path, required=True)
    parser.add_argument("--endpoint", required=True)
    parser.add_argument("--visual", default="Ship cost per Segment")
    parser.add_argument("--iterations", type=int, default=20)
    parser.add_argument("--load-iterations", type=int, default=3)
    parser.add_argument("--concurrency", type=int, default=4)
    parser.add_argument("--cache-header", default="X-Cache")
    parser.add_argument("--dataset-label", default="unspecified")
    parser.add_argument(
        "--browser-cdp-url",
        help="optional local Chrome DevTools HTTP or WebSocket endpoint",
    )
    parser.add_argument("--browser-page-url", help="exact page URL to select from CDP")
    parser.add_argument(
        "--browser-reload",
        action="store_true",
        help="reload the selected local page to collect explicit Network cache signals",
    )
    parser.add_argument("--browser-timeout", type=float, default=10.0)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.iterations < 1 or args.load_iterations < 1 or args.concurrency < 1:
        parser.error("iterations, load-iterations, and concurrency must be positive")

    payload = json.loads(args.payload.read_text(encoding="utf-8"))
    visual = next(
        (
            item
            for item in payload["plan"]["visuals"]
            if item.get("title") == args.visual or item.get("name", "").endswith(args.visual)
        ),
        None,
    )
    if not visual or not visual.get("query"):
        parser.error(f"visual with executable query not found: {args.visual}")
    query = visual["query"]

    _post(args.endpoint, query, args.cache_header)
    query_durations: list[float] = []
    query_results: list[RequestResult] = []
    for _ in range(args.iterations):
        duration, result = _timed_post(args.endpoint, query, args.cache_header)
        query_durations.append(duration)
        query_results.append(result)

    runtime_endpoint = _runtime_endpoint(args.endpoint)
    load_durations: list[float] = []
    load_sizes: list[int] = []
    load_error: str | None = None
    if runtime_endpoint:
        for _ in range(args.load_iterations):
            started = time.perf_counter()
            try:
                load_sizes.append(_get(runtime_endpoint))
            except (OSError, urllib.error.URLError) as exc:
                load_error = f"runtime endpoint unavailable: {exc}"
                break
            load_durations.append((time.perf_counter() - started) * 1000)
    else:
        load_error = "query endpoint does not have the /query suffix needed to derive /runtime"

    concurrent_durations: list[float] = []
    concurrent_results: list[RequestResult] = []
    concurrent_wall_ms: float | None = None
    if args.concurrency > 1:
        started = time.perf_counter()
        with ThreadPoolExecutor(max_workers=args.concurrency) as executor:
            futures = [
                executor.submit(_timed_post, args.endpoint, query, args.cache_header)
                for _ in range(args.iterations)
            ]
            for future in futures:
                duration, result = future.result()
                concurrent_durations.append(duration)
                concurrent_results.append(result)
        concurrent_wall_ms = (time.perf_counter() - started) * 1000

    query_summary = timing_summary(query_durations)
    query_cache = _cache_metric(
        [result["cache_status"] for result in query_results], args.cache_header
    )
    browser_metrics = _browser_metrics(
        args.browser_cdp_url,
        args.browser_page_url,
        args.endpoint,
        args.browser_reload,
        args.browser_timeout,
    )
    metrics: dict[str, dict[str, Any]] = {
        "load": (
            {"status": "measured", **timing_summary(load_durations), "response_bytes": load_sizes}
            if load_durations
            else {"status": "unavailable", "reason": load_error or "no load samples captured"}
        ),
        "query": {
            "status": "measured",
            **query_summary,
            "row_counts": sorted({r["row_count"] for r in query_results}),
        },
        "render": browser_metrics["render"],
        "dom": browser_metrics["dom"],
        "cpu": browser_metrics["cpu"],
        "heap": browser_metrics["heap"],
        "cache": (query_cache if query_cache["status"] == "measured" else browser_metrics["cache"]),
        "concurrency": (
            {
                "status": "measured",
                **timing_summary(concurrent_durations),
                "max_concurrency": args.concurrency,
                "wall_ms": round(concurrent_wall_ms or 0, 3),
                "throughput_requests_per_second": round(
                    len(concurrent_durations) / ((concurrent_wall_ms or 1) / 1000), 3
                ),
            }
            if concurrent_durations
            else {"status": "not_evaluated", "reason": "concurrency is set to 1"}
        ),
        "size": {
            "status": "measured",
            "payload_bytes": args.payload.stat().st_size,
            "query_response_bytes": sorted({r["response_bytes"] for r in query_results}),
        },
    }
    report = {
        "schema_version": "1.1.0",
        "captured_at": datetime.now(UTC).isoformat(),
        "endpoint": args.endpoint,
        "visual": args.visual,
        "dataset_label": args.dataset_label,
        "iterations": args.iterations,
        "p50_ms": query_summary["p50_ms"],
        "p95_ms": query_summary["p95_ms"],
        "max_ms": query_summary["max_ms"],
        "row_counts": sorted({r["row_count"] for r in query_results}),
        "budget_p95_ms": 750,
        "budget_passed": query_summary["p95_ms"] < 750,
        "environment": {"platform": platform.platform(), "python": platform.python_version()},
        "metrics": metrics,
        "not_measured": [
            name for name, metric in metrics.items() if metric["status"] != "measured"
        ],
        "claim_boundary": (
            "local HTTP runtime and optional local browser DevTools evidence only; no production claim"
        ),
        "browser_instrumentation": {
            "status": "requested" if args.browser_cdp_url else "not_requested",
            "reload_requested": args.browser_reload,
            "source": "Chrome DevTools Protocol and browser Performance APIs",
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, sort_keys=True), encoding="utf-8")
    print(json.dumps(report, indent=2, sort_keys=True))

if __name__ == "__main__":
    main()
