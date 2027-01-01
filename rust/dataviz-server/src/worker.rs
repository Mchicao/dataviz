mod archive;
mod cache;
mod dax;
mod hydration;
pub mod isolated;
pub(crate) mod page_selection;
mod parquet_rows;
mod powerbi;
mod tableau;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use dataviz_service_catalog::{
    ConnectorCredentialService, CredentialCipher, PostgresConnectorCredentialStore,
};
use dataviz_service_core::{ServiceError, ServiceResult, SharedObjects};
use dataviz_service_http::AuthorizationService;
use dataviz_service_insight::{
    ArtifactAnalysisRepository, ConnectorCredentialsPort, ConnectorResolver,
    EnterpriseRefreshHandler, PostgresDocumentRepository, PostgresKnowledgeRegistry,
    PostgresRefreshScheduler,
};
use dataviz_service_migration::{
    self as migration, PowerBiDependencies, TableauDependencies, WorkerRuntime, WorkerSettings,
    listener::PostgresListenerFactory, maintenance::MaintenanceStore, ports::*,
};
use dataviz_service_sources as sources;
use serde_json::{Value, json};

use crate::{adapters::*, managed_sources, runtime::Runtime};

const RUNS_PER_POLL: usize = 2;
const SCHEDULES_PER_POLL: usize = 50;

struct Native;

pub(crate) fn pbip_projects() -> impl migration::ports::PbipProjectBuilder {
    Native
}

#[async_trait]
impl migration::TenantDirectory for Runtime {
    async fn active_tenants(&self) -> ServiceResult<Vec<String>> {
        self.store.active_tenants().await
    }
}

struct WorkerMaintenance {
    freshness: SourceFreshnessAdapter,
    runtime: Arc<Runtime>,
    temp_dir: PathBuf,
    upload_staging: PathBuf,
}

#[async_trait]
impl MaintenanceStore for WorkerMaintenance {
    async fn prune_terminal_jobs(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.runtime
            .prune_terminal_jobs(tenant_id, older_than, now)
            .await
    }

    async fn prune_settled_proposals(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.runtime
            .prune_settled_proposals(tenant_id, older_than, now)
            .await
    }

    async fn prune_api_usage(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.runtime
            .prune_api_usage(tenant_id, older_than, now)
            .await
    }

