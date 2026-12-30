use chrono::{DateTime, Utc};
use dataviz_knowledge_projection::{DEFAULT_BUDGET, handle_request, protocol::PROTOCOL};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::common::{is_sha256_hex, stable_uuid};
use crate::knowledge::models::{
    AssetKind, AssetState, KNOWLEDGE_SCHEMA_VERSION, KnowledgeAsset, MetricCertification,
    MetricRegistryEntry, SemanticEntity, SemanticEntityType, check_display_name,
    is_valid_node_path, node_checksum, publication_version_checksum,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedKnowledgeProjection {
    pub ir_checksum: String,
    pub semantic_asset: KnowledgeAsset,
    pub tables: Vec<KnowledgeAsset>,
    pub columns: Vec<KnowledgeAsset>,
    pub metric_assets: Vec<KnowledgeAsset>,
    pub semantic_entities: Vec<SemanticEntity>,
    pub metric_entries: Vec<MetricRegistryEntry>,
    pub omitted: Vec<String>,
}

pub struct ProjectionInput<'a> {
    pub semantic: &'a Value,
    pub presentation: &'a Value,
    pub interaction: &'a Value,
    pub declared_checksum: &'a str,
    pub tenant_id: &'a str,
    pub version_id: &'a str,
    pub origin_kind: &'a str,
    pub created_by: &'a str,
    pub owner: &'a str,
    pub observed_at: DateTime<Utc>,
    pub semantic_asset_id_override: Option<&'a str>,
}

pub fn resolve_postgres_projection_plan(
    input: &ProjectionInput<'_>,
) -> ServiceResult<PlannedKnowledgeProjection> {
    let pres_doc_id = input.presentation.get("doc_id").and_then(Value::as_str);
    let inter_doc_id = input.interaction.get("doc_id").and_then(Value::as_str);
    if pres_doc_id.is_none() || pres_doc_id != inter_doc_id {
        return Err(ServiceError::bad_request(
            "canonical version presentation/interaction document identity mismatch",
        ));
    }
    let trusted_checksum =
        publication_version_checksum(input.semantic, input.presentation, input.interaction)?;
    if input.declared_checksum != trusted_checksum {
        return Err(ServiceError::bad_request(
            "canonical version checksum does not match its durable three-IR content",
        ));
    }
    let request = json!({
        "protocol": PROTOCOL,
        "source_kind": "postgres",
        "tenant_id": input.tenant_id,
        "origin_kind": input.origin_kind,
        "created_by": input.created_by,
        "owner": input.owner,
        "observed_at": dataviz_service_core::time::isoformat(input.observed_at),
        "canonical_version_id": input.version_id,
        "expected_ir_version": input.declared_checksum,
        "semantic_asset_id_override": input.semantic_asset_id_override,
        "semantic_model": input.semantic,
        "presentation_ir": input.presentation,
        "interaction_ir": input.interaction,
    });
    let payload = serde_json::to_vec(&request).map_err(|_| {
        ServiceError::bad_request("Knowledge projection request serialization failed.")
    })?;
    let response_bytes = handle_request(&payload, &DEFAULT_BUDGET);
    let response: Value = serde_json::from_slice(&response_bytes)
        .map_err(|_| ServiceError::internal("Knowledge projection returned malformed JSON."))?;
    if response.get("protocol").and_then(Value::as_u64) != Some(u64::from(PROTOCOL)) {
        return Err(ServiceError::internal(
            "Knowledge projection returned an invalid envelope.",
        ));
    }
    let status = response.get("status").and_then(Value::as_str).unwrap_or("");
    if matches!(status, "rejected" | "invalid" | "bounds" | "unsupported") {
        let code = response
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or(status);
        let message = safe_projection_message(code).unwrap_or(
            response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Knowledge projection rejected request."),
        );
        return Err(ServiceError::bad_request(message));
    }
    if status != "ok" {
        return Err(ServiceError::internal(
            "Knowledge projection returned an unexpected response shape.",
        ));
    }
    let ir_checksum = response
        .get("ir_checksum")
        .and_then(Value::as_str)
        .ok_or_else(|| ServiceError::internal("Missing ir_checksum in projection plan."))?;
    if !is_sha256_hex(ir_checksum) || ir_checksum != trusted_checksum {
        return Err(ServiceError::internal(
            "Knowledge projection ir_checksum disagrees with expected version.",
        ));
    }
    let semantic_asset: KnowledgeAsset = serde_json::from_value(
        response
            .get("semantic_asset")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| ServiceError::internal("Invalid projected semantic_asset."))?;
    let tables: Vec<KnowledgeAsset> =
        serde_json::from_value(response.get("tables").cloned().unwrap_or(Value::Null))
            .map_err(|_| ServiceError::internal("Invalid projected tables."))?;
    let columns: Vec<KnowledgeAsset> =
        serde_json::from_value(response.get("columns").cloned().unwrap_or(Value::Null))
            .map_err(|_| ServiceError::internal("Invalid projected columns."))?;
    let metric_assets: Vec<KnowledgeAsset> = serde_json::from_value(
        response
            .get("metric_assets")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| ServiceError::internal("Invalid projected metric_assets."))?;
    let semantic_entities: Vec<SemanticEntity> = serde_json::from_value(
        response
            .get("semantic_entities")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| ServiceError::internal("Invalid projected semantic_entities."))?;
    let metric_entries: Vec<MetricRegistryEntry> = serde_json::from_value(
        response
            .get("metric_entries")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| ServiceError::internal("Invalid projected metric_entries."))?;
    let omitted: Vec<String> = match response.get("omitted") {
        Some(positions) => serde_json::from_value(positions.clone())
            .map_err(|_| ServiceError::internal("Invalid projected omissions."))?,
        None => Vec::new(),
    };

    let mut plan = PlannedKnowledgeProjection {
        ir_checksum: ir_checksum.to_owned(),
        semantic_asset,
        tables,
        columns,
        metric_assets,
        semantic_entities,
        metric_entries,
        omitted,
    };
    verify_plan_coherence(input, &mut plan)?;
    Ok(plan)
}

