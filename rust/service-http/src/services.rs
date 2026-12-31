use crate::{
    AuthorizationRepository, ResourceRef,
    http::{error, unavailable},
};
use async_trait::async_trait;
use axum::body::{Body, Bytes};
pub use dataviz_service_core::write_receipt::WriteReceipt;
use dataviz_service_core::{Job, Principal, Project, ServiceError, ServiceResult, UploadLink};
use futures_util::Stream;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    pin::Pin,
    sync::Arc,
};

pub type QueryOutcomes = Pin<Box<dyn Stream<Item = ServiceResult<Value>> + Send>>;

pub struct JobInput<'a> {
    pub tenant_id: &'a str,
    pub job_id: String,
    pub project_id: &'a str,
    pub version_id: &'a str,
    pub job_type: &'static str,
    pub input_payload: Value,
    pub idempotency_key: String,
}

#[derive(Clone, Copy)]
pub struct LinkClaim<'a> {
    pub tenant_id: &'a str,
    pub link_id: &'a str,
    pub claim_id: &'a str,
}

pub struct AuthoringWrite<'a> {
    pub principal: &'a Principal,
    pub project_id: &'a str,
    pub idempotency_key: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub message: String,
    pub can_manage_rls: bool,
}

#[derive(Default)]
pub struct Operations {
    pub semantic_ops: Vec<dataviz_semantic_authoring::Operation>,
    pub presentation_ops: Vec<dataviz_semantic_authoring::PresentationOperation>,
    pub interaction_ops: Vec<dataviz_semantic_authoring::InteractionOperation>,
}

#[async_trait]
pub trait ReadinessCheck: Send + Sync {
    async fn check(&self) -> ServiceResult<bool>;
}

pub struct PowerBiProject {
    pub file_name: String,
    pub content: Vec<u8>,
    pub notices: Value,
}

