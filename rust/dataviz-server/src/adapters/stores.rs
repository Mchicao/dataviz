use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_semantic_authoring::{
    DEFAULT_BUDGET, OpKind, Operation, SemanticModel, Target, materialize,
};
use dataviz_service_catalog::ConnectorCredentialService;
use dataviz_service_core::{Job, Principal, ServiceError, ServiceResult, Version};
use dataviz_service_insight::{
    AgentProposalApprovalRepository, ArtifactAnalysisRepository, AuthoringStore,
    ConnectorCredentialsPort, DatasetResult, EnterpriseRefreshHandler, JobEnqueuer, JobRequest,
    PostgresDocumentRepository, PostgresRefreshScheduler, PreparedRefreshCommit,
    RefreshCheckpointWriter, VersionRecord, publication_version_checksum,
};
use dataviz_service_migration::errors::JobFailure;
use dataviz_service_migration::maintenance::{ExpiredAnalyses, ExpiredDocuments};
use dataviz_service_migration::runtime::{RefreshScheduler, TabularRefreshPoller};
use dataviz_service_migration::worker::{
    CheckpointWriter, EnterpriseRefreshCommit, JobCompletion, JobHandler,
};
use dataviz_service_sources::{
    DerivedVersionPayload, LifecycleGuard, LifecycleLease, ManagedSourcesService, PhysicalField,
    PhysicalType, PostgresImportParams, RefreshImportCall, RefreshImportOutcome, SourceDirectory,
    TabularImportExecutor, TabularRefreshPoller as SourcesTabularRefreshPoller,
    VersionRuntimeAdapter,
};
use dataviz_service_store::{
    DEFAULT_MAX_ATTEMPTS, JobRequest as StoreJobRequest, LifecycleLease as StoreLease,
    PostgresStore, advisory_key, canonical_ir_snapshot, recompile_render_plan,
    runtime_materialization, safe_segment,
};
use futures_util::FutureExt;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::adapters::authorization::PrincipalIdentityGrantsLookup;
use crate::adapters::insight::ProposalReviewStore;
use crate::runtime::Runtime;

pub struct PostgresStoreAdapter {
    store: Arc<PostgresStore>,
}

impl PostgresStoreAdapter {
    pub fn new(store: Arc<PostgresStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl PrincipalIdentityGrantsLookup for PostgresStoreAdapter {
    async fn principal_identity_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        self.store
            .principal_identity_grants(tenant_id, principal_id)
            .await
    }
}

#[async_trait]
impl ProposalReviewStore for PostgresStoreAdapter {
    async fn list_agent_proposals(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        self.store.list_agent_proposals(tenant, project).await
    }

    async fn agent_proposal_detail(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        self.store
            .agent_proposal_detail(tenant, project, proposal_id)
            .await
    }

    async fn review_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        let review = self
            .store
            .review_agent_proposal(tenant, project, proposal_id)
            .await?;
        serde_json::to_value(review).map_err(ServiceError::internal)
    }

    async fn reject_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<Value> {
        let decision = self
            .store
            .reject_agent_proposal(tenant, project, proposal_id, principal_id, expected_sha256)
            .await?;
        serde_json::to_value(decision).map_err(ServiceError::internal)
    }
}

#[async_trait]
impl AgentProposalApprovalRepository for PostgresStoreAdapter {
    async fn approve_agent_proposal_to_draft(
        &self,
        tenant_id: &str,
        proposal_id: &str,
        approver_id: &str,
        confirm_destructive: bool,
        confirm_high_cost: bool,
    ) -> ServiceResult<Version> {
        self.store
            .approve_agent_proposal_to_draft(
                tenant_id,
                proposal_id,
                approver_id,
                confirm_destructive,
                confirm_high_cost,
            )
            .await
    }
}

#[async_trait]
impl JobEnqueuer for PostgresStoreAdapter {
    async fn enqueue_job(
        &self,
        tenant_id: &str,
        request: JobRequest<'_>,
    ) -> ServiceResult<Option<String>> {
        let input_payload = request
            .input_payload
            .as_object()
            .cloned()
            .ok_or_else(|| ServiceError::bad_request("input_payload must be a JSON object."))?;
        let (job, created) = self
            .store
            .enqueue_job(&StoreJobRequest {
                tenant_id: tenant_id.to_owned(),
                job_id: request.job_id.to_owned(),
                project_id: request.project_id.to_owned(),
                version_id: request.version_id.to_owned(),
                job_type: request.job_type.to_owned(),
                input_payload,
                idempotency_key: request.idempotency_key.to_owned(),
                max_attempts: DEFAULT_MAX_ATTEMPTS,
            })
            .await?;
        Ok(created.then_some(job.id))
    }
}

