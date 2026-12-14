from __future__ import annotations

import hashlib
import json

import pytest
from psycopg2.extras import Json
from starlette.testclient import TestClient

from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.intelligence import build_intelligence
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import _serialize_datasets
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_enterprise_refresh_postgres import (
    ADMIN_DSN,
    database,
)
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR

pytestmark = pytest.mark.skipif(not ADMIN_DSN, reason="isolated priority134 PostgreSQL not enabled")


@pytest.fixture
def pg_database(request):
    return request.getfixturevalue("database")


def seed(pg_database):
    store, _, _, principal, _, _ = pg_database
    fixture, _, _, _ = analysis_fixture()
    presentation = PresentationIR(doc_id="project")
    interaction = InteractionIR(doc_id="project")
    checksum = publication_version_checksum(fixture.model.to_dict(), presentation.to_dict(), interaction.to_dict())
    datasets = {"orders": Dataset.from_records("orders", [
        {"owner": "owner", "amount": 12}, {"owner": "owner", "amount": 8}, {"owner": "other", "amount": 900}])}
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("UPDATE versions SET checksum=%s,semantic_model=%s,presentation_ir=%s,interaction_ir=%s,datasets=%s "
                       "WHERE tenant_id=%s AND project_id='project' AND id='version'",
                       (checksum, Json(fixture.model.to_dict()), Json(presentation.to_dict()),
                        Json(interaction.to_dict()), Json(_serialize_datasets(datasets)), principal.tenant_id))
    intelligence = build_intelligence(store, InMemoryObjectBackend())
    snapshot = intelligence.analysis.run(principal, "project", sum_query())
    assert snapshot.rows == ({"total": 20},)
    return intelligence, principal, snapshot


def test_native_human_approval_creates_executable_rls_draft_and_replay(pg_database):
    intelligence, principal, snapshot = seed(pg_database)
    proposal = DashboardProposalBridge(lambda actor: intelligence.adapter(actor, native=True))(
        principal, "project", snapshot, sum_query(), "Total visible")["proposal"]
    assert proposal["origin"] == "native_agent"
    class Verifier:
        def verify(self, _):
            return principal
    client = TestClient(create_app(store=intelligence.store, verifier=Verifier(), allowed_hosts=["testserver"],
        allowed_origins=["http://localhost"], analysis=intelligence.analysis))
    route = f"/api/projects/project/agent/proposals/{proposal['proposal_id']}/approve"
    body = {"proposal_sha256": proposal["proposal_sha256"], "base_checksum": proposal["base_checksum"]}
    headers = {"Authorization": "Bearer synthetic"}
    assert client.post(route, json={**body, "proposal_sha256": "f" * 64}, headers=headers).status_code == 409
    approved = client.post(route, json=body, headers=headers)
    assert approved.status_code == 200
    draft = approved.json()
    runtime = intelligence.store.get_runtime_payload(principal.tenant_id, draft["id"], principal=principal)
    values = [value for visual in runtime["results"]["visuals"].values() for value in visual.values()]
    assert 20 in values and 900 not in values
    replay = client.post(route, json=body, headers=headers)
    assert replay.status_code == 200 and replay.json()["id"] == draft["id"]
    with intelligence.store.transaction(principal.tenant_id) as cursor:
        cursor.execute("SELECT parent_version_id,created_by,runtime_results,datasets FROM versions WHERE tenant_id=%s AND id=%s",
                       (principal.tenant_id, draft["id"]))
        row = cursor.fetchone()
        assert row["parent_version_id"] == "version" and row["created_by"] == principal.id
        assert row["runtime_results"] is None and row["datasets"] is not None


def test_external_agent_cannot_self_approve_or_forge_trusted_origin(pg_database):
    intelligence, principal, snapshot = seed(pg_database)
    adapter = intelligence.adapter(principal)
    for field in ("origin", "proposal_origin"):
        with pytest.raises(Exception):
            adapter.call("request_authoring_proposal", project_id="project", **{field: "native_agent"})
    proposal = DashboardProposalBridge(intelligence.adapter)(principal, "project", snapshot, sum_query(), "Total")["proposal"]
    with pytest.raises(IdempotencyConflictError):
        intelligence.store.approve_agent_proposal_to_draft(principal.tenant_id, proposal["proposal_id"], approver_id=principal.id)
    with intelligence.store.transaction(principal.tenant_id) as cursor:
        cursor.execute("SELECT proposal_payload FROM agent_proposals WHERE tenant_id=%s AND proposal_id=%s",
                       (principal.tenant_id, proposal["proposal_id"]))
        payload = cursor.fetchone()["proposal_payload"]
        payload["identity"]["origin"] = "native_agent"
        cursor.execute("UPDATE agent_proposals SET proposal_payload=%s WHERE tenant_id=%s AND proposal_id=%s",
                       (Json(payload), principal.tenant_id, proposal["proposal_id"]))
    forged_digest = hashlib.sha256(json.dumps(payload["identity"], ensure_ascii=False, sort_keys=True,
                                            separators=(",", ":")).encode()).hexdigest()
    assert forged_digest != proposal["proposal_sha256"]
    with pytest.raises(IdempotencyConflictError):
        intelligence.store.approve_agent_proposal_to_draft(principal.tenant_id, proposal["proposal_id"], approver_id=principal.id)
