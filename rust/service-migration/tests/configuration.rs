use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_migration::WorkerSettings;
use dataviz_service_migration::maintenance::{
    ExpiredDocuments, MaintenancePass, MaintenanceStore, SystemUtcClock,
};
use dataviz_service_migration::settings::MaintenanceIntervals;
use dataviz_service_migration::worker_loop::WorkerClock;

const TENANTS: (&str, &str) = ("DATAVIZ_WORKER_TENANTS", "tenant-a");

fn settings(variables: &[(&str, &str)]) -> Result<WorkerSettings, String> {
    WorkerSettings::from_lookup(
        &|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        },
        &|name| Ok(format!("private-{name}")),
    )
}

fn api_usage_every(seconds: f64) -> MaintenanceIntervals {
    MaintenanceIntervals {
        api_usage_seconds: Some(seconds),
        ..MaintenanceIntervals::default()
    }
}

#[test]
fn settings_require_explicit_tenants_or_a_star() {
    let every = settings(&[("DATAVIZ_WORKER_TENANTS", " * ")]).unwrap();
    assert!(every.tenants.is_none());
    assert!(settings(&[]).is_err());
    for raw in ["  ,", "tenant-a,*"] {
        assert!(settings(&[("DATAVIZ_WORKER_TENANTS", raw)]).is_err());
    }
}

#[test]
fn settings_parse_tenants_and_apply_defaults() {
    let settings =
        settings(&[("DATAVIZ_WORKER_TENANTS", " tenant-a , tenant-b ,tenant-a")]).unwrap();
    assert_eq!(
        settings.tenants.as_deref().unwrap(),
        ["tenant-a", "tenant-b"]
    );
    assert_eq!(settings.idle_seconds.to_bits(), 5.0_f64.to_bits());
    assert_eq!(settings.fallback_seconds.to_bits(), 60.0_f64.to_bits());
    assert_eq!(settings.maintenance, api_usage_every(604_800.0));
    assert!(!format!("{settings:?}").contains("private-"));
}

#[test]
fn settings_reject_an_out_of_bounds_fallback() {
    for raw in ["0", "301", "inf", "NaN", "invalid"] {
        assert!(settings(&[TENANTS, ("DATAVIZ_WORKER_FALLBACK_SECONDS", raw)]).is_err());
    }
    assert!(settings(&[TENANTS, ("DATAVIZ_WORKER_FALLBACK_SECONDS", "300")]).is_ok());
}

#[test]
fn settings_reject_invalid_maintenance_intervals() {
    for (name, raw) in [
        ("DATAVIZ_MAINTENANCE_JOBS_SECONDS", "0.5"),
        ("DATAVIZ_MAINTENANCE_PURGE_SECONDS", "daily"),
        ("DATAVIZ_MAINTENANCE_GC_SECONDS", "inf"),
    ] {
        assert!(settings(&[TENANTS, (name, raw)]).is_err());
    }
}

#[test]
fn settings_let_the_environment_change_or_disable_the_api_usage_purge() {
    let name = "DATAVIZ_MAINTENANCE_API_USAGE_SECONDS";
    let maintenance = |raw| settings(&[TENANTS, (name, raw)]).map(|found| found.maintenance);
    assert_eq!(maintenance("60").unwrap(), api_usage_every(60.0));
    for raw in ["", "  "] {
        assert_eq!(maintenance(raw).unwrap(), MaintenanceIntervals::default());
    }
    for raw in ["0", "0.5", "weekly"] {
        assert!(maintenance(raw).is_err());
    }
}

#[test]
fn settings_accept_only_an_existing_absolute_decoder() {
    let name = "DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH";
    let directory = tempfile::tempdir().unwrap();
    let decoder = directory.path().join("decoder");
    let path = decoder.to_str().unwrap();
    assert!(settings(&[TENANTS, (name, path)]).is_err());
    std::fs::write(&decoder, b"decoder").unwrap();
    assert!(settings(&[TENANTS, (name, "decoder")]).is_err());
    let settings = settings(&[TENANTS, (name, path)]).unwrap();
    assert_eq!(settings.embedded_m_decoder_path, Some(decoder));
}

#[derive(Default)]
struct Clock(Mutex<f64>);

#[async_trait]
impl WorkerClock for Clock {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap()
    }

    async fn sleep(&self, _: f64) {}
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<String>>,
    knowledge: Mutex<Vec<String>>,
}

impl Recorder {
    fn record(&self, event: String) {
        self.events.lock().unwrap().push(event);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.events.lock().unwrap())
    }
}

#[async_trait]
impl MaintenanceStore for Recorder {
    async fn prune_terminal_jobs(
        &self,
        tenant_id: &str,
        older_than: Duration,
        _: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.record(format!("jobs:{tenant_id}:{}", older_than.num_seconds()));
        if tenant_id == "tenant-a" {
            return Err(ServiceError::internal("unreachable"));
        }
        Ok(1)
    }

    async fn prune_settled_proposals(
        &self,
        tenant_id: &str,
        _: Duration,
        _: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.record(format!("proposals:{tenant_id}"));
        Ok(0)
    }

    async fn prune_api_usage(
        &self,
        tenant_id: &str,
        older_than: Duration,
        _: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.record(format!(
            "api_usage:{tenant_id}:{}",
            older_than.num_seconds()
        ));
        Ok(0)
    }

    async fn collect_snapshot_garbage(
        &self,
        tenant_id: &str,
        _: DateTime<Utc>,
    ) -> ServiceResult<()> {
        self.record(format!("gc:{tenant_id}"));
        Ok(())
    }

