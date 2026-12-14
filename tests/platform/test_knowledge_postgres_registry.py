from __future__ import annotations

import hashlib
import json
import uuid
from datetime import UTC, datetime

import psycopg2
import pytest
from psycopg2 import sql
from psycopg2.extras import Json

from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.registry import RegistrationConflict
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.knowledge import (
    AssetKind,
    BusinessRule,
    CalendarGrain,
    EvidenceArtifact,
    EvidenceKind,
    InsightRecord,
    KnowledgeAsset,
    LineageEdge,
    LineageEdgeKind,
    MetricCertification,
    MetricRegistryEntry,
    SemanticEntity,
    SemanticEntityType,
    TimeRange,
    ValueRef,
)
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Grain,
    Metric,
    Relationship,
    SemanticModel,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


pytestmark = pytest.mark.usefixtures("s04_listener")


def _digest(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _semantic(label: str) -> SemanticModel:
    revenue = Expression(kind="field_ref", entity="Sales", name="Revenue")
    cost = Expression(kind="field_ref", entity="Sales", name="Cost")
    gross_margin = Expression(
        kind="binary",
        op="sub",
        children=(
            Expression(kind="agg", name="sum", children=(revenue,)),
            Expression(kind="agg", name="sum", children=(cost,)),
        ),
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name=f"SalesModel{label}",
        entities=[
            Entity(
                name="Sales",
                fields=[
                    Field(name="Revenue", data_type=DataType.DECIMAL),
                    Field(name="Cost", data_type=DataType.DECIMAL),
                ],
            )
        ],
        metrics=[Metric(name="GrossMargin", expression=gross_margin, data_type=DataType.DECIMAL)],
    )


def _node_checksum(payload: dict) -> str:
    blob = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(blob.encode("utf-8")).hexdigest()


def _projection_semantic(
    label: str, *, entity_name: str = "Sales", metric_name: str = "GrossMargin"
) -> SemanticModel:
    gross_margin = Expression(
        kind="binary",
        op="sub",
        children=(
            Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", entity=entity_name, name="Revenue"),),
            ),
            Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", entity=entity_name, name="Cost"),),
            ),
        ),
    )
    units_total = Expression(
        kind="agg",
        name="sum",
        children=(Expression(kind="field_ref", entity=entity_name, name="Units"),),
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name=f"SalesModel{label}",
        entities=[
            Entity(
                name=entity_name,
                description="Sales transactions by market.",
                grain=Grain(fields=["Market"]),
                fields=[
                    Field(name="Revenue", data_type=DataType.DECIMAL),
                    Field(name="Cost", data_type=DataType.DECIMAL),
                    Field(name="Market", data_type=DataType.STRING),
                    Field(name="Units", data_type=DataType.INTEGER),
                ],
            ),
            Entity(
                name="Geo",
                description="Geographic regions.",
                fields=[Field(name="Country", data_type=DataType.STRING)],
            ),
        ],
        relationships=[
            Relationship(
                name="SalesToGeo",
                from_entity=entity_name,
                from_fields=["Market"],
                to_entity="Geo",
                to_fields=["Country"],
            ),
        ],
        metrics=[
            Metric(name=metric_name, expression=gross_margin, data_type=DataType.DECIMAL),
            Metric(name="UnitsTotal", expression=units_total, data_type=DataType.INTEGER),
        ],
    )


