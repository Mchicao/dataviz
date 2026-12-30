use std::sync::Arc;

use async_trait::async_trait;
use chrono::Duration;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::analysis::contracts::{
    AnalysisEvidence, AnalysisSnapshot, QueryPolicy, QuerySpec, StoredAnalysis, analysis_checksum,
};
use crate::analysis::freshness::{SourceObservation, evaluate_freshness};
use crate::analysis::repository::AnalysisRepository;
use crate::common::{
    AuthoringStore, AuthorizationPort, Clock, ResourceRef, SystemClock,
    require_principal_active_and_scope,
};

#[derive(Debug, Clone)]
pub struct PlannedQuery {
    pub query: QuerySpec,
    pub applied: Vec<String>,
    pub policy: QueryPolicy,
}

#[derive(Debug, Clone)]
pub struct QueryPlanner {
    policy: QueryPolicy,
}

impl Default for QueryPlanner {
    fn default() -> Self {
        Self::new(QueryPolicy::default())
    }
}

impl QueryPlanner {
    pub fn new(policy: QueryPolicy) -> Self {
        Self { policy }
    }

    pub fn policy(&self) -> &QueryPolicy {
        &self.policy
    }

    pub fn plan(&self, query: &QuerySpec) -> ServiceResult<PlannedQuery> {
        self.policy.validate()?;
        query.validate()?;
        if !self.policy.allowed_datasources.is_empty()
            && !self
                .policy
                .allowed_datasources
                .contains(&query.from_datasource)
        {
            return Err(ServiceError::new(
                format!(
                    "datasource {:?} not in policy allowlist ({} allowed)",
                    query.from_datasource,
                    self.policy.allowed_datasources.len()
                ),
                400,
                "POLICY_VIOLATION",
            ));
        }
        if !self.policy.allowed_fields.is_empty() || !self.policy.denied_fields.is_empty() {
            let mut denied: Option<String> = None;
            let mut missing: Option<String> = None;
            let mut inspect = |expr: &crate::analysis::contracts::QueryExpression| {
                expr.walk(&mut |node| {
                    if node.kind == "field_ref" {
                        if self.policy.denied_fields.contains(&node.name) && denied.is_none() {
                            denied = Some(node.name.clone());
                        }
                        if !self.policy.allowed_fields.is_empty()
                            && !self.policy.allowed_fields.contains(&node.name)
                            && missing.is_none()
                        {
                            missing = Some(node.name.clone());
                        }
                    }
                });
            };
            for item in &query.select {
                inspect(&item.expression);
            }
            for pred in query.filters.iter().chain(query.selections.iter()) {
                inspect(&pred.expression);
            }
            for group in &query.group_by {
                inspect(group);
            }
            if let Some(name) = denied {
                return Err(ServiceError::new(
                    format!("field {name:?} is not available for queries"),
                    400,
                    "POLICY_VIOLATION",
                ));
            }
            if let Some(name) = missing {
                return Err(ServiceError::new(
                    format!("field {name:?} is not available for queries"),
                    400,
                    "POLICY_VIOLATION",
                ));
            }
        }
        if self.policy.require_non_empty_select && query.select.is_empty() {
            return Err(ServiceError::new(
                "policy requires an explicit select list (SELECT * is not allowed)",
                400,
                "POLICY_VIOLATION",
            ));
        }
        if query.select.is_empty()
            && (!self.policy.allowed_fields.is_empty() || !self.policy.denied_fields.is_empty())
        {
            return Err(ServiceError::new(
                "field policy requires an explicit select list (SELECT * is not allowed)",
                400,
                "POLICY_VIOLATION",
            ));
        }
        let mut applied = Vec::new();
        let mut rewritten = query.clone();
        match query.limit {
            None => {
                if let Some(default_limit) = self.policy.default_limit {
                    rewritten.limit = Some(default_limit);
                    applied.push(format!("default_limit applied: {default_limit}"));
                } else if let Some(max_limit) = self.policy.max_limit {
                    rewritten.limit = Some(max_limit);
                    applied.push(format!("max_limit applied: {max_limit}"));
                }
            }
            Some(limit) => {
                if let Some(max_limit) = self.policy.max_limit
                    && limit > max_limit
                {
                    rewritten.limit = Some(max_limit);
                    applied.push(format!("limit clamped: {limit} -> {max_limit}"));
                }
            }
        }
        Ok(PlannedQuery {
            query: rewritten,
            applied,
            policy: self.policy.clone(),
        })
    }
}

