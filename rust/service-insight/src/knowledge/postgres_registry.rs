use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Database, ServiceError, ServiceResult, TenantTransaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Json;

use crate::common::{Clock, ProjectVersionAuthority, SystemClock, VersionRecord};
use crate::knowledge::models::{
    AssetKind, AssetState, KNOWLEDGE_SCHEMA_VERSION, KnowledgeAsset, MetricRegistryEntry,
    SemanticEntity, SemanticEntityType, node_checksum, publication_version_checksum,
    registration_conflict,
};
use crate::knowledge::projection::{ProjectionInput, resolve_postgres_projection_plan};
use crate::knowledge::read::KnowledgeReadRepository;

const UNPROJECTED_VERSIONS_SQL: &str = "SELECT p.id AS project_id, \
           v.version_number::bigint AS version_number \
    FROM projects p JOIN versions v ON v.tenant_id=p.tenant_id AND v.project_id=p.id \
     WHERE p.tenant_id=$1::text AND EXISTS (\
         SELECT 1 FROM publication_records r WHERE r.tenant_id=v.tenant_id \
          AND r.project_id=v.project_id AND r.target_version=v.version_number) \
       AND NOT EXISTS (\
      SELECT 1 FROM knowledge_assets a WHERE a.tenant_id=v.tenant_id \
        AND a.asset_kind='semantic_model' AND a.natural_key='semantic:' || v.checksum) \
     ORDER BY hashtextextended(v.id, floor(extract(epoch from now())/60)::bigint) LIMIT 100";

const INSIGHT_VISIBILITY_SQL: &str = "(asset_kind <> 'insight' OR EXISTS (\
    SELECT 1 FROM versions v \
    WHERE v.tenant_id = knowledge_assets.tenant_id \
      AND v.id = knowledge_assets.canonical_version_id \
      AND v.semantic_model -> 'rls_intents' = '[]'::jsonb))";

const INSIGHT_VISIBILITY_SQL_A: &str = "(a.asset_kind <> 'insight' OR EXISTS (\
    SELECT 1 FROM versions v \
    WHERE v.tenant_id = a.tenant_id \
      AND v.id = a.canonical_version_id \
      AND v.semantic_model -> 'rls_intents' = '[]'::jsonb))";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticProjectionResult {
    pub canonical_version_id: String,
    pub ir_checksum: String,
    pub semantic_asset: KnowledgeAsset,
    pub tables: Vec<KnowledgeAsset>,
    pub columns: Vec<KnowledgeAsset>,
    pub metric_assets: Vec<KnowledgeAsset>,
    pub semantic_entities: Vec<SemanticEntity>,
    pub metric_entries: Vec<MetricRegistryEntry>,
    pub omitted: Vec<String>,
}

struct VerifiedVersion {
    project_id: String,
    checksum: String,
    semantic: Value,
    presentation: Value,
    interaction: Value,
}

#[derive(Clone)]
pub struct PostgresKnowledgeRegistry {
    db: Database,
}

impl PostgresKnowledgeRegistry {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn project_missing_versions(&self, tenant_id: &str) -> ServiceResult<u64> {
        let tx = self.db.transaction(tenant_id).await?;
        let rows = tx.query(UNPROJECTED_VERSIONS_SQL, &[&tenant_id]).await?;
        tx.commit().await?;
        let mut projected = 0;
        for row in rows {
            let project_id: String = row.get("project_id");
            let version_number: i64 = row.get("version_number");
            match self
                .project_published_version(tenant_id, &project_id, version_number)
                .await
            {
                Ok(_) => projected += 1,
                Err(error) => tracing::error!(
                    tenant = tenant_id,
                    project = %project_id,
                    version = version_number,
                    error_code = %error.code,
                    "knowledge_projection_failed"
                ),
            }
        }
        Ok(projected)
    }

    fn decode_asset(row: &Row) -> ServiceResult<KnowledgeAsset> {
        let kind_raw: String = row.get("asset_kind");
        let state_raw: String = row.get("state");
        let asset_kind = AssetKind::parse(&kind_raw)
            .ok_or_else(|| ServiceError::internal("unknown asset_kind in database"))?;
        let state = AssetState::parse(&state_raw)
            .ok_or_else(|| ServiceError::internal("unknown asset state in database"))?;
        Ok(KnowledgeAsset {
            schema_version: row.get("schema_version"),
            asset_id: row.get("asset_id"),
            tenant_id: row.get("tenant_id"),
            asset_kind,
            natural_key: row.get("natural_key"),
            display_name: row.get("display_name"),
            description: row.get("description"),
            content_fingerprint: row.get("content_fingerprint"),
            origin_kind: row.get("origin_kind"),
            first_seen_at: row.get("first_seen_at"),
            last_seen_at: row.get("last_seen_at"),
            state,
            created_by: row.get("created_by"),
        })
    }

