
from __future__ import annotations

import base64
import os
import uuid
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import ResourceNotFoundError, Scope
from apps.dataviz_service.knowledge.read import KnowledgeReadService
from apps.dataviz_service.platform.contracts import QuotaExceededError
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.connector_credentials import (
    MASTER_KEY_ENV_VAR,
    CredentialCipher,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.tests.test_analysis_service import sum_query
from apps.dataviz_service.tests.test_tenant_adversarial import (
    PROJECT,
    TENANT_A,
    StaticVerifier,
    TwoTenantStore,
    headers,
    principal_of,
)
from core.contracts.knowledge import (
    SCHEMA_VERSION,
    AssetKind,
    AssetState,
    KnowledgeAsset,
)
from core.contracts.provenance import OriginKind


class QuotaStore(TwoTenantStore):

    def __init__(self, limit: int) -> None:
        super().__init__()
        self.consumed = 0
        self._limit = limit

    def consume_api_request(self, tenant_id: str) -> None:
        self.consumed += 1
        if self.consumed > self._limit:
            raise QuotaExceededError("The minute request quota was exceeded.")


def analysis_world(store):
    auth = AuthorizationService(store)
    store.attach(auth)
    alice = principal_of(TENANT_A, "alice")
    store.principals["alice"] = alice
    auth.grant(RoleAssignment(principal_id="alice", tenant_id=TENANT_A, role=Role.EDITOR,
                              scope=ResourceScope.PROJECT, resource_id=PROJECT))
    analysis = AnalysisService(
        authorization=auth, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend())),
    )
    client = TestClient(create_app(
        store=store, verifier=StaticVerifier(alice),
        allowed_origins=["http://localhost"], allowed_hosts=["testserver"],
        analysis=analysis,
    ))
    return SimpleNamespace(client=client, analysis=analysis, alice=alice)


def stored_snapshot(world):
    response = world.client.post(
        f"/api/projects/{PROJECT}/analysis",
        headers=headers("alice"),
        json={"query": sum_query().to_dict()},
    )
    assert response.status_code == 200
    return response.json()["snapshot_id"]


def test_snapshot_get_and_replay_each_consume_api_quota():
    store = QuotaStore(limit=100)
    world = analysis_world(store)
    snapshot = stored_snapshot(world)
    before = store.consumed
    assert before >= 1
    assert world.client.get(f"/api/projects/{PROJECT}/analysis/{snapshot}",
                            headers=headers("alice")).status_code == 200
    assert store.consumed > before
    before = store.consumed
    assert world.client.post(f"/api/projects/{PROJECT}/analysis/{snapshot}/replay",
                             headers=headers("alice")).status_code == 200
    assert store.consumed > before


def test_snapshot_route_with_exhausted_quota_answers_sanitized_429():
    store = QuotaStore(limit=1)
    world = analysis_world(store)
    snapshot = stored_snapshot(world)
    exhausted = world.client.get(f"/api/projects/{PROJECT}/analysis/{snapshot}",
                                 headers=headers("alice"))
    assert exhausted.status_code == 429
    assert exhausted.json()["error"] == "QUOTA_EXCEEDED"
    assert set(exhausted.json()) == {"error", "correlation_id"}
    replay = world.client.post(f"/api/projects/{PROJECT}/analysis/{snapshot}/replay",
                               headers=headers("alice"))
    assert replay.status_code == 429
    assert replay.json()["error"] == "QUOTA_EXCEEDED"

KNOWLEDGE_TENANT = "tenant-kp"
PROJECT_A = "project-a"
PROJECT_B = "project-b"
VERSION_A = "version-a"
VERSION_B = "version-b"


def aid(name: str) -> str:
    return str(uuid.uuid5(uuid.NAMESPACE_URL, f"kp/{name}"))


class ProjectKnowledgeStore(InMemoryAuthorizationRepository):

    def ready(self) -> bool:
        return True

    def consume_api_request(self, tenant_id: str) -> None:
        return None

    def get_version(self, tenant_id: str, version_id: str):
        projects = {VERSION_A: PROJECT_A, VERSION_B: PROJECT_B}
        if version_id not in projects:
            raise ResourceNotFoundError("Version", version_id)
        return SimpleNamespace(project_id=projects[version_id])