def _seed_custom_version(
    store: PostgresStore,
    *,
    tenant_id: str,
    project_id: str,
    version_id: str,
    version_number: int,
    semantic: SemanticModel,
    checksum_override: str | None = None,
) -> tuple[SemanticModel, str]:
    store.migrate()
    presentation = PresentationIR(
        doc_id=f"doc-{project_id}",
        title=f"Sales {semantic.name}",
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=f"doc-{project_id}",
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    checksum = checksum_override or publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    with store.transaction(tenant_id) as cursor:
        cursor.execute(
            "INSERT INTO tenants(id,name) VALUES (%s,%s) ON CONFLICT (id) DO NOTHING",
            (tenant_id, "Knowledge Test"),
        )
        cursor.execute(
            """INSERT INTO projects(tenant_id,id,name) VALUES (%s,%s,%s)
               ON CONFLICT (tenant_id,id) DO NOTHING""",
            (tenant_id, project_id, "Knowledge Project"),
        )
        cursor.execute(
            """INSERT INTO versions(
                   tenant_id, project_id, id, version_number, checksum,
                   semantic_model, presentation_ir, interaction_ir
               ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
            (
                tenant_id,
                project_id,
                version_id,
                version_number,
                checksum,
                Json(semantic.to_dict()),
                Json(presentation.to_dict()),
                Json(interaction.to_dict()),
            ),
        )
    return semantic, checksum


def _seed_version(
    store: PostgresStore,
    *,
    tenant_id: str,
    project_id: str,
    version_id: str,
    version_number: int,
    label: str,
) -> tuple[SemanticModel, str]:
    return _seed_custom_version(
        store,
        tenant_id=tenant_id,
        project_id=project_id,
        version_id=version_id,
        version_number=version_number,
        semantic=_semantic(label),
    )


def _metric_checksum(semantic: SemanticModel) -> str:
    payload = next(item for item in semantic.to_dict()["metrics"] if item["name"] == "GrossMargin")
    blob = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(blob.encode("utf-8")).hexdigest()


def test_knowledge_registry_uses_durable_three_ir_version_and_rls() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_a = f"t_kp_a_{run}"
    tenant_b = f"t_kp_b_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _, checksum = _seed_version(
            store,
            tenant_id=tenant_a,
            project_id=project,
            version_id=version_id,
            version_number=1,
            label="A",
        )
        with store.transaction(tenant_b) as cursor:
            cursor.execute(
                "INSERT INTO tenants(id,name) VALUES (%s,%s) ON CONFLICT (id) DO NOTHING",
                (tenant_b, "Tenant B"),
            )
        registry = PostgresKnowledgeRegistry(store)
        asset = registry.register_canonical_version(
            tenant_id=tenant_a,
            version_id=version_id,
            origin_kind=OriginKind.POWER_BI,
            created_by="user:author",
        )
        assert asset.natural_key == f"semantic:{checksum}"
        assert asset.content_fingerprint == checksum
        assert registry.get_asset_version_ref(tenant_a, asset.asset_id) == version_id

        role = f"kp_rls_{run}"
        password = f"kp_{uuid.uuid4().hex}"
        admin = psycopg2.connect(S04_DSN)
        admin.autocommit = True
        try:
            with admin.cursor() as cursor:
                cursor.execute(
                    sql.SQL("CREATE ROLE {} LOGIN PASSWORD %s NOSUPERUSER NOBYPASSRLS").format(
                        sql.Identifier(role)
                    ),
                    (password,),
                )
                cursor.execute(
                    sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role))
                )
                cursor.execute(
                    sql.SQL("GRANT SELECT ON knowledge_assets TO {}").format(sql.Identifier(role))
                )
            app = psycopg2.connect(
                host=S04_HOST,
                port=S04_PORT,
                dbname="dataviz_s04",
                user=role,
                password=password,
            )
            try:
                with app, app.cursor() as cursor:
                    cursor.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant_b,))
                    cursor.execute(
                        "SELECT count(*) FROM knowledge_assets WHERE tenant_id=%s",
                        (tenant_a,),
                    )
                    assert cursor.fetchone()[0] == 0
                    cursor.execute("SELECT set_config('app.tenant_id', '', true)")
                    cursor.execute("SELECT count(*) FROM knowledge_assets")
                    assert cursor.fetchone()[0] == 0
            finally:
                app.close()
        finally:
            with admin.cursor() as cursor:
                cursor.execute(
                    sql.SQL("REVOKE SELECT ON knowledge_assets FROM {}").format(
                        sql.Identifier(role)
                    )
                )
                cursor.execute(
                    sql.SQL("REVOKE USAGE ON SCHEMA public FROM {}").format(
                        sql.Identifier(role)
                    )
                )
                cursor.execute(sql.SQL("DROP ROLE IF EXISTS {}").format(sql.Identifier(role)))
            admin.close()
    finally:
        store.close()


def test_metric_rule_insight_are_grounded_in_real_canonical_nodes() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_kp_metric_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        semantic, checksum = _seed_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            label="Metric",
        )
        registry = PostgresKnowledgeRegistry(store)
        semantic_asset = registry.register_canonical_version(
            tenant_id=tenant,
            version_id=version_id,
            origin_kind=OriginKind.UNKNOWN,
            created_by="user:author",
        )
        metric_checksum = _metric_checksum(semantic)
        now = datetime.now(UTC)
        metric_asset = KnowledgeAsset(
            asset_id=str(uuid.uuid4()),
            tenant_id=tenant,
            asset_kind=AssetKind.METRIC,
            natural_key=f"{semantic_asset.asset_id}:metrics/GrossMargin",
            display_name="Gross Margin",
            description="Revenue minus Cost",
            content_fingerprint=metric_checksum,
            origin_kind=OriginKind.UNKNOWN,
            first_seen_at=now,
            last_seen_at=now,
            created_by="user:author",
        )
        metric_asset = registry.register_asset(
            metric_asset,
            actor="user:author",
            canonical_version_id=version_id,
        )
        metric = MetricRegistryEntry(
            metric_id=str(uuid.uuid4()),
            tenant_id=tenant,
            asset_id=metric_asset.asset_id,
            ir_version=checksum,
            node_path="metrics/GrossMargin",
            metric_checksum=metric_checksum,
            owner="user:finance-owner",
            created_at=now,
            created_by="user:author",
        )
        stored_metric = registry.register_metric(metric, canonical_version_id=version_id)
        assert stored_metric.metric_checksum == metric_checksum

        entity = SemanticEntity(
            entity_id=str(uuid.uuid4()),
            tenant_id=tenant,
            ir_version=checksum,
            node_path="entities/Sales/fields/Revenue",
            entity_type=SemanticEntityType.COLUMN,
            created_at=now,
            created_by="user:author",
        )
        assert registry.register_semantic_entity(
            entity, canonical_version_id=version_id
        ).node_path == entity.node_path

        rule = BusinessRule(
            rule_id=str(uuid.uuid4()),
            tenant_id=tenant,
            ir_version=checksum,
            node_path="metrics/GrossMargin",
            statement="Gross Margin is Revenue minus Cost.",
            owner="user:finance-owner",
            created_at=now,
            created_by="user:author",
        )
        assert registry.register_business_rule(
            rule, canonical_version_id=version_id
        ).statement == rule.statement

        evidence_hash = _digest("metric-evidence")
        insight = InsightRecord(
            insight_id=str(uuid.uuid4()),
            tenant_id=tenant,
            statement="Gross Margin was positive in the observed period.",
            metric_ref=stored_metric.metric_id,
            grain="month",
            filter_context={},
            time_range=TimeRange(
                start=datetime(2026, 1, 1, tzinfo=UTC),
                end=datetime(2026, 1, 31, tzinfo=UTC),
                calendar_grain=CalendarGrain.MONTH,
            ),
            value_refs=(ValueRef(value_checksum=_digest("value"), locator="result/0"),),
            ir_version=checksum,
            query_plan_version="render-plan-v1",
            evidence=(
                EvidenceArtifact(
                    artifact_hash=evidence_hash,
                    kind=EvidenceKind.RUNTIME_CAPTURE,
                ),
            ),
            as_of=now,
            created_at=now,
            created_by="user:analyst",
        )
        assert registry.register_insight(
            insight, canonical_version_id=version_id
        ).insight_id == insight.insight_id
        description = registry.describe_metric(tenant, stored_metric.metric_id)
        assert description["metric"]["display_name"] == "Gross Margin"
        assert description["business_rules"][0]["statement"] == rule.statement
        assert description["insights"][0]["insight_id"] == insight.insight_id

        forged = metric.model_copy(update={"metric_id": str(uuid.uuid4()), "node_path": "metrics/Missing"})
        with pytest.raises(ValueError, match="does not resolve"):
            registry.register_metric(forged, canonical_version_id=version_id)
    finally:
        store.close()


def test_lineage_replay_cycle_and_tampering_fail_closed() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_kp_lineage_{run}"
    project = f"p_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _, checksum1 = _seed_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=f"v1_{run}",
            version_number=1,
            label="One",
        )
        _, checksum2 = _seed_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=f"v2_{run}",
            version_number=2,
            label="Two",
        )
        registry = PostgresKnowledgeRegistry(store)
        first = registry.register_canonical_version(
            tenant_id=tenant,
            version_id=f"v1_{run}",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
        )
        second = registry.register_canonical_version(
            tenant_id=tenant,
            version_id=f"v2_{run}",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
        )
        edge = LineageEdge(
            edge_id=str(uuid.uuid4()),
            tenant_id=tenant,
            from_asset_id=second.asset_id,
            to_asset_id=first.asset_id,
            edge_kind=LineageEdgeKind.ORIGIN_OF,
            observed_at=datetime.now(UTC),
            evidence_ref=f"ir:{checksum2}",
        )
        stored = registry.register_lineage_edge(edge)
        replay = registry.register_lineage_edge(edge.model_copy(update={"edge_id": str(uuid.uuid4())}))
        assert replay.edge_id == stored.edge_id
        with pytest.raises(RegistrationConflict, match="evidence_ref"):
            registry.register_lineage_edge(
                edge.model_copy(
                    update={
                        "edge_id": str(uuid.uuid4()),
                        "evidence_ref": f"ir:{checksum1}",
                    }
                )
            )

        cycle = LineageEdge(
            edge_id=str(uuid.uuid4()),
            tenant_id=tenant,
            from_asset_id=first.asset_id,
            to_asset_id=second.asset_id,
            edge_kind=LineageEdgeKind.ORIGIN_OF,
            observed_at=datetime.now(UTC),
            evidence_ref=f"ir:{checksum1}",
        )
        with pytest.raises(ValueError, match="cycle"):
            registry.register_lineage_edge(cycle)
    finally:
        store.close()


def test_semantic_asset_replay_cannot_rebind_to_another_version() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_kp_replay_{run}"
    project = f"p_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _, checksum = _seed_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=f"v1_{run}",
            version_number=1,
            label="Stable",
        )
        _, _ = _seed_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=f"v2_{run}",
            version_number=2,
            label="Other",
        )
        registry = PostgresKnowledgeRegistry(store)
        asset = registry.register_canonical_version(
            tenant_id=tenant,
            version_id=f"v1_{run}",
            origin_kind=OriginKind.UNKNOWN,
            created_by="user:author",
        )
        forged = asset.model_copy(
            update={
                "asset_id": str(uuid.uuid4()),
                "content_fingerprint": checksum,
            }
        )
        with pytest.raises((RegistrationConflict, ValueError)):
            registry.register_asset(
                forged,
                actor="user:author",
                canonical_version_id=f"v2_{run}",
            )
    finally:
        store.close()


def test_projection_creates_deterministic_semantic_assets() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_proj_full_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        semantic, checksum = _seed_custom_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("Full"),
        )
        registry = PostgresKnowledgeRegistry(store)
        result = registry.project_canonical_version(
            tenant_id=tenant,
            version_id=version_id,
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
            default_owner="user:finance-owner",
        )
        assert result.canonical_version_id == version_id
        assert result.ir_checksum == checksum
        assert result.semantic_asset.natural_key == f"semantic:{checksum}"
        assert result.semantic_asset.display_name == "SalesModelFull"
        assert {asset.display_name for asset in result.tables} == {"Sales", "Geo"}
        assert len(result.columns) == 5
        assert len(result.metric_assets) == 2
        assert len(result.metric_entries) == 2
        sales = next(asset for asset in result.tables if asset.display_name == "Sales")
        gross_margin = next(asset for asset in result.metric_assets if asset.display_name == "GrossMargin")
        assert sales.natural_key == f"{result.semantic_asset.asset_id}:entities/Sales"
        assert gross_margin.natural_key == f"{result.semantic_asset.asset_id}:metrics/GrossMargin"
        expected_metric_hash = _node_checksum(
            next(payload for payload in semantic.to_dict()["metrics"] if payload["name"] == "GrossMargin")
        )
        assert gross_margin.content_fingerprint == expected_metric_hash
        entry = next(item for item in result.metric_entries if item.node_path == "metrics/GrossMargin")
        assert entry.owner == "user:finance-owner"
        assert entry.metric_checksum == gross_margin.content_fingerprint
        assert entry.certification is MetricCertification.NONE and entry.certified_by is None
        table_entity = next(item for item in result.semantic_entities if item.node_path == "entities/Sales")
        assert table_entity.entity_type is SemanticEntityType.TABLE
        assert table_entity.grain == "Market"
        column_entity = next(
            item for item in result.semantic_entities
            if item.node_path == "entities/Sales/fields/Units"
        )
        assert column_entity.entity_type is SemanticEntityType.COLUMN
        relationship_entity = next(
            item for item in result.semantic_entities if item.node_path == "relationships/SalesToGeo"
        )
        assert relationship_entity.entity_type is SemanticEntityType.RELATIONSHIP
        for asset in (result.semantic_asset, *result.tables, *result.columns, *result.metric_assets):
            assert registry.get_asset_version_ref(tenant, asset.asset_id) == version_id
    finally:
        store.close()


def test_projection_exact_replay_is_idempotent() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_proj_replay_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_custom_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("Replay"),
        )
        registry = PostgresKnowledgeRegistry(store)
        kwargs = {
            "tenant_id": tenant,
            "version_id": version_id,
            "origin_kind": OriginKind.TABLEAU,
            "created_by": "user:author",
            "default_owner": "user:finance-owner",
        }
        first = registry.project_canonical_version(**kwargs)
        second = registry.project_canonical_version(**kwargs)
        assert second.semantic_asset.asset_id == first.semantic_asset.asset_id
        assert second.semantic_asset.natural_key == first.semantic_asset.natural_key
        assert second.tables == first.tables
        assert second.columns == first.columns
        assert second.metric_assets == first.metric_assets
        assert second.semantic_entities == first.semantic_entities
        assert second.metric_entries == first.metric_entries
    finally:
        store.close()


def test_projection_conflict_rolls_back_whole_version() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_proj_conflict_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_custom_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("Conflict"),
        )
        registry = PostgresKnowledgeRegistry(store)
        first = registry.project_canonical_version(
            tenant_id=tenant,
            version_id=version_id,
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
        )
        with pytest.raises(RegistrationConflict, match="origin_kind"):
            registry.project_canonical_version(
                tenant_id=tenant,
                version_id=version_id,
                origin_kind=OriginKind.POWER_BI,
                created_by="user:author",
            )
        sales = next(asset for asset in first.tables if asset.display_name == "Sales")
        persisted = registry.get_asset(tenant, sales.asset_id)
        assert persisted is not None and persisted.origin_kind is OriginKind.TABLEAU
        with store.transaction(tenant) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_assets WHERE tenant_id=%s", (tenant,)
            )
            assert cursor.fetchone()["n"] == 1 + 2 + 5 + 2
    finally:
        store.close()


def test_projection_failure_modes_roll_back_whole_version() -> None:
    run = uuid.uuid4().hex[:10]
    store = PostgresStore(S04_DSN)
    try:
        tenant_tamper = f"t_proj_tamper_{run}"
        project = f"p_{run}"
        _seed_custom_version(
            store,
            tenant_id=tenant_tamper,
            project_id=project,
            version_id=f"v1_{run}",
            version_number=1,
            semantic=_projection_semantic("Tamper"),
            checksum_override=_digest("not-the-durable-content"),
        )
        registry = PostgresKnowledgeRegistry(store)
        with pytest.raises(ValueError, match="checksum"):
            registry.project_canonical_version(
                tenant_id=tenant_tamper,
                version_id=f"v1_{run}",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:author",
            )
        with store.transaction(tenant_tamper) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_assets WHERE tenant_id=%s", (tenant_tamper,)
            )
            assert cursor.fetchone()["n"] == 0

        tenant_mid = f"t_proj_mid_{run}"
        version_id = f"v2_{run}"
        _seed_custom_version(
            store,
            tenant_id=tenant_mid,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("BadMetric", metric_name="GM 2026"),
        )
        with pytest.raises(ValueError, match="natural key"):
            registry.project_canonical_version(
                tenant_id=tenant_mid,
                version_id=version_id,
                origin_kind=OriginKind.TABLEAU,
                created_by="user:author",
            )
        with store.transaction(tenant_mid) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_assets WHERE tenant_id=%s", (tenant_mid,)
            )
            assert cursor.fetchone()["n"] == 0
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_semantic_entities WHERE tenant_id=%s", (tenant_mid,)
            )
            assert cursor.fetchone()["n"] == 0
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_metric_registry WHERE tenant_id=%s", (tenant_mid,)
            )
            assert cursor.fetchone()["n"] == 0
    finally:
        store.close()


def test_projection_rejects_invalid_semantic_node_path() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_proj_path_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_custom_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("BadPath", entity_name="Sales West"),
        )
        registry = PostgresKnowledgeRegistry(store)
        with pytest.raises(ValueError, match="natural key"):
            registry.project_canonical_version(
                tenant_id=tenant,
                version_id=version_id,
                origin_kind=OriginKind.TABLEAU,
                created_by="user:author",
            )
        with store.transaction(tenant) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_assets WHERE tenant_id=%s", (tenant,)
            )
            assert cursor.fetchone()["n"] == 0
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_semantic_entities WHERE tenant_id=%s", (tenant,)
            )
            assert cursor.fetchone()["n"] == 0
    finally:
        store.close()


def test_projection_is_tenant_isolated() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_a = f"t_proj_iso_a_{run}"
    tenant_b = f"t_proj_iso_b_{run}"
    project = f"p_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_custom_version(
            store,
            tenant_id=tenant_a,
            project_id=project,
            version_id="v_shared",
            version_number=1,
            semantic=_projection_semantic("A"),
        )
        _seed_custom_version(
            store,
            tenant_id=tenant_b,
            project_id=project,
            version_id="v_shared",
            version_number=1,
            semantic=_projection_semantic("B"),
        )
        registry = PostgresKnowledgeRegistry(store)
        a_result = registry.project_canonical_version(
            tenant_id=tenant_a,
            version_id="v_shared",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
        )
        b_result = registry.project_canonical_version(
            tenant_id=tenant_b,
            version_id="v_shared",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:author",
        )
        assert a_result.semantic_asset.asset_id != b_result.semantic_asset.asset_id
        assert registry.get_asset(tenant_b, a_result.semantic_asset.asset_id) is None
        assert registry.get_asset(tenant_a, b_result.semantic_asset.asset_id) is None
        _seed_custom_version(
            store,
            tenant_id=tenant_a,
            project_id=project,
            version_id="v_only_a",
            version_number=2,
            semantic=_projection_semantic("A2"),
        )
        with pytest.raises(ValueError, match="does not exist in tenant"):
            registry.project_canonical_version(
                tenant_id=tenant_b,
                version_id="v_only_a",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:author",
            )
        with store.transaction(tenant_b) as cursor:
            cursor.execute(
                "SELECT count(*) AS n FROM knowledge_assets WHERE tenant_id=%s", (tenant_b,)
            )
            assert cursor.fetchone()["n"] == 1 + 2 + 5 + 2
    finally:
        store.close()


def test_projection_never_grants_metric_certification_to_agents() -> None:
    run = uuid.uuid4().hex[:10]
    tenant = f"t_proj_agent_{run}"
    project = f"p_{run}"
    version_id = f"v_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_custom_version(
            store,
            tenant_id=tenant,
            project_id=project,
            version_id=version_id,
            version_number=1,
            semantic=_projection_semantic("Agent"),
        )
        registry = PostgresKnowledgeRegistry(store)
        result = registry.project_canonical_version(
            tenant_id=tenant,
            version_id=version_id,
            origin_kind=OriginKind.TABLEAU,
            created_by="agent:ingest",
        )
        assert all(asset.created_by == "agent:ingest" for asset in result.metric_assets)
        for entry in result.metric_entries:
            assert entry.certification is MetricCertification.NONE
            assert entry.certified_by is None
            assert entry.certified_at is None
    finally:
        store.close()