    async fn version_snapshot(
        tx: &TenantTransaction,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<VerifiedVersion> {
        let row = tx
            .query_opt(
                "SELECT id, project_id, version_number, checksum, \
                        semantic_model, presentation_ir, interaction_ir \
                 FROM versions WHERE tenant_id=$1::text AND id=$2::text FOR SHARE",
                &[&tenant_id, &version_id],
            )
            .await?
            .ok_or_else(|| {
                ServiceError::bad_request(format!(
                    "canonical version {version_id:?} does not exist in tenant"
                ))
            })?;
        let Json(semantic): Json<Value> = row.get("semantic_model");
        let Json(presentation): Json<Value> = row.get("presentation_ir");
        let Json(interaction): Json<Value> = row.get("interaction_ir");
        if !semantic.is_object() || !presentation.is_object() || !interaction.is_object() {
            return Err(ServiceError::bad_request(
                "canonical version does not contain a complete three-IR snapshot",
            ));
        }
        let pres_doc = presentation.get("doc_id").and_then(Value::as_str);
        let inter_doc = interaction.get("doc_id").and_then(Value::as_str);
        if pres_doc.is_none() || pres_doc != inter_doc {
            return Err(ServiceError::bad_request(
                "canonical version presentation/interaction document identity mismatch",
            ));
        }
        let checksum: String = row.get("checksum");
        let expected = publication_version_checksum(&semantic, &presentation, &interaction)?;
        if checksum != expected {
            return Err(ServiceError::bad_request(
                "canonical version checksum does not match its durable three-IR content",
            ));
        }
        Ok(VerifiedVersion {
            project_id: row.get("project_id"),
            checksum,
            semantic,
            presentation,
            interaction,
        })
    }

    fn named_node<'a>(parent: &'a Value, section: &str, name: &str) -> Option<&'a Value> {
        parent
            .get(section)
            .and_then(Value::as_array)?
            .iter()
            .find(|node| node.get("name").and_then(Value::as_str) == Some(name))
    }

    fn semantic_node<'a>(semantic: &'a Value, node_path: &str, kind: &str) -> Option<&'a Value> {
        let (section, name) = node_path.split_once('/')?;
        match (kind, section) {
            ("metric", "metrics") | ("relationship", "relationships") | ("entity", "entities") => {
                Self::named_node(semantic, section, name)
            }
            ("field", "entities") => semantic
                .get(section)
                .and_then(Value::as_array)?
                .iter()
                .find_map(|entity| {
                    let field = name
                        .strip_prefix(entity.get("name").and_then(Value::as_str)?)?
                        .strip_prefix("/fields/")?;
                    Self::named_node(entity, "fields", field)
                }),
            _ => None,
        }
    }

    fn assert_asset_replay(
        stored: &KnowledgeAsset,
        incoming: &KnowledgeAsset,
        stored_version_id: Option<&str>,
        incoming_version_id: &str,
    ) -> ServiceResult<()> {
        if stored.content_fingerprint != incoming.content_fingerprint {
            return Err(registration_conflict(
                "asset replay changed content_fingerprint",
            ));
        }
        if stored.asset_kind != AssetKind::SemanticModel
            && stored.origin_kind != incoming.origin_kind
        {
            return Err(registration_conflict("asset replay changed origin_kind"));
        }
        if stored.display_name != incoming.display_name
            || stored.description != incoming.description
        {
            return Err(registration_conflict(
                "asset replay changed immutable descriptive identity",
            ));
        }
        if stored_version_id != Some(incoming_version_id) {
            return Err(registration_conflict(
                "asset replay changed canonical_version_id",
            ));
        }
        Ok(())
    }

    async fn register_asset_in_tx(
        tx: &TenantTransaction,
        asset: &KnowledgeAsset,
        canonical_version_id: &str,
        verified: &VerifiedVersion,
    ) -> ServiceResult<KnowledgeAsset> {
        asset.validate()?;
        if asset.asset_kind == AssetKind::SemanticModel
            && verified.checksum != asset.content_fingerprint
        {
            return Err(ServiceError::bad_request(
                "semantic_model asset fingerprint must equal canonical triple-IR checksum",
            ));
        }

        let existing = tx
            .query_opt(
                "SELECT * FROM knowledge_assets \
                 WHERE tenant_id=$1::text AND asset_kind=$2::text AND natural_key=$3::text FOR UPDATE",
                &[
                    &asset.tenant_id,
                    &asset.asset_kind.as_str(),
                    &asset.natural_key,
                ],
            )
            .await?;
        if let Some(row) = existing {
            let stored = Self::decode_asset(&row)?;
            let stored_version: Option<String> = row.get("canonical_version_id");
            Self::assert_asset_replay(
                &stored,
                asset,
                stored_version.as_deref(),
                canonical_version_id,
            )?;
            return Ok(stored);
        }

        let insert = tx
            .query_one(
                "INSERT INTO knowledge_assets(\
                    schema_version, asset_id, tenant_id, asset_kind, natural_key, \
                    display_name, description, content_fingerprint, origin_kind, \
                    canonical_version_id, first_seen_at, last_seen_at, state, created_by\
                 ) VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7::text,\
                           $8::text,$9::text,$10::text,$11::timestamptz,$12::timestamptz,$13::text,$14::text) \
                 RETURNING *",
                &[
                    &KNOWLEDGE_SCHEMA_VERSION,
                    &asset.asset_id,
                    &asset.tenant_id,
                    &asset.asset_kind.as_str(),
                    &asset.natural_key,
                    &asset.display_name,
                    &asset.description,
                    &asset.content_fingerprint,
                    &asset.origin_kind,
                    &canonical_version_id,
                    &asset.first_seen_at,
                    &asset.last_seen_at,
                    &asset.state.as_str(),
                    &asset.created_by,
                ],
            )
            .await;
        match insert {
            Ok(row) => Self::decode_asset(&row),
            Err(err)
                if err
                    .as_db_error()
                    .is_some_and(|db| db.code() == &SqlState::UNIQUE_VIOLATION) =>
            {
                Err(registration_conflict("knowledge asset identity collision"))
            }
            Err(err) => Err(err.into()),
        }
    }

    async fn register_semantic_entity_in_tx(
        tx: &TenantTransaction,
        entity: &SemanticEntity,
        canonical_version_id: &str,
        verified: &VerifiedVersion,
    ) -> ServiceResult<SemanticEntity> {
        entity.validate()?;
        if verified.checksum != entity.ir_version {
            return Err(ServiceError::bad_request(
                "knowledge ir_version must equal the durable checksum of canonical_version_id",
            ));
        }
        let kind = match entity.entity_type {
            SemanticEntityType::Table => "entity",
            SemanticEntityType::Column => "field",
            SemanticEntityType::Relationship => "relationship",
        };
        if Self::semantic_node(&verified.semantic, &entity.node_path, kind).is_none() {
            return Err(ServiceError::bad_request(
                "semantic entity node_path does not resolve in canonical SemanticModel",
            ));
        }
        tx.execute(
            "INSERT INTO knowledge_semantic_entities(\
                schema_version, entity_id, tenant_id, canonical_version_id, \
                ir_version, node_path, entity_type, grain, created_at, created_by\
             ) VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7::text,$8::text,$9::timestamptz,$10::text) \
             ON CONFLICT (tenant_id, canonical_version_id, node_path) DO NOTHING",
            &[
                &KNOWLEDGE_SCHEMA_VERSION,
                &entity.entity_id,
                &entity.tenant_id,
                &canonical_version_id,
                &entity.ir_version,
                &entity.node_path,
                &entity.entity_type.as_str(),
                &entity.grain,
                &entity.created_at,
                &entity.created_by,
            ],
        )
        .await?;
        let row = tx
            .query_one(
                "SELECT * FROM knowledge_semantic_entities \
                 WHERE tenant_id=$1::text AND canonical_version_id=$2::text AND node_path=$3::text",
                &[&entity.tenant_id, &canonical_version_id, &entity.node_path],
            )
            .await?;
        let entity_type_raw: String = row.get("entity_type");
        let entity_type = match entity_type_raw.as_str() {
            "table" => SemanticEntityType::Table,
            "column" => SemanticEntityType::Column,
            "relationship" => SemanticEntityType::Relationship,
            _ => return Err(ServiceError::internal("invalid entity_type in database")),
        };
        let stored = SemanticEntity {
            schema_version: row.get("schema_version"),
            entity_id: row.get("entity_id"),
            tenant_id: row.get("tenant_id"),
            ir_version: row.get("ir_version"),
            node_path: row.get("node_path"),
            entity_type,
            grain: row.get("grain"),
            created_at: row.get("created_at"),
            created_by: row.get("created_by"),
        };
        if stored.schema_version != entity.schema_version
            || stored.tenant_id != entity.tenant_id
            || stored.ir_version != entity.ir_version
            || stored.node_path != entity.node_path
            || stored.entity_type != entity.entity_type
            || stored.grain != entity.grain
        {
            return Err(registration_conflict(
                "semantic entity replay changed payload",
            ));
        }
        Ok(stored)
    }

    async fn register_metric_in_tx(
        tx: &TenantTransaction,
        metric: &MetricRegistryEntry,
        canonical_version_id: &str,
        verified: &VerifiedVersion,
    ) -> ServiceResult<MetricRegistryEntry> {
        metric.validate()?;
        if verified.checksum != metric.ir_version {
            return Err(ServiceError::bad_request(
                "knowledge ir_version must equal the durable checksum of canonical_version_id",
            ));
        }
        let node = Self::semantic_node(&verified.semantic, &metric.node_path, "metric")
            .ok_or_else(|| {
                ServiceError::bad_request(
                    "metric node_path does not resolve in canonical SemanticModel",
                )
            })?;
        let expected_checksum = node_checksum(node)?;
        if metric.metric_checksum != expected_checksum {
            return Err(ServiceError::bad_request(
                "metric_checksum does not match canonical metric definition",
            ));
        }
        let asset_row = tx
            .query_opt(
                "SELECT * FROM knowledge_assets WHERE tenant_id=$1::text AND asset_id=$2::text FOR SHARE",
                &[&metric.tenant_id, &metric.asset_id],
            )
            .await?
            .ok_or_else(|| {
                ServiceError::bad_request("metric registry entry requires a metric KnowledgeAsset")
            })?;
        if asset_row.get::<_, String>("asset_kind") != "metric" {
            return Err(ServiceError::bad_request(
                "metric registry entry requires a metric KnowledgeAsset",
            ));
        }
        if asset_row
            .get::<_, Option<String>>("canonical_version_id")
            .as_deref()
            != Some(canonical_version_id)
        {
            return Err(ServiceError::bad_request(
                "metric KnowledgeAsset must reference the same canonical version",
            ));
        }
        if asset_row.get::<_, String>("content_fingerprint") != metric.metric_checksum {
            return Err(ServiceError::bad_request(
                "metric KnowledgeAsset fingerprint must equal metric_checksum",
            ));
        }
        let semantic_asset_row = tx
            .query_opt(
                "SELECT asset_id FROM knowledge_assets \
                 WHERE tenant_id=$1::text AND asset_kind='semantic_model' AND canonical_version_id=$2::text",
                &[&metric.tenant_id, &canonical_version_id],
            )
            .await?
            .ok_or_else(|| {
                ServiceError::bad_request(
                    "metric asset natural key must be rooted in canonical semantic asset",
                )
            })?;
        let root_id: String = semantic_asset_row.get("asset_id");
        let natural_key: String = asset_row.get("natural_key");
        if !natural_key.starts_with(&format!("{root_id}:")) {
            return Err(ServiceError::bad_request(
                "metric asset natural key must be rooted in canonical semantic asset",
            ));
        }
        let filter_json = metric
            .default_filter_context
            .as_ref()
            .map(|m| Json(Value::Object(m.clone())));
        tx.execute(
            "INSERT INTO knowledge_metric_registry(\
                schema_version, metric_id, tenant_id, asset_id, canonical_version_id, \
                ir_version, node_path, metric_checksum, owner, certification, \
                certified_by, certified_at, grain, default_filter_context, created_at, created_by\
             ) VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7::text,$8::text,\
                       $9::text,$10::text,$11::text,$12::timestamptz,$13::text,$14::jsonb,\
                       $15::timestamptz,$16::text) \
             ON CONFLICT (tenant_id, canonical_version_id, node_path) DO NOTHING",
            &[
                &KNOWLEDGE_SCHEMA_VERSION,
                &metric.metric_id,
                &metric.tenant_id,
                &metric.asset_id,
                &canonical_version_id,
                &metric.ir_version,
                &metric.node_path,
                &metric.metric_checksum,
                &metric.owner,
                &metric.certification.as_str(),
                &metric.certified_by,
                &metric.certified_at,
                &metric.grain,
                &filter_json,
                &metric.created_at,
                &metric.created_by,
            ],
        )
        .await?;
        let row = tx
            .query_one(
                "SELECT * FROM knowledge_metric_registry \
                 WHERE tenant_id=$1::text AND canonical_version_id=$2::text AND node_path=$3::text",
                &[&metric.tenant_id, &canonical_version_id, &metric.node_path],
            )
            .await?;
        let cert_raw: String = row.get("certification");
        let certification = serde_json::from_value(json!(cert_raw))
            .map_err(|_| ServiceError::internal("invalid metric certification"))?;
        let default_filter_context = row
            .get::<_, Option<Json<Value>>>("default_filter_context")
            .and_then(|Json(v)| v.as_object().cloned());
        let stored = MetricRegistryEntry {
            schema_version: row.get("schema_version"),
            metric_id: row.get("metric_id"),
            tenant_id: row.get("tenant_id"),
            asset_id: row.get("asset_id"),
            ir_version: row.get("ir_version"),
            node_path: row.get("node_path"),
            metric_checksum: row.get("metric_checksum"),
            owner: row.get("owner"),
            certification,
            certified_by: row.get("certified_by"),
            certified_at: row.get("certified_at"),
            grain: row.get("grain"),
            default_filter_context,
            created_at: row.get("created_at"),
            created_by: row.get("created_by"),
        };
        if stored.schema_version != metric.schema_version
            || stored.tenant_id != metric.tenant_id
            || stored.asset_id != metric.asset_id
            || stored.ir_version != metric.ir_version
            || stored.node_path != metric.node_path
            || stored.metric_checksum != metric.metric_checksum
            || stored.owner != metric.owner
            || stored.certification != metric.certification
            || stored.certified_by != metric.certified_by
            || stored.certified_at != metric.certified_at
            || stored.grain != metric.grain
            || stored.default_filter_context != metric.default_filter_context
        {
            return Err(registration_conflict(
                "metric registry replay changed payload",
            ));
        }
        Ok(stored)
    }

    pub async fn project_published_version(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_number: i64,
    ) -> ServiceResult<SemanticProjectionResult> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT v.id, v.presentation_ir #>> '{metadata,origin}' AS origin, r.published_by \
                 FROM versions v \
                 JOIN publication_records r ON r.tenant_id=v.tenant_id \
                  AND r.project_id=v.project_id AND r.target_version=v.version_number \
                 WHERE v.tenant_id=$1::text AND v.project_id=$2::text \
                   AND v.version_number=$3::bigint \
                 ORDER BY r.published_at, r.id LIMIT 1",
                &[&tenant_id, &project_id, &version_number],
            )
            .await?
            .ok_or_else(|| ServiceError::bad_request("only published versions can be projected"))?;
        tx.commit().await?;
        let version_id: String = row.get("id");
        let origin: Option<String> = row.get("origin");
        let publisher: String = row.get("published_by");
        let origin_kind = match origin.as_deref() {
            Some("tableau") => "tableau",
            Some("power_bi") => "power_bi",
            _ => "unknown",
        };
        self.project_canonical_version(tenant_id, &version_id, origin_kind, &publisher, None)
            .await
    }

    pub async fn project_canonical_version(
        &self,
        tenant_id: &str,
        version_id: &str,
        origin_kind: &str,
        created_by: &str,
        default_owner: Option<&str>,
    ) -> ServiceResult<SemanticProjectionResult> {
        let owner = default_owner.unwrap_or(created_by);
        let tx = self.db.transaction(tenant_id).await?;
        let verified = Self::version_snapshot(&tx, tenant_id, version_id).await?;
        let now = SystemClock.now();
        let mut plan = resolve_postgres_projection_plan(&ProjectionInput {
            semantic: &verified.semantic,
            presentation: &verified.presentation,
            interaction: &verified.interaction,
            declared_checksum: &verified.checksum,
            tenant_id,
            version_id,
            origin_kind,
            created_by,
            owner,
            observed_at: now,
            semantic_asset_id_override: None,
        })?;
        let semantic_asset =
            Self::register_asset_in_tx(&tx, &plan.semantic_asset, version_id, &verified).await?;
        if semantic_asset.asset_id != plan.semantic_asset.asset_id {
            plan = resolve_postgres_projection_plan(&ProjectionInput {
                semantic: &verified.semantic,
                presentation: &verified.presentation,
                interaction: &verified.interaction,
                declared_checksum: &verified.checksum,
                tenant_id,
                version_id,
                origin_kind,
                created_by,
                owner,
                observed_at: now,
                semantic_asset_id_override: Some(&semantic_asset.asset_id),
            })?;
        }
        let mut tables = Vec::with_capacity(plan.tables.len());
        for table in &plan.tables {
            tables.push(Self::register_asset_in_tx(&tx, table, version_id, &verified).await?);
        }
        let mut columns = Vec::with_capacity(plan.columns.len());
        for column in &plan.columns {
            columns.push(Self::register_asset_in_tx(&tx, column, version_id, &verified).await?);
        }
        let mut semantic_entities = Vec::with_capacity(plan.semantic_entities.len());
        for entity in &plan.semantic_entities {
            semantic_entities.push(
                Self::register_semantic_entity_in_tx(&tx, entity, version_id, &verified).await?,
            );
        }
        let mut metric_assets = Vec::with_capacity(plan.metric_assets.len());
        let mut metric_entries = Vec::with_capacity(plan.metric_entries.len());
        for (metric_asset, metric_entry) in
            plan.metric_assets.iter().zip(plan.metric_entries.iter())
        {
            let stored_metric_asset =
                Self::register_asset_in_tx(&tx, metric_asset, version_id, &verified).await?;
            let mut resolved_entry = metric_entry.clone();
            if stored_metric_asset.asset_id != resolved_entry.asset_id {
                resolved_entry.asset_id = stored_metric_asset.asset_id.clone();
            }
            metric_assets.push(stored_metric_asset);
            metric_entries.push(
                Self::register_metric_in_tx(&tx, &resolved_entry, version_id, &verified).await?,
            );
        }
        tx.commit().await?;
        Ok(SemanticProjectionResult {
            canonical_version_id: version_id.to_owned(),
            ir_checksum: plan.ir_checksum,
            semantic_asset,
            tables,
            columns,
            metric_assets,
            semantic_entities,
            metric_entries,
            omitted: plan.omitted,
        })
    }

    async fn describe_metric_inner(
        &self,
        tenant_id: &str,
        metric_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
        lineage_limit: usize,
    ) -> ServiceResult<Map<String, Value>> {
        if !(1..=101).contains(&lineage_limit) {
            return Err(ServiceError::bad_request("Invalid lineage limit"));
        }
        let tx = self.db.transaction(tenant_id).await?;
        let metric_row = tx
            .query_opt(
                "SELECT m.*, a.display_name, a.description, a.natural_key \
                 FROM knowledge_metric_registry m \
                 JOIN knowledge_assets a ON a.tenant_id=m.tenant_id AND a.asset_id=m.asset_id \
                 WHERE m.tenant_id=$1::text AND m.metric_id=$2::text",
                &[&tenant_id, &metric_id],
            )
            .await?
            .ok_or_else(|| ServiceError::bad_request("metric not found in tenant"))?;
        let canonical_version_id: String = metric_row.get("canonical_version_id");
        let verified = Self::version_snapshot(&tx, tenant_id, &canonical_version_id).await?;
        if let Some(proj) = project_id
            && verified.project_id != proj
        {
            return Err(ServiceError::bad_request("metric not found in project"));
        }
        if let Some(ver) = version_id
            && canonical_version_id != ver
        {
            return Err(ServiceError::bad_request("metric not found in version"));
        }
        let metric_asset_id: String = metric_row.get("asset_id");
        let usage_sql = format!(
            "SELECT e.edge_id, e.from_asset_id, e.edge_kind, e.evidence_ref \
             FROM knowledge_lineage_edges e \
             JOIN knowledge_assets a ON a.tenant_id=e.tenant_id AND a.asset_id=e.from_asset_id \
             LEFT JOIN versions v ON v.tenant_id=a.tenant_id AND v.id=a.canonical_version_id \
             WHERE e.tenant_id=$1::text AND e.to_asset_id=$2::text AND {INSIGHT_VISIBILITY_SQL_A} \
               AND ($3::text IS NULL OR v.project_id=$3::text) \
               AND ($4::text IS NULL OR v.id=$4::text) \
             ORDER BY e.observed_at, e.edge_id LIMIT $5::bigint"
        );
        let limit_i64 = lineage_limit as i64;
        let usage_rows = tx
            .query(
                &usage_sql,
                &[
                    &tenant_id,
                    &metric_asset_id,
                    &project_id,
                    &version_id,
                    &limit_i64,
                ],
            )
            .await?;
        let used_by: Vec<Value> = usage_rows
            .into_iter()
            .map(|r| {
                json!({
                    "edge_id": r.get::<_, String>("edge_id"),
                    "from_asset_id": r.get::<_, String>("from_asset_id"),
                    "edge_kind": r.get::<_, String>("edge_kind"),
                    "evidence_ref": r.get::<_, String>("evidence_ref"),
                })
            })
            .collect();
        let has_rls = verified
            .semantic
            .get("rls_intents")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
        let insights = if has_rls {
            Vec::new()
        } else {
            let rows = tx
                .query(
                    "SELECT insight_id, statement, grain, filter_context, time_range, \
                            certification, as_of \
                     FROM knowledge_insights \
                     WHERE tenant_id=$1::text AND metric_ref=$2::text \
                     ORDER BY as_of DESC",
                    &[&tenant_id, &metric_id],
                )
                .await?;
            rows.into_iter()
                .map(|r| {
                    json!({
                        "insight_id": r.get::<_, String>("insight_id"),
                        "statement": r.get::<_, String>("statement"),
                        "grain": r.get::<_, String>("grain"),
                        "filter_context": r.get::<_, Json<Value>>("filter_context").0,
                        "time_range": r.get::<_, Json<Value>>("time_range").0,
                        "certification": r.get::<_, String>("certification"),
                        "as_of": dataviz_service_core::time::isoformat(r.get("as_of")),
                    })
                })
                .collect()
        };
        let rule_rows = tx
            .query(
                "SELECT rule_id, node_path, statement, references_rls, owner \
                 FROM knowledge_business_rules \
                 WHERE tenant_id=$1::text AND canonical_version_id=$2::text \
                 ORDER BY node_path",
                &[&tenant_id, &canonical_version_id],
            )
            .await?;
        let business_rules: Vec<Value> = rule_rows
            .into_iter()
            .map(|r| {
                json!({
                    "rule_id": r.get::<_, String>("rule_id"),
                    "node_path": r.get::<_, String>("node_path"),
                    "statement": r.get::<_, String>("statement"),
                    "references_rls": r.get::<_, bool>("references_rls"),
                    "owner": r.get::<_, String>("owner"),
                })
            })
            .collect();
        tx.commit().await?;
        let metric_map = json!({
            "schema_version": metric_row.get::<_, String>("schema_version"),
            "metric_id": metric_row.get::<_, String>("metric_id"),
            "tenant_id": metric_row.get::<_, String>("tenant_id"),
            "asset_id": metric_asset_id,
            "canonical_version_id": canonical_version_id,
            "ir_version": metric_row.get::<_, String>("ir_version"),
            "node_path": metric_row.get::<_, String>("node_path"),
            "metric_checksum": metric_row.get::<_, String>("metric_checksum"),
            "owner": metric_row.get::<_, String>("owner"),
            "certification": metric_row.get::<_, String>("certification"),
            "certified_by": metric_row.get::<_, Option<String>>("certified_by"),
            "certified_at": metric_row.get::<_, Option<DateTime<Utc>>>("certified_at").map(dataviz_service_core::time::isoformat),
            "grain": metric_row.get::<_, Option<String>>("grain"),
            "default_filter_context": metric_row.get::<_, Option<Json<Value>>>("default_filter_context").map(|Json(v)| v),
            "created_at": dataviz_service_core::time::isoformat(metric_row.get("created_at")),
            "created_by": metric_row.get::<_, String>("created_by"),
            "display_name": metric_row.get::<_, String>("display_name"),
            "description": metric_row.get::<_, Option<String>>("description"),
            "natural_key": metric_row.get::<_, String>("natural_key"),
        });
        let mut out = Map::new();
        out.insert("metric".to_owned(), metric_map);
        out.insert("used_by".to_owned(), Value::Array(used_by));
        out.insert("business_rules".to_owned(), Value::Array(business_rules));
        out.insert("insights".to_owned(), Value::Array(insights));
        Ok(out)
    }

    pub async fn list_assets_for_scope(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        if !(1..=100).contains(&limit) {
            return Err(ServiceError::bad_request(
                "asset list limit must be between 1 and 100",
            ));
        }
        let kind_str = asset_kind.map(AssetKind::as_str);
        let fetch_limit = (limit + 1) as i64;
        let offset_i64 = offset as i64;
        let tx = self.db.transaction(tenant_id).await?;
        let rows = if let Some(proj) = project_id {
            let query = format!(
                "SELECT knowledge_assets.* FROM knowledge_assets \
                 JOIN versions project_version \
                   ON project_version.tenant_id=knowledge_assets.tenant_id \
                  AND project_version.id=knowledge_assets.canonical_version_id \
                 WHERE knowledge_assets.tenant_id=$1::text AND knowledge_assets.state<>'deleted' \
                   AND project_version.project_id=$2::text \
                   AND ($3::text IS NULL OR knowledge_assets.canonical_version_id=$3::text) \
                   AND {INSIGHT_VISIBILITY_SQL} \
                   AND ($4::text IS NULL OR knowledge_assets.asset_kind=$4::text) \
                 ORDER BY knowledge_assets.asset_id LIMIT $5::bigint OFFSET $6::bigint"
            );
            tx.query(
                &query,
                &[
                    &tenant_id,
                    &proj,
                    &version_id,
                    &kind_str,
                    &fetch_limit,
                    &offset_i64,
                ],
            )
            .await?
        } else {
            let query = format!(
                "SELECT knowledge_assets.* FROM knowledge_assets \
                 WHERE knowledge_assets.tenant_id=$1::text AND knowledge_assets.state<>'deleted' \
                   AND ($2::text IS NULL OR knowledge_assets.canonical_version_id=$2::text) \
                   AND {INSIGHT_VISIBILITY_SQL} \
                   AND ($3::text IS NULL OR knowledge_assets.asset_kind=$3::text) \
                 ORDER BY knowledge_assets.asset_id LIMIT $4::bigint OFFSET $5::bigint"
            );
            tx.query(
                &query,
                &[
                    &tenant_id,
                    &version_id,
                    &kind_str,
                    &fetch_limit,
                    &offset_i64,
                ],
            )
            .await?
        };
        tx.commit().await?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            items.push(Self::decode_asset(row)?);
        }
        Ok((items, has_more))
    }
}