pub struct StoreLifecycleGuard {
    store: Arc<PostgresStore>,
    lease: Option<StoreLease>,
    finished: bool,
}

impl LifecycleGuard for StoreLifecycleGuard {
    fn mark_finished(&mut self) {
        self.finished = true;
    }
}

impl Drop for StoreLifecycleGuard {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let store = Arc::clone(&self.store);
            let finished = self.finished;
            handle.spawn(async move {
                if let Err(error) = store.finish_lease(lease, finished).await {
                    tracing::warn!(error_code = %error.code, "lifecycle_lease_finish_failed");
                }
            });
        }
    }
}

#[async_trait]
impl LifecycleLease for PostgresStoreAdapter {
    async fn acquire(
        &self,
        tenant_id: &str,
        publication_version: &str,
    ) -> ServiceResult<Box<dyn LifecycleGuard>> {
        let lease = self
            .store
            .publication_lease(tenant_id, publication_version)
            .await?;
        Ok(Box::new(StoreLifecycleGuard {
            store: Arc::clone(&self.store),
            lease: Some(lease),
            finished: false,
        }))
    }
}

pub struct RuntimeAuthoringStoreAdapter {
    runtime: Arc<Runtime>,
}

impl RuntimeAuthoringStoreAdapter {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        Self { runtime }
    }
}

fn value_to_dataset_result(value: Value) -> ServiceResult<DatasetResult> {
    let obj = value
        .as_object()
        .ok_or_else(|| ServiceError::internal("query result must be a JSON object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let columns = obj
        .get("columns")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let rows = obj
        .get("rows")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.as_object()
                        .cloned()
                        .ok_or_else(|| ServiceError::internal("query row must be a JSON object"))
                })
                .collect::<ServiceResult<Vec<Map<String, Value>>>>()
        })
        .transpose()?
        .unwrap_or_default();
    let has_more = obj
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(DatasetResult {
        name,
        columns,
        rows,
        has_more,
    })
}

#[async_trait]
impl AuthoringStore for RuntimeAuthoringStoreAdapter {
    async fn get_authoring_state(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let state = self
            .runtime
            .store
            .get_authoring_state(tenant_id, project_id)
            .await?;
        let value = serde_json::to_value(state).map_err(ServiceError::internal)?;
        value
            .as_object()
            .cloned()
            .ok_or_else(|| ServiceError::internal("authoring state must be a JSON object"))
    }

    async fn get_authoring_head(
        &self,
        principal: &Principal,
        project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let store = &self.runtime.store;
        let tenant_id = &principal.tenant_id;
        let drafts = store
            .can_read_drafts(tenant_id, &principal.id, project_id)
            .await?;
        let head = store
            .get_authoring_head(tenant_id, project_id, !drafts)
            .await?;
        match serde_json::to_value(head).map_err(ServiceError::internal)? {
            Value::Object(head) => Ok(head),
            _ => Err(ServiceError::internal(
                "authoring head must be a JSON object",
            )),
        }
    }

    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionRecord> {
        let version = self
            .runtime
            .store
            .get_version(tenant_id, version_id)
            .await?;
        let row = self
            .runtime
            .store
            .query_version_row(tenant_id, version_id)
            .await?;
        Ok(VersionRecord {
            id: version.id,
            project_id: version.project_id,
            version_number: version.version_number,
            checksum: row.checksum,
            semantic_model: row.semantic_model,
            presentation_ir: row.presentation_ir,
            interaction_ir: row.interaction_ir,
        })
    }

    async fn execute_query(
        &self,
        tenant_id: &str,
        version_id: &str,
        query: &Value,
        principal: &Principal,
    ) -> ServiceResult<DatasetResult> {
        let result = self
            .runtime
            .execute_secured_query(tenant_id, version_id, query, principal)
            .await?;
        value_to_dataset_result(result)
    }

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        self.runtime
            .store
            .authorization_grants(
                tenant_id,
                principal_id,
                organization_id,
                project_id,
                version_id,
            )
            .await
    }
}

pub struct CatalogCredentialsPortAdapter {
    credentials: Arc<ConnectorCredentialService>,
}

