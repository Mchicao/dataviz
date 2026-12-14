from __future__ import annotations

import hashlib
import json
import logging
import os
import shutil
import subprocess
import sys
import time
import uuid
from dataclasses import replace
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal
from pathlib import Path
from zoneinfo import ZoneInfo

import pytest
from pydantic import ValidationError

from apps.dataviz_service import observability
from apps.dataviz_service import rust_ops_engine as ops
from apps.dataviz_service.analysis.freshness import (
    ArtifactSourceObservations,
    SourceObservation,
    evaluate_freshness,
)
from apps.dataviz_service.connectors.enterprise import (
    DynatraceConnector,
    JiraConnector,
    NotionConnector,
)
from apps.dataviz_service.connectors.enterprise.adapters import resource_id, rich_text
from apps.dataviz_service.contracts import RequestContext, Scope
from apps.dataviz_service.governance import (
    AssetType,
    CatalogItem,
    CertificationStatus,
    CertifiedMetric,
    GovernanceService,
    LineageEdge,
)
from apps.dataviz_service.jobs import StateStore, _safe_component
from apps.dataviz_service.knowledge.registry import _deterministic_uuid, canonical_semantic_checksum
from apps.dataviz_service.platform.contracts import (
    AlertChannel,
    AlertTargetType,
    AlertTrigger,
    RefreshFrequency,
    RefreshRunStatus,
)
from apps.dataviz_service.platform.services import (
    AlertService,
    RefreshScheduler,
    SubscriptionService,
    compute_next_run,
)
from apps.dataviz_service.runtime.jobs import JobRuntime, LeaseLostError, _sanitize_error
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.storage.artifacts import ArtifactRef, _safe_segment
from apps.dataviz_service.tabular import extract_worker as worker
from apps.dataviz_service.tabular.refresh import (
    _failure_transition,
    _lease_valid,
    backoff_delay,
    import_idempotency_key,
    refresh_run_id,
)
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture
from apps.dataviz_service.tests.test_enterprise_sources import BINDING, connector, issue
from apps.dataviz_service.tests.test_knowledge_registry import minimal_model
from core import rust_bridge
from core.connectors import rust_postgres_compile
from core.rust_binary import workspace_binary

NOW = datetime(2026, 11, 2, 8, 14, 25, 54321, tzinfo=UTC)


@pytest.fixture(scope="session")
def binary() -> Path:
    configured = os.environ.get(ops.BINARY_ENV)
    if configured:
        return Path(configured)
    root = Path(__file__).resolve().parents[3]
    default = workspace_binary("dataviz-service-ops-engine")
    if default.is_file():
        return default
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.fail("Cargo or DATAVIZ_SERVICE_OPS_ENGINE_BIN is required for native verification.")
    subprocess.run(
        [cargo, "build", "--release", "--locked", "--offline",
         "-p", "dataviz-service-ops-engine"],
        check=True, cwd=root / "rust", timeout=120,
    )
    return default


@pytest.fixture(params=["python", "shadow", "rust"])
def mode(request, monkeypatch, binary, caplog):
    monkeypatch.setenv(ops.BINARY_ENV, str(binary))
    monkeypatch.setenv(ops.MODE_ENV, request.param)
    caplog.set_level(logging.INFO, logger=ops.__name__)
    yield request.param
    if request.param == "shadow":
        outcomes = [
            record.message for record in caplog.get_records("call") if record.name == ops.__name__
        ]
        assert outcomes and all(message.endswith("status=match") for message in outcomes), outcomes


