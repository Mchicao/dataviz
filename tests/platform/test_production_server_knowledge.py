
import json
import uuid
from dataclasses import dataclass, field
from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any

import anyio

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.knowledge.read import KnowledgeReadService
from apps.dataviz_service.security.authorization import AuthorizationService
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from core.contracts.knowledge import SCHEMA_VERSION, AssetKind, AssetState, KnowledgeAsset
from core.contracts.provenance import OriginKind

TENANT_A = "tenant-a"
TENANT_B = "tenant-b"
USER_A = "user-a"
USER_B = "user-b"
PROJECT = "project-a"
NOW = datetime(2026, 9, 4, 12, 0, 0, tzinfo=UTC)


def make_asset(
    asset_id: str,
    *,
    tenant: str = TENANT_A,
    kind: AssetKind = AssetKind.SOURCE_ARTIFACT,
) -> KnowledgeAsset:
    if kind is AssetKind.SOURCE_ARTIFACT:
        natural_key = f"tableau:{'a' * 64}"
        fingerprint = "a" * 64
        origin = OriginKind.TABLEAU.value
    elif kind is AssetKind.DATASET:
        natural_key = "postgres:public-orders"
        fingerprint = "b" * 64
        origin = OriginKind.UNKNOWN.value
    elif kind is AssetKind.METRIC:
        natural_key = f"{uuid.uuid4()}:metrics/profit"
        fingerprint = "c" * 64
        origin = OriginKind.UNKNOWN.value
    else:
        raise AssertionError(f"no fixture for {kind}")
    return KnowledgeAsset(
        asset_id=asset_id,
        tenant_id=tenant,
        asset_kind=kind,
        natural_key=natural_key,
        display_name="Asset",
        content_fingerprint=fingerprint,
        origin_kind=origin,
        first_seen_at=NOW,
        last_seen_at=NOW,
        state=AssetState.ACTIVE,
        created_by="user:alice",
    )