impl CatalogCredentialsPortAdapter {
    pub fn new(credentials: Arc<ConnectorCredentialService>) -> Self {
        Self { credentials }
    }
}

#[async_trait]
impl ConnectorCredentialsPort for CatalogCredentialsPortAdapter {
    async fn binding_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64> {
        self.credentials
            .binding_generation(tenant_id, project_id, source_id)
            .await
    }

    async fn allowed_principals(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Option<Vec<String>>> {
        self.credentials
            .allowed_principals(tenant_id, project_id, source_id)
            .await
    }

    async fn disallowed_sources_for_reader(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<String>> {
        self.credentials
            .disallowed_sources_for_reader(tenant_id, project_id, principal_id)
            .await
    }

    async fn validate_commit(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
        document_readers: &[Vec<String>],
    ) -> ServiceResult<()> {
        let _ = self
            .credentials
            .validate_commit(
                tenant_id,
                project_id,
                source_id,
                expected_generation,
                document_readers,
            )
            .await?;
        Ok(())
    }

    async fn invalidate_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()> {
        let _ = self
            .credentials
            .invalidate_binding(tenant_id, project_id, source_id)
            .await?;
        Ok(())
    }
}

const ENQUEUE_LIMIT: usize = 50;

pub struct RefreshSchedulerAdapter {
    scheduler: Arc<PostgresRefreshScheduler>,
    enqueuer: Arc<dyn JobEnqueuer>,
}

impl RefreshSchedulerAdapter {
    pub fn new(scheduler: Arc<PostgresRefreshScheduler>, enqueuer: Arc<dyn JobEnqueuer>) -> Self {
        Self {
            scheduler,
            enqueuer,
        }
    }
}

#[async_trait]
impl RefreshScheduler for RefreshSchedulerAdapter {
    async fn enqueue_due(&self, tenant_id: &str) -> ServiceResult<()> {
        let _ = self
            .scheduler
            .enqueue_due(tenant_id, &self.enqueuer, None, ENQUEUE_LIMIT)
            .await?;
        Ok(())
    }
}

pub struct TabularRefreshPollerAdapter {
    poller: Arc<SourcesTabularRefreshPoller>,
}

impl TabularRefreshPollerAdapter {
    pub fn new(poller: Arc<SourcesTabularRefreshPoller>) -> Self {
        Self { poller }
    }
}

#[async_trait]
impl TabularRefreshPoller for TabularRefreshPollerAdapter {
    async fn poll(&self, tenant_id: &str) -> ServiceResult<()> {
        let _ = self.poller.poll(tenant_id).await;
        Ok(())
    }
}

pub struct ExpiredDocumentsAdapter {
    repository: Arc<PostgresDocumentRepository>,
}

impl ExpiredDocumentsAdapter {
    pub fn new(repository: Arc<PostgresDocumentRepository>) -> Self {
        Self { repository }
    }
}

#[async_trait]
impl ExpiredDocuments for ExpiredDocumentsAdapter {
    async fn purge_expired(&self, tenant_id: &str, as_of: DateTime<Utc>) -> ServiceResult<u64> {
        self.repository.purge_expired(tenant_id, as_of).await
    }
}

pub struct ExpiredAnalysesAdapter {
    repository: Arc<ArtifactAnalysisRepository>,
    store: Arc<PostgresStore>,
}

impl ExpiredAnalysesAdapter {
    pub fn new(repository: Arc<ArtifactAnalysisRepository>, store: Arc<PostgresStore>) -> Self {
        Self { repository, store }
    }
}

#[async_trait]
impl ExpiredAnalyses for ExpiredAnalysesAdapter {
    async fn purge_expired(&self, tenant_id: &str, as_of: DateTime<Utc>) -> ServiceResult<()> {
        let safe_tenant = safe_segment(tenant_id, "tenant_id")?;
        let key = advisory_key(&format!("dataviz:lifecycle:{safe_tenant}"));
        let connection = self.store.database().dedicated().await?;
        let acquired: bool = connection
            .query_one("SELECT pg_try_advisory_lock($1::bigint)", &[&key])
            .await?
            .try_get(0)?;
        if !acquired {
            return Err(runtime_materialization(
                "Dataset lifecycle maintenance is active; retry operation.",
            ));
        }
        let outcome = self.repository.purge_expired(&safe_tenant, as_of).await;
        drop(connection);
        let _ = outcome?;
        Ok(())
    }
}

type CheckpointRequest = (Value, oneshot::Sender<Result<(), JobFailure>>);

struct ChannelRefreshCheckpoint {
    sender: mpsc::Sender<CheckpointRequest>,
    last_failure: Arc<Mutex<Option<JobFailure>>>,
}

#[async_trait]
impl RefreshCheckpointWriter for ChannelRefreshCheckpoint {
    async fn write(&self, payload: &Value) -> ServiceResult<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.sender
            .send((payload.clone(), reply_tx))
            .await
            .map_err(|_| ServiceError::internal("refresh checkpoint channel closed"))?;
        match reply_rx
            .await
            .map_err(|_| ServiceError::internal("refresh checkpoint reply dropped"))?
        {
            Ok(()) => Ok(()),
            Err(failure) => {
                let error = match &failure {
                    JobFailure::LeaseLost(message) => {
                        ServiceError::new(*message, 409, "JOB_LEASE_LOST")
                    }
                    JobFailure::Service(err) => err.clone(),
                };
                if let Ok(mut guard) = self.last_failure.lock() {
                    *guard = Some(failure);
                }
                Err(error)
            }
        }
    }
}

struct EnterpriseRefreshCommitAdapter(PreparedRefreshCommit);

#[async_trait]
impl EnterpriseRefreshCommit for EnterpriseRefreshCommitAdapter {
    async fn commit(&self, lease_token: &str) -> ServiceResult<bool> {
        self.0.commit(lease_token).await
    }
}

pub struct EnterpriseRefreshJobHandler {
    handler: Arc<EnterpriseRefreshHandler>,
}

impl EnterpriseRefreshJobHandler {
    pub fn new(handler: Arc<EnterpriseRefreshHandler>) -> Self {
        Self { handler }
    }
}

#[async_trait]
impl JobHandler for EnterpriseRefreshJobHandler {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        _resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        let (sender, mut receiver) = mpsc::channel::<CheckpointRequest>(1);
        let last_failure = Arc::new(Mutex::new(None));
        let writer: Arc<dyn RefreshCheckpointWriter> = Arc::new(ChannelRefreshCheckpoint {
            sender,
            last_failure: Arc::clone(&last_failure),
        });
        let exec_fut = self.handler.execute(job, input, Some(writer)).fuse();
        futures_util::pin_mut!(exec_fut);
        let mut channel_open = true;
        let prepared = loop {
            tokio::select! {
                result = &mut exec_fut => match result {
                    Ok(prepared) => break prepared,
                    Err(error) => {
                        let saved = last_failure
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take();
                        return Err(saved.unwrap_or(JobFailure::Service(error)));
                    }
                },
                maybe_req = receiver.recv(), if channel_open => {
                    match maybe_req {
                        Some((payload, reply_tx)) => {
                            let response = checkpoint.checkpoint(payload).await;
                            let _ = reply_tx.send(response);
                        }
                        None => channel_open = false,
                    }
                }
            }
        };
        Ok(JobCompletion::EnterpriseRefresh(Box::new(
            EnterpriseRefreshCommitAdapter(prepared),
        )))
    }
}