def test_scheduling_rules_and_refresh_completion(mode):
    assert compute_next_run(RefreshFrequency.MANUAL, hour_of_day=0, day_of_week=0, from_time=NOW) is None
    assert compute_next_run(RefreshFrequency.HOURLY, hour_of_day=0, day_of_week=0, from_time=NOW) == NOW.replace(
        hour=9, minute=0, second=0, microsecond=0,
    )
    for frequency, days in [(RefreshFrequency.DAILY, 1), (RefreshFrequency.WEEKLY, 7)]:
        expected = NOW.replace(minute=0, second=0, microsecond=0) + timedelta(days=days)
        assert compute_next_run(frequency, hour_of_day=8, day_of_week=0, from_time=NOW) == expected
    ambiguous = datetime(2026, 11, 1, 1, 12, tzinfo=ZoneInfo("America/New_York"), fold=1)
    assert compute_next_run(
        RefreshFrequency.HOURLY, hour_of_day=0, day_of_week=0, from_time=ambiguous
    ).isoformat() == "2026-11-01T02:00:00-05:00"
    with pytest.raises(ValueError, match="hour must be in"):
        compute_next_run(RefreshFrequency.DAILY, hour_of_day=24, day_of_week=0, from_time=NOW)

    context = RequestContext(tenant_id="tenant", scopes={Scope.READ, Scope.WRITE, Scope.RUN})
    scheduler = RefreshScheduler(clock=lambda: NOW, refresh_runner=lambda ctx, schedule: None)
    schedule = scheduler.create_schedule(
        context, project_id="p", dataset_id="d", frequency=RefreshFrequency.DAILY, hour_of_day=9,
    )
    assert scheduler.compute_due(context, now=NOW) == []
    assert scheduler.compute_due(context, now=NOW.replace(hour=9)) == [schedule]
    run = scheduler.trigger_refresh(context, schedule.id)
    assert run.status is RefreshRunStatus.COMPLETED
    subscriptions = SubscriptionService(alert_service=AlertService(clock=lambda: NOW), clock=lambda: NOW)
    matching, *_ = [
        subscriptions.create_subscription(
            context, principal_id="user", target_type=AlertTargetType.DATASET, target_id=target,
            trigger=AlertTrigger.DATA_REFRESHED, channel=AlertChannel.EMAIL,
            destination="ops@example.test", enabled=enabled,
        )
        for target, enabled in [("d", True), ("d", False), ("other", True)]
    ]
    assert [e.subscription_id for e in subscriptions.notify_refresh_completed(context, target_id="d", run=run)] == [
        matching.id
    ]


def test_refresh_id_backoff_and_transition(mode):
    assert [backoff_delay(n).total_seconds() for n in (1, 2, 5, 6, 2**50)] == [30, 60, 480, 900, 900]
    with pytest.raises(ValueError, match="attempt must be"):
        backoff_delay(0)
    assert refresh_run_id("tenant", "é", NOW) == str(
        uuid.uuid5(uuid.NAMESPACE_URL, "tabular-refresh:tenant:é:2026-11-02T08:14:25.054321+00:00")
    )
    assert len(import_idempotency_key("雪" * 239)) == 255
    with pytest.raises(ValueError, match="255 characters"):
        import_idempotency_key("雪" * 240)
    row = {"status": "running", "attempt": 1, "max_attempts": 2, "cancel_requested": False,
           "lease_expires_at": NOW + timedelta(microseconds=1)}
    assert _lease_valid(row, NOW)
    assert not _lease_valid(row, row["lease_expires_at"])
    assert not _lease_valid(dict(row, cancel_requested=True), NOW)
    assert _failure_transition(row, True) == "pending"
    assert _failure_transition(dict(row, attempt=2), True) == "failed"
    assert _failure_transition(dict(row, status="cancelled"), True) == "unchanged"


def test_metrics_bytes_and_label_order(mode):
    assert observability.status_class(-1) == "-1xx"
    assert observability._normalize_method("poſt") == "POST"
    assert observability._normalize_method("PROPFIND") == "OTHER"
    raw = 'a\\b\n"雪'
    escaped = r'a\\b\n\"雪'
    assert observability._escape_label_value(raw) == escaped
    assert observability._format_labels((("z", raw), ("a", "2"))) == f'{{z="{escaped}",a="2"}}'
    assert [observability._format_value(x) for x in (1e-6, -0.0, 2.0**53, float("inf"))] == [
        "1e-06", "0", "9007199254740992.0", "inf",
    ]
    registry = observability.MetricsRegistry()
    registry.set_gauge("z", 2e-6)
    registry.inc("a", labels={"z": raw})
    registry.inc("a", labels={"a": "1"}, value=2)
    assert registry.render() == f'# TYPE a counter\na{{a="1"}} 2\na{{z="{escaped}"}} 1\n# TYPE z gauge\nz 2e-06\n'


