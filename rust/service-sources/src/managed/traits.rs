use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Permission, Principal, ServiceResult, TenantTransaction, Version};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::postgres::compile::PostgresSourceProfile;
use crate::postgres::extract::PostgresSourceDirectory;
use crate::types::{
    AuthorizeGuard, CancelGuard, DatasetManifest, PhysicalField, PreparedSnapshot, TypedTable,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}

impl ResourceRef {
    pub fn project(tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        let tenant = tenant_id.into();
        Self {
            organization_id: tenant.clone(),
            tenant_id: tenant,
            project_id: Some(project_id.into()),
            version_id: None,
        }
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[async_trait]
pub trait SnapshotStorage: Send + Sync {
    async fn prepare(
        &self,
        tenant_id: &str,
        datasource: &str,
        table: &TypedTable,
        schema: &[PhysicalField],
    ) -> ServiceResult<PreparedSnapshot>;

    async fn stored_digest(
        &self,
        tenant_id: &str,
        manifest: &DatasetManifest,
        manifest_sha256: &str,
        schema: &[PhysicalField],
    ) -> ServiceResult<(String, usize)>;
}

#[async_trait]
pub trait Authorizer: Send + Sync {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()>;
}

#[async_trait]
pub trait PrincipalResolver: Send + Sync {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal>;
}

#[derive(Debug, Clone)]
pub struct DerivedVersionPayload {
    pub semantic_model: Value,
    pub presentation_ir: Value,
    pub interaction_ir: Value,
    pub render_plan: Value,
    pub checksum: String,
}

#[async_trait]
pub trait VersionRuntimeAdapter: Send + Sync {
    fn publication_version_checksum(
        &self,
        semantic_model: &Value,
        presentation_ir: &Value,
        interaction_ir: &Value,
    ) -> ServiceResult<String>;

    fn entity_names(&self, semantic_model: &Value) -> ServiceResult<Vec<String>>;

    fn put_entity_and_plan(
        &self,
        semantic_model: &Value,
        presentation_ir: &Value,
        interaction_ir: &Value,
        render_plan: Option<&Value>,
        datasource: &str,
        schema: &[PhysicalField],
    ) -> ServiceResult<DerivedVersionPayload>;
}

pub trait LifecycleGuard: Send {
    fn mark_finished(&mut self);
}

#[async_trait]
pub trait LifecycleLease: Send + Sync {
    async fn acquire(
        &self,
        tenant_id: &str,
        publication_version: &str,
    ) -> ServiceResult<Box<dyn LifecycleGuard>>;
}

#[derive(Debug, Default)]
pub struct NoopLifecycleLease;

struct NoopLifecycleGuard;

impl LifecycleGuard for NoopLifecycleGuard {
    fn mark_finished(&mut self) {}
}

#[async_trait]
impl LifecycleLease for NoopLifecycleLease {
    async fn acquire(
        &self,
        _tenant_id: &str,
        _publication_version: &str,
    ) -> ServiceResult<Box<dyn LifecycleGuard>> {
        Ok(Box::new(NoopLifecycleGuard))
    }
}

#[async_trait]
pub trait SourceFreshness: Send + Sync {
    async fn materialized(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: &str,
        checked_at: DateTime<Utc>,
        datasources: &[String],
    );
}

#[derive(Debug, Default)]
pub struct UnrecordedFreshness;

#[async_trait]
impl SourceFreshness for UnrecordedFreshness {
    async fn materialized(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _version_id: &str,
        _checked_at: DateTime<Utc>,
        _datasources: &[String],
    ) {
    }
}

#[async_trait]
pub trait ImportFinalizer: Send + Sync {
    async fn finalize(
        &self,
        tx: &TenantTransaction,
        version: &Version,
        source_rows: Option<usize>,
    ) -> ServiceResult<()>;
}

#[async_trait]
pub trait SourceDirectory: Send + Sync {
    fn available(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<Value>>;

    fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        profile_id: &str,
    ) -> ServiceResult<PostgresSourceProfile>;

    async fn read(
        &self,
        profile: &PostgresSourceProfile,
        schema: &[PhysicalField],
        max_rows: usize,
        authorize: Arc<dyn AuthorizeGuard>,
        cancel: Arc<dyn CancelGuard>,
    ) -> ServiceResult<TypedTable>;
}

#[async_trait]
impl SourceDirectory for PostgresSourceDirectory {
    fn available(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<Value>> {
        PostgresSourceDirectory::available(self, tenant_id, project_id, principal_id)
    }

    fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        profile_id: &str,
    ) -> ServiceResult<PostgresSourceProfile> {
        PostgresSourceDirectory::resolve(self, tenant_id, project_id, principal_id, profile_id)
    }

    async fn read(
        &self,
        profile: &PostgresSourceProfile,
        schema: &[PhysicalField],
        max_rows: usize,
        authorize: Arc<dyn AuthorizeGuard>,
        cancel: Arc<dyn CancelGuard>,
    ) -> ServiceResult<TypedTable> {
        PostgresSourceDirectory::read(self, profile, schema, max_rows, authorize, cancel).await
    }
}

pub struct RefreshImportCall {
    pub tenant_id: String,
    pub project_id: String,
    pub profile_id: String,
    pub mode: String,
    pub principal_id: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub idempotency_key: String,
    pub authorize: Arc<dyn AuthorizeGuard>,
    pub cancel: Arc<dyn CancelGuard>,
    pub finalizer: Option<Arc<dyn ImportFinalizer>>,
}

#[derive(Debug, Clone)]
pub struct RefreshImportOutcome {
    pub version: Version,
    pub replayed: bool,
    pub source_rows: Option<usize>,
}

#[async_trait]
pub trait TabularImportExecutor: Send + Sync {
    async fn execute_import(&self, call: RefreshImportCall) -> ServiceResult<RefreshImportOutcome>;
}