class FakeKnowledgeRepository:

    def __init__(self) -> None:
        self.assets: dict[tuple[str, str], KnowledgeAsset] = {}
        self.version_refs: dict[tuple[str, str], str] = {}
        self.metric_details: dict[tuple[str, str], dict[str, Any]] = {}

    def seed_asset(self, asset: KnowledgeAsset, version_id: str | None = None) -> None:
        self.assets[(asset.tenant_id, asset.asset_id)] = asset
        self.version_refs[(asset.tenant_id, asset.asset_id)] = (
            version_id or f"version-{len(self.version_refs) + 1}"
        )

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None:
        return self.version_refs.get((tenant_id, asset_id))

    def seed_metric(self, tenant_id: str, metric_id: str, detail: dict[str, Any]) -> None:
        self.metric_details[(tenant_id, metric_id)] = detail

    def get_asset(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None:
        return self.assets.get((tenant_id, asset_id))

    def list_assets(
        self,
        tenant_id: str,
        *,
        asset_kind: AssetKind | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> tuple[list[KnowledgeAsset], bool]:
        matches = sorted(
            (
                asset
                for (tenant, _), asset in self.assets.items()
                if tenant == tenant_id
                and asset.state is not AssetState.DELETED
                and (asset_kind is None or asset.asset_kind is asset_kind)
            ),
            key=lambda asset: asset.asset_id,
        )
        page = matches[offset : offset + limit]
        return page, offset + limit < len(matches)

    def describe_metric(self, tenant_id: str, metric_id: str) -> dict[str, Any]:
        if (tenant_id, metric_id) not in self.metric_details:
            raise ValueError("metric not found in tenant")
        return self.metric_details[(tenant_id, metric_id)]


@dataclass
class FakeStore:

    allowed: bool = True
    quota_exceeded: bool = False
    grants: dict[tuple[str, str], set[str]] = field(default_factory=dict)

    def __post_init__(self) -> None:
        self.grants = {(TENANT_A, USER_A): {"editor"}}

    def consume_api_request(self, tenant_id: str) -> None:
        if self.quota_exceeded:
            from apps.dataviz_service.platform.contracts import QuotaExceededError

            raise QuotaExceededError("quota")

    def authorization_grants(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> tuple[set[str], set[str]]:
        if self.allowed:
            return self.grants.get((tenant_id, principal_id), set()), set()
        return set(), set()

    def get_version(self, tenant_id: str, version_id: str) -> Any:
        return SimpleNamespace(project_id=PROJECT)


class FakeVerifier:
    def verify(self, token: str) -> Principal:
        if token not in {"valid-token", "write-token", "run-token", "guest-token"}:
            raise ValueError("invalid")
        if token == "guest-token":
            return Principal(
                id=USER_B,
                tenant_id=TENANT_B,
                issuer="issuer",
                audiences=frozenset({"api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=datetime.now(UTC),
            )
        scopes = frozenset({Scope.READ, Scope.WRITE}) if token == "write-token" else frozenset({Scope.READ})
        if token == "run-token":
            scopes = frozenset({Scope.RUN})
        return Principal(
            id=USER_A,
            tenant_id=TENANT_A,
            issuer="issuer",
            audiences=frozenset({"api"}),
            scopes=scopes,
            expires_at=datetime.now(UTC),
        )


def _knowledge_app(
    *,
    repository: FakeKnowledgeRepository,
    store: FakeStore | None = None,
    knowledge: KnowledgeReadService | None = None,
):
    store = store or FakeStore()
    if knowledge is None:
        knowledge = KnowledgeReadService(
            authorization=AuthorizationService(store),
            repository=repository,
            project_authority=SimpleNamespace(
                get_version=store.get_version,
                get_asset_version_ref=repository.get_asset_version_ref,
            ),
        )
    return create_app(
        store=store,
        verifier=FakeVerifier(),
        allowed_origins=["https://studio.example.test"],
        allowed_hosts=["testserver"],
        knowledge=knowledge,
    )


def _request(
    app,
    path: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
):
    async def invoke():
        sent: list[dict[str, Any]] = []
        pending = True

        async def receive() -> dict[str, Any]:
            nonlocal pending
            if pending:
                pending = False
                return {"type": "http.request", "body": b"", "more_body": False}
            return {"type": "http.disconnect"}

        async def send(message: dict[str, Any]) -> None:
            sent.append(message)

        scope_path, separator, scope_query = path.partition("?")
        encoded_headers = [(b"host", b"testserver")]
        encoded_headers.extend(
            (key.lower().encode("latin-1"), value.encode("latin-1"))
            for key, value in (headers or {}).items()
        )
        scope = {
            "type": "http",
            "asgi": {"version": "3.0"},
            "http_version": "1.1",
            "method": method,
            "scheme": "http",
            "path": scope_path,
            "raw_path": scope_path.encode(),
            "query_string": scope_query.encode(),
            "root_path": "",
            "headers": encoded_headers,
            "client": ("127.0.0.1", 12345),
            "server": ("testserver", 80),
        }
        await app(scope, receive, send)
        start = next(message for message in sent if message["type"] == "http.response.start")
        body = b"".join(
            message.get("body", b"") for message in sent if message["type"] == "http.response.body"
        )
        response_headers = {
            key.decode("latin-1"): value.decode("latin-1") for key, value in start["headers"]
        }
        content_type = response_headers.get("content-type", "")
        payload = json.loads(body) if body and "application/json" in content_type else body.decode()
        return start["status"], response_headers, payload

    return anyio.run(invoke)


def _bearer(token: str) -> dict[str, str]:
    return {"Authorization": f"Bearer {token}"}


def test_knowledge_requires_bearer_authentication() -> None:
    status, _, _ = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets",
    )

    assert status == 401


def test_knowledge_read_scope_required() -> None:
    status, _, _ = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets",
        headers=_bearer("run-token"),
    )

    assert status == 403


def test_knowledge_denied_without_persistent_role() -> None:
    status, _, _ = _request(
        _knowledge_app(repository=FakeKnowledgeRepository(), store=FakeStore(allowed=False)),
        f"/api/projects/{PROJECT}/knowledge/assets",
        headers=_bearer("valid-token"),
    )

    assert status == 403


def test_knowledge_cross_tenant_denied() -> None:
    status, _, _ = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets",
        headers=_bearer("guest-token"),
    )

    assert status == 403


def test_knowledge_assets_returns_tenant_scoped_paginated_envelope() -> None:
    repo = FakeKnowledgeRepository()
    repo.seed_asset(make_asset(str(uuid.uuid4())))
    repo.seed_asset(make_asset(str(uuid.uuid4()), kind=AssetKind.DATASET))
    repo.seed_asset(make_asset(str(uuid.uuid4()), tenant=TENANT_B))
    status, _, payload = _request(
        _knowledge_app(repository=repo),
        f"/api/projects/{PROJECT}/knowledge/assets",
        headers=_bearer("valid-token"),
    )

    assert status == 200
    assert payload["schema_version"] == SCHEMA_VERSION
    assert payload["as_of"]
    assert payload["tenant_id"] == TENANT_A
    assert payload["asset_kind"] is None
    assert payload["limit"] == 50
    assert payload["offset"] == 0
    assert payload["has_more"] is False
    assert len(payload["items"]) == 2
    assert all(item["tenant_id"] == TENANT_A for item in payload["items"])


def test_knowledge_assets_filters_by_kind() -> None:
    repo = FakeKnowledgeRepository()
    repo.seed_asset(make_asset(str(uuid.uuid4())))
    repo.seed_asset(make_asset(str(uuid.uuid4()), kind=AssetKind.DATASET))
    status, _, payload = _request(
        _knowledge_app(repository=repo),
        f"/api/projects/{PROJECT}/knowledge/assets?asset_kind=dataset",
        headers=_bearer("valid-token"),
    )

    assert status == 200
    assert payload["asset_kind"] == "dataset"
    assert len(payload["items"]) == 1
    assert payload["items"][0]["asset_kind"] == "dataset"


def test_knowledge_assets_reject_invalid_kind() -> None:
    status, _, payload = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets?asset_kind=bogus",
        headers=_bearer("valid-token"),
    )

    assert status == 400
    assert payload["error"] == "INVALID_ASSET_KIND"


def test_knowledge_assets_reject_invalid_pagination() -> None:
    status, _, payload = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets?limit=abc",
        headers=_bearer("valid-token"),
    )

    assert status == 400
    assert payload["error"] == "INVALID_PAGINATION"


