use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::common::{AuthorizationPort, Clock, ProjectVersionAuthority, ResourceRef, SystemClock};
use crate::knowledge::models::{AssetKind, KNOWLEDGE_SCHEMA_VERSION, KnowledgeAsset};

pub const DEFAULT_LIST_LIMIT: usize = 50;
pub const MAX_LIST_LIMIT: usize = 100;
pub const MAX_LINEAGE_EDGES: usize = 100;
pub const LINEAGE_DEPTH_LIMIT: usize = 1;

#[async_trait]
pub trait KnowledgeReadRepository: Send + Sync {
    async fn get_asset(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<KnowledgeAsset>>;

    async fn get_asset_version_ref(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<String>>;

    async fn list_assets(
        &self,
        tenant_id: &str,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)>;

    async fn list_assets_for_scope(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _version_id: Option<&str>,
        _asset_kind: Option<AssetKind>,
        _limit: usize,
        _offset: usize,
    ) -> ServiceResult<Option<(Vec<KnowledgeAsset>, bool)>> {
        Ok(None)
    }

    async fn describe_metric(
        &self,
        tenant_id: &str,
        metric_id: &str,
    ) -> ServiceResult<Map<String, Value>>;

    async fn describe_metric_for_scope(
        &self,
        _tenant_id: &str,
        _metric_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
        _lineage_limit: usize,
    ) -> ServiceResult<Option<Map<String, Value>>> {
        Ok(None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetListEnvelope {
    pub schema_version: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub as_of: DateTime<Utc>,
    pub tenant_id: String,
    pub asset_kind: Option<AssetKind>,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
    pub items: Vec<KnowledgeAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEnvelope {
    pub schema_version: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub as_of: DateTime<Utc>,
    pub tenant_id: String,
    pub asset: KnowledgeAsset,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricEnvelope {
    pub schema_version: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub as_of: DateTime<Utc>,
    pub tenant_id: String,
    pub metric: Value,
    pub used_by: Vec<Value>,
    pub business_rules: Vec<Value>,
    pub insights: Vec<Value>,
    pub lineage_depth: usize,
    pub lineage_truncated: bool,
}

pub struct KnowledgeReadService {
    authorization: Arc<dyn AuthorizationPort>,
    repository: Arc<dyn KnowledgeReadRepository>,
    project_authority: Option<Arc<dyn ProjectVersionAuthority>>,
    clock: Arc<dyn Clock>,
}

impl KnowledgeReadService {
    pub fn new(
        authorization: Arc<dyn AuthorizationPort>,
        repository: Arc<dyn KnowledgeReadRepository>,
        project_authority: Option<Arc<dyn ProjectVersionAuthority>>,
    ) -> Self {
        Self::with_clock(
            authorization,
            repository,
            project_authority,
            Arc::new(SystemClock),
        )
    }

    pub fn with_clock(
        authorization: Arc<dyn AuthorizationPort>,
        repository: Arc<dyn KnowledgeReadRepository>,
        project_authority: Option<Arc<dyn ProjectVersionAuthority>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            authorization,
            repository,
            project_authority,
            clock,
        }
    }

    async fn authorize_read(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        project_id: Option<&str>,
    ) -> ServiceResult<Option<String>> {
        if principal.tenant_id != resource.tenant_id {
            return Err(ServiceError::access_denied());
        }
        let mut effective_project = resource.project_id.clone();
        if effective_project.is_some() || resource.version_id.is_some() {
            let authority = self
                .project_authority
                .as_ref()
                .ok_or_else(ServiceError::access_denied)?;
            if let Some(version_id) = resource.version_id.as_deref() {
                let version = match authority.get_version(&resource.tenant_id, version_id).await {
                    Ok(v) => v,
                    Err(err) if err.status == 404 => return Err(ServiceError::access_denied()),
                    Err(err) => return Err(err),
                };
                if version.project_id.is_empty()
                    || effective_project
                        .as_deref()
                        .is_some_and(|p| p != version.project_id)
                {
                    return Err(ServiceError::access_denied());
                }
                effective_project = Some(version.project_id);
            }
        }
        if let Some(requested) = project_id
            && effective_project.as_deref() != Some(requested)
        {
            return Err(ServiceError::access_denied());
        }
        let mut scoped = resource.clone();
        scoped.project_id = effective_project.clone();
        self.authorization
            .authorize(principal, Permission::Read, &scoped)
            .await?;
        Ok(effective_project)
    }

    async fn version_belongs_to_project(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: Option<&str>,
        required_version_id: Option<&str>,
    ) -> ServiceResult<bool> {
        let authority = self
            .project_authority
            .as_ref()
            .ok_or_else(ServiceError::access_denied)?;
        let Some(version_id) = version_id.filter(|v| !v.is_empty()) else {
            return Ok(false);
        };
        if let Some(required) = required_version_id
            && version_id != required
        {
            return Ok(false);
        }
        match authority.get_version(tenant_id, version_id).await {
            Ok(version) => Ok(version.project_id == project_id),
            Err(err) if err.status == 404 => Ok(false),
            Err(err) => Err(err),
        }
    }

    async fn scan_project_page(
        &self,
        tenant_id: &str,
        project_id: &str,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
        version_id: Option<&str>,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        let wanted = offset + limit + 1;
        let mut matches = Vec::new();
        let mut version_projects: BTreeMap<Option<String>, bool> = BTreeMap::new();
        version_projects.insert(None, false);
        version_projects.insert(Some(String::new()), false);
        let mut scan_offset = 0usize;
        while matches.len() < wanted {
            let (items, has_more) = self
                .repository
                .list_assets(tenant_id, asset_kind, MAX_LIST_LIMIT, scan_offset)
                .await?;
            for asset in &items {
                let asset_version = self
                    .repository
                    .get_asset_version_ref(tenant_id, &asset.asset_id)
                    .await?;
                let belongs = if let Some(&cached) = version_projects.get(&asset_version) {
                    cached
                } else {
                    let ok = self
                        .version_belongs_to_project(
                            tenant_id,
                            project_id,
                            asset_version.as_deref(),
                            version_id,
                        )
                        .await?;
                    version_projects.insert(asset_version, ok);
                    ok
                };
                if belongs {
                    matches.push(asset.clone());
                    if matches.len() >= wanted {
                        break;
                    }
                }
            }
            if matches.len() >= wanted || !has_more {
                break;
            }
            if items.is_empty() {
                return Err(ServiceError::bad_request(
                    "knowledge pagination did not make progress",
                ));
            }
            scan_offset += items.len();
        }
        let has_more = matches.len() > offset + limit;
        let page = matches.into_iter().skip(offset).take(limit).collect();
        Ok((page, has_more))
    }

    pub async fn list_assets(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
        project_id: Option<&str>,
    ) -> ServiceResult<AssetListEnvelope> {
        let effective_project = self.authorize_read(principal, resource, project_id).await?;
        let clamped_limit = limit.clamp(1, MAX_LIST_LIMIT);
        let (items, has_more) = if let Some(ref proj) = effective_project {
            if let Some(scoped) = self
                .repository
                .list_assets_for_scope(
                    &resource.tenant_id,
                    proj,
                    resource.version_id.as_deref(),
                    asset_kind,
                    clamped_limit,
                    offset,
                )
                .await?
            {
                scoped
            } else {
                self.scan_project_page(
                    &resource.tenant_id,
                    proj,
                    asset_kind,
                    clamped_limit,
                    offset,
                    resource.version_id.as_deref(),
                )
                .await?
            }
        } else {
            self.repository
                .list_assets(&resource.tenant_id, asset_kind, clamped_limit, offset)
                .await?
        };
        Ok(AssetListEnvelope {
            schema_version: KNOWLEDGE_SCHEMA_VERSION.to_owned(),
            as_of: self.clock.now(),
            tenant_id: resource.tenant_id.clone(),
            asset_kind,
            limit: clamped_limit,
            offset,
            has_more,
            items,
        })
    }

    pub async fn get_asset(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        asset_id: &str,
        project_id: Option<&str>,
    ) -> ServiceResult<AssetEnvelope> {
        let effective_project = self.authorize_read(principal, resource, project_id).await?;
        let trimmed = asset_id.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::bad_request("asset_id must not be empty"));
        }
        let asset = self
            .repository
            .get_asset(&resource.tenant_id, trimmed)
            .await?
            .ok_or_else(|| ServiceError::not_found("asset", trimmed))?;
        if let Some(ref proj) = effective_project {
            let asset_version = self
                .repository
                .get_asset_version_ref(&resource.tenant_id, trimmed)
                .await?;
            if !self
                .version_belongs_to_project(
                    &resource.tenant_id,
                    proj,
                    asset_version.as_deref(),
                    resource.version_id.as_deref(),
                )
                .await?
            {
                return Err(ServiceError::not_found("asset", trimmed));
            }
        }
        Ok(AssetEnvelope {
            schema_version: KNOWLEDGE_SCHEMA_VERSION.to_owned(),
            as_of: self.clock.now(),
            tenant_id: resource.tenant_id.clone(),
            asset,
        })
    }

    pub async fn get_metric(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        metric_id: &str,
        project_id: Option<&str>,
    ) -> ServiceResult<MetricEnvelope> {
        let effective_project = self.authorize_read(principal, resource, project_id).await?;
        let trimmed = metric_id.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::bad_request("metric_id must not be empty"));
        }
        let scoped_result = self
            .repository
            .describe_metric_for_scope(
                &resource.tenant_id,
                trimmed,
                effective_project.as_deref(),
                resource.version_id.as_deref(),
                MAX_LINEAGE_EDGES + 1,
            )
            .await;
        let (detail, scoped_lineage) = match scoped_result {
            Ok(Some(detail)) => (detail, true),
            Ok(None) => {
                let detail = self
                    .repository
                    .describe_metric(&resource.tenant_id, trimmed)
                    .await
                    .map_err(|err| {
                        if err.status == 400 {
                            ServiceError::not_found("metric", trimmed)
                        } else {
                            err
                        }
                    })?;
                (detail, false)
            }
            Err(err) if err.status == 400 => {
                return Err(ServiceError::not_found("metric", trimmed));
            }
            Err(err) => return Err(err),
        };
        let metric = detail.get("metric").cloned().unwrap_or(Value::Null);
        if let Some(ref proj) = effective_project {
            let version_id = metric.get("canonical_version_id").and_then(Value::as_str);
            if !self
                .version_belongs_to_project(
                    &resource.tenant_id,
                    proj,
                    version_id,
                    resource.version_id.as_deref(),
                )
                .await?
            {
                return Err(ServiceError::not_found("metric", trimmed));
            }
        }
        let raw_edges = detail
            .get("used_by")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let used_by = if scoped_lineage {
            raw_edges
        } else {
            self.visible_metric_edges(
                &resource.tenant_id,
                effective_project.as_deref(),
                &raw_edges,
                resource.version_id.as_deref(),
            )
            .await?
        };
        let lineage_truncated = used_by.len() > MAX_LINEAGE_EDGES;
        let business_rules = detail
            .get("business_rules")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let insights = detail
            .get("insights")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(MetricEnvelope {
            schema_version: KNOWLEDGE_SCHEMA_VERSION.to_owned(),
            as_of: self.clock.now(),
            tenant_id: resource.tenant_id.clone(),
            metric,
            used_by: used_by.into_iter().take(MAX_LINEAGE_EDGES).collect(),
            business_rules,
            insights,
            lineage_depth: LINEAGE_DEPTH_LIMIT,
            lineage_truncated,
        })
    }

    async fn visible_metric_edges(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        edges: &[Value],
        version_id: Option<&str>,
    ) -> ServiceResult<Vec<Value>> {
        let mut matches = Vec::new();
        let mut asset_visibility: BTreeMap<String, bool> = BTreeMap::new();
        let mut asset_versions: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut version_projects: BTreeMap<Option<String>, bool> = BTreeMap::new();
        version_projects.insert(None, false);
        version_projects.insert(Some(String::new()), false);
        for edge in edges {
            let Some(asset_id) = edge.get("from_asset_id").and_then(Value::as_str) else {
                continue;
            };
            let visible = if let Some(&cached) = asset_visibility.get(asset_id) {
                cached
            } else {
                let exists = self
                    .repository
                    .get_asset(tenant_id, asset_id)
                    .await?
                    .is_some();
                asset_visibility.insert(asset_id.to_owned(), exists);
                exists
            };
            if !visible {
                continue;
            }
            if let Some(proj) = project_id {
                let asset_version = if let Some(cached) = asset_versions.get(asset_id) {
                    cached.clone()
                } else {
                    let fetched = self
                        .repository
                        .get_asset_version_ref(tenant_id, asset_id)
                        .await?;
                    asset_versions.insert(asset_id.to_owned(), fetched.clone());
                    fetched
                };
                let belongs = if let Some(&cached) = version_projects.get(&asset_version) {
                    cached
                } else {
                    let ok = self
                        .version_belongs_to_project(
                            tenant_id,
                            proj,
                            asset_version.as_deref(),
                            version_id,
                        )
                        .await?;
                    version_projects.insert(asset_version, ok);
                    ok
                };
                if !belongs {
                    continue;
                }
            }
            matches.push(edge.clone());
            if matches.len() > MAX_LINEAGE_EDGES {
                break;
            }
        }
        Ok(matches)
    }
}