#[async_trait]
pub trait RuntimeStore: AuthorizationRepository {
    async fn check_scoped_write(&self, _receipt: &WriteReceipt) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn reserve_write(&self, _receipt: &WriteReceipt) -> ServiceResult<i64> {
        Err(unavailable("WRITE_RECEIPTS_UNAVAILABLE"))
    }
    async fn finish_write(
        &self,
        _receipt: &WriteReceipt,
        _attempt: i64,
        _completed: bool,
    ) -> ServiceResult<()> {
        Err(unavailable("WRITE_RECEIPTS_UNAVAILABLE"))
    }
    async fn ready(&self) -> ServiceResult<bool>;
    async fn tenant_active(&self, tenant_id: &str) -> ServiceResult<bool>;
    async fn consume_api_request(
        &self,
        tenant_id: &str,
        principal_id: &str,
        units: usize,
    ) -> ServiceResult<()>;
    async fn can_read_version(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _version_id: &str,
    ) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn can_read_drafts(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _project_id: &str,
    ) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn can_run_version_jobs(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _project_id: &str,
        _version_id: &str,
    ) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn get_project(&self, _tenant_id: &str, _project_id: &str) -> ServiceResult<Project> {
        Err(ServiceError::access_denied())
    }
    async fn published_version_id(
        &self,
        _tenant_id: &str,
        _project_id: &str,
    ) -> ServiceResult<Option<String>> {
        Ok(None)
    }
    async fn get_version_image(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _principal: &Principal,
        _digest: &str,
    ) -> ServiceResult<(&'static str, Vec<u8>)> {
        Err(ServiceError::access_denied())
    }
    async fn power_bi_project(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _version_id: &str,
        _include_data: bool,
    ) -> ServiceResult<PowerBiProject> {
        Err(ServiceError::access_denied())
    }
    async fn get_runtime_payload(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _principal: &Principal,
        _page_id: Option<&str>,
        _first_page: bool,
        _materialization_token: Option<&str>,
    ) -> ServiceResult<Value> {
        Err(error(409, "RUNTIME_NOT_MATERIALIZED"))
    }
    async fn execute_query(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _query: Value,
        _principal: &Principal,
        _materialization_token: Option<&str>,
    ) -> ServiceResult<Value> {
        Err(error(409, "RUNTIME_NOT_MATERIALIZED"))
    }
    async fn execute_query_batch(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _queries: Vec<Value>,
        _principal: &Principal,
        _materialization_token: Option<&str>,
    ) -> ServiceResult<QueryOutcomes> {
        Err(error(409, "RUNTIME_NOT_MATERIALIZED"))
    }
    async fn get_query_semantic_model(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _principal: &Principal,
    ) -> ServiceResult<Value> {
        Err(error(409, "RUNTIME_NOT_MATERIALIZED"))
    }
    async fn enqueue_job(&self, _input: JobInput<'_>) -> ServiceResult<(Job, bool)> {
        Err(unavailable("JOBS_UNAVAILABLE"))
    }
    async fn get_job(&self, _tenant_id: &str, _job_id: &str) -> ServiceResult<Job> {
        Err(ServiceError::access_denied())
    }
    async fn jobs_ahead(&self, _tenant_id: &str, _job_id: &str) -> ServiceResult<Option<i64>> {
        Ok(None)
    }
    async fn cancel_job(&self, _tenant_id: &str, _job_id: &str) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn data_role_members(
        &self,
        _principal: &Principal,
        _project_id: &str,
    ) -> ServiceResult<BTreeMap<String, Vec<String>>> {
        Err(unavailable("DATA_ROLES_UNAVAILABLE"))
    }
    async fn change_data_role_members(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _role: &str,
        _add: &BTreeSet<String>,
        _remove: &BTreeSet<String>,
        _expected_members: Option<&BTreeSet<String>>,
    ) -> ServiceResult<()> {
        Err(unavailable("DATA_ROLES_UNAVAILABLE"))
    }
    async fn create_upload_link(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _source_name: &str,
        _token_sha256: &str,
    ) -> ServiceResult<UploadLink> {
        Err(unavailable("UPLOADS_UNAVAILABLE"))
    }
    async fn upload_link(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _link_id: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        Err(unavailable("UPLOADS_UNAVAILABLE"))
    }
    async fn usable_upload_link(
        &self,
        _tenant_id: &str,
        _token_sha256: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        Err(unavailable("UPLOADS_UNAVAILABLE"))
    }
    async fn claim_upload_link(&self, _claim: LinkClaim<'_>, _seconds: i32) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn hold_upload_link(&self, _claim: LinkClaim<'_>, _seconds: i32) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn release_upload_link(&self, _claim: LinkClaim<'_>) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn complete_upload_link(
        &self,
        _claim: LinkClaim<'_>,
        _source_key: &str,
        _size_bytes: i64,
    ) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn upload_key_referenced(&self, _tenant_id: &str, _key: &str) -> ServiceResult<bool> {
        Ok(false)
    }
    async fn get_authoring_state(
        &self,
        _tenant_id: &str,
        _project_id: &str,
    ) -> ServiceResult<Value> {
        Err(unavailable("AUTHORING_READ_UNAVAILABLE"))
    }
    async fn get_authoring_state_summary(
        &self,
        tenant_id: &str,
        project_id: &str,
        _published_only: bool,
    ) -> ServiceResult<Value> {
        self.get_authoring_state(tenant_id, project_id).await
    }
    async fn apply_authoring_operations_to_draft(
        &self,
        _write: AuthoringWrite<'_>,
        _ops: Operations,
    ) -> ServiceResult<Value> {
        Err(unavailable("AUTHORING_UNAVAILABLE"))
    }
    async fn rollback_authoring_to_draft(
        &self,
        _write: AuthoringWrite<'_>,
        _target_version: i64,
    ) -> ServiceResult<Value> {
        Err(unavailable("AUTHORING_UNAVAILABLE"))
    }
}