def test_knowledge_assets_clamps_limit_and_supports_offsets() -> None:
    repo = FakeKnowledgeRepository()
    for index in range(10):
        repo.seed_asset(make_asset(str(uuid.uuid4())))
    status, _, payload = _request(
        _knowledge_app(repository=repo),
        f"/api/projects/{PROJECT}/knowledge/assets?limit=3&offset=6",
        headers=_bearer("valid-token"),
    )

    assert status == 200
    assert payload["limit"] == 3
    assert payload["offset"] == 6
    assert len(payload["items"]) == 3
    assert payload["has_more"] is True


def test_knowledge_asset_returns_detail_envelope() -> None:
    repo = FakeKnowledgeRepository()
    asset = make_asset(str(uuid.uuid4()))
    repo.seed_asset(asset)
    status, _, payload = _request(
        _knowledge_app(repository=repo),
        f"/api/projects/{PROJECT}/knowledge/assets/{asset.asset_id}",
        headers=_bearer("valid-token"),
    )

    assert status == 200
    assert payload["schema_version"] == SCHEMA_VERSION
    assert payload["tenant_id"] == TENANT_A
    assert payload["asset"]["asset_id"] == asset.asset_id
    assert payload["asset"]["asset_kind"] == "source_artifact"
    assert payload["asset"]["origin_kind"] == "tableau"


def test_knowledge_asset_not_found() -> None:
    status, _, payload = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets/{str(uuid.uuid4())}",
        headers=_bearer("valid-token"),
    )

    assert status == 404
    assert payload["error"] == "RESOURCE_NOT_FOUND"


def test_knowledge_metric_returns_governance_with_lineage() -> None:
    repo = FakeKnowledgeRepository()
    metric_id = str(uuid.uuid4())
    source_asset = make_asset(str(uuid.uuid4()))
    repo.seed_asset(source_asset, version_id="version-visual")
    repo.seed_metric(
        TENANT_A,
        metric_id,
        {
            "metric": {"metric_id": metric_id, "name": "Profit", "expression": "SUM([Profit])",
                       "canonical_version_id": "version-metric"},
            "used_by": [{"from_asset_id": source_asset.asset_id, "kind": "visual"}],
            "business_rules": [{"id": "rule-1", "description": "Exclude returns"}],
            "insights": [],
        },
    )
    status, _, payload = _request(
        _knowledge_app(repository=repo),
        f"/api/projects/{PROJECT}/knowledge/metrics/{metric_id}",
        headers=_bearer("valid-token"),
    )

    assert status == 200
    assert payload["metric"]["metric_id"] == metric_id
    assert len(payload["used_by"]) == 1
    assert len(payload["business_rules"]) == 1
    assert payload["lineage_depth"] == 1
    assert payload["lineage_truncated"] is False


def test_knowledge_metric_not_found() -> None:
    status, _, payload = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/metrics/{uuid.uuid4()}",
        headers=_bearer("valid-token"),
    )

    assert status == 404
    assert payload["error"] == "RESOURCE_NOT_FOUND"


def test_knowledge_routes_are_read_only() -> None:
    status, _, _ = _request(
        _knowledge_app(repository=FakeKnowledgeRepository()),
        f"/api/projects/{PROJECT}/knowledge/assets",
        method="POST",
        headers=_bearer("write-token"),
    )

    assert status == 405


def test_knowledge_routes_absent_without_injected_service() -> None:
    status, _, _ = _request(
        create_app(
            store=FakeStore(),
            verifier=FakeVerifier(),
            allowed_origins=["https://studio.example.test"],
            allowed_hosts=["testserver"],
        ),
        f"/api/projects/{PROJECT}/knowledge/assets",
        headers=_bearer("valid-token"),
    )

    assert status == 404