fn safe_projection_message(code: &str) -> Option<&'static str> {
    match code {
        "checksum_mismatch" => Some("ir_version or canonical checksum does not match content"),
        "doc_id_mismatch" => {
            Some("canonical version presentation/interaction document identity mismatch")
        }
        "grain_too_long" => Some("entity grain label exceeds 200 chars"),
        "invalid_natural_key" => Some("natural key node_path is invalid"),
        "invalid_tenant" => Some("tenant_id is invalid"),
        "invalid_origin" => Some("origin_kind is invalid"),
        "invalid_created_by" => Some("created_by principal is invalid"),
        "invalid_owner" => Some("owner principal is invalid"),
        "invalid_display_name" => Some("display_name is invalid"),
        "description_too_long" => Some("description exceeds 4000 chars"),
        "duplicate_entity" => Some("duplicate entity name in semantic model"),
        "duplicate_field" => Some("duplicate field name in entity"),
        "duplicate_relationship" => Some("duplicate relationship name in semantic model"),
        "duplicate_metric" => Some("duplicate metric name in semantic model"),
        "incompatible_schema_version" => Some("semantic model schema_version is incompatible"),
        "invalid_ir_version" => Some("ir_version must be a 64-char lowercase hex SHA-256"),
        _ => None,
    }
}

fn optional_non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn node_name(node: &Value) -> &str {
    node.get("name").and_then(Value::as_str).unwrap_or("")
}

fn unaddressable_nodes(entities: &[Value], metrics: &[Value]) -> Vec<String> {
    let mut positions = Vec::new();
    for (entity_idx, entity) in entities.iter().enumerate() {
        let name = node_name(entity);
        let fields = entity.get("fields").and_then(Value::as_array);
        for (field_idx, field) in fields.into_iter().flatten().enumerate() {
            if !is_valid_node_path(&format!("entities/{name}/fields/{}", node_name(field))) {
                positions.push(format!("entities/{entity_idx}/fields/{field_idx}"));
            }
        }
    }
    for (metric_idx, metric) in metrics.iter().enumerate() {
        if !is_valid_node_path(&format!("metrics/{}", node_name(metric))) {
            positions.push(format!("metrics/{metric_idx}"));
        }
    }
    positions
}

