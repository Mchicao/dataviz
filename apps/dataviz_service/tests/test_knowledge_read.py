
from __future__ import annotations

import sqlite3
import uuid
from contextlib import contextmanager
from datetime import UTC, datetime
from types import SimpleNamespace

import pytest

from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.read import (
    MAX_LINEAGE_EDGES,
    MAX_LIST_LIMIT,
    KnowledgeReadService,
)
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    Permission,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.knowledge import SCHEMA_VERSION, AssetKind, AssetState, KnowledgeAsset
from core.contracts.provenance import OriginKind

TENANT = "tenant-a"
ORG = "org-a"
PROJECT = "project-a"
NOW = datetime(2026, 9, 4, 12, 0, 0, tzinfo=UTC)


def principal(user_id: str, tenant_id: str = TENANT) -> Principal:
    return Principal(
        id=user_id,
        tenant_id=tenant_id,
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset(),
        expires_at=datetime(2030, 1, 1),
    )


def resource(tenant_id: str = TENANT) -> ResourceRef:
    return ResourceRef(tenant_id=tenant_id, organization_id=ORG, project_id=PROJECT)


def grant(authz: AuthorizationService, user_id: str, *permissions: Permission) -> None:
    for permission in permissions:
        authz.grant_permission(
            PermissionAssignment(
                principal_id=user_id,
                tenant_id=TENANT,
                permission=permission,
                scope=ResourceScope.PROJECT,
                resource_id=PROJECT,
            )
        )


def make_asset(
    asset_id: str,
    *,
    tenant: str = TENANT,
    kind: AssetKind = AssetKind.SOURCE_ARTIFACT,
    natural_key: str | None = None,
    state: AssetState = AssetState.ACTIVE,
) -> KnowledgeAsset:
    if natural_key is None:
        if kind is AssetKind.SOURCE_ARTIFACT:
            natural_key = f"tableau:{'a' * 64}"
        elif kind is AssetKind.DATASET:
            natural_key = "postgres:public-orders"
        elif kind is AssetKind.METRIC:
            natural_key = f"{uuid.uuid4()}:metrics/profit"
        else:
            raise AssertionError(f"no fixture natural_key for {kind}")
    fingerprint = 'a' * 64 if kind is AssetKind.SOURCE_ARTIFACT else 'b' * 64
    return KnowledgeAsset(
        asset_id=asset_id,
        tenant_id=tenant,
        asset_kind=kind,
        natural_key=natural_key,
        display_name="Asset",
        content_fingerprint=fingerprint,
        origin_kind=OriginKind.TABLEAU.value if kind is AssetKind.SOURCE_ARTIFACT else OriginKind.UNKNOWN.value,
        first_seen_at=NOW,
        last_seen_at=NOW,
        state=state,
        created_by="user:alice",
    )


class FakeKnowledgeReadRepository:

    def __init__(self) -> None:
        self.assets: dict[tuple[str, str], KnowledgeAsset] = {}
        self.metric_details: dict[tuple[str, str], dict] = {}

    def seed_asset(self, asset: KnowledgeAsset) -> None:
        self.assets[(asset.tenant_id, asset.asset_id)] = asset

    def seed_metric(self, tenant_id: str, metric_id: str, detail: dict) -> None:
        self.metric_details[(tenant_id, metric_id)] = detail

    def get_asset(self, tenant_id: str, asset_id: str) -> KnowledgeAsset | None:
        return self.assets.get((tenant_id, asset_id))

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None:
        return "local-version" if (tenant_id, asset_id) in self.assets else None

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

    def describe_metric(self, tenant_id: str, metric_id: str) -> dict:
        if (tenant_id, metric_id) not in self.metric_details:
            raise ValueError("metric not found in tenant")
        return self.metric_details[(tenant_id, metric_id)]


@pytest.fixture
def read_service() -> KnowledgeReadService:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    repository = FakeKnowledgeReadRepository()
    return KnowledgeReadService(authorization=authz, repository=repository,
                                project_authority=SimpleNamespace(
                                    get_version=lambda *args: SimpleNamespace(project_id=PROJECT),
                                ))


