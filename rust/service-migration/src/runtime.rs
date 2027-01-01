use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult};

use crate::listener::JobListenerFactory;
use crate::maintenance::{
    ExpiredAnalyses, ExpiredDocuments, MaintenancePass, MaintenanceStore, SystemUtcClock,
};
use crate::settings::WorkerSettings;
use crate::tenants::{TenantDirectory, Tenants};
use crate::worker::{DurableJobStore, JobHandler};
use crate::worker_loop::{BeforePoll, MonotonicClock, WorkerClock, WorkerLoop};

#[async_trait]
pub trait RefreshScheduler: Send + Sync {
    async fn enqueue_due(&self, tenant_id: &str) -> ServiceResult<()>;
}

#[async_trait]
pub trait TabularRefreshPoller: Send + Sync {
    async fn poll(&self, tenant_id: &str) -> ServiceResult<()>;
}

pub fn unresolved_enterprise_connector() -> ServiceError {
    ServiceError::new(
        "Enterprise source credentials are not resolvable yet.",
        409,
        "REFRESH_CONNECTOR_UNRESOLVED",
    )
}

pub struct WorkerRuntime {
    pub store: Arc<dyn DurableJobStore>,
    pub handler: Arc<dyn JobHandler>,
    pub refresh_scheduler: Arc<dyn RefreshScheduler>,
    pub tabular_poller: Option<Arc<dyn TabularRefreshPoller>>,
    pub maintenance_store: Arc<dyn MaintenanceStore>,
    pub documents: Arc<dyn ExpiredDocuments>,
    pub analyses: Option<Arc<dyn ExpiredAnalyses>>,
    pub listener_factory: Arc<dyn JobListenerFactory>,
    pub tenant_directory: Arc<dyn TenantDirectory>,
}

pub struct WorkerTick {
    pub refresh_scheduler: Arc<dyn RefreshScheduler>,
    pub tabular_poller: Option<Arc<dyn TabularRefreshPoller>>,
    pub maintenance: MaintenancePass,
}

#[async_trait]
impl BeforePoll for WorkerTick {
    async fn before_poll(&self, tenant_id: &str) -> ServiceResult<()> {
        if let Err(error) = self.refresh_scheduler.enqueue_due(tenant_id).await {
            tracing::error!(
                tenant = tenant_id,
                error_code = %error.code,
                "refresh_schedule_tick_failed"
            );
        }
        if let Some(poller) = &self.tabular_poller {
            poller.poll(tenant_id).await?;
        }
        self.maintenance.run_due().await;
        Ok(())
    }
}

pub async fn run_worker<S>(
    settings: &WorkerSettings,
    runtime: WorkerRuntime,
    shutdown: S,
) -> Result<(), String>
where
    S: Future<Output = ()>,
{
    if runtime.tabular_poller.is_none() {
        tracing::info!(
            reason = "source_directory_not_injected",
            "tabular_refresh_disabled"
        );
    }
    let clock: Arc<dyn WorkerClock> = Arc::new(MonotonicClock::default());
    let tenants = Tenants::select(settings.tenants.clone(), runtime.tenant_directory);
    let maintenance = MaintenancePass::new(
        runtime.maintenance_store,
        runtime.documents,
        runtime.analyses,
        tenants.clone(),
        settings.maintenance,
        Arc::clone(&clock),
        Arc::new(SystemUtcClock),
    )?;
    let worker = WorkerLoop {
        idle_seconds: settings.idle_seconds,
        fallback_seconds: settings.fallback_seconds,
        lease_seconds: settings.lease_seconds,
        heartbeat_seconds: settings.heartbeat_seconds,
        before_poll: Some(Arc::new(WorkerTick {
            refresh_scheduler: runtime.refresh_scheduler,
            tabular_poller: runtime.tabular_poller,
            maintenance,
        })),
        listener_factory: Some(runtime.listener_factory),
        clock,
        ..WorkerLoop::new(runtime.store, runtime.handler, tenants)
    };
    worker.run_worker_loop(shutdown).await
}
