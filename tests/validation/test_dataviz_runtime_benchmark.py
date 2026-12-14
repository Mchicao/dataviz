from scripts.benchmark_dataviz_runtime import (
    _browser_metrics,
    _cache_metric,
    _cache_metric_from_cdp,
    timing_summary,
)


def test_timing_summary_keeps_runtime_baseline_fields() -> None:
    assert timing_summary([1.0, 2.0, 3.0, 4.0, 5.0]) == {
        "sample_count": 5,
        "p50_ms": 3.0,
        "p95_ms": 4.8,
        "max_ms": 5.0,
    }


def test_cache_metric_distinguishes_unavailable_from_measured() -> None:
    assert _cache_metric([None, None], "X-Cache")["status"] == "unavailable"
    measured = _cache_metric(["MISS", "HIT", "HIT"], "X-Cache")
    assert measured["status"] == "measured"
    assert measured["hit_rate"] == 0.667


def test_cdp_cache_metric_requires_explicit_network_signal() -> None:
    endpoint = "http://127.0.0.1:8765/api/versions/demo/runtime"
    events = [
        {
            "method": "Network.requestWillBeSent",
            "params": {"requestId": "1", "request": {"url": endpoint}},
        },
        {"method": "Network.requestServedFromCache", "params": {"requestId": "1"}},
        {
            "method": "Network.responseReceived",
            "params": {
                "requestId": "1",
                "response": {"url": endpoint, "fromDiskCache": False},
            },
        },
    ]
    measured = _cache_metric_from_cdp(events, {endpoint})
    assert measured["status"] == "measured"
    assert measured["hits"] == 1
    assert _cache_metric_from_cdp([], {endpoint})["status"] == "unavailable"


def test_browser_metrics_stay_unavailable_without_local_cdp() -> None:
    metrics = _browser_metrics(None, None, "http://127.0.0.1:8765/query", False, 1.0)
    assert set(metrics) == {"render", "dom", "cpu", "heap", "cache"}
    assert all(metric["status"] == "unavailable" for metric in metrics.values())


def test_browser_metrics_reads_runtime_evaluate_value(monkeypatch) -> None:
    class FakeClient:
        def __init__(self, _websocket_url: str, _timeout: float) -> None:
            self.events = []

        def command(self, method: str, _params=None):
            if method == "Performance.getMetrics":
                return {"metrics": [{"name": "TaskDuration", "value": 0.2}]}
            if method == "Runtime.evaluate":
                return {
                    "result": {
                        "value": {
                            "paints": [{"name": "first-paint", "startTime": 12.5}],
                            "domNodes": 42,
                            "resources": [],
                        }
                    }
                }
            return {}

        def wait_for_event(self, _method: str, _timeout: float):
            return self.events

        def close(self) -> None:
            return None

    monkeypatch.setattr(
        "scripts.benchmark_dataviz_runtime._browser_page_websocket_url",
        lambda _cdp_url, _page_url: "ws://127.0.0.1:9223/devtools/page/test",
    )
    monkeypatch.setattr("scripts.benchmark_dataviz_runtime._CdpClient", FakeClient)

    metrics = _browser_metrics(
        "http://127.0.0.1:9223",
        "http://127.0.0.1:5173",
        "http://127.0.0.1:8765/query",
        False,
        1.0,
    )

    assert metrics["render"]["status"] == "measured"
    assert metrics["dom"] == {
        "status": "measured",
        "source": "Runtime.evaluate",
        "node_count": 42,
    }