pub struct ManagedTabularImportExecutor {
    service: Arc<ManagedSourcesService>,
    directory: Arc<dyn SourceDirectory>,
}

impl ManagedTabularImportExecutor {
    pub fn new(service: Arc<ManagedSourcesService>, directory: Arc<dyn SourceDirectory>) -> Self {
        Self { service, directory }
    }
}

#[async_trait]
impl TabularImportExecutor for ManagedTabularImportExecutor {
    async fn execute_import(&self, call: RefreshImportCall) -> ServiceResult<RefreshImportOutcome> {
        let result = self
            .service
            .import_tabular_postgres(PostgresImportParams {
                tenant_id: &call.tenant_id,
                project_id: &call.project_id,
                directory: Arc::clone(&self.directory),
                profile_id: &call.profile_id,
                mode: &call.mode,
                principal_id: &call.principal_id,
                base_version: call.base_version,
                base_checksum: &call.base_checksum,
                idempotency_key: &call.idempotency_key,
                authorize: call.authorize,
                cancel: call.cancel,
                finalizer: call.finalizer,
            })
            .await?;
        Ok(RefreshImportOutcome {
            version: result.version,
            replayed: result.replayed,
            source_rows: result.source_rows,
        })
    }
}

pub struct StoreVersionRuntimeAdapter;

impl Default for StoreVersionRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreVersionRuntimeAdapter {
    pub fn new() -> Self {
        Self
    }
}