def test_lineage_and_catalog_transition(mode):
    context = RequestContext(tenant_id="tenant", scopes={Scope.READ, Scope.WRITE})
    service = GovernanceService(require_g5=False)
    for node in ["root", "incoming", "outgoing", "peer", "disconnected"]:
        service.register_catalog_item(context, CatalogItem(
            id=node, tenant_id="tenant", name=node, asset_type=AssetType.DATASET,
        ))
    for i, (source, target) in enumerate([
        ("incoming", "root"), ("root", "outgoing"), ("peer", "outgoing"),
        ("outgoing", "root"), ("root", "root"),
    ]):
        service.add_lineage_edge(context, LineageEdge(
            id=str(i), tenant_id="tenant", source_id=source, target_id=target,
        ))
    graph = service.get_lineage(context, "root")
    assert graph.upstream_ids == ["incoming", "outgoing", "peer"]
    assert graph.downstream_ids == ["outgoing"]
    assert [edge.id for edge in graph.edges] == ["0", "1", "2", "3", "4"]
    metric = service.register_certified_metric(context, CertifiedMetric(
        tenant_id="tenant", metric_name="Revenue", expression="sum(revenue)",
    ))
    certified = service.certify_metric(context, metric.id, CertificationStatus.CERTIFIED, "reviewer")
    deprecated = service.certify_metric(context, metric.id, CertificationStatus.DEPRECATED, "other")
    assert deprecated.certified_at == certified.certified_at
    assert deprecated.certified_by == certified.certified_by == "reviewer"


def test_keys_checksums_and_graph_rejections(mode):
    assert _safe_segment("\x1cabc-_.\u00a0", "test") == "abc-_."
    for value in [".", "..", "foo/bar", "c\\d", "é", "x" * 256]:
        with pytest.raises(ValueError, match="Invalid artifact key segment"):
            _safe_segment(value, "test")
    ref = ArtifactRef(
        resource=ResourceRef(tenant_id="tenant", organization_id="org", project_id="p", version_id="v"),
        name="hello.json",
    )
    assert ref.object_key == "tenant/org/p/v/hello.json"
    assert _safe_component("ten-ant_1", "tenant") == "ten-ant_1"
    with pytest.raises(ValueError, match="Invalid tenant"):
        _safe_component("foo.bar", "tenant")
    model = minimal_model("Ventas 漢")
    assert canonical_semantic_checksum(model) == hashlib.sha256(model.to_json(indent=None).encode()).hexdigest()
    assert _deterministic_uuid("tenant", "é") == str(uuid.uuid5(uuid.NAMESPACE_URL, "tenant\x1fé"))
    if mode != "python":
        assert ops.execute("predecessor_issue", {
            "source": "a", "target": "b", "edges": {"b": ["c"], "c": ["a"]},
        }) == ["cycle", "a"]
        assert ops.execute("predecessor_issue", {
            "source": "a", "target": "b", "edges": {"b": ["c", "d"]},
        }) == ["ambiguous", "b"]


def test_observations_renew_monotonically(mode):
    _, _, principal, _ = analysis_fixture()
    from apps.dataviz_service.storage.artifacts import ArtifactService
    from apps.dataviz_service.storage.backend import InMemoryObjectBackend

    artifacts = ArtifactService(InMemoryObjectBackend())
    service = ArtifactSourceObservations(artifacts)
    older = SourceObservation(version_id="version", datasource="orders", checked_at=NOW,
                              valid_until=NOW + timedelta(minutes=1))
    newer = SourceObservation(version_id="version", datasource="orders", checked_at=older.valid_until,
                              valid_until=NOW + timedelta(minutes=2))
    base = service._ref(principal, "project", "version", "orders")
    artifacts.put(principal, base, older.model_dump_json().encode())
    service.record(principal, "project", newer)
    service.record(principal, "project", older)
    assert service.read(principal, "project", "version", "orders") == newer
    assert evaluate_freshness(None, NOW) == "unknown"
    assert evaluate_freshness(newer, NOW) == "fresh"
    assert evaluate_freshness(newer, newer.valid_until) == "stale"
    with pytest.raises(ValidationError, match="La vigencia"):
        SourceObservation(version_id="v", datasource="d", checked_at=NOW, valid_until=NOW)
    with pytest.raises(ValidationError, match="actualización futura"):
        SourceObservation(version_id="v", datasource="d", checked_at=NOW, valid_until=newer.valid_until,
                          source_updated_at=newer.checked_at)


def test_job_runtime_preserves_leases_and_retries(mode, tmp_path):
    runtime = JobRuntime(StateStore(tmp_path), default_max_attempts=2)
    job, created = runtime.launch("tenant", "request", "project", "version", "import")
    assert created
    assert runtime.launch("tenant", "request", "project", "version", "import") == (job, False)
    token = runtime.acquire("tenant", job.id)
    runtime.heartbeat("tenant", job.id, token)
    with pytest.raises(LeaseLostError):
        runtime.complete("tenant", job.id, "wrong-token")
    assert runtime.fail("tenant", job.id, token, error="secret sample", retryable=True).status == "PENDING"
    token = runtime.acquire("tenant", job.id)
    assert runtime.cancel("tenant", job.id, lease_token=token).status == "CANCELLED"
    error = _sanitize_error("secret sample", "FAILURE")
    assert error.message == f"An unexpected error occurred while processing the job. (Correlation ID: {error.correlation_id})"