#[async_trait]
impl ProjectVersionAuthority for PostgresKnowledgeRegistry {
    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionRecord> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT id, project_id, version_number, checksum, \
                        semantic_model, presentation_ir, interaction_ir \
                 FROM versions WHERE tenant_id=$1::text AND id=$2::text",
                &[&tenant_id, &version_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("version", version_id))?;
        tx.commit().await?;
        let version_number: i32 = row.get("version_number");
        Ok(VersionRecord {
            id: row.get("id"),
            project_id: row.get("project_id"),
            version_number: i64::from(version_number),
            checksum: row.get("checksum"),
            semantic_model: row
                .get::<_, Option<Json<Value>>>("semantic_model")
                .map(|Json(v)| v),
            presentation_ir: row
                .get::<_, Option<Json<Value>>>("presentation_ir")
                .map(|Json(v)| v),
            interaction_ir: row
                .get::<_, Option<Json<Value>>>("interaction_ir")
                .map(|Json(v)| v),
        })
    }
}

#[async_trait]
impl KnowledgeReadRepository for PostgresKnowledgeRegistry {
    async fn get_asset(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<KnowledgeAsset>> {
        let query = format!(
            "SELECT * FROM knowledge_assets \
             WHERE tenant_id=$1::text AND asset_id=$2::text AND {INSIGHT_VISIBILITY_SQL}"
        );
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx.query_opt(&query, &[&tenant_id, &asset_id]).await?;
        tx.commit().await?;
        match row {
            Some(r) => Ok(Some(Self::decode_asset(&r)?)),
            None => Ok(None),
        }
    }

    async fn get_asset_version_ref(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<String>> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT canonical_version_id FROM knowledge_assets \
                 WHERE tenant_id=$1::text AND asset_id=$2::text",
                &[&tenant_id, &asset_id],
            )
            .await?;
        tx.commit().await?;
        Ok(row.and_then(|r| r.get("canonical_version_id")))
    }

    async fn list_assets(
        &self,
        tenant_id: &str,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        self.list_assets_for_scope(tenant_id, None, None, asset_kind, limit, offset)
            .await
    }

    async fn list_assets_for_scope(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: Option<&str>,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        if project_id.is_empty() {
            return Err(ServiceError::bad_request("project_id is required"));
        }
        Self::list_assets_for_scope(
            self,
            tenant_id,
            Some(project_id),
            version_id,
            asset_kind,
            limit,
            offset,
        )
        .await
    }

    async fn describe_metric_for_scope(
        &self,
        tenant_id: &str,
        metric_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
        lineage_limit: usize,
    ) -> ServiceResult<Map<String, Value>> {
        self.describe_metric_inner(tenant_id, metric_id, project_id, version_id, lineage_limit)
            .await
    }
}
