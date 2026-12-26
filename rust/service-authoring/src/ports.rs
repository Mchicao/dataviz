use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_semantic_authoring::SemanticModel;
use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult, Version};
use serde_json::Value;

use crate::{ApplyRequest, McpSession, Proposal};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub version_id: Option<String>,
}

#[async_trait]
pub trait Clock: Send + Sync {
    async fn now(&self) -> DateTime<Utc>;
}

pub struct SystemClock;

#[async_trait]
impl Clock for SystemClock {
    async fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[async_trait]
pub trait Authorization: Send + Sync {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()>;

    async fn is_apply_authoring_authorized(
        &self,
        _principal: &Principal,
        _resource: &ResourceRef,
    ) -> ServiceResult<bool> {
        Ok(false)
    }

    async fn authorize_apply_authoring(
        &self,
        _principal: &Principal,
        _resource: &ResourceRef,
    ) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
}

fn read_unavailable() -> ServiceError {
    ServiceError::new(
        "Bounded authoring reads are not supported by this store.",
        503,
        "AUTHORING_READ_UNAVAILABLE",
    )
}

#[async_trait]
pub trait McpStore: Send + Sync {
    async fn consume_api_request(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<()>;
    async fn get_authoring_state(&self, tenant_id: &str, project_id: &str) -> ServiceResult<Value>;
    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<Version>;
    async fn save_agent_proposal(&self, proposal: Proposal) -> ServiceResult<Proposal>;
    async fn apply_authoring_operations_to_draft(
        &self,
        tenant_id: &str,
        project_id: &str,
        request: ApplyRequest,
    ) -> ServiceResult<Version>;

    async fn broken_visuals(
        &self,
        _base: (SemanticModel, Value, Value),
        _candidate: (SemanticModel, Value, Value),
    ) -> ServiceResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn get_authoring_head(&self, tenant_id: &str, project_id: &str) -> ServiceResult<Value> {
        let mut state = self.get_authoring_state(tenant_id, project_id).await?;
        Ok(state
            .as_object_mut()
            .and_then(|m| m.shift_remove("head"))
            .unwrap_or_default())
    }

    async fn get_authoring_history_summaries(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Value> {
        self.get_authoring_state(tenant_id, project_id).await
    }

    async fn get_authoring_history_context(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _anchor_id: Option<&str>,
        _anchor_number: Option<i64>,
    ) -> ServiceResult<Value> {
        Err(read_unavailable())
    }
    async fn list_authoring_version_metadata(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _anchor_number: i64,
        _before_number: Option<i64>,
        _limit: usize,
    ) -> ServiceResult<Vec<Value>> {
        Err(read_unavailable())
    }
    async fn get_authoring_version_detail(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _version_id: &str,
    ) -> ServiceResult<Value> {
        Err(read_unavailable())
    }
}

#[async_trait]
pub trait ConnectorRegistry: Send + Sync {
    async fn to_registry_dict(&self) -> ServiceResult<Value>;
}

#[async_trait]
pub trait KnowledgeRepository: Send + Sync {
    async fn get_asset_version_ref(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<String>>;
}

#[async_trait]
pub trait KnowledgeRead: Send + Sync {
    async fn list_assets(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        asset_kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<Value>;
    async fn get_asset(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        asset_id: &str,
    ) -> ServiceResult<Value>;
    async fn get_metric(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        metric_id: &str,
    ) -> ServiceResult<Value>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassageSearch {
    pub query: String,
    pub limit: usize,
    pub source_ids: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub include_context: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentWindow {
    pub source_id: String,
    pub document_id: String,
    pub chunk_id: Option<String>,
    pub neighbor_chunks: usize,
    pub char_start: usize,
    pub max_chars: usize,
}

#[async_trait]
pub trait DocumentSearch: Send + Sync {
    async fn search_passages(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        request: PassageSearch,
    ) -> ServiceResult<Value>;
    async fn get_document_window(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        request: DocumentWindow,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait LegacySearch: Send + Sync {
    async fn search(
        &self,
        principal: &Principal,
        project_id: &str,
        query: &str,
        limit: usize,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AnalysisQuery: Send + Sync {
    async fn plan_query(&self) -> ServiceResult<Value>;
    async fn run(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AnalysisService: Send + Sync {
    async fn persistence_enabled(&self) -> bool;
    async fn parse_query<'a>(&'a self, query: &Value)
    -> ServiceResult<Box<dyn AnalysisQuery + 'a>>;
    async fn validate_snapshot(&self, principal: &Principal, snapshot: &Value)
    -> ServiceResult<()>;
    async fn get_snapshot(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value>;
    async fn replay(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value>;
    async fn context(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AnalysisAgent: Send + Sync {
    async fn answer(
        &self,
        principal: &Principal,
        project_id: &str,
        question: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait DashboardBridge: Send + Sync {
    async fn prepare(
        &self,
        session: McpSession,
        project_id: &str,
        planned: &Value,
        title: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Box<dyn PreparedDashboard>>;
}

#[async_trait]
pub trait PreparedDashboard: Send + Sync {
    fn version_id(&self) -> &str;
    async fn submit(self: Box<Self>, snapshot: &Value) -> ServiceResult<Value>;
}

pub struct Services {
    pub store: Arc<dyn McpStore>,
    pub authorization: Arc<dyn Authorization>,
    pub clock: Arc<dyn Clock>,
    pub connector_registry: Arc<dyn ConnectorRegistry>,
    pub knowledge: Option<Arc<dyn KnowledgeRead>>,
    pub knowledge_repository: Option<Arc<dyn KnowledgeRepository>>,
    pub enterprise_knowledge: Option<Arc<dyn DocumentSearch>>,
    pub enterprise_search: Option<Arc<dyn LegacySearch>>,
    pub knowledge_search: Option<Arc<dyn LegacySearch>>,
    pub analysis: Option<Arc<dyn AnalysisService>>,
    pub analysis_agent: Option<Arc<dyn AnalysisAgent>>,
    pub dashboard_bridge: Option<Arc<dyn DashboardBridge>>,
}

impl Services {
    pub fn new(
        store: Arc<dyn McpStore>,
        authorization: Arc<dyn Authorization>,
        connector_registry: Arc<dyn ConnectorRegistry>,
    ) -> Self {
        Self {
            store,
            authorization,
            clock: Arc::new(SystemClock),
            connector_registry,
            knowledge: None,
            knowledge_repository: None,
            enterprise_knowledge: None,
            enterprise_search: None,
            knowledge_search: None,
            analysis: None,
            analysis_agent: None,
            dashboard_bridge: None,
        }
    }
}