    async fn collect_snapshot_garbage(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<()> {
        self.runtime
            .collect_snapshot_garbage(tenant_id, as_of)
            .await
    }

    async fn collect_abandoned_uploads(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.runtime
            .store
            .collect_abandoned_uploads(tenant_id, as_of)
            .await
    }

    async fn project_missing_knowledge(&self, tenant_id: &str) -> ServiceResult<u64> {
        if let Err(error) = self
            .freshness
            .drain(&self.runtime.store, tenant_id, None)
            .await
        {
            tracing::error!(tenant_id, code=%error.code, "source_freshness_repair_failed");
        }
        PostgresKnowledgeRegistry::new(self.runtime.store.database().clone())
            .project_missing_versions(tenant_id)
            .await
    }

    async fn clean_abandoned_staging(&self) -> ServiceResult<u64> {
        let temp_dir = self.temp_dir.clone();
        let upload_staging = self.upload_staging.clone();
        blocking(move || {
            let removed = migration::staging::remove_abandoned_directories(&temp_dir)
                + migration::staging::remove_abandoned_uploads(&upload_staging);
            Ok(removed as u64)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ServiceError::internal)?
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn rejected(response: &Value) -> ServiceError {
    tracing::warn!(
        protocol = %response["protocol"],
        status = %response["status"],
        response = %response,
        "migration_engine_rejected"
    );
    migration::errors::invalid_migration_input(
        "The migration engine rejected the source or exceeded its limits.",
    )
}

fn invoke(request: Value, engine: fn(&[u8]) -> Vec<u8>) -> ServiceResult<Value> {
    let bytes = serde_json::to_vec(&request).map_err(ServiceError::internal)?;
    let response: Value =
        serde_json::from_slice(&engine(&bytes)).map_err(ServiceError::internal)?;
    if response["protocol"] != request["protocol"] || response["status"] != "ok" {
        return Err(rejected(&response));
    }
    Ok(response)
}

type Engine = fn(&[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>>;

fn invoke_explained(request: &Value, engine: Engine) -> ServiceResult<Value> {
    let bytes = serde_json::to_vec(request).map_err(ServiceError::internal)?;
    let output = engine(&bytes).map_err(|reason| {
        let reason = if reason.is::<serde_json::Error>() {
            "invalid JSON".to_owned()
        } else {
            reason.to_string()
        };
        tracing::warn!(protocol = %request["protocol"], %reason, "migration_engine_rejected");
        migration::errors::invalid_migration_input(
            "The migration engine rejected the source or exceeded its limits.",
        )
    })?;
    serde_json::from_slice(&output).map_err(ServiceError::internal)
}

pub fn native_handlers_with_runtime(
    objects: &SharedObjects,
    runtime: Arc<dyn RuntimeResultsMaterializer>,
    queries: Arc<dyn LocalQueryExecutor>,
    refresh: Option<Arc<dyn dataviz_service_migration::JobHandler>>,
) -> ServiceResult<dataviz_service_migration::JobDispatcher> {
    dispatcher(objects, runtime, queries, refresh, Arc::new(Native))
}

pub fn native_handlers_with_runtime_and_pages(
    objects: &SharedObjects,
    runtime: Arc<dyn RuntimeResultsMaterializer>,
    queries: Arc<dyn LocalQueryExecutor>,
    refresh: Option<Arc<dyn dataviz_service_migration::JobHandler>>,
    pages: &[String],
) -> ServiceResult<dataviz_service_migration::JobDispatcher> {
    if pages.is_empty() {
        return native_handlers_with_runtime(objects, runtime, queries, refresh);
    }
    let compiler = page_selection::PageSelectingCompiler::new(Arc::new(Native), pages)?;
    dispatcher(objects, runtime, queries, refresh, Arc::new(compiler))
}

fn dispatcher(
    objects: &SharedObjects,
    runtime: Arc<dyn RuntimeResultsMaterializer>,
    queries: Arc<dyn LocalQueryExecutor>,
    refresh: Option<Arc<dyn dataviz_service_migration::JobHandler>>,
    tableau_compiler: Arc<dyn SourceAstCompiler>,
) -> ServiceResult<dataviz_service_migration::JobDispatcher> {
    let native = Arc::new(Native);
    let archives = Arc::new(archive::Archives::default());
    migration::production_handlers(
        objects,
        TableauDependencies {
            archives: archives.clone(),
            packages: native.clone(),
            compiler: tableau_compiler,
            datasets: native.clone(),
            runtime: runtime.clone(),
            projects: native.clone(),
        },
        PowerBiDependencies {
            archives,
            projects: native.clone(),
            diagnosis: native.clone(),
            pbix: native.clone(),
            dax: native.clone(),
            compiler: native,
            hydrator: Arc::new(hydration::PowerQuery::new()),
            runtime,
            queries,
        },
        refresh,
    )
}

fn build(runtime: Arc<Runtime>, objects: SharedObjects) -> ServiceResult<WorkerRuntime> {
    let db = runtime.store.database();
    let (config, tls) = db.listener_config();
    let store = Arc::new(PostgresStoreAdapter::new(runtime.store.clone()));
    let authorization = Arc::new(AuthorizationAdapter::new(
        Arc::new(AuthorizationService::new(runtime.clone(), false)),
        runtime.clone(),
    ));
    let scheduler = PostgresRefreshScheduler::new(
        db.clone(),
        authorization.clone(),
        Arc::new(PostgresKnowledgeRegistry::new(db.clone())),
    );
    let credentials = CredentialCipher::from_environment()?.map(|cipher| {
        Arc::new(ConnectorCredentialService::new(
            Arc::new(PostgresConnectorCredentialStore::new(db.clone())),
            Some(cipher),
        ))
    });
    let documents = PostgresDocumentRepository::new(
        db.clone(),
        credentials.as_ref().map(|service| {
            Arc::new(CatalogCredentialsPortAdapter::new(service.clone()))
                as Arc<dyn ConnectorCredentialsPort>
        }),
    );
    let resolver: Arc<dyn ConnectorResolver> = match credentials {
        Some(service) => Arc::new(StoredCredentialConnectorResolver::new(service)),
        None => Arc::new(UnresolvedEnterpriseConnectorResolver::new()),
    };
    let refresh = EnterpriseRefreshHandler::new(
        scheduler.clone(),
        documents.clone(),
        authorization.clone(),
        Arc::new(DurablePrincipalResolver::new(store.clone())),
        resolver,
    );
    let tabular_poller = managed_sources::directory_from_environment()
        .map_err(ServiceError::internal)?
        .map(|directory| {
            let managed =
                managed_sources::managed_service(&runtime, store.clone(), objects.clone());
            let service = managed_sources::refresh_service(
                &runtime,
                managed,
                directory,
                authorization,
                store.clone(),
            );
            sources::TabularRefreshPoller::new(service, RUNS_PER_POLL, SCHEDULES_PER_POLL)
        })
        .transpose()?
        .map(|poller| {
            Arc::new(TabularRefreshPollerAdapter::new(Arc::new(poller)))
                as Arc<dyn migration::runtime::TabularRefreshPoller>
        });
    let imports = isolated::IsolatedImports::from_environment(objects.clone())
        .map_err(ServiceError::internal)?;
    let handler = isolated::dispatcher(
        imports,
        Some(Arc::new(EnterpriseRefreshJobHandler::new(Arc::new(
            refresh,
        )))),
    );
    let upload_staging = crate::runtime::staging_directory()
        .map_err(ServiceError::internal)?
        .join("uploads");
    Ok(WorkerRuntime {
        tenant_directory: runtime.clone(),
        store: Arc::new(FreshnessJobStore::new(runtime.clone(), objects.clone())),
        handler: Arc::new(handler),
        refresh_scheduler: Arc::new(RefreshSchedulerAdapter::new(Arc::new(scheduler), store)),
        tabular_poller,
        documents: Arc::new(ExpiredDocumentsAdapter::new(Arc::new(documents))),
        analyses: Some(Arc::new(ExpiredAnalysesAdapter::new(
            Arc::new(ArtifactAnalysisRepository::new(objects.clone())),
            runtime.store.clone(),
        ))),
        listener_factory: Arc::new(PostgresListenerFactory::new(config, tls)),
        maintenance_store: Arc::new(WorkerMaintenance {
            freshness: SourceFreshnessAdapter::new(objects),
            runtime,
            temp_dir: std::env::temp_dir(),
            upload_staging,
        }),
    })
}

pub async fn run_with_shutdown<F>(
    database_url: &str,
    runtime: Arc<Runtime>,
    objects: SharedObjects,
    shutdown: F,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send,
{
    let upload_staging = crate::runtime::staging_directory()?.join("uploads");
    blocking(move || {
        let removed = migration::staging::remove_abandoned_directories(&std::env::temp_dir());
        if removed > 0 {
            tracing::info!(removed, "abandoned_directories_removed");
        }
        let uploads = migration::staging::remove_abandoned_uploads(&upload_staging);
        if uploads > 0 {
            tracing::info!(removed = uploads, "abandoned_uploads_removed");
        }
        Ok::<_, ServiceError>(())
    })
    .await
    .map_err(|error| error.message)?;
    let settings =
        WorkerSettings::from_lookup(&|name| std::env::var(name).ok(), &|name| match name {
            "DATAVIZ_DATABASE_URL" => Ok(database_url.to_owned()),
            _ => dataviz_service_core::read_secret(name),
        })?;
    let worker = blocking(move || build(runtime, objects).map(|worker| (settings, worker)))
        .await
        .map_err(|error| error.message)?;
    migration::run_worker(&worker.0, worker.1, shutdown).await
}
