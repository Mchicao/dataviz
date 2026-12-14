
import hashlib
import json

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.tests import test_snapshot_lifecycle_postgres as lifecycle_pg
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.contracts.query_ast import QuerySpec

lifecycle = lifecycle_pg.lifecycle
lifecycle_database = lifecycle_pg.lifecycle_database
pytestmark = lifecycle_pg.pytestmark


def seed(store, tenant):
    row = version(1, 12)
    with store.transaction(tenant) as cursor:
        cursor.execute("""UPDATE versions SET semantic_model=%s,presentation_ir=%s,
            interaction_ir=%s,checksum=%s,datasets=%s WHERE tenant_id=%s AND id='version'""",
            (Json(row["semantic_model"]), Json(row["presentation_ir"]),
             Json(row["interaction_ir"]), row["checksum"], Json(row["datasets"]), tenant))
    return row


@pytest.mark.parametrize("backfilled", [False, True])
def test_pg_snapshot_enabled_authoring_and_rollback(lifecycle, backfilled):
    store, _, tenant, _, _, _ = lifecycle
    row = seed(store, tenant)
    query = QuerySpec(from_datasource="orders")
    assert store.execute_query(tenant, "version", query).rows == ({"amount": 12},)
    if backfilled:
        store.backfill_dataset_snapshots(tenant, "version")
    draft = store.apply_authoring_operations_to_draft(
        tenant, "project", principal_id="human", idempotency_key="edit",
        base_version=1, base_checksum=row["checksum"], semantic_ops=[],
        presentation_ops=[], interaction_ops=[])
    assert draft.version_number == 2
    assert store.execute_query(tenant, draft.id, query).rows == ({"amount": 12},)
    AuthorizationService(store).grant(RoleAssignment(
        principal_id="owner", tenant_id=tenant, role=Role.OWNER,
        scope=ResourceScope.PROJECT, resource_id="project"))
    restored = store.rollback_authoring_to_draft(
        tenant, "project", principal_id="owner", idempotency_key="rollback",
        base_version=2, base_checksum=draft.checksum, target_version=1)
    assert restored.version_number == 3
    assert store.execute_query(tenant, restored.id, query).rows == ({"amount": 12},)
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT datasets,dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id=%s",
                       (tenant, draft.id))
        persisted = cursor.fetchone()
    if backfilled:
        assert persisted["datasets"] is None
        assert persisted["dataset_binding_sha256"] is not None
        assert store._snapshot_query_metadata(tenant, restored.id, "orders")["status"] == "ready"
    else:
        assert persisted["datasets"] == row["datasets"]
        assert persisted["dataset_binding_sha256"] is None
        store.backfill_dataset_snapshots(tenant, draft.id)
        assert store._snapshot_query_metadata(tenant, draft.id, "orders")["status"] == "ready"
        assert store.execute_query(tenant, draft.id, query).rows == ({"amount": 12},)


@pytest.mark.parametrize("backfilled", [False, True])
def test_pg_snapshot_enabled_approval(lifecycle, backfilled):
    store, _, tenant, _, _, _ = lifecycle
    proposal_id = "b" * 32
    row = seed(store, tenant)
    if backfilled:
        store.backfill_dataset_snapshots(tenant, "version")
    identity = {"semantic_ops": [], "presentation_ops": [], "interaction_ops": [],
                "candidate_checksum": row["checksum"]}
    digest = hashlib.sha256(json.dumps(identity, ensure_ascii=False, sort_keys=True,
                                      separators=(",", ":")).encode()).hexdigest()
    payload = {"identity": identity, "candidate_checksum": row["checksum"], "candidate": {
        "semantic": row["semantic_model"], "presentation": row["presentation_ir"],
        "interaction": row["interaction_ir"]}}
    with store.transaction(tenant) as cursor:
        cursor.execute("""INSERT INTO agent_proposals(tenant_id,proposal_id,doc_id,project_id,
            base_version,base_checksum,head_checksum,proposal_type,proposal_payload,
            proposal_sha256,status,author) VALUES (%s,%s,'doc','project',1,%s,%s,
            'authoring',%s,%s,'pending','agent')""",
            (tenant, proposal_id, row["checksum"], row["checksum"], Json(payload), digest))
    draft = store.approve_agent_proposal_to_draft(tenant, proposal_id, approver_id="human")
    assert draft.version_number == 2
    assert store.execute_query(tenant, draft.id, QuerySpec(from_datasource="orders")).rows == ({"amount": 12},)
    assert store.approve_agent_proposal_to_draft(tenant, proposal_id, approver_id="human").id == draft.id
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT datasets,dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id=%s",
                       (tenant, draft.id))
        persisted = cursor.fetchone()
    assert (persisted["datasets"] is None) is backfilled
    assert (persisted["dataset_binding_sha256"] is not None) is backfilled


@pytest.mark.parametrize("repeat", [False, True])
def test_pg_metadata_only_materialization_survives_expiry(lifecycle, monkeypatch, repeat):
    store, _, tenant, _, _, _ = lifecycle
    plan, results = {"regression": "committed"}, {"state": "ready"}
    if repeat:
        store.materialize_version(tenant, "version", render_plan=plan, runtime_results=results)
    monkeypatch.setattr(store, "_lifecycle_ttl", -1)
    store.materialize_version(tenant, "version", render_plan=plan, runtime_results=results)
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT render_plan,runtime_results,dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id='version'", (tenant,))
        row = cursor.fetchone()
    assert row["render_plan"] == plan
    assert row["runtime_results"] == results
    assert row["dataset_binding_sha256"] is None


def test_pg_stale_job_keeps_false_after_expiry(lifecycle, monkeypatch):
    store, _, tenant, _, _, _ = lifecycle
    monkeypatch.setattr(store, "_lifecycle_ttl", -1)
    assert store.complete_version_job(
        tenant, "missing-job", "stale-token", project_id="project", version_id="version",
        result={}, materialization={}) is False


def test_pg_completed_job_without_binding_survives_expiry(lifecycle, monkeypatch):
    store, _, tenant, _, _, _ = lifecycle
    monkeypatch.setattr(store, "_snapshot_storage", None)
    with store.transaction(tenant) as cursor:
        cursor.execute("""INSERT INTO jobs(tenant_id,id,project_id,version_id,job_type,input,
            status,idempotency_key,lease_token,lease_expires_at) VALUES
            (%s,'job','project','version','noop','{}','RUNNING','job-key','token',now()+interval '1 hour')""", (tenant,))
    monkeypatch.setattr(store, "_lifecycle_ttl", -1)
    assert store.complete_version_job(
        tenant, "job", "token", project_id="project", version_id="version",
        result={"done": True}, materialization={"render_plan": {"done": True}}) is True
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT render_plan,dataset_binding_sha256 FROM versions WHERE tenant_id=%s AND id='version'", (tenant,))
        row = cursor.fetchone()
        cursor.execute("SELECT status FROM jobs WHERE tenant_id=%s AND id='job'", (tenant,))
        assert cursor.fetchone()["status"] == "COMPLETED"
    assert row["render_plan"] == {"done": True}
    assert row["dataset_binding_sha256"] is None
