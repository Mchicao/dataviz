use dataviz_pycompat::strip;
use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::adapter::{blocking, bounded, invalid, missing, number, optional, string};
use crate::safety::{
    assert_output_safe, filter_unsafe_knowledge_items, trim_document_window_budget,
    trim_knowledge_search_budget,
};
use crate::{DocumentWindow, McpSession, PassageSearch};

const ASSET_KINDS: &[&str] = &[
    "source_artifact",
    "connection",
    "dataset",
    "semantic_model",
    "dashboard",
    "report_page",
    "visual",
    "metric",
    "column",
    "table",
    "insight",
];

fn normalize(
    values: &Value,
    max_items: usize,
    max_len: usize,
) -> ServiceResult<Option<Vec<String>>> {
    if values.is_null() {
        return Ok(None);
    }
    let values = values
        .as_array()
        .filter(|a| a.len() <= max_items)
        .ok_or_else(invalid)?;
    let mut cleaned = Vec::new();
    for item in values {
        let value = strip(string(item)?);
        if value.is_empty() || value.chars().count() > max_len {
            return Err(invalid());
        }
        if !cleaned.iter().any(|s| s == value) {
            cleaned.push(value.to_owned());
        }
    }
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

fn unavailable() -> ServiceError {
    ServiceError::new(
        "Knowledge is not configured.",
        503,
        "MCP_KNOWLEDGE_UNAVAILABLE",
    )
}
fn search_unavailable() -> ServiceError {
    ServiceError::new(
        "Knowledge search is not configured.",
        503,
        "MCP_KNOWLEDGE_UNAVAILABLE",
    )
}

impl McpSession {
    pub(crate) async fn knowledge_search(
        &self,
        project: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        self.active().await?;
        let resource = self.authorize(project, Permission::Read, true).await?;
        let search = bounded(&args["search"], 500)?;
        let limit = number(args, "limit", 20, 1, 100)?;
        let top_k = if args["top_k"].is_null() {
            None
        } else {
            Some(number(args, "top_k", 0, 1, 25)?)
        };
        let include_context = match args.get("include_context") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(invalid)?,
        };
        let source_ids = normalize(&args["source_ids"], 20, 200)?;
        let kinds = normalize(&args["kinds"], 10, 64)?;
        let mut result = if let Some(service) = &self.services.enterprise_knowledge {
            let request = PassageSearch {
                query: search.to_owned(),
                limit: top_k.unwrap_or(limit.min(25)),
                source_ids,
                kinds,
                include_context,
            };
            service
                .search_passages(&self.principal, &resource, request)
                .await?
        } else if let Some(service) = &self.services.enterprise_search {
            service
                .search(
                    &self.principal,
                    &resource.project_id,
                    search,
                    top_k.unwrap_or(limit),
                )
                .await?
        } else if let Some(callback) = &self.services.knowledge_search {
            callback
                .search(&self.principal, project, search, top_k.unwrap_or(limit))
                .await?
        } else {
            return Err(search_unavailable());
        };
        let bounded = blocking(move || {
            if !result.is_object() {
                return Err(invalid());
            }
            filter_unsafe_knowledge_items(&mut result)?;
            trim_knowledge_search_budget(result)
        })
        .await?;
        self.active().await?;
        self.authorize(project, Permission::Read, false).await?;
        Ok(bounded)
    }

    pub(crate) async fn knowledge_get_document(
        &self,
        project: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        self.active().await?;
        let resource = self.authorize(project, Permission::Read, true).await?;
        let request = DocumentWindow {
            source_id: bounded(&args["source_id"], 200)?.to_owned(),
            document_id: bounded(&args["document_id"], 512)?.to_owned(),
            chunk_id: if args["chunk_id"].is_null() {
                None
            } else {
                Some(bounded(&args["chunk_id"], 512)?.to_owned())
            },
            neighbor_chunks: number(args, "neighbor_chunks", 1, 0, 2)?,
            char_start: number(args, "char_start", 0, 0, usize::MAX)?,
            max_chars: number(args, "max_chars", 8000, 200, 16000)?,
        };
        let service = self
            .services
            .enterprise_knowledge
            .as_ref()
            .ok_or_else(search_unavailable)?;
        let result = service
            .get_document_window(&self.principal, &resource, request)
            .await
            .map_err(|e| match e.code.as_str() {
                "RESOURCE_NOT_FOUND" | "KEY_ERROR" => {
                    ServiceError::new("Document is not available.", 404, "MCP_NOT_FOUND")
                }
                _ => e,
            })?;
        let bounded = blocking(move || {
            assert_output_safe(&result)?;
            trim_document_window_budget(result)
        })
        .await?;
        self.active().await?;
        self.authorize(project, Permission::Read, false).await?;
        Ok(bounded)
    }

    pub(crate) async fn knowledge_read(
        &self,
        project: &str,
        name: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        let resource = self.authorize(project, Permission::Read, true).await?;
        let service = self.services.knowledge.as_ref().ok_or_else(unavailable)?;
        let project = &resource.project_id;
        let actor = &self.principal;
        match name {
            "knowledge_list_assets" => {
                let kind = optional(&args["asset_kind"])?;
                if kind.is_some_and(|k| !ASSET_KINDS.contains(&k)) {
                    return Err(invalid());
                }
                let limit = match args.get("limit") {
                    None => 50,
                    Some(v) => v.as_i64().ok_or_else(invalid)?.clamp(1, 100) as usize,
                };
                let offset = number(args, "offset", 0, 0, usize::MAX)?;
                let result = service
                    .list_assets(actor, &resource, kind, limit, offset)
                    .await?;
                Ok(json!({
                    "schema_version": result["schema_version"], "as_of": result["as_of"],
                    "project_id": project, "asset_kind": result["asset_kind"],
                    "limit": limit, "offset": offset, "has_more": result["has_more"],
                    "items": result["items"]
                }))
            }
            "knowledge_get_asset" => {
                let repository = self
                    .services
                    .knowledge_repository
                    .as_ref()
                    .ok_or_else(unavailable)?;
                let asset = string(&args["asset_id"])?;
                let version = repository
                    .get_asset_version_ref(&actor.tenant_id, asset)
                    .await?;
                if !self.version_belongs(version.as_deref(), project).await? {
                    return Err(missing());
                }
                let result = service.get_asset(actor, &resource, asset).await?;
                Ok(
                    json!({"schema_version":result["schema_version"],"as_of":result["as_of"],"project_id":project,"asset":result["asset"]}),
                )
            }
            _ => {
                let result = service
                    .get_metric(actor, &resource, string(&args["metric_id"])?)
                    .await?;
                if !self
                    .version_belongs(result["metric"]["canonical_version_id"].as_str(), project)
                    .await?
                {
                    return Err(missing());
                }
                Ok(json!({
                    "schema_version": result["schema_version"], "as_of": result["as_of"],
                    "project_id": project, "metric": result["metric"],
                    "used_by": result["used_by"], "business_rules": result["business_rules"],
                    "insights": result["insights"], "lineage_depth": result["lineage_depth"],
                    "lineage_truncated": result["lineage_truncated"]
                }))
            }
        }
    }
}