def test_list_assets_requires_read_permission(read_service: KnowledgeReadService) -> None:
    with pytest.raises(AccessDeniedError):
        read_service.list_assets(principal("u1"), resource())


def test_list_assets_cross_tenant_denied(read_service: KnowledgeReadService) -> None:
    with pytest.raises(AccessDeniedError):
        read_service.list_assets(principal("u1", tenant_id="tenant-b"), resource(tenant_id=TENANT))


def test_list_assets_returns_tenant_scoped_page(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    a1 = make_asset(str(uuid.uuid4()))
    a2 = make_asset(str(uuid.uuid4()), tenant="tenant-b")
    read_service._repository.seed_asset(a1)
    read_service._repository.seed_asset(a2)

    result = read_service.list_assets(principal("u1"), resource())

    assert [item.asset_id for item in result.items] == [a1.asset_id]
    assert result.has_more is False
    assert result.tenant_id == TENANT
    assert result.schema_version == SCHEMA_VERSION
    assert result.as_of.tzinfo is not None


def test_list_assets_kind_filter_and_excludes_deleted(
    read_service: KnowledgeReadService,
) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    source = make_asset(str(uuid.uuid4()), kind=AssetKind.SOURCE_ARTIFACT)
    dataset = make_asset(str(uuid.uuid4()), kind=AssetKind.DATASET)
    deleted = make_asset(str(uuid.uuid4()), state=AssetState.DELETED)
    for asset in (source, dataset, deleted):
        read_service._repository.seed_asset(asset)

    result = read_service.list_assets(principal("u1"), resource(), asset_kind=AssetKind.DATASET)

    assert [item.asset_id for item in result.items] == [dataset.asset_id]
    assert result.asset_kind is AssetKind.DATASET


def test_list_assets_clamps_limit_and_reports_has_more(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    for i in range(3):
        read_service._repository.seed_asset(make_asset(f"00000000-0000-0000-0000-00000000000{i}"))

    page1 = read_service.list_assets(principal("u1"), resource(), limit=2)
    assert len(page1.items) == 2
    assert page1.has_more is True
    assert page1.limit == 2

    page2 = read_service.list_assets(principal("u1"), resource(), limit=2, offset=2)
    assert len(page2.items) == 1
    assert page2.has_more is False

    huge = read_service.list_assets(principal("u1"), resource(), limit=10_000)
    assert len(huge.items) == 3
    assert huge.limit == MAX_LIST_LIMIT


def test_list_assets_rejects_negative_offset(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    with pytest.raises(ValueError):
        read_service.list_assets(principal("u1"), resource(), offset=-1)


def test_get_asset_returns_envelope(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    asset = make_asset(str(uuid.uuid4()))
    read_service._repository.seed_asset(asset)

    result = read_service.get_asset(principal("u1"), resource(), asset_id=asset.asset_id)

    assert result.asset == asset
    assert result.tenant_id == TENANT
    assert result.schema_version == SCHEMA_VERSION


def test_get_asset_not_found_raises_404(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    with pytest.raises(ResourceNotFoundError) as excinfo:
        read_service.get_asset(principal("u1"), resource(), asset_id=str(uuid.uuid4()))
    assert excinfo.value.status_code == 404
    assert excinfo.value.error_code == "RESOURCE_NOT_FOUND"


def test_get_asset_requires_read_permission(read_service: KnowledgeReadService) -> None:
    with pytest.raises(AccessDeniedError):
        read_service.get_asset(principal("u1"), resource(), asset_id=str(uuid.uuid4()))


def test_get_metric_returns_bounded_lineage(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    metric_id = str(uuid.uuid4())
    used_by = [{"edge_id": f"e{i}", "from_asset_id": str(uuid.uuid4())} for i in range(3)]
    for edge in used_by:
        read_service._repository.seed_asset(make_asset(edge["from_asset_id"]))
    read_service._repository.seed_metric(
        TENANT,
        metric_id,
        {
            "metric": {"metric_id": metric_id, "node_path": "metrics/profit", "canonical_version_id": "local-version"},
            "used_by": used_by,
            "business_rules": [{"rule_id": "r1"}],
            "insights": [{"insight_id": "i1"}],
        },
    )

    result = read_service.get_metric(principal("u1"), resource(), metric_id=metric_id)

    assert result.metric["metric_id"] == metric_id
    assert len(result.used_by) == 3
    assert result.lineage_depth == 1
    assert result.lineage_truncated is False
    assert result.schema_version == SCHEMA_VERSION


def test_get_metric_caps_usage_edges(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    metric_id = str(uuid.uuid4())
    many_edges = [{"edge_id": f"e{i}", "from_asset_id": str(uuid.uuid4())} for i in range(MAX_LINEAGE_EDGES + 5)]
    for edge in many_edges:
        read_service._repository.seed_asset(make_asset(edge["from_asset_id"]))
    read_service._repository.seed_metric(
        TENANT,
        metric_id,
        {
            "metric": {"metric_id": metric_id, "canonical_version_id": "local-version"},
            "used_by": many_edges,
            "business_rules": [],
            "insights": [],
        },
    )

    result = read_service.get_metric(principal("u1"), resource(), metric_id=metric_id)

    assert len(result.used_by) == MAX_LINEAGE_EDGES
    assert result.lineage_truncated is True


def test_get_metric_not_found_maps_to_404(read_service: KnowledgeReadService) -> None:
    grant(read_service._authorization, "u1", Permission.READ)
    with pytest.raises(ResourceNotFoundError) as excinfo:
        read_service.get_metric(principal("u1"), resource(), metric_id=str(uuid.uuid4()))
    assert excinfo.value.status_code == 404


def test_get_metric_requires_read_permission(read_service: KnowledgeReadService) -> None:
    with pytest.raises(AccessDeniedError):
        read_service.get_metric(principal("u1"), resource(), metric_id=str(uuid.uuid4()))


@pytest.mark.parametrize("operation", ["list_assets", "get_asset", "get_metric"])
def test_project_filter_cannot_escape_authorized_resource(read_service, operation):
    grant(read_service._authorization, "u1", Permission.READ)
    identifiers = {"get_asset": {"asset_id": str(uuid.uuid4())},
                   "get_metric": {"metric_id": str(uuid.uuid4())}}
    with pytest.raises(AccessDeniedError):
        getattr(read_service, operation)(
            principal("u1"), resource(), project_id="private-project",
            **identifiers.get(operation, {}),
        )


def test_project_metric_lineage_excludes_foreign_and_unresolved_assets(read_service):
    grant(read_service._authorization, "u1", Permission.READ)
    metric_id = str(uuid.uuid4())
    local_id, foreign_id, unresolved_id = (str(uuid.uuid4()) for _ in range(3))
    versions = {local_id: "local-version", foreign_id: "private-version"}
    projects = {"local-version": PROJECT, "private-version": "private-project"}
    read_service._project_authority = SimpleNamespace(
        get_version=lambda tenant, version: SimpleNamespace(project_id=projects[version]),
    )
    read_service._repository.get_asset_version_ref = lambda tenant, asset: versions.get(asset)
    for asset_id in (local_id, foreign_id):
        read_service._repository.seed_asset(make_asset(asset_id))
    local_edge = {"edge_id": "local", "from_asset_id": local_id}
    read_service._repository.seed_metric(TENANT, metric_id, {
        "metric": {"metric_id": metric_id, "canonical_version_id": "local-version"},
        "used_by": [
            {"edge_id": "private", "from_asset_id": foreign_id},
            {"edge_id": "unresolved", "from_asset_id": unresolved_id},
            {"edge_id": "missing-source"},
            local_edge,
        ],
    })

    result = read_service.get_metric(
        principal("u1"), resource(), metric_id=metric_id, project_id=PROJECT,
    )
    assert result.used_by == [local_edge]
    assert result.lineage_truncated is False

    org_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG)
    with pytest.raises(AccessDeniedError):
        read_service.get_metric(principal("u1"), org_resource, metric_id=metric_id)
    read_service._authorization.grant_permission(PermissionAssignment(
        principal_id="u1", tenant_id=TENANT, permission=Permission.READ,
        scope=ResourceScope.ORGANIZATION, resource_id=ORG,
    ))
    tenant_result = read_service.get_metric(principal("u1"), org_resource, metric_id=metric_id)
    assert [edge["edge_id"] for edge in tenant_result.used_by] == ["private", "local"]


@pytest.mark.parametrize("foreign_count,local_count", [(0, 1000), (900, 100), (899, 101)])
def test_project_lineage_fallback_memoizes_versions_and_stops_at_sentinel(
    read_service, foreign_count, local_count,
):
    grant(read_service._authorization, "u1", Permission.READ)
    edges = [{"edge_id": str(i), "from_asset_id": str(i)}
             for i in range(foreign_count + local_count)]
    lookups, versions = [], []

    def asset_version(tenant, asset):
        assert tenant == TENANT
        lookups.append(asset)
        return "foreign-version" if int(asset) < foreign_count else "local-version"

    def version(tenant, identifier):
        assert tenant == TENANT
        versions.append(identifier)
        return SimpleNamespace(project_id=PROJECT if identifier == "local-version" else "private")

    read_service._repository.get_asset_version_ref = asset_version
    read_service._repository.get_asset = lambda tenant, asset: SimpleNamespace(asset_id=asset)
    read_service._project_authority = SimpleNamespace(get_version=version)
    read_service._repository.seed_metric(TENANT, "metric", {
        "metric": {"canonical_version_id": "local-version"}, "used_by": edges,
    })
    result = read_service.get_metric(principal("u1"), resource(), metric_id="metric", project_id=PROJECT)
    assert result.used_by == edges[foreign_count:foreign_count + MAX_LINEAGE_EDGES]
    assert result.lineage_truncated is (local_count > MAX_LINEAGE_EDGES)
    assert len(lookups) == foreign_count + min(local_count, MAX_LINEAGE_EDGES + 1)
    assert versions.count("local-version") <= 2
    assert versions.count("foreign-version") <= 1


def test_project_lineage_fallback_excludes_suppressed_assets_before_truncation(read_service):
    grant(read_service._authorization, "u1", Permission.READ)
    visible = [{"from_asset_id": f"visible-{i}"} for i in range(MAX_LINEAGE_EDGES)]
    hidden = [{"from_asset_id": f"hidden-{i}"} for i in range(MAX_LINEAGE_EDGES + 1)]
    read_service._repository.get_asset = lambda tenant, asset: (
        SimpleNamespace(asset_id=asset) if asset.startswith("visible-") else None
    )
    read_service._repository.get_asset_version_ref = lambda *args: "local"
    read_service._project_authority = SimpleNamespace(get_version=lambda *args: SimpleNamespace(project_id=PROJECT))
    read_service._repository.seed_metric(TENANT, "metric", {
        "metric": {"canonical_version_id": "local"}, "used_by": hidden + visible,
    })
    result = read_service.get_metric(principal("u1"), resource(), metric_id="metric", project_id=PROJECT)
    assert result.used_by == visible
    assert not result.lineage_truncated


def test_postgres_project_lineage_join_is_bounded_and_tenant_scoped(read_service, monkeypatch):
    grant(read_service._authorization, "u1", Permission.READ)
    connection = sqlite3.connect(":memory:")
    connection.row_factory = sqlite3.Row
    statements = []
    try:
        connection.executescript("""
            CREATE TABLE knowledge_assets (tenant_id, asset_id, canonical_version_id,
                display_name, description, natural_key, asset_kind);
            CREATE TABLE versions (tenant_id, id, project_id, semantic_model);
            CREATE TABLE knowledge_metric_registry (tenant_id, metric_id, asset_id, canonical_version_id);
            CREATE TABLE knowledge_lineage_edges (tenant_id, edge_id, from_asset_id,
                to_asset_id, edge_kind, evidence_ref, observed_at);
            CREATE TABLE knowledge_insights (tenant_id, metric_ref, insight_id, statement,
                grain, filter_context, time_range, certification, as_of);
            CREATE TABLE knowledge_business_rules (tenant_id, canonical_version_id,
                rule_id, node_path, statement, references_rls, owner);
        """)
        connection.executemany("INSERT INTO versions VALUES (?,?,?,?)", [
            (TENANT, "local", PROJECT, '{"rls_intents":[]}'),
            (TENANT, "foreign", "private", '{"rls_intents":[]}'),
            (TENANT, "rls", PROJECT, '{"rls_intents":[{}]}'),
            ("other-tenant", "foreign", PROJECT, '{"rls_intents":[]}'),
        ])
        connection.execute("INSERT INTO knowledge_metric_registry VALUES (?,?,?,?)",
                           (TENANT, "metric", "metric-asset", "local"))
        connection.executemany("INSERT INTO knowledge_assets VALUES (?,?,?,?,?,?,?)", [
            (TENANT, "metric-asset", "local", "Metric", "", "metric", "metric"),
            *[(TENANT, str(i), "foreign" if i < 900 else "local", "", "", "", "visual") for i in range(1000)],
            ("other-tenant", "0", "foreign", "", "", "", "visual"),
        ])
        connection.executemany("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)", [
            (TENANT, f"e{i}", str(i), "metric-asset", "uses", "evidence", i) for i in range(1000)
        ])

        class Cursor:
            def execute(self, query, params):
                self.cursor = connection.execute(query.replace("%s", "?").replace("'[]'::jsonb", "'[]'"), params)

            def fetchone(self):
                return self.cursor.fetchone()

            def fetchall(self):
                return self.cursor.fetchall()

        class Store(PostgresStore):
            def __init__(self):
                self.transactions = 0

            @contextmanager
            def transaction(self, tenant):
                assert tenant == TENANT
                self.transactions += 1
                yield Cursor()

        store = Store()
        registry = PostgresKnowledgeRegistry(store)
        monkeypatch.setattr(registry, "_version_snapshot", lambda *args: (
            {"project_id": PROJECT}, SimpleNamespace(rls_intents=[]), None, None,
        ))
        monkeypatch.setattr(registry, "get_asset_version_ref",
                            lambda *args: pytest.fail("per-edge lookup on batch path"))
        read_service._repository = registry
        read_service._project_authority = SimpleNamespace(
            get_version=lambda *args: SimpleNamespace(project_id=PROJECT),
        )
        connection.set_trace_callback(statements.append)
        result = read_service.get_metric(principal("u1"), resource(), metric_id="metric", project_id=PROJECT)
        assert [edge["edge_id"] for edge in result.used_by] == [f"e{i}" for i in range(900, 1000)]
        assert not result.lineage_truncated
        assert store.transactions == 1
        assert len([sql for sql in statements if "FROM knowledge_lineage_edges e" in sql]) == 1

        connection.execute("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "sentinel", "999", "metric-asset", "uses", "evidence", 1000))
        result = read_service.get_metric(principal("u1"), resource(), metric_id="metric", project_id=PROJECT)
        assert result.lineage_truncated
        assert len(result.used_by) == MAX_LINEAGE_EDGES
        assert store.transactions == 2
        tenant_detail = registry.describe_metric(TENANT, "metric")
        assert len(tenant_detail["used_by"]) == MAX_LINEAGE_EDGES + 1
        assert tenant_detail["used_by"][0]["edge_id"] == "e0"
        connection.execute("INSERT INTO knowledge_assets VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "hidden", "rls", "", "", "", "insight"))
        connection.execute("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "hidden-edge", "hidden", "metric-asset", "uses", "hidden-evidence", -1))
        result = read_service.get_metric(principal("u1"), resource(), metric_id="metric", project_id=PROJECT)
        assert all(edge["from_asset_id"] != "hidden" for edge in result.used_by)
        assert len(result.used_by) == MAX_LINEAGE_EDGES
        tenant_detail = registry.describe_metric(TENANT, "metric")
        assert all(edge["from_asset_id"] != "hidden" for edge in tenant_detail["used_by"])
        assert len(tenant_detail["used_by"]) == MAX_LINEAGE_EDGES + 1

        connection.execute("DELETE FROM knowledge_lineage_edges WHERE observed_at<900 OR observed_at>=1000")
        connection.executemany("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)", [
            (TENANT, f"hidden-{i}", "hidden", "metric-asset", "uses", "hidden-evidence", -i - 1)
            for i in range(MAX_LINEAGE_EDGES + 1)
        ])
        org_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG)
        read_service._authorization.grant_permission(PermissionAssignment(
            principal_id="u1", tenant_id=TENANT, permission=Permission.READ,
            scope=ResourceScope.ORGANIZATION, resource_id=ORG,
        ))
        before = store.transactions
        org_detail = read_service.get_metric(principal("u1"), org_resource, metric_id="metric")
        assert len(org_detail.used_by) == MAX_LINEAGE_EDGES
        assert not org_detail.lineage_truncated
        assert store.transactions == before + 1

        connection.execute("INSERT INTO versions VALUES (?,?,?,?)", (TENANT, "local-2", PROJECT, '{"rls_intents":[]}'))
        connection.execute("INSERT INTO knowledge_assets VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "sibling", "local-2", "", "", "", "visual"))
        connection.execute("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "sibling-edge", "sibling", "metric-asset", "uses", "sibling-evidence", -102))
        version_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG, project_id=PROJECT, version_id="local")
        before = store.transactions
        version_detail = read_service.get_metric(principal("u1"), version_resource, metric_id="metric")
        assert len(version_detail.used_by) == MAX_LINEAGE_EDGES
        assert not version_detail.lineage_truncated
        assert all(edge["from_asset_id"] != "sibling" for edge in version_detail.used_by)
        assert store.transactions == before + 1

        connection.execute("INSERT INTO knowledge_assets VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "unversioned", None, "", "", "", "visual"))
        connection.execute("INSERT INTO knowledge_lineage_edges VALUES (?,?,?,?,?,?,?)",
                           (TENANT, "unversioned-edge", "unversioned", "metric-asset", "uses", "evidence", -103))
        org_detail = registry.describe_metric(TENANT, "metric")
        assert org_detail["used_by"][0]["from_asset_id"] == "unversioned"
    finally:
        connection.close()


def test_project_asset_page_fallback_caches_version_resolution(read_service):
    grant(read_service._authorization, "u1", Permission.READ)
    for i in range(1005):
        read_service._repository.seed_asset(make_asset(str(uuid.UUID(int=i))))
    versions = []

    def resolve(tenant, version):
        assert tenant == TENANT
        versions.append(version)
        return SimpleNamespace(project_id=PROJECT if version == "local" else "private")

    read_service._project_authority = SimpleNamespace(get_version=resolve)
    read_service._repository.get_asset_version_ref = lambda tenant, asset: "foreign" if uuid.UUID(asset).int < 1000 else "local"
    page = read_service.list_assets(principal("u1"), resource(), project_id=PROJECT, limit=2, offset=1)
    assert [asset.asset_id for asset in page.items] == [str(uuid.UUID(int=i)) for i in (1001, 1002)]
    assert page.has_more
    assert versions == ["foreign", "local"]


def test_postgres_project_asset_pagination_filters_before_offset(read_service, monkeypatch):
    grant(read_service._authorization, "u1", Permission.READ)
    connection = sqlite3.connect(":memory:")
    connection.row_factory = sqlite3.Row
    try:
        connection.executescript("""
            CREATE TABLE knowledge_assets (schema_version, asset_id, tenant_id, asset_kind,
                natural_key, display_name, description, content_fingerprint, origin_kind,
                first_seen_at, last_seen_at, state, created_by, canonical_version_id);
            CREATE TABLE versions (tenant_id, id, project_id, semantic_model);
        """)
        connection.executemany("INSERT INTO versions VALUES (?,?,?,?)", [
            (TENANT, "local", PROJECT, '{"rls_intents":[]}'),
            (TENANT, "private", "private", '{"rls_intents":[]}'),
            (TENANT, "rls", PROJECT, '{"rls_intents":[{}]}'),
            ("other-tenant", "private", PROJECT, '{"rls_intents":[]}'),
        ])

        def seed(index, *, kind=AssetKind.SOURCE_ARTIFACT, version="local", state=AssetState.ACTIVE,
                 tenant=TENANT):
            asset = make_asset(str(uuid.UUID(int=index)), kind=kind, tenant=tenant, state=state,
                               natural_key="insight:" + "b" * 64 if kind is AssetKind.INSIGHT else None)
            payload = asset.model_dump(mode="json")
            connection.execute("INSERT INTO knowledge_assets VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)", (
                *(payload[name] for name in ("schema_version", "asset_id", "tenant_id", "asset_kind",
                  "natural_key", "display_name", "description", "content_fingerprint", "origin_kind",
                  "first_seen_at", "last_seen_at", "state", "created_by")), version,
            ))

        for i in range(1000):
            seed(i, version="private")
        for i in range(1000, 1003):
            seed(i)
        for i in (1003, 1004):
            seed(i, kind=AssetKind.DATASET)
        seed(1005, state=AssetState.DELETED)
        seed(1006, kind=AssetKind.INSIGHT)
        seed(1007, kind=AssetKind.INSIGHT, version="rls")
        seed(1008, version=None)
        seed(0, tenant="other-tenant", version="private")

        class Cursor:
            def execute(self, query, params):
                self.cursor = connection.execute(query.replace("%s", "?").replace("'[]'::jsonb", "'[]'"), params)

            def fetchall(self):
                return self.cursor.fetchall()

        class Store(PostgresStore):
            def __init__(self):
                self.transactions = 0

            @contextmanager
            def transaction(self, tenant):
                assert tenant == TENANT
                self.transactions += 1
                yield Cursor()

        store = Store()
        registry = PostgresKnowledgeRegistry(store)
        monkeypatch.setattr(registry, "get_asset_version_ref", lambda *args: pytest.fail("per-asset lookup"))
        read_service._repository = registry
        page = read_service.list_assets(principal("u1"), resource(), project_id=PROJECT, limit=2, offset=1)
        assert [asset.asset_id for asset in page.items] == [str(uuid.UUID(int=i)) for i in (1001, 1002)]
        assert page.has_more
        assert store.transactions == 1
        sources = read_service.list_assets(principal("u1"), resource(), project_id=PROJECT,
                                           asset_kind=AssetKind.SOURCE_ARTIFACT, limit=2, offset=1)
        assert sources.items == page.items
        assert not sources.has_more
        final = read_service.list_assets(principal("u1"), resource(), project_id=PROJECT, limit=2, offset=5)
        assert [asset.asset_id for asset in final.items] == [str(uuid.UUID(int=1006))]
        assert not final.has_more
        assert store.transactions == 3
        connection.execute("INSERT INTO versions VALUES (?,?,?,?)", (TENANT, "local-2", PROJECT, '{"rls_intents":[]}'))
        seed(1009, version="local-2")
        version_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG, project_id=PROJECT, version_id="local")
        page = read_service.list_assets(principal("u1"), version_resource, limit=100)
        assert [asset.asset_id for asset in page.items] == [str(uuid.UUID(int=i)) for i in range(1000, 1005)] + [str(uuid.UUID(int=1006))]
        assert not page.has_more
        assert store.transactions == 4
    finally:
        connection.close()


@pytest.mark.parametrize("operation", ["list_assets", "get_asset", "get_metric"])
def test_omitted_project_filter_keeps_authorized_project_scope(read_service, operation):
    grant(read_service._authorization, "u1", Permission.READ)
    asset_a, asset_b = (make_asset(str(uuid.uuid4())) for _ in range(2))
    for asset in (asset_a, asset_b):
        read_service._repository.seed_asset(asset)
    versions = {asset_a.asset_id: "version-a", asset_b.asset_id: "version-b"}
    read_service._repository.get_asset_version_ref = lambda tenant, asset: versions.get(asset)
    read_service._project_authority = SimpleNamespace(
        get_version=lambda tenant, version: SimpleNamespace(project_id=PROJECT if version == "version-a" else "project-b"),
    )
    read_service._repository.seed_metric(TENANT, "metric-b", {
        "metric": {"canonical_version_id": "version-b"}, "used_by": [],
    })

    if operation == "list_assets":
        result = read_service.list_assets(principal("u1"), resource())
        assert [asset.asset_id for asset in result.items] == [asset_a.asset_id]
    else:
        kwargs = {"asset_id": asset_b.asset_id} if operation == "get_asset" else {"metric_id": "metric-b"}
        with pytest.raises(ResourceNotFoundError):
            getattr(read_service, operation)(principal("u1"), resource(), **kwargs)


@pytest.mark.parametrize("with_project", [False, True])
@pytest.mark.parametrize("grant_scope", [ResourceScope.VERSION, ResourceScope.PROJECT])
def test_version_only_permission_keeps_assets_metrics_and_lineage_within_version(read_service, with_project, grant_scope):
    read_service._authorization.grant_permission(PermissionAssignment(
        principal_id="u1", tenant_id=TENANT, permission=Permission.READ,
        scope=grant_scope, resource_id="version-a" if grant_scope == ResourceScope.VERSION else PROJECT,
    ))
    scoped_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG,
                                  project_id=PROJECT if with_project else None, version_id="version-a")
    a, a2 = (make_asset(str(uuid.uuid4())) for _ in range(2))
    for asset in (a, a2):
        read_service._repository.seed_asset(asset)
    versions = {a.asset_id: "version-a", a2.asset_id: "version-a2"}
    read_service._repository.get_asset_version_ref = lambda tenant, asset: versions.get(asset)
    read_service._project_authority = SimpleNamespace(get_version=lambda *args: SimpleNamespace(project_id=PROJECT))
    read_service._repository.seed_metric(TENANT, "metric-a", {
        "metric": {"canonical_version_id": "version-a"},
        "used_by": [{"from_asset_id": a.asset_id}, {"from_asset_id": a2.asset_id}],
    })
    read_service._repository.seed_metric(TENANT, "metric-a2", {
        "metric": {"canonical_version_id": "version-a2"}, "used_by": [],
    })

    assert [asset.asset_id for asset in read_service.list_assets(principal("u1"), scoped_resource).items] == [a.asset_id]
    with pytest.raises(ResourceNotFoundError):
        read_service.get_asset(principal("u1"), scoped_resource, asset_id=a2.asset_id)
    with pytest.raises(ResourceNotFoundError):
        read_service.get_metric(principal("u1"), scoped_resource, metric_id="metric-a2")
    result = read_service.get_metric(principal("u1"), scoped_resource, metric_id="metric-a")
    assert result.used_by == [{"from_asset_id": a.asset_id}]


def test_project_scope_without_version_authority_fails_closed(read_service):
    grant(read_service._authorization, "u1", Permission.READ)
    read_service._project_authority = None
    with pytest.raises(AccessDeniedError):
        read_service.list_assets(principal("u1"), resource())


def test_unscoped_fallback_lineage_checks_source_visibility_before_sentinel(read_service):
    org_resource = ResourceRef(tenant_id=TENANT, organization_id=ORG)
    read_service._authorization.grant_permission(PermissionAssignment(
        principal_id="u1", tenant_id=TENANT, permission=Permission.READ,
        scope=ResourceScope.ORGANIZATION, resource_id=ORG,
    ))
    visible = [{"from_asset_id": f"visible-{i}"} for i in range(MAX_LINEAGE_EDGES)]
    hidden = [{"from_asset_id": f"hidden-{i}"} for i in range(MAX_LINEAGE_EDGES + 1)]
    read_service._repository.get_asset = lambda tenant, asset: SimpleNamespace(asset_id=asset) if asset.startswith("visible-") else None
    read_service._repository.seed_metric(TENANT, "metric", {
        "metric": {"canonical_version_id": "local"}, "used_by": hidden + visible,
    })

    result = read_service.get_metric(principal("u1"), org_resource, metric_id="metric")
    assert result.used_by == visible
    assert not result.lineage_truncated