#[async_trait]
pub trait SourceObserver: Send + Sync {
    async fn observe(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: &str,
        datasource: &str,
    ) -> ServiceResult<Option<SourceObservation>>;
}

fn scalar_value(value: &Value) -> ServiceResult<Value> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(value.clone()),
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err(ServiceError::bad_request(
                    "The result contains a non-scalar value.",
                ));
            }
            Ok(value.clone())
        }
        Value::Array(_) | Value::Object(_) => Err(ServiceError::bad_request(
            "The result contains a non-scalar value.",
        )),
    }
}

pub struct AnalysisService {
    authorization: Arc<dyn AuthorizationPort>,
    store: Arc<dyn AuthoringStore>,
    planner: QueryPlanner,
    ttl_seconds: i64,
    repository: Option<Arc<dyn AnalysisRepository>>,
    source_observer: Option<Arc<dyn SourceObserver>>,
    clock: Arc<dyn Clock>,
}

impl AnalysisService {
    pub fn new(
        authorization: Arc<dyn AuthorizationPort>,
        store: Arc<dyn AuthoringStore>,
        policy: Option<QueryPolicy>,
        snapshot_ttl_seconds: i64,
        repository: Option<Arc<dyn AnalysisRepository>>,
        source_observer: Option<Arc<dyn SourceObserver>>,
    ) -> ServiceResult<Self> {
        Self::with_clock(
            authorization,
            store,
            policy,
            snapshot_ttl_seconds,
            repository,
            source_observer,
            Arc::new(SystemClock),
        )
    }

    pub fn with_clock(
        authorization: Arc<dyn AuthorizationPort>,
        store: Arc<dyn AuthoringStore>,
        policy: Option<QueryPolicy>,
        snapshot_ttl_seconds: i64,
        repository: Option<Arc<dyn AnalysisRepository>>,
        source_observer: Option<Arc<dyn SourceObserver>>,
        clock: Arc<dyn Clock>,
    ) -> ServiceResult<Self> {
        if !(1..=3600).contains(&snapshot_ttl_seconds) {
            return Err(ServiceError::bad_request(
                "snapshot_ttl_seconds must be between 1 and 3600.",
            ));
        }
        Ok(Self {
            authorization,
            store,
            planner: QueryPlanner::new(policy.unwrap_or_default()),
            ttl_seconds: snapshot_ttl_seconds,
            repository,
            source_observer,
            clock,
        })
    }

    pub fn persistence_enabled(&self) -> bool {
        self.repository.is_some()
    }

    pub fn plan_query(&self, query: &QuerySpec) -> ServiceResult<QuerySpec> {
        Ok(self.planner.plan(query)?.query)
    }

