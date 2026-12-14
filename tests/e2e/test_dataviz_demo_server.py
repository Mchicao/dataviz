
import io
import json
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path

from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)
from scripts.serve_dataviz_demo import Handler, execute_query


def test_demo_script_starts_from_repository_root_and_serves_runtime(tmp_path) -> None:
    payload_path = tmp_path / "payload.json"
    payload = {
        "plan": {"description": "synthetic authorized runtime"},
        "results": {"schema_version": "2.0.0", "visuals": {}},
    }
    payload_path.write_text(json.dumps(payload), encoding="utf-8")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]

    process = subprocess.Popen(
        [
            sys.executable,
            str(Path(__file__).parents[2] / "scripts" / "serve_dataviz_demo.py"),
            "--payload",
            str(payload_path),
            "--port",
            str(port),
        ],
        cwd=Path(__file__).parents[2],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        deadline = time.monotonic() + 5
        while True:
            if process.poll() is not None:
                stderr = process.stderr.read() if process.stderr else ""
                raise AssertionError(f"demo server exited during startup: {stderr}")
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz", timeout=0.2) as response:
                    assert response.status == 200
                    break
            except (urllib.error.URLError, TimeoutError):
                if time.monotonic() >= deadline:
                    raise AssertionError("demo server did not become healthy") from None
                time.sleep(0.05)

        for path, expected in (("/healthz", {"status": "ok"}), ("/readyz", {"status": "ready"})):
            with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=1) as response:
                assert response.status == 200
                assert json.load(response) == expected

        for suffix in ("", "?first_page=true"):
            request = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/versions/tableau-dashboards/runtime{suffix}",
                headers={"Authorization": "Bearer synthetic-read-token"},
            )
            with urllib.request.urlopen(request, timeout=1) as response:
                assert response.status == 200
                assert json.load(response) == payload
    finally:
        process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=2)


def test_demo_query_uses_the_persisted_semantic_measure() -> None:
    category = Expression(kind="field_ref", name="Category")
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="orders",
        entities=[Entity(name="orders", fields=[Field("Category"), Field("Sales")])],
        metrics=[
            Metric(
                name="Sales",
                entity="orders",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="Sales"),),
                ),
            )
        ],
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(category, "Category"),
            SelectItem(Expression(kind="measure_ref", name="Sales"), "Sales"),
        ],
        filters=[Predicate("eq", category, ["Furniture"])],
        group_by=[category],
    )
    context = {
        "semantic_model": model.to_dict(),
        "datasets": {
            "orders": {
                "name": "orders",
                "columns": ["Category", "Sales"],
                "rows": [
                    {"Category": "Furniture", "Sales": 10},
                    {"Category": "Technology", "Sales": 20},
                ],
            }
        },
    }

    assert execute_query(query.to_dict(), context)["rows"] == [
        {"Category": "Furniture", "Sales": 10}
    ]

    class Demo(Handler):
        query_context = context

    page = {**query.to_dict(), "filters": [], "limit": 1, "offset": 0}
    with ThreadingHTTPServer(("127.0.0.1", 0), Demo) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/api/versions/tableau-dashboards/queries"
            body = json.dumps({"queries": [query.to_dict(), None, page, {**page, "offset": 1}]}).encode()
            with urllib.request.urlopen(url, data=body, timeout=5) as response:
                filtered, invalid, first, last = json.load(response)["results"]
        finally:
            server.shutdown()
            thread.join()
    assert filtered["status"] == 200
    assert filtered["dataset"]["rows"] == [{"Category": "Furniture", "Sales": 10}]
    assert invalid == {"status": 400, "error": "INVALID_QUERY"}
    assert first["dataset"]["has_more"] and not last["dataset"]["has_more"]
    assert sorted(row["Sales"] for item in (first, last) for row in item["dataset"]["rows"]) == [10, 20]


def test_demo_cache_disabled_still_evaluates_lazy_body(monkeypatch) -> None:
    handler = object.__new__(Handler)
    sent: list[tuple[int, bytes, str | None]] = []
    handler._send_raw = lambda status, raw, *, cache_status=None: sent.append(
        (status, raw, cache_status)
    )
    monkeypatch.setattr(Handler, "cache_enabled", False)
    monkeypatch.setattr(Handler, "response_cache", {})

    handler._send_cached("query", 200, lambda: {"status": "ok"})

    assert sent == [(200, b'{"status": "ok"}', None)]


def test_demo_post_wires_lazy_producer_for_cache_hits(monkeypatch) -> None:
    handler = object.__new__(Handler)
    handler.path = "/api/versions/tableau-dashboards/query"
    handler.headers = {"Content-Length": "2"}
    sent: list[tuple[int, bytes, str | None]] = []
    handler._send_raw = lambda status, raw, *, cache_status=None: sent.append(
        (status, raw, cache_status)
    )
    handler._send = lambda status, body: sent.append(
        (status, json.dumps(body).encode("utf-8"), None)
    )
    calls = 0

    def fake_execute(_query, _context):
        nonlocal calls
        calls += 1
        return {"rows": [{"value": 1}]}

    monkeypatch.setattr("scripts.serve_dataviz_demo.execute_query", fake_execute)
    monkeypatch.setattr(Handler, "cache_enabled", True)
    monkeypatch.setattr(Handler, "response_cache", {})
    handler.query_context = {}

    handler.rfile = io.BytesIO(b"{}")
    handler.do_POST()
    handler.rfile = io.BytesIO(b"{}")
    handler.do_POST()

    assert calls == 1
    assert [cache_status for _, _, cache_status in sent] == ["MISS", "HIT"]