#[async_trait]
pub trait QueryPlanner: Send + Sync {
    async fn plan(&self, raw: Value) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AuthoringReadStore: Send + Sync {
    async fn get_authoring_history_context(
        &self,
        tenant: &str,
        project: &str,
        anchor_id: Option<&str>,
        anchor_number: Option<i64>,
        published_only: bool,
    ) -> ServiceResult<Value>;
    async fn list_authoring_version_metadata(
        &self,
        tenant: &str,
        project: &str,
        anchor_number: i64,
        before_number: Option<i64>,
        limit: usize,
        published_only: bool,
    ) -> ServiceResult<Vec<Value>>;
    async fn get_authoring_version_detail(
        &self,
        tenant: &str,
        project: &str,
        version_id: &str,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait PublicationService: Send + Sync {
    async fn request_publication(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        target_version: i64,
    ) -> ServiceResult<Value>;
    async fn request_rollback(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        target_version: i64,
    ) -> ServiceResult<Value>;
    async fn open_requests(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
    ) -> ServiceResult<Value>;
    async fn approve(&self, principal: &Principal, candidate_id: &str) -> ServiceResult<Value>;
    async fn activate(
        &self,
        principal: &Principal,
        candidate_id: &str,
        approval_id: &str,
    ) -> ServiceResult<Value>;
    async fn review_candidate(
        &self,
        principal: &Principal,
        candidate_id: &str,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait McpStore: Send + Sync {
    async fn call(
        &self,
        principal: &Principal,
        project_id: &str,
        name: &str,
        arguments: Value,
    ) -> ServiceResult<Value>;
    async fn authorize_authoring_delivery(
        &self,
        principal: &Principal,
        project_id: &str,
    ) -> ServiceResult<()>;
}

#[async_trait]
pub trait ProposalRepository: Send + Sync {
    async fn list_agent_proposals(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>>;
    async fn agent_proposal_detail(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value>;
    async fn review_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value>;
    async fn reject_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<Value>;
    async fn approve_proposal(
        &self,
        principal: &Principal,
        project: &str,
        proposal_id: &str,
        decision: Value,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AnalysisService: Send + Sync {
    async fn run(
        &self,
        principal: &Principal,
        project: &str,
        specification: Value,
        version: Option<&str>,
    ) -> ServiceResult<Value>;
    async fn replay(
        &self,
        principal: &Principal,
        project: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value>;
    async fn get_snapshot(
        &self,
        principal: &Principal,
        project: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value>;
    async fn authorize(&self, principal: &Principal, project: &str) -> ServiceResult<ResourceRef>;
    async fn validate_snapshot(&self, principal: &Principal, snapshot: &Value)
    -> ServiceResult<()>;
}

#[async_trait]
pub trait NativeAnalysisAgent: Send + Sync {
    async fn answer(
        &self,
        principal: &Principal,
        project: &str,
        question: &str,
        version: Option<&str>,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AnalysisQueries: Send + Sync {
    async fn run(&self, queries: Vec<Value>) -> ServiceResult<Vec<Value>>;
    async fn model(&self) -> ServiceResult<Value>;
}

#[async_trait]
pub trait AdvancedAnalytics: Send + Sync {
    async fn execute(&self, raw: Value, queries: &dyn AnalysisQueries) -> ServiceResult<Value>;
}

pub struct Search<'a> {
    pub query: &'a str,
    pub limit: u64,
    pub source_ids: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub include_context: bool,
}

pub struct DocumentWindow<'a> {
    pub source_id: &'a str,
    pub document_id: &'a str,
    pub chunk_id: Option<&'a str>,
    pub neighbor_chunks: u64,
    pub char_start: u64,
    pub max_chars: u64,
}

#[async_trait]
pub trait EnterpriseKnowledgeService: Send + Sync {
    async fn search_passages(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        search: Search<'_>,
    ) -> ServiceResult<Value>;
    async fn index_private(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        document: Value,
    ) -> ServiceResult<Value>;
    async fn revoke_source(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        source_id: &str,
    ) -> ServiceResult<()>;
    async fn revoke_source_if_generation(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        source_id: &str,
        expected: Option<i64>,
    ) -> ServiceResult<()> {
        if expected.is_some() {
            return Err(error(409, "CONNECTOR_BINDING_STALE"));
        }
        self.revoke_source(principal, resource, source_id).await
    }
    async fn get_document_window(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        window: DocumentWindow<'_>,
    ) -> ServiceResult<Value>;
}

#[async_trait]
pub trait KnowledgeReadService: Send + Sync {
    async fn list_assets(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        kind: Option<&str>,
        limit: i64,
        offset: i64,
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

#[async_trait]
pub trait BookmarkService: Send + Sync {
    async fn list_bookmarks(
        &self,
        p: &Principal,
        version: &str,
        include_shared: bool,
        limit: usize,
    ) -> ServiceResult<Vec<Value>>;
    async fn get_bookmark(&self, p: &Principal, version: &str, id: &str) -> ServiceResult<Value>;
    async fn create_bookmark(
        &self,
        p: &Principal,
        version: &str,
        payload: Value,
    ) -> ServiceResult<Value>;
    async fn update_bookmark(
        &self,
        p: &Principal,
        version: &str,
        id: &str,
        payload: Value,
    ) -> ServiceResult<Value>;
    async fn share_bookmark(
        &self,
        p: &Principal,
        version: &str,
        id: &str,
        payload: Value,
    ) -> ServiceResult<Value>;
    async fn delete_bookmark(&self, p: &Principal, version: &str, id: &str) -> ServiceResult<()>;
}

#[async_trait]
pub trait WorkspaceService: Send + Sync {
    async fn list_workspaces(&self, p: &Principal) -> ServiceResult<Vec<Value>>;
    async fn list_projects(
        &self,
        p: &Principal,
        workspace: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> ServiceResult<Value>;
    async fn create_project(
        &self,
        p: &Principal,
        workspace: &str,
        name: &str,
        description: Option<&str>,
        idempotency_key: &str,
    ) -> ServiceResult<Value>;
    async fn list_members(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> ServiceResult<Value>;
    async fn set_member_role(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        member: &str,
        role: &str,
        expected: Option<&str>,
    ) -> ServiceResult<Value>;
    async fn remove_member(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        member: &str,
        expected: Option<&str>,
    ) -> ServiceResult<Value>;
    async fn list_invitations(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<Value>>;
    async fn create_invitation(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        payload: Value,
    ) -> ServiceResult<Value>;
    async fn revoke_invitation(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        id: &str,
    ) -> ServiceResult<()>;
    async fn accept_invitation(&self, p: &Principal, token: &str) -> ServiceResult<Value>;
}

#[async_trait]
pub trait RefreshScheduleDirectory: Send + Sync {
    async fn save(&self, p: &Principal, project: &str, payload: Value) -> ServiceResult<Value>;
    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>>;
    async fn get(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>>;
}

#[async_trait]
pub trait TabularRefreshService: Send + Sync {
    async fn save(&self, p: &Principal, project: &str, payload: Value) -> ServiceResult<Value>;
    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>>;
    async fn get(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>>;
    async fn cancel(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>>;
    async fn list_runs(
        &self,
        tenant: &str,
        schedule: &str,
        limit: usize,
    ) -> ServiceResult<Vec<Value>>;
}

#[async_trait]
pub trait ConnectorCredentialService: Send + Sync {
    async fn save_if_generation(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
        source: &str,
        payload: Value,
        expected: Option<i64>,
    ) -> ServiceResult<Value> {
        if expected.is_some() {
            return Err(error(409, "CONNECTOR_BINDING_STALE"));
        }
        self.save(tenant, principal, project, source, payload).await
    }
    async fn delete_if_generation(
        &self,
        tenant: &str,
        project: &str,
        source: &str,
        expected: Option<i64>,
    ) -> ServiceResult<bool> {
        if expected.is_some() {
            return Err(error(409, "CONNECTOR_BINDING_STALE"));
        }
        self.delete(tenant, project, source).await
    }
    async fn save(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
        source: &str,
        payload: Value,
    ) -> ServiceResult<Value>;
    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>>;
    async fn get(&self, tenant: &str, project: &str, source: &str) -> ServiceResult<Option<Value>>;
    async fn delete(&self, tenant: &str, project: &str, source: &str) -> ServiceResult<bool>;
}

#[async_trait]
pub trait PostgresSourceDirectory: Send + Sync {
    async fn available(
        &self,
        tenant: &str,
        project: &str,
        principal: &str,
    ) -> ServiceResult<Vec<Value>>;
}

#[async_trait]
pub trait ImportAuthorization: Send + Sync {
    async fn authorize(&self) -> ServiceResult<()>;
    fn cancel(&self) -> bool;
}

pub struct TabularImport<'a> {
    pub principal: &'a Principal,
    pub project_id: &'a str,
    pub idempotency_key: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub authorization: Arc<dyn ImportAuthorization>,
}

#[async_trait]
pub trait ExternalSourceService: Send + Sync {
    async fn list(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>>;
    async fn warnings(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>>;
    async fn advice(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>>;
    async fn queries(
        &self,
        p: &Principal,
        project: &str,
        entity: Option<&str>,
    ) -> ServiceResult<Vec<Value>>;
    async fn review_count(&self, p: &Principal, project: &str) -> ServiceResult<i64>;
    async fn connect(
        &self,
        p: &Principal,
        project: &str,
        server: &str,
        username: &str,
        password: &str,
    ) -> ServiceResult<()>;
    async fn disconnect(&self, p: &Principal, project: &str, server: &str) -> ServiceResult<bool>;
    async fn check(&self, p: &Principal, project: &str, entity: &str) -> ServiceResult<Value>;
    async fn load(
        &self,
        import: TabularImport<'_>,
        entities: BTreeSet<String>,
    ) -> ServiceResult<Value>;
}

pub enum PreparationResult {
    Success(Value),
    InvalidStep(Value),
}

#[async_trait]
pub trait TabularStore: Send + Sync {
    async fn tabular_source_state(&self, tenant: &str, project: &str) -> ServiceResult<Value>;
    async fn import_tabular_postgres(
        &self,
        import: TabularImport<'_>,
        directory: &dyn PostgresSourceDirectory,
        profile: &str,
        mode: &str,
    ) -> ServiceResult<Value>;
    async fn create_tabular_csv(
        &self,
        import: TabularImport<'_>,
        datasource: &str,
        body: Bytes,
        schema: Value,
    ) -> ServiceResult<Value>;
    async fn bind_model_csv(
        &self,
        _import: TabularImport<'_>,
        _entity: &str,
        _body: Bytes,
    ) -> ServiceResult<Value> {
        Err(unavailable("TABULAR_STORAGE_UNAVAILABLE"))
    }
    async fn reimport_tabular_csv(
        &self,
        import: TabularImport<'_>,
        datasource: &str,
        body: Bytes,
    ) -> ServiceResult<Value>;
    async fn preview_csv(&self, body: Bytes) -> ServiceResult<Value>;
    fn supports_prepare(&self) -> bool {
        false
    }
    async fn prepare(
        &self,
        _principal: &Principal,
        _project: &str,
        _key: &str,
        _authorize: Arc<dyn ImportAuthorization>,
        _payload: Value,
    ) -> ServiceResult<PreparationResult> {
        Err(unavailable("TABULAR_STORAGE_UNAVAILABLE"))
    }
}

#[async_trait]
pub trait MotionWorker: Send + Sync {
    fn snapshot_hash(&self, snapshot: &Value) -> ServiceResult<String>;
    async fn get_snapshot(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value>;
    async fn metadata(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value>;
    async fn get_spec(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value>;
    async fn get_output(&self, job_id: &str, principal: &Principal) -> ServiceResult<Body>;
    async fn get_captions(&self, job_id: &str, principal: &Principal) -> ServiceResult<Body>;
    async fn prepare(
        &self,
        spec: Value,
        snapshot: Value,
        principal: &Principal,
    ) -> ServiceResult<String>;
    async fn retry(&self, job_id: &str, principal: &Principal) -> ServiceResult<String>;
    async fn cancel(&self, job_id: &str, principal: &Principal) -> ServiceResult<()>;
    async fn claim(&self, job_id: &str, principal: &Principal) -> ServiceResult<()>;
    async fn release_claim(&self, job_id: &str, principal: &Principal) -> ServiceResult<()>;
    async fn execute(
        &self,
        job_id: &str,
        render: bool,
        principal: &Principal,
        approval: &str,
    ) -> ServiceResult<()>;
}