fn physical_to_semantic_type(physical_type: PhysicalType) -> ServiceResult<&'static str> {
    match physical_type {
        PhysicalType::String => Ok("string"),
        PhysicalType::Int64 => Ok("integer"),
        PhysicalType::Decimal => Ok("decimal"),
        PhysicalType::Boolean => Ok("boolean"),
        PhysicalType::Date => Ok("date"),
        PhysicalType::Timestamp => Ok("datetime"),
        PhysicalType::Float64 => Err(ServiceError::bad_request(
            "Unsupported physical type 'float64' for managed semantic entity.",
        )),
    }
}

#[async_trait]
impl VersionRuntimeAdapter for StoreVersionRuntimeAdapter {
    fn publication_version_checksum(
        &self,
        semantic_model: &Value,
        presentation_ir: &Value,
        interaction_ir: &Value,
    ) -> ServiceResult<String> {
        publication_version_checksum(semantic_model, presentation_ir, interaction_ir)
    }

    fn entity_names(&self, semantic_model: &Value) -> ServiceResult<Vec<String>> {
        let model = SemanticModel::parse(semantic_model).map_err(ServiceError::bad_request)?;
        Ok(model
            .section(Target::Entity)
            .iter()
            .filter_map(|entity| {
                entity
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect())
    }

    fn put_entity_and_plan(
        &self,
        semantic_model: &Value,
        presentation_ir: &Value,
        interaction_ir: &Value,
        stored_plan: Option<&Value>,
        datasource: &str,
        schema: &[PhysicalField],
    ) -> ServiceResult<DerivedVersionPayload> {
        let model = SemanticModel::parse(semantic_model).map_err(ServiceError::bad_request)?;
        if self
            .entity_names(semantic_model)?
            .iter()
            .any(|name| name == datasource)
        {
            let updated = retyped_model(semantic_model, datasource, schema)?;
            return derived_payload(
                semantic_model,
                &updated,
                presentation_ir,
                interaction_ir,
                stored_plan,
            );
        }
        let mut fields = Vec::with_capacity(schema.len());
        for field in schema {
            fields.push(json!({
                "name": field.name,
                "data_type": physical_to_semantic_type(field.physical_type)?,
                "nullable": field.nullable,
                "source_column": field.name,
            }));
        }
        let op = Operation {
            kind: OpKind::Add,
            target: Target::Entity,
            name: datasource.to_owned(),
            payload: Some(json!({
                "name": datasource,
                "fields": fields,
            })),
        };
        let updated = materialize(&model, &[op], &DEFAULT_BUDGET)
            .map_err(|err| ServiceError::bad_request(err.message))?;
        derived_payload(
            semantic_model,
            &updated.to_value(),
            presentation_ir,
            interaction_ir,
            stored_plan,
        )
    }
}

fn retyped_model(
    semantic_model: &Value,
    datasource: &str,
    schema: &[PhysicalField],
) -> ServiceResult<Value> {
    let mut model = semantic_model.clone();
    let fields = model["entities"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|entity| entity["name"] == datasource)
        .filter_map(|entity| entity["fields"].as_array_mut())
        .flatten();
    for field in fields {
        let column = field["source_column"]
            .as_str()
            .filter(|column| !column.is_empty())
            .or_else(|| field["name"].as_str());
        if let Some(typed) = schema
            .iter()
            .find(|typed| Some(typed.name.as_str()) == column)
        {
            field["data_type"] = json!(physical_to_semantic_type(typed.physical_type)?);
            field["nullable"] = json!(typed.nullable);
        }
    }
    Ok(model)
}

fn derived_payload(
    semantic_model: &Value,
    updated: &Value,
    presentation_ir: &Value,
    interaction_ir: &Value,
    stored_plan: Option<&Value>,
) -> ServiceResult<DerivedVersionPayload> {
    let snapshot =
        canonical_ir_snapshot(Some(updated), Some(presentation_ir), Some(interaction_ir))?;
    let base = canonical_ir_snapshot(
        Some(semantic_model),
        Some(presentation_ir),
        Some(interaction_ir),
    )?;
    let render_plan = recompile_render_plan(&base.ir, stored_plan, &snapshot.ir)?;
    Ok(DerivedVersionPayload {
        semantic_model: snapshot.ir.semantic.to_value(),
        presentation_ir: snapshot.ir.presentation,
        interaction_ir: snapshot.ir.interaction,
        render_plan,
        checksum: snapshot.checksum,
    })
}