fn has_refused_grain(entity: &Value) -> bool {
    entity
        .pointer("/grain/fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|name| check_display_name(name).is_err())
}

fn verify_plan_coherence(
    input: &ProjectionInput<'_>,
    plan: &mut PlannedKnowledgeProjection,
) -> ServiceResult<()> {
    let expected_semantic_id = match input.semantic_asset_id_override {
        Some(id) => id.to_owned(),
        None => stable_uuid(&[input.tenant_id, "semantic_model", &plan.ir_checksum]),
    };
    let model_name = input
        .semantic
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let model_desc = optional_non_empty(input.semantic.get("description"));
    let sa = &plan.semantic_asset;
    sa.validate()?;
    if sa.asset_id != expected_semantic_id
        || sa.schema_version != KNOWLEDGE_SCHEMA_VERSION
        || sa.tenant_id != input.tenant_id
        || sa.asset_kind != AssetKind::SemanticModel
        || sa.natural_key != format!("semantic:{}", plan.ir_checksum)
        || sa.display_name != model_name
        || sa.description.as_deref() != model_desc
        || sa.content_fingerprint != plan.ir_checksum
        || sa.origin_kind != input.origin_kind
        || sa.state != AssetState::Active
        || sa.first_seen_at != input.observed_at
        || sa.last_seen_at != input.observed_at
        || sa.created_by != input.created_by
    {
        return Err(ServiceError::internal(
            "Knowledge projection semantic_asset coherence check failed.",
        ));
    }

    let entities = input
        .semantic
        .get("entities")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("SemanticModel missing entities array."))?;
    let relationships = input
        .semantic
        .get("relationships")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("SemanticModel missing relationships array."))?;
    let metrics = input
        .semantic
        .get("metrics")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("SemanticModel missing metrics array."))?;

    let total_fields: usize = entities
        .iter()
        .map(|e| {
            e.get("fields")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        })
        .sum();
    let unaddressable = unaddressable_nodes(entities, metrics);
    let omitted_metrics = unaddressable
        .iter()
        .filter(|position| position.starts_with("metrics/"))
        .count();
    let planned_fields = total_fields - (unaddressable.len() - omitted_metrics);
    let planned_metrics = metrics.len() - omitted_metrics;
    if plan.omitted != unaddressable
        || plan.tables.len() != entities.len()
        || plan.columns.len() != planned_fields
        || plan.metric_assets.len() != planned_metrics
        || plan.metric_entries.len() != planned_metrics
        || plan.semantic_entities.len() != entities.len() + planned_fields + relationships.len()
    {
        return Err(ServiceError::internal(
            "Knowledge projection cardinality mismatch.",
        ));
    }

    let mut refused_ids: HashSet<String> = HashSet::new();
    let mut refused_grains: Vec<usize> = Vec::new();
    let mut refused_positions: Vec<String> = Vec::new();
    let mut col_idx = 0usize;
    let mut ent_idx = 0usize;
    for (table_idx, entity_val) in entities.iter().enumerate() {
        let name = entity_val.get("name").and_then(Value::as_str).unwrap_or("");
        let table_path = format!("entities/{name}");
        let table_asset = &plan.tables[table_idx];
        table_asset.validate()?;
        if table_asset.asset_id
            != stable_uuid(&[input.tenant_id, "table", &table_asset.natural_key])
            || table_asset.content_fingerprint != node_checksum(entity_val)?
            || table_asset.natural_key != format!("{}:{table_path}", sa.asset_id)
            || table_asset.asset_kind != AssetKind::Table
            || table_asset.display_name != name
            || table_asset.created_by != input.created_by
        {
            return Err(ServiceError::internal(
                "Knowledge projection table asset coherence check failed.",
            ));
        }
        let table_entity = &plan.semantic_entities[ent_idx];
        if table_entity.grain.is_some() && has_refused_grain(entity_val) {
            refused_grains.push(ent_idx);
            refused_positions.push(format!("entities/{table_idx}/grain"));
        }
        ent_idx += 1;
        table_entity.validate()?;
        if table_entity.entity_id
            != stable_uuid(&[
                input.tenant_id,
                "semantic_entity",
                &plan.ir_checksum,
                &table_path,
            ])
            || table_entity.node_path != table_path
            || table_entity.entity_type != SemanticEntityType::Table
        {
            return Err(ServiceError::internal(
                "Knowledge projection table entity coherence check failed.",
            ));
        }
        if let Some(fields) = entity_val.get("fields").and_then(Value::as_array) {
            for (field_idx, field_val) in fields.iter().enumerate() {
                let field_name = field_val.get("name").and_then(Value::as_str).unwrap_or("");
                let field_path = format!("entities/{name}/fields/{field_name}");
                if !is_valid_node_path(&field_path) {
                    continue;
                }
                let column_asset = &plan.columns[col_idx];
                col_idx += 1;
                if column_asset.asset_id
                    != stable_uuid(&[input.tenant_id, "column", &column_asset.natural_key])
                    || column_asset.content_fingerprint != node_checksum(field_val)?
                    || column_asset.natural_key != format!("{}:{field_path}", sa.asset_id)
                    || column_asset.asset_kind != AssetKind::Column
                {
                    return Err(ServiceError::internal(
                        "Knowledge projection column asset coherence check failed.",
                    ));
                }
                let column_entity = &plan.semantic_entities[ent_idx];
                ent_idx += 1;
                if column_entity.entity_id
                    != stable_uuid(&[
                        input.tenant_id,
                        "semantic_entity",
                        &plan.ir_checksum,
                        &field_path,
                    ])
                    || column_entity.node_path != field_path
                    || column_entity.entity_type != SemanticEntityType::Column
                {
                    return Err(ServiceError::internal(
                        "Knowledge projection column entity coherence check failed.",
                    ));
                }
                if column_asset.check_text().is_err() {
                    refused_ids.insert(column_asset.asset_id.clone());
                    refused_ids.insert(column_entity.entity_id.clone());
                    refused_positions.push(format!("entities/{table_idx}/fields/{field_idx}"));
                    continue;
                }
                column_asset.validate()?;
                column_entity.validate()?;
            }
        }
    }

    for rel_val in relationships {
        let rel_name = rel_val.get("name").and_then(Value::as_str).unwrap_or("");
        let rel_path = format!("relationships/{rel_name}");
        let rel_entity = &plan.semantic_entities[ent_idx];
        ent_idx += 1;
        rel_entity.validate()?;
        if rel_entity.entity_id
            != stable_uuid(&[
                input.tenant_id,
                "semantic_entity",
                &plan.ir_checksum,
                &rel_path,
            ])
            || rel_entity.node_path != rel_path
            || rel_entity.entity_type != SemanticEntityType::Relationship
        {
            return Err(ServiceError::internal(
                "Knowledge projection relationship entity coherence check failed.",
            ));
        }
    }

    let mut planned_idx = 0usize;
    for (metric_idx, metric_val) in metrics.iter().enumerate() {
        let metric_path = format!("metrics/{}", node_name(metric_val));
        if !is_valid_node_path(&metric_path) {
            continue;
        }
        let metric_asset = &plan.metric_assets[planned_idx];
        let metric_entry = &plan.metric_entries[planned_idx];
        planned_idx += 1;
        if metric_asset.asset_id
            != stable_uuid(&[input.tenant_id, "metric", &metric_asset.natural_key])
            || metric_asset.content_fingerprint != node_checksum(metric_val)?
            || metric_asset.natural_key != format!("{}:{metric_path}", sa.asset_id)
            || metric_asset.asset_kind != AssetKind::Metric
        {
            return Err(ServiceError::internal(
                "Knowledge projection metric asset coherence check failed.",
            ));
        }
        if metric_entry.metric_id
            != stable_uuid(&[input.tenant_id, "metric", &plan.ir_checksum, &metric_path])
            || metric_entry.asset_id != metric_asset.asset_id
            || metric_entry.node_path != metric_path
            || metric_entry.metric_checksum != metric_asset.content_fingerprint
            || metric_entry.owner != input.owner
            || metric_entry.certification != MetricCertification::None
            || metric_entry.certified_by.is_some()
            || metric_entry.certified_at.is_some()
            || metric_entry.created_by != input.created_by
        {
            return Err(ServiceError::internal(
                "Knowledge projection metric entry coherence check failed.",
            ));
        }
        if metric_asset.check_text().is_err() {
            refused_ids.insert(metric_asset.asset_id.clone());
            refused_ids.insert(metric_entry.metric_id.clone());
            refused_positions.push(format!("metrics/{metric_idx}"));
            continue;
        }
        metric_asset.validate()?;
        metric_entry.validate()?;
    }
    for entity_idx in refused_grains {
        plan.semantic_entities[entity_idx].grain = None;
    }
    plan.columns
        .retain(|asset| !refused_ids.contains(&asset.asset_id));
    plan.semantic_entities
        .retain(|entity| !refused_ids.contains(&entity.entity_id));
    plan.metric_assets
        .retain(|asset| !refused_ids.contains(&asset.asset_id));
    plan.metric_entries
        .retain(|entry| !refused_ids.contains(&entry.metric_id));
    plan.omitted.extend(refused_positions);
    Ok(())
}