class FakeProjectRepository:

    def __init__(self) -> None:
        self.assets: dict[tuple[str, str], KnowledgeAsset] = {}
        self.version_refs: dict[tuple[str, str], str] = {}
        self.metric_details: dict[tuple[str, str], dict] = {}

    def seed_asset(self, asset: KnowledgeAsset, version_id: str) -> None:
        self.assets[(asset.tenant_id, asset.asset_id)] = asset
        self.version_refs[(asset.tenant_id, asset.asset_id)] = version_id

    def get_asset(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None:
        return self.assets.get((tenant_id, asset_id))

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None:
        return self.version_refs.get((tenant_id, asset_id))

    def list_assets(self, tenant_id: str, *, asset_kind: AssetKind | None = None,
                    limit: int = 100, offset: int = 0):
        matches = sorted(
            (asset for (tenant, _), asset in self.assets.items()
             if tenant == tenant_id and asset.state is not AssetState.DELETED
             and (asset_kind is None or asset.asset_kind is asset_kind)),
            key=lambda asset: asset.asset_id,
        )
        return matches[offset:offset + limit], offset + limit < len(matches)

    def describe_metric(self, tenant_id: str, metric_id: str) -> dict:
        if (tenant_id, metric_id) not in self.metric_details:
            raise ValueError("metric not found in tenant")
        return self.metric_details[(tenant_id, metric_id)]


def knowledge_asset(asset_id: str, tenant_id: str = KNOWLEDGE_TENANT) -> KnowledgeAsset:
    return KnowledgeAsset(
        asset_id=asset_id,
        tenant_id=tenant_id,
        asset_kind=AssetKind.SOURCE_ARTIFACT,
        natural_key=f"tableau:{'a' * 64}",
        display_name="Asset",
        content_fingerprint="a" * 64,
        origin_kind=OriginKind.TABLEAU.value,
        first_seen_at=datetime.now(UTC),
        last_seen_at=datetime.now(UTC),
        state=AssetState.ACTIVE,
        created_by="user:alice",
    )


def knowledge_principal(user_id: str) -> Principal:
    return Principal(
        id=user_id, tenant_id=KNOWLEDGE_TENANT, issuer="https://issuer.kp.test",
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


@pytest.fixture
def knowledge_api(monkeypatch):
    monkeypatch.setenv(MASTER_KEY_ENV_VAR, base64.b64encode(os.urandom(32)).decode())
    CredentialCipher.from_environment()
    store = ProjectKnowledgeStore()
    auth = AuthorizationService(store)
    repository = FakeProjectRepository()
    for name, version_id in (
        ("asset-b0", VERSION_B), ("asset-b1", VERSION_B),
        ("asset-a0", VERSION_A), ("asset-a1", VERSION_A),
    ):
        repository.seed_asset(knowledge_asset(aid(name)), version_id)
    repository.metric_details[(KNOWLEDGE_TENANT, "metric-a")] = {
        "metric": {"metric_id": "metric-a", "canonical_version_id": VERSION_A},
        "used_by": [], "business_rules": [], "insights": [],
    }
    repository.metric_details[(KNOWLEDGE_TENANT, "metric-b")] = {
        "metric": {"metric_id": "metric-b", "canonical_version_id": VERSION_B},
        "used_by": [], "business_rules": [], "insights": [],
    }
    viewer_a, viewer_b = knowledge_principal("viewer-a"), knowledge_principal("viewer-b")
    auth.grant(RoleAssignment(principal_id="viewer-a", tenant_id=KNOWLEDGE_TENANT,
                              role=Role.VIEWER, scope=ResourceScope.PROJECT,
                              resource_id=PROJECT_A))
    auth.grant(RoleAssignment(principal_id="viewer-b", tenant_id=KNOWLEDGE_TENANT,
                              role=Role.VIEWER, scope=ResourceScope.PROJECT,
                              resource_id=PROJECT_B))
    service = KnowledgeReadService(
        authorization=auth, repository=repository,
        project_authority=SimpleNamespace(
            get_version=store.get_version,
            get_asset_version_ref=repository.get_asset_version_ref,
        ),
    )
    client = TestClient(create_app(store=store, verifier=StaticVerifier(viewer_a, viewer_b),
                                   allowed_hosts=["testserver"],
                                   allowed_origins=["http://localhost"], knowledge=service))
    return SimpleNamespace(client=client, repository=repository)


def test_project_route_listing_hides_other_project_assets(knowledge_api):
    response = knowledge_api.client.get(f"/api/projects/{PROJECT_A}/knowledge/assets",
                                        headers=headers("viewer-a"))
    assert response.status_code == 200
    items = response.json()["items"]
    assert [item["asset_id"] for item in items] == [aid("asset-a1"), aid("asset-a0")]
    assert response.json()["schema_version"] == SCHEMA_VERSION


def test_project_route_pagination_is_project_relative(knowledge_api):
    first = knowledge_api.client.get(f"/api/projects/{PROJECT_A}/knowledge/assets?limit=1",
                                     headers=headers("viewer-a")).json()
    assert [item["asset_id"] for item in first["items"]] == [aid("asset-a1")]
    assert first["has_more"] is True
    second = knowledge_api.client.get(
        f"/api/projects/{PROJECT_A}/knowledge/assets?limit=1&offset=1",
        headers=headers("viewer-a")).json()
    assert [item["asset_id"] for item in second["items"]] == [aid("asset-a0")]
    assert second["has_more"] is False


def test_foreign_project_asset_and_metric_answer_404_through_project_route(knowledge_api):
    base = f"/api/projects/{PROJECT_A}/knowledge"
    for suffix in (f"/assets/{aid('asset-b0')}", f"/assets/{aid('asset-b1')}",
                   "/metrics/metric-b"):
        response = knowledge_api.client.get(base + suffix, headers=headers("viewer-a"))
        assert response.status_code == 404, (suffix, response.text)
        assert response.json()["error"] == "RESOURCE_NOT_FOUND"
        assert aid("asset-b0") not in response.text


def test_same_project_asset_and_metric_stay_readable(knowledge_api):
    base = f"/api/projects/{PROJECT_A}/knowledge"
    asset = knowledge_api.client.get(base + f"/assets/{aid('asset-a0')}",
                                     headers=headers("viewer-a"))
    assert asset.status_code == 200
    assert asset.json()["asset"]["asset_id"] == aid("asset-a0")
    metric = knowledge_api.client.get(base + "/metrics/metric-a", headers=headers("viewer-a"))
    assert metric.status_code == 200
    assert metric.json()["metric"]["metric_id"] == "metric-a"
    other = knowledge_api.client.get(f"/api/projects/{PROJECT_B}/knowledge/assets/{aid('asset-b0')}",
                                     headers=headers("viewer-b"))
    assert other.status_code == 200
    assert other.json()["asset"]["asset_id"] == aid("asset-b0")


def test_knowledge_route_without_project_grant_stays_403(knowledge_api):
    response = knowledge_api.client.get(f"/api/projects/{PROJECT_B}/knowledge/assets",
                                        headers=headers("viewer-a"))
    assert response.status_code == 403
    assert response.json()["error"] == "ACCESS_DENIED"