    pub async fn authorize(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<ResourceRef> {
        let project = project_id.trim();
        if project.is_empty() {
            return Err(ServiceError::access_denied());
        }
        require_principal_active_and_scope(principal, &[Scope::Read], self.clock.now())?;
        let resource = ResourceRef {
            tenant_id: principal.tenant_id.clone(),
            organization_id: principal.tenant_id.clone(),
            project_id: Some(project.to_owned()),
            version_id: version_id.map(str::to_owned),
        };
        self.authorization
            .authorize(principal, Permission::Read, &resource)
            .await?;
        Ok(resource)
    }

    async fn policy_ref(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: &str,
    ) -> ServiceResult<String> {
        let (roles, grants) = self
            .store
            .authorization_grants(
                &principal.tenant_id,
                &principal.id,
                &principal.tenant_id,
                Some(project_id),
                Some(version_id),
            )
            .await?;
        let sorted_roles: Vec<&String> = roles.iter().collect();
        let sorted_grants: Vec<&String> = grants.iter().collect();
        analysis_checksum(&json!({
            "principal": principal.id,
            "roles": sorted_roles,
            "grants": sorted_grants,
            "identity": {
                "tenant": principal.tenant_id,
                "issuer": principal.issuer,
                "email": principal.email,
            },
            "query_policy": self.planner.policy().to_value(),
        }))
    }

    async fn stored(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<StoredAnalysis> {
        let resource = self.authorize(principal, project_id, None).await?;
        let repository = self.repository.as_ref().ok_or_else(|| {
            ServiceError::new(
                "Analysis persistence is not configured.",
                503,
                "ANALYSIS_PERSISTENCE_UNAVAILABLE",
            )
        })?;
        let effective_project = resource.project_id.as_deref().unwrap_or("");
        let record = repository
            .get(principal, effective_project, snapshot_id)
            .await?;
        if record.principal_id != principal.id
            || record.snapshot.tenant_id != principal.tenant_id
            || record.snapshot.project_id != effective_project
            || record.snapshot.snapshot_id != snapshot_id
        {
            return Err(ServiceError::access_denied());
        }
        Ok(record)
    }

    pub async fn get_snapshot(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<AnalysisSnapshot> {
        let record = self.stored(principal, project_id, snapshot_id).await?;
        self.validate_snapshot(principal, &record.snapshot).await?;
        Ok(record.snapshot)
    }

    pub async fn replay(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<AnalysisSnapshot> {
        let record = self.stored(principal, project_id, snapshot_id).await?;
        let query = QuerySpec::from_value(&record.query)?;
        self.run(
            principal,
            project_id,
            &query,
            Some(&record.snapshot.version_ref),
            Some(snapshot_id),
        )
        .await
    }

    pub async fn validate_snapshot(
        &self,
        principal: &Principal,
        snapshot: &AnalysisSnapshot,
    ) -> ServiceResult<()> {
        if snapshot.tenant_id != principal.tenant_id || snapshot.expires_at <= self.clock.now() {
            return Err(ServiceError::access_denied());
        }
        self.authorize(principal, &snapshot.project_id, Some(&snapshot.version_ref))
            .await?;
        let version = self
            .store
            .get_version(&principal.tenant_id, &snapshot.version_ref)
            .await?;
        if version.project_id != snapshot.project_id {
            return Err(ServiceError::access_denied());
        }
        let current_policy = self
            .policy_ref(principal, &snapshot.project_id, &snapshot.version_ref)
            .await?;
        if current_policy != snapshot.policy_ref {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }

    pub async fn context(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Map<String, Value>> {
        let resource = self.authorize(principal, project_id, version_id).await?;
        let effective_project = resource.project_id.as_deref().unwrap_or("");
        let head = self
            .store
            .get_authoring_head(principal, effective_project)
            .await?;
        let head_id = head
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("authoring head is missing"))?;
        if let Some(requested) = version_id
            && head_id != requested
        {
            return Err(ServiceError::bad_request(
                "El contexto del agente requiere la versión head actual.",
            ));
        }
        let semantic = head
            .get("semantic")
            .and_then(Value::as_object)
            .ok_or_else(|| ServiceError::bad_request("No hay modelo semántico disponible."))?;
        let mut out = Map::new();
        out.insert("version_id".to_owned(), json!(head_id));
        out.insert("semantic_model".to_owned(), Value::Object(semantic.clone()));
        Ok(out)
    }

    pub async fn run(
        &self,
        principal: &Principal,
        project_id: &str,
        query: &QuerySpec,
        version_id: Option<&str>,
        replay_of: Option<&str>,
    ) -> ServiceResult<AnalysisSnapshot> {
        let resource = self.authorize(principal, project_id, version_id).await?;
        let effective_project = resource.project_id.as_deref().unwrap_or("");
        let planned = self.planner.plan(query)?;
        let resolved_version = match version_id {
            Some(v) => v.to_owned(),
            None => {
                let head = self
                    .store
                    .get_authoring_head(principal, effective_project)
                    .await?;
                head.get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            }
        };
        if resolved_version.trim().is_empty() {
            return Err(ServiceError::bad_request("version_id is required."));
        }
        let version = self
            .store
            .get_version(&principal.tenant_id, &resolved_version)
            .await?;
        if version.project_id != effective_project {
            return Err(ServiceError::access_denied());
        }
        self.authorize(principal, project_id, Some(&resolved_version))
            .await?;
        let policy_ref = self
            .policy_ref(principal, effective_project, &resolved_version)
            .await?;
        let planned_query_value = planned.query.to_value();
        let result = self
            .store
            .execute_query(
                &principal.tenant_id,
                &resolved_version,
                &planned_query_value,
                principal,
            )
            .await?;
        let mut rows = Vec::with_capacity(result.rows.len());
        for row in &result.rows {
            let mut normalized = Map::with_capacity(row.len());
            for (k, v) in row {
                normalized.insert(k.clone(), scalar_value(v)?);
            }
            rows.push(normalized);
        }
        let query_hash = analysis_checksum(&planned_query_value)?;
        let source_ref = format!(
            "version:{resolved_version}/datasource:{}",
            planned.query.from_datasource
        );
        let content_hash = analysis_checksum(&json!({
            "columns": result.columns,
            "rows": rows,
        }))?;
        self.authorize(principal, project_id, Some(&resolved_version))
            .await?;
        let after_policy = self
            .policy_ref(principal, effective_project, &resolved_version)
            .await?;
        if after_policy != policy_ref {
            return Err(ServiceError::access_denied());
        }
        let now = self.clock.now();
        let observation = if let Some(observer) = &self.source_observer {
            observer
                .observe(
                    principal,
                    effective_project,
                    &resolved_version,
                    &planned.query.from_datasource,
                )
                .await?
        } else {
            None
        };
        if let Some(ref obs) = observation
            && (obs.checked_at > now
                || obs.version_id != resolved_version
                || obs.datasource != planned.query.from_datasource)
        {
            return Err(ServiceError::bad_request("Atestación de origen inválida."));
        }
        let freshness = evaluate_freshness(observation.as_ref(), now);
        let ttl_expiry = now + Duration::seconds(self.ttl_seconds);
        let expires_at = match (&observation, freshness) {
            (Some(obs), crate::analysis::contracts::FreshnessStatus::Fresh) => {
                ttl_expiry.min(obs.valid_until)
            }
            _ => ttl_expiry,
        };
        let evidence_id = format!("query:{}:{}", &query_hash[..16], &content_hash[..16]);
        let snapshot = AnalysisSnapshot {
            schema_version: crate::analysis::contracts::ANALYSIS_SCHEMA_VERSION.to_owned(),
            snapshot_id: Uuid::new_v4().to_string(),
            tenant_id: principal.tenant_id.clone(),
            project_id: effective_project.to_owned(),
            query_hash: query_hash.clone(),
            version_ref: resolved_version.clone(),
            created_at: now,
            expires_at,
            source_refs: vec![source_ref.clone()],
            policy_ref,
            columns: result.columns,
            rows,
            evidence: vec![AnalysisEvidence {
                evidence_id,
                source_ref: source_ref.clone(),
                observed_at: now,
                content_hash,
                query_ref: Some(query_hash),
            }],
            freshness,
            source_checked_at: observation.as_ref().map(|o| o.checked_at),
            source_valid_until: observation.as_ref().map(|o| o.valid_until),
            lineage_refs: vec![format!("version:{resolved_version}"), source_ref],
            policy_decisions: planned.applied,
        };
        snapshot.validate()?;
        if let Some(repository) = &self.repository {
            let stored = StoredAnalysis {
                schema_version: crate::analysis::contracts::ANALYSIS_SCHEMA_VERSION.to_owned(),
                principal_id: principal.id.clone(),
                query: planned_query_value,
                snapshot: snapshot.clone(),
                replay_of: replay_of.map(str::to_owned),
            };
            repository.save(principal, &stored).await?;
        }
        self.validate_snapshot(principal, &snapshot).await?;
        Ok(snapshot)
    }
}
