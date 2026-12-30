use async_trait::async_trait;
use chrono::Utc;
use dataviz_service_authoring as mcp;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult, Version};
use dataviz_service_insight as insight;
use dataviz_service_query as query;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub(super) struct Store {
    pub principal: Principal,
    pub project: &'static str,
    pub head: Value,
    pub fingerprint: Option<Value>,
    pub model: query::SemanticModel,
    pub datasets: BTreeMap<String, query::Dataset>,
    pub proposals: Mutex<Vec<mcp::Proposal>>,
}

impl Store {
    fn check(&self, tenant: &str, project: &str) -> ServiceResult<()> {
        if tenant != self.principal.tenant_id || project != self.project {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }

    fn authorize(
        &self,
        p: &Principal,
        permission: Permission,
        tenant: &str,
        project: &str,
    ) -> ServiceResult<()> {
        self.check(tenant, project)?;
        if p.id != self.principal.id
            || p.tenant_id != tenant
            || p.is_expired(Utc::now())
            || !(permission == Permission::Read
                || (permission == Permission::Author
                    && self.principal.scopes.contains(&Scope::Write)))
        {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }

    fn version(&self, tenant: &str, id: &str) -> ServiceResult<Version> {
        self.check(tenant, self.project)?;
        if self.project == "project" && id == "foreign" {
            return Err(ServiceError::access_denied());
        }
        if self.head["id"] != id {
            return Err(ServiceError::not_found("version", id));
        }
        Ok(Version {
            id: id.into(),
            project_id: self.project.into(),
            version_number: 1,
            checksum: self.head["checksum"].as_str().unwrap_or_default().into(),
            is_active: true,
            created_at: self.principal.expires_at - chrono::Duration::hours(1),
        })
    }
}

#[async_trait]
impl mcp::Authorization for Store {
    async fn authorize(
        &self,
        p: &Principal,
        permission: Permission,
        r: &mcp::ResourceRef,
    ) -> ServiceResult<()> {
        self.authorize(p, permission, &r.tenant_id, &r.project_id)
    }
}

#[async_trait]
impl mcp::ConnectorRegistry for Store {
    async fn to_registry_dict(&self) -> ServiceResult<Value> {
        Ok(json!({}))
    }
}

#[async_trait]
impl mcp::McpStore for Store {
    async fn consume_api_request(&self, tenant: &str, _: &str) -> ServiceResult<()> {
        self.check(tenant, self.project)
    }
    async fn get_authoring_state(&self, tenant: &str, project: &str) -> ServiceResult<Value> {
        self.check(tenant, project)?;
        Ok(json!({"head":self.head}))
    }
    async fn get_version(&self, tenant: &str, id: &str) -> ServiceResult<Version> {
        self.version(tenant, id)
    }
    async fn save_agent_proposal(&self, proposal: mcp::Proposal) -> ServiceResult<mcp::Proposal> {
        self.check(&proposal.tenant_id, &proposal.project_id)?;
        if proposal.status != "pending" || !self.principal.scopes.contains(&Scope::Write) {
            return Err(ServiceError::access_denied());
        }
        if self.head["checksum"] != proposal.base_checksum || proposal.base_version != 1 {
            return Err(ServiceError::new(
                "Demo head changed",
                409,
                "IDEMPOTENCY_CONFLICT",
            ));
        }
        self.proposals.lock().await.push(proposal.clone());
        Ok(proposal)
    }
    async fn apply_authoring_operations_to_draft(
        &self,
        _: &str,
        _: &str,
        _: mcp::ApplyRequest,
    ) -> ServiceResult<Version> {
        Err(ServiceError::access_denied())
    }
}

type Grants = (BTreeSet<String>, BTreeSet<String>);

#[async_trait]
impl insight::AuthorizationPort for Store {
    async fn authorize(
        &self,
        p: &Principal,
        permission: Permission,
        r: &insight::ResourceRef,
    ) -> ServiceResult<()> {
        self.authorize(
            p,
            permission,
            &r.tenant_id,
            r.project_id.as_deref().unwrap_or_default(),
        )
    }
    async fn authorization_grants(
        &self,
        tenant: &str,
        id: &str,
        org: &str,
        project: Option<&str>,
        version: Option<&str>,
    ) -> ServiceResult<Grants> {
        self.check(tenant, project.unwrap_or_default())?;
        if tenant != org || self.principal.id != id {
            return Err(ServiceError::access_denied());
        }
        if let Some(id) = version {
            self.version(tenant, id)?;
        }
        let role = if self.principal.scopes.contains(&Scope::Write) {
            "editor"
        } else {
            "viewer"
        };
        Ok(([role.to_owned()].into(), BTreeSet::new()))
    }
}

#[async_trait]
impl insight::AuthoringStore for Store {
    async fn get_authoring_head(
        &self,
        p: &Principal,
        project: &str,
    ) -> ServiceResult<Map<String, Value>> {
        self.check(&p.tenant_id, project)?;
        self.head
            .as_object()
            .cloned()
            .ok_or_else(|| ServiceError::bad_request("authoring head is missing"))
    }
    async fn get_version(&self, tenant: &str, id: &str) -> ServiceResult<insight::VersionRecord> {
        let version = self.version(tenant, id)?;
        Ok(insight::VersionRecord {
            id: version.id,
            project_id: version.project_id,
            checksum: version.checksum,
            version_number: 1,
            semantic_model: Some(self.head["semantic"].clone()),
            presentation_ir: self.head.get("presentation").cloned(),
            interaction_ir: self.head.get("interaction").cloned(),
        })
    }
    async fn execute_query(
        &self,
        tenant: &str,
        id: &str,
        raw: &Value,
        p: &Principal,
    ) -> ServiceResult<insight::DatasetResult> {
        self.version(tenant, id)?;
        self.authorize(p, Permission::Read, tenant, self.project)?;
        let spec: query::QuerySpec = serde_json::from_value(raw.clone())
            .map_err(|_| ServiceError::bad_request("Invalid query"))?;
        let data = self
            .datasets
            .get(&spec.from_datasource)
            .ok_or_else(|| ServiceError::not_found("datasource", &spec.from_datasource))?;
        let result = query::execute_in_memory(
            &spec,
            &self.model,
            data,
            p,
            1000,
            Instant::now() + Duration::from_secs(30),
        )?;
        let rows = result
            .rows
            .iter()
            .map(|row| {
                result
                    .columns
                    .iter()
                    .zip(row)
                    .map(|(column, cell)| Ok((column.clone(), cell.value()?)))
                    .collect::<ServiceResult<Map<_, _>>>()
            })
            .collect::<ServiceResult<Vec<_>>>()?;
        Ok(insight::DatasetResult {
            name: result.name,
            columns: result.columns,
            rows,
            has_more: result.window.is_some_and(|w| w.has_more),
        })
    }
    async fn authorization_grants(
        &self,
        tenant: &str,
        id: &str,
        org: &str,
        project: Option<&str>,
        version: Option<&str>,
    ) -> ServiceResult<Grants> {
        insight::AuthorizationPort::authorization_grants(self, tenant, id, org, project, version)
            .await
    }
}