    async fn collect_abandoned_uploads(
        &self,
        tenant_id: &str,
        _: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.record(format!("uploads_gc:{tenant_id}"));
        if tenant_id == "tenant-a" {
            return Err(ServiceError::internal("unreachable"));
        }
        Ok(2)
    }

    async fn project_missing_knowledge(&self, tenant_id: &str) -> ServiceResult<u64> {
        self.knowledge.lock().unwrap().push(tenant_id.to_owned());
        if tenant_id == "tenant-a" {
            return Err(ServiceError::internal("unreachable"));
        }
        Ok(1)
    }

    async fn clean_abandoned_staging(&self) -> ServiceResult<u64> {
        self.record("staging_gc".into());
        Ok(1)
    }
}

#[async_trait]
impl ExpiredDocuments for Recorder {
    async fn purge_expired(&self, tenant_id: &str, _: DateTime<Utc>) -> ServiceResult<u64> {
        self.record(format!("purge:{tenant_id}"));
        Ok(0)
    }
}

#[tokio::test]
async fn maintenance_runs_only_configured_passes_when_they_are_due() {
    let recorder = Arc::new(Recorder::default());
    let clock = Arc::new(Clock::default());
    let maintenance = MaintenancePass::new(
        recorder.clone(),
        recorder.clone(),
        None,
        vec!["tenant-a".into(), "tenant-b".into()],
        MaintenanceIntervals {
            jobs_seconds: Some(60.0),
            purge_seconds: Some(100.0),
            ..MaintenanceIntervals::default()
        },
        clock.clone(),
        Arc::new(SystemUtcClock),
    )
    .unwrap();

    maintenance.run_due().await;
    assert_eq!(
        recorder.take(),
        [
            "purge:tenant-a",
            "purge:tenant-b",
            "jobs:tenant-a:60",
            "jobs:tenant-b:60",
        ]
    );
    *clock.0.lock().unwrap() = 59.0;
    maintenance.run_due().await;
    assert!(recorder.take().is_empty());
    *clock.0.lock().unwrap() = 60.0;
    maintenance.run_due().await;
    assert_eq!(recorder.take(), ["jobs:tenant-a:60", "jobs:tenant-b:60"]);
}

#[tokio::test]
async fn missing_knowledge_is_projected_without_any_configured_pass() {
    let recorder = Arc::new(Recorder::default());
    let clock = Arc::new(Clock::default());
    let maintenance = MaintenancePass::new(
        recorder.clone(),
        recorder.clone(),
        None,
        vec!["tenant-a".into(), "tenant-b".into()],
        MaintenanceIntervals::default(),
        clock.clone(),
        Arc::new(SystemUtcClock),
    )
    .unwrap();

    maintenance.run_due().await;
    assert_eq!(
        *recorder.knowledge.lock().unwrap(),
        ["tenant-a", "tenant-b"]
    );
    *clock.0.lock().unwrap() = 3599.0;
    maintenance.run_due().await;
    assert_eq!(recorder.knowledge.lock().unwrap().len(), 2);
    *clock.0.lock().unwrap() = 3600.0;
    maintenance.run_due().await;
    assert_eq!(recorder.knowledge.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn api_usage_is_purged_after_seven_days_unless_the_environment_overrides_it() {
    let name = "DATAVIZ_MAINTENANCE_API_USAGE_SECONDS";
    for (variables, seconds) in [(vec![TENANTS], 604_800), (vec![TENANTS, (name, "60")], 60)] {
        let recorder = Arc::new(Recorder::default());
        let clock = Arc::new(Clock::default());
        let settings = settings(&variables).unwrap();
        let maintenance = MaintenancePass::new(
            recorder.clone(),
            recorder.clone(),
            None,
            settings.tenants.unwrap(),
            settings.maintenance,
            clock.clone(),
            Arc::new(SystemUtcClock),
        )
        .unwrap();
        let expected = [format!("api_usage:tenant-a:{seconds}")];

        maintenance.run_due().await;
        assert_eq!(recorder.take(), expected);
        *clock.0.lock().unwrap() = f64::from(seconds - 1);
        maintenance.run_due().await;
        assert!(recorder.take().is_empty());
        *clock.0.lock().unwrap() = f64::from(seconds);
        maintenance.run_due().await;
        assert_eq!(recorder.take(), expected);
    }
}

#[tokio::test]
async fn gc_maintenance_runs_abandoned_upload_and_staging_cleanup_per_tenant() {
    let recorder = Arc::new(Recorder::default());
    let clock = Arc::new(Clock::default());
    let maintenance = MaintenancePass::new(
        recorder.clone(),
        recorder.clone(),
        None,
        vec!["tenant-a".into(), "tenant-b".into()],
        MaintenanceIntervals {
            gc_seconds: Some(30.0),
            ..MaintenanceIntervals::default()
        },
        clock.clone(),
        Arc::new(SystemUtcClock),
    )
    .unwrap();

    maintenance.run_due().await;
    assert_eq!(
        recorder.take(),
        [
            "gc:tenant-a",
            "uploads_gc:tenant-a",
            "gc:tenant-b",
            "uploads_gc:tenant-b",
            "staging_gc",
        ]
    );
    *clock.0.lock().unwrap() = 29.0;
    maintenance.run_due().await;
    assert!(recorder.take().is_empty());
    *clock.0.lock().unwrap() = 30.0;
    maintenance.run_due().await;
    assert_eq!(
        recorder.take(),
        [
            "gc:tenant-a",
            "uploads_gc:tenant-a",
            "gc:tenant-b",
            "uploads_gc:tenant-b",
            "staging_gc",
        ]
    );
}