def test_worker_json_and_typed_row_admission(mode):
    value = {
        "z": [-0.0, 1e-6, 1.25e40, 2**81],
        "é": {"text": "\u001f雪", "a": True},
        "nested": {"$serde_json::private::Number": "123"},
    }
    assert worker.canonical_json(value) == json.dumps(
        value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
    ).encode()
    projection = worker.validate_projection([
        {"name": "n", "physical_type": "int64", "nullable": False},
        {"name": "d", "physical_type": "decimal", "nullable": False, "precision": 6, "scale": 3},
        {"name": "day", "physical_type": "date", "nullable": False},
        {"name": "t", "physical_type": "timestamp", "nullable": False, "time_unit": "us", "timezone": "UTC"},
        {"name": "flag", "physical_type": "boolean", "nullable": False},
        {"name": "s", "physical_type": "string", "nullable": True},
    ])
    expected = (-(2**63), Decimal("-0.001"), date(2000, 2, 29), NOW, True, None)
    payload = b'["-9223372036854775808","-0.001","2000-02-29","2026-11-02T08:14:25.054321Z",true,null]'
    frame = len(payload).to_bytes(8, "big") + payload
    budget = len(worker.schema_frames(projection)) + len(frame)
    validator = worker.RowValidator(projection, max_rows=2, max_bytes=budget)
    assert validator.admit(frame) == expected
    with pytest.raises(worker.WorkerError, match="budget"):
        validator.admit(frame)
    for invalid in [
        payload.replace(b"2000-02-29", b"1900-02-29"),
        payload.replace(b"-0.001", b"-0.000"),
        payload.replace(b"true", b'"true"'),
        payload.replace(b",null", b", null"),
    ]:
        with pytest.raises(worker.WorkerError, match="schema"):
            worker.decode_row(projection, len(invalid).to_bytes(8, "big") + invalid)
    with pytest.raises(worker.WorkerError, match="protocol"):
        worker.decode_row(projection, b"\x00" * 8 + payload)


def test_connector_records_and_scope_rejections(mode):
    assert resource_id("a_b-.,") == "a_b-.%2C"
    with pytest.raises(ValueError, match="invalid scoped"):
        resource_id("..")
    assert rich_text([{"text": "a"}, {"plain_text": "", "content": ["ignored"]}, "雪"]) == "a 雪"
    assert rich_text("too deep", depth=13) == ""
    jira = connector(JiraConnector, None)
    assert jira.normalize(issue(), NOW).text == "CPU regression\nstatus: Open\nlatency rose 20%\nrelated issues: "
    with pytest.raises(ValueError, match="outside the authorized project"):
        jira.normalize(issue(project="OTHER"), NOW)
    with pytest.raises(KeyError, match="fields"):
        jira.normalize({}, NOW)
    dynatrace = connector(DynatraceConnector, None)
    event = dynatrace.normalize({
        "managementZones": [{"id": "OPS"}], "problemId": "p_1", "title": "Incident", "status": "雪😀",
        "startTime": 1e-6,
    }, NOW)
    assert event.text == "Incident\n" + json.dumps({
        "status": "雪😀", "severityLevel": None, "impactLevel": None, "startTime": 1e-6, "endTime": None,
    })
    with pytest.raises(ValueError, match="outside authorized management zone"):
        dynatrace.normalize({"managementZones": [{"id": "OTHER"}]}, NOW)
    notion = connector(NotionConnector, None, replace(BINDING, scope="page-id"))
    assert notion.normalize({
        "id": "block", "type": "paragraph", "paragraph": {"rich_text": [{"plain_text": "Body"}]},
        "has_children": True,
    }, NOW).text == "Body\n[child content not retrieved]"


def test_modes_fail_closed_and_shadow_preserves_python(monkeypatch, caplog):
    monkeypatch.setenv(ops.BINARY_ENV, "relative-binary")
    caplog.set_level(logging.INFO, logger=ops.__name__)
    monkeypatch.setenv(ops.MODE_ENV, "python")
    assert observability.status_class(206) == "2xx"
    monkeypatch.setenv(ops.MODE_ENV, "shadow")
    assert observability.status_class(206) == "2xx"
    assert "status=rejected" in caplog.text
    monkeypatch.setattr(ops, "execute", lambda op, fields: "3xx")
    assert observability.status_class(206) == "2xx"
    assert "status=mismatch" in caplog.text
    monkeypatch.setenv(ops.MODE_ENV, "rust")
    assert observability.status_class(206) == "3xx"
    monkeypatch.setattr(ops, "execute", lambda op, fields: 3)
    with pytest.raises(ops.RustServiceOpsError, match="shape"):
        observability.status_class(206)
    monkeypatch.setenv(ops.MODE_ENV, "invalid")
    with pytest.raises(ops.RustServiceOpsError, match="mode"):
        observability.status_class(206)


