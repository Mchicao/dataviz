import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Thread
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from apps.dataviz_service.api import create_server, route
from apps.dataviz_service.jobs import JobStatus, JobStore
from apps.dataviz_service.worker import process_next


def _store(tmp_path: Path) -> JobStore:
    store = JobStore(tmp_path / "jobs.sqlite3")
    store.initialize()
    return store


def _source(tmp_path: Path) -> Path:
    source = tmp_path / "demo.twb"
    source.write_text("<workbook />", encoding="utf-8")
    return source


def test_job_lifecycle_is_durable(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output", "demo")

    finished = process_next(store, runner=lambda job: 0)

    assert queued.status is JobStatus.QUEUED
    assert finished is not None
    assert finished.status is JobStatus.SUCCEEDED
    assert JobStore(store.database).get(queued.id) == finished


def test_failed_worker_persists_sanitized_error(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")

    finished = process_next(store, runner=lambda job: 7)

    assert finished is not None
    assert finished.status is JobStatus.FAILED
    assert finished.error == "migrate.py terminó con código 7"
    assert finished.lease_id is not None
    with pytest.raises(ValueError, match="lease inválido"):
        store.succeed(queued.id, finished.lease_id)


def test_api_is_read_only_and_reports_readiness(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")

    assert route("GET", "/healthz", store) == (200, {"status": "ok"})
    assert route("GET", "/readyz", store) == (200, {"status": "ready"})
    status, payload = route("GET", f"/jobs/{queued.id}", store)
    assert status == 200
    assert payload["status"] == "queued"
    assert route("POST", "/jobs", store)[0] == 405


def test_readiness_requires_initialized_schema(tmp_path: Path) -> None:
    store = JobStore(tmp_path / "missing-schema.sqlite3")

    assert store.ready() is False


def test_concurrent_workers_claim_a_job_only_once(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")

    with ThreadPoolExecutor(max_workers=2) as pool:
        claims = list(pool.map(lambda _: JobStore(store.database).claim_next(), range(2)))

    assert sum(job is not None for job in claims) == 1
    running = store.get(queued.id)
    assert running is not None
    assert running.status is JobStatus.RUNNING


def test_interrupted_worker_does_not_leave_running_job(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")

    def interrupt(_job: object) -> int:
        raise KeyboardInterrupt

    with pytest.raises(KeyboardInterrupt):
        process_next(store, runner=interrupt)

    interrupted = store.get(queued.id)
    assert interrupted is not None
    assert interrupted.status is JobStatus.FAILED
    assert interrupted.error == "worker_interrupted"


def test_api_hides_internal_failure_detail(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")
    running = store.claim_next()
    assert running is not None
    assert running.lease_id is not None
    store.fail(queued.id, running.lease_id, r"falló C:\clientes\secreto\ventas.twbx")

    status, payload = route("GET", f"/jobs/{queued.id}", store)

    assert status == 200
    assert payload["error"] == "migration_failed"
    assert "clientes" not in json.dumps(payload)


def test_http_server_is_loopback_get_only_and_closes(tmp_path: Path) -> None:
    server = create_server(_store(tmp_path), 0)
    host = str(server.server_address[0])
    port = int(server.server_address[1])
    thread = Thread(target=server.serve_forever)
    thread.start()
    try:
        assert host == "127.0.0.1"
        request = Request(f"http://{host}:{port}/jobs", method="PUT")
        with pytest.raises(HTTPError) as captured:
            urlopen(request, timeout=2)
        assert captured.value.code == 405
        assert captured.value.headers["Allow"] == "GET"
        assert json.load(captured.value) == {"error": "method_not_allowed"}
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)

    assert thread.is_alive() is False


def test_heartbeat_renews_only_the_active_lease(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")
    running = store.claim_next(lease_seconds=30)

    assert running is not None
    assert running.lease_id is not None
    assert running.lease_expires_at is not None
    renewed = store.heartbeat(running.id, running.lease_id, lease_seconds=60)
    assert renewed.heartbeat_at is not None
    assert renewed.lease_expires_at is not None
    assert renewed.lease_expires_at > running.lease_expires_at
    with pytest.raises(ValueError, match="lease inválido"):
        store.heartbeat(queued.id, "lease-obsoleto", lease_seconds=60)
    with pytest.raises(ValueError, match="lease inválido"):
        store.succeed(queued.id, "lease-obsoleto")


def test_expired_lease_requires_explicit_recovery(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")
    running = store.claim_next(lease_seconds=30)
    assert running is not None
    assert store.claim_next() is None

    recovered = store.recover_expired(now="9999-01-01T00:00:00+00:00")

    assert recovered == 1
    retry = store.get(queued.id)
    assert retry is not None
    assert retry.status is JobStatus.QUEUED
    assert retry.lease_id is None
    assert retry.lease_expires_at is None
    assert retry.started_at is None


def test_initialize_upgrades_existing_job_database(tmp_path: Path) -> None:
    database = tmp_path / "jobs.sqlite3"
    with sqlite3.connect(database) as connection:
        connection.execute(
            """
            CREATE TABLE migration_jobs (
                id TEXT PRIMARY KEY, source TEXT NOT NULL, output TEXT NOT NULL,
                name TEXT, status TEXT NOT NULL, created_at TEXT NOT NULL,
                started_at TEXT, finished_at TEXT, error TEXT
            )
            """
        )
    store = JobStore(database)

    store.initialize()
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")
    running = store.claim_next()

    assert running is not None
    assert running.id == queued.id
    assert running.lease_id is not None


def test_worker_renews_lease_while_runner_is_active(tmp_path: Path) -> None:
    store = _store(tmp_path)
    queued = store.enqueue(_source(tmp_path), tmp_path / "output")
    observed_heartbeats: list[str | None] = []

    def slow_runner(_job: object) -> int:
        initial = store.get(queued.id)
        assert initial is not None
        observed_heartbeats.append(initial.heartbeat_at)
        time.sleep(0.12)
        renewed = store.get(queued.id)
        assert renewed is not None
        observed_heartbeats.append(renewed.heartbeat_at)
        return 0

    finished = process_next(
        store,
        runner=slow_runner,
        lease_seconds=1,
        heartbeat_seconds=0.04,
    )

    assert finished is not None
    assert finished.status is JobStatus.SUCCEEDED
    assert observed_heartbeats[0] is not None
    assert observed_heartbeats[1] is not None
    assert observed_heartbeats[1] > observed_heartbeats[0]
