use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use dataviz_service_core::ServiceResult;

use crate::settings::MaintenanceIntervals;
use crate::tenants::Tenants;
use crate::worker_loop::WorkerClock;

const KNOWLEDGE_SECONDS: f64 = 3600.0;

#[async_trait]
pub trait MaintenanceStore: Send + Sync {
    async fn prune_terminal_jobs(
        &self,
        tenant_id: &str,
        older_than: Duration,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64>;

    async fn prune_settled_proposals(
        &self,
        tenant_id: &str,
        older_than: Duration,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64>;

    async fn prune_api_usage(
        &self,
        tenant_id: &str,
        older_than: Duration,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64>;

    async fn collect_snapshot_garbage(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<()>;

    async fn collect_abandoned_uploads(
        &self,
        _tenant_id: &str,
        _as_of: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        Ok(0)
    }

    async fn project_missing_knowledge(&self, _tenant_id: &str) -> ServiceResult<u64> {
        Ok(0)
    }

    async fn clean_abandoned_staging(&self) -> ServiceResult<u64> {
        Ok(0)
    }
}

#[async_trait]
pub trait ExpiredDocuments: Send + Sync {
    async fn purge_expired(&self, tenant_id: &str, as_of: DateTime<Utc>) -> ServiceResult<u64>;
}

#[async_trait]
pub trait ExpiredAnalyses: Send + Sync {
    async fn purge_expired(&self, tenant_id: &str, as_of: DateTime<Utc>) -> ServiceResult<()>;
}

pub trait UtcClock: Send + Sync {
    fn utc_now(&self) -> DateTime<Utc>;
}

pub struct SystemUtcClock;

impl UtcClock for SystemUtcClock {
    fn utc_now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    Purge,
    Jobs,
    Proposals,
    ApiUsage,
    SnapshotGarbage,
    Knowledge,
}

impl Pass {
    fn name(self) -> &'static str {
        match self {
            Self::Purge => "purge",
            Self::Jobs => "jobs",
            Self::Proposals => "proposals",
            Self::ApiUsage => "api_usage",
            Self::SnapshotGarbage => "gc",
            Self::Knowledge => "knowledge",
        }
    }
}

struct Schedule {
    pass: Pass,
    interval: f64,
    last: Option<f64>,
}

impl Schedule {
    fn is_due(&self, current: f64) -> bool {
        self.last.is_none_or(|last| current - last >= self.interval)
    }
}

pub struct MaintenancePass {
    store: Arc<dyn MaintenanceStore>,
    documents: Arc<dyn ExpiredDocuments>,
    analyses: Option<Arc<dyn ExpiredAnalyses>>,
    tenants: Tenants,
    clock: Arc<dyn WorkerClock>,
    utc: Arc<dyn UtcClock>,
    schedules: Mutex<Vec<Schedule>>,
}

impl MaintenancePass {
    pub fn new(
        store: Arc<dyn MaintenanceStore>,
        documents: Arc<dyn ExpiredDocuments>,
        analyses: Option<Arc<dyn ExpiredAnalyses>>,
        tenants: impl Into<Tenants>,
        intervals: MaintenanceIntervals,
        clock: Arc<dyn WorkerClock>,
        utc: Arc<dyn UtcClock>,
    ) -> Result<Self, String> {
        let mut schedules = Vec::new();
        for (pass, interval) in [
            (Pass::Purge, intervals.purge_seconds),
            (Pass::Jobs, intervals.jobs_seconds),
            (Pass::Proposals, intervals.proposals_seconds),
            (Pass::ApiUsage, intervals.api_usage_seconds),
            (Pass::SnapshotGarbage, intervals.gc_seconds),
            (Pass::Knowledge, Some(KNOWLEDGE_SECONDS)),
        ] {
            let Some(interval) = interval else { continue };
            if interval.is_nan() || interval <= 0.0 {
                return Err("interval_seconds must be positive".into());
            }
            if pass == Pass::SnapshotGarbage && (!interval.is_finite() || interval < 1.0) {
                return Err("gc_seconds must be finite and >= 1".into());
            }
            schedules.push(Schedule {
                pass,
                interval,
                last: None,
            });
        }
        Ok(Self {
            store,
            documents,
            analyses,
            tenants: tenants.into(),
            clock,
            utc,
            schedules: Mutex::new(schedules),
        })
    }

    pub async fn run_due(&self) {
        if !self.any_due() {
            return;
        }
        let tenants = match self.tenants.current().await {
            Ok(tenants) => tenants,
            Err(error) => {
                tracing::error!(error_code = %error.code, "maintenance_tenants_failed");
                return;
            }
        };
        let due = self.take_due();
        let as_of = self.utc.utc_now();
        for (pass, interval) in due {
            match pass {
                Pass::Purge => self.purge_documents(&tenants, as_of).await,
                Pass::SnapshotGarbage => self.collect_garbage(&tenants, as_of).await,
                Pass::Knowledge => self.project_missing_knowledge(&tenants).await,
                Pass::Jobs | Pass::Proposals | Pass::ApiUsage => {
                    self.prune(&tenants, pass, interval, as_of).await;
                }
            }
        }
    }

    fn any_due(&self) -> bool {
        let current = self.clock.now();
        self.schedules
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|schedule| schedule.is_due(current))
    }

    fn take_due(&self) -> Vec<(Pass, f64)> {
        let current = self.clock.now();
        let mut schedules = self
            .schedules
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        schedules
            .iter_mut()
            .filter(|schedule| schedule.is_due(current))
            .map(|schedule| {
                schedule.last = Some(current);
                (schedule.pass, schedule.interval)
            })
            .collect()
    }

    async fn purge_documents(&self, tenants: &[String], as_of: DateTime<Utc>) {
        for tenant in tenants {
            match self.documents.purge_expired(tenant, as_of).await {
                Ok(0) => {}
                Ok(purged) => tracing::info!(tenant, purged, "maintenance_purge"),
                Err(error) => {
                    tracing::error!(tenant, error_code = %error.code, "maintenance_purge_failed");
                }
            }
        }
    }

    async fn project_missing_knowledge(&self, tenants: &[String]) {
        for tenant in tenants {
            match self.store.project_missing_knowledge(tenant).await {
                Ok(0) => {}
                Ok(projected) => {
                    tracing::info!(tenant, projected, "maintenance_knowledge_projected");
                }
                Err(error) => {
                    tracing::error!(
                        tenant,
                        error_code = %error.code,
                        "maintenance_knowledge_failed"
                    );
                }
            }
        }
    }

    async fn prune(&self, tenants: &[String], pass: Pass, interval: f64, as_of: DateTime<Utc>) {
        let table = pass.name();
        let Some(horizon) = horizon(interval) else {
            for tenant in tenants {
                tracing::error!(table, tenant, "maintenance_prune_failed");
            }
            return;
        };
        for tenant in tenants {
            let outcome = match pass {
                Pass::Jobs => self.store.prune_terminal_jobs(tenant, horizon, as_of).await,
                Pass::Proposals => {
                    self.store
                        .prune_settled_proposals(tenant, horizon, as_of)
                        .await
                }
                _ => self.store.prune_api_usage(tenant, horizon, as_of).await,
            };
            match outcome {
                Ok(0) => {}
                Ok(pruned) => tracing::info!(table, tenant, pruned, "maintenance_prune"),
                Err(error) => {
                    tracing::error!(
                        table,
                        tenant,
                        error_code = %error.code,
                        "maintenance_prune_failed"
                    );
                }
            }
        }
    }

    async fn collect_garbage(&self, tenants: &[String], as_of: DateTime<Utc>) {
        for tenant in tenants {
            if let Err(error) = self.store.collect_snapshot_garbage(tenant, as_of).await {
                tracing::error!(
                    tenant,
                    error_code = %error.code,
                    "maintenance_snapshot_gc_failed"
                );
            }
            match self.store.collect_abandoned_uploads(tenant, as_of).await {
                Ok(0) => {}
                Ok(removed) => tracing::info!(tenant, removed, "maintenance_upload_gc"),
                Err(error) => {
                    tracing::error!(
                        tenant,
                        error_code = %error.code,
                        "maintenance_upload_gc_failed"
                    );
                }
            }
            if let Some(analyses) = &self.analyses
                && let Err(error) = analyses.purge_expired(tenant, as_of).await
            {
                tracing::error!(
                    tenant,
                    error_code = %error.code,
                    "maintenance_analysis_gc_failed"
                );
            }
        }
        match self.store.clean_abandoned_staging().await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "abandoned_staging_removed"),
            Err(error) => {
                tracing::error!(
                    error_code = %error.code,
                    "maintenance_staging_cleanup_failed"
                );
            }
        }
    }
}

fn horizon(seconds: f64) -> Option<Duration> {
    let seconds = std::time::Duration::try_from_secs_f64(seconds).ok()?;
    Duration::from_std(seconds).ok()
}