@pytest.mark.parametrize("response", [
    b'{"protocol":"different","status":"ok","result":1}',
    b'{"protocol":"dataviz.service_ops_engine.v1","status":"ok","result":1,"result":2}',
    b'{"protocol":"dataviz.service_ops_engine.v1","status":"ok","result":NaN}',
    b'{"protocol":"dataviz.service_ops_engine.v1","status":"ok","result":1e3000}',
    b"[" * 65 + b"]" * 65,
    b'{"protocol":',
    b"\xff",
])
def test_response_validation(response):
    with pytest.raises(ops.RustServiceOpsError):
        ops.parse_response(response)


def _assert_persistent_parity(monkeypatch, run):
    rust_bridge.close_persistent_workers()
    try:
        monkeypatch.setenv(rust_bridge.PERSISTENT_ENV, "0")
        expected = run()
        assert not rust_bridge._POOL.workers
        monkeypatch.setenv(rust_bridge.PERSISTENT_ENV, "1")
        assert run() == expected
        worker, = rust_bridge._POOL.workers
        assert worker.requests >= 2
        assert worker.process.poll() is None
    finally:
        rust_bridge.close_persistent_workers()


def test_service_ops_persistent_parity(monkeypatch, binary):
    monkeypatch.setenv(ops.BINARY_ENV, str(binary))
    requests = [
        b"{",
        b'{"protocol":"other","op":"method","args":{}}',
        ops.encode_request("backoff_delay", {"attempt": 0}),
        ops.encode_request("status_class", {"code": 206}),
    ]

    def run():
        responses = [ops._invoke(payload, time.monotonic() + 5) for payload in requests]
        invalid, mismatch, error, success = map(ops.parse_response, responses)
        assert invalid["reason"] == "invalid_request"
        assert mismatch["reason"] == "protocol_mismatch"
        assert error["class"] == "ValueError"
        assert success["result"] == "2xx"
        return responses

    _assert_persistent_parity(monkeypatch, run)


def test_profile_admission_persistent_parity(monkeypatch):
    from tests.test_postgres_sources import profile

    if rust_postgres_compile.BINARY_ENV not in os.environ and not workspace_binary("dataviz-query-compiler").is_file():
        pytest.skip("Build the locked query-compiler release binary.")
    monkeypatch.setenv(rust_postgres_compile.PROFILE_ADMISSION_MODE_ENV, "rust")

    def run():
        with pytest.raises(ValueError, match="Invalid configured PostgreSQL budgets") as error:
            profile(max_rows=0)
        return str(error.value), profile(max_rows=1)

    _assert_persistent_parity(monkeypatch, run)


def test_native_protocol_and_request_budget(monkeypatch, binary):
    monkeypatch.setenv(ops.BINARY_ENV, str(binary))
    with pytest.raises(ops.RustServiceOpsError, match="unknown_operation"):
        ops.execute("unknown_operation", {})
    with pytest.raises(ops.RustServiceOpsError, match="invalid_argument"):
        ops.execute("status_class", {"code": "not-an-int"})
    monkeypatch.setattr(ops, "MAX_REQUEST_BYTES", 128)
    with pytest.raises(ops.RustServiceOpsError, match="request budget"):
        ops.execute("method", {"method": "x" * 129})


@pytest.mark.parametrize("program", [
    b"import sys\nsys.stdout.write('x' * 100000)\n",
    b"import sys\nsys.stderr.write('x' * 100000)\n",
    b"import time\ntime.sleep(15)\n",
    b"raise SystemExit(23)\n",
])
def test_child_process_limits_and_exit(monkeypatch, program):
    monkeypatch.setattr(ops, "configured_binary", lambda: Path(sys.executable))
    monkeypatch.setattr(ops, "MAX_RESPONSE_BYTES", 1024)
    monkeypatch.setattr(ops, "MAX_STDERR_BYTES", 1024)
    started = time.monotonic()
    with pytest.raises(ops.RustServiceOpsError):
        ops._invoke(program, started + 1.0)
    assert time.monotonic() - started < 10.0
