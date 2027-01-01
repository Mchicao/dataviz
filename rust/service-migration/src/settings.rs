use std::fmt;
use std::path::{Path, PathBuf};

use dataviz_pycompat::{parse_float, strip};
use dataviz_service_core::read_secret;

use crate::worker::{DEFAULT_HEARTBEAT_SECONDS, DEFAULT_LEASE_SECONDS};
use crate::worker_loop::{DEFAULT_FALLBACK_SECONDS, DEFAULT_IDLE_SECONDS, MAX_FALLBACK_SECONDS};

const MAINTENANCE_API_USAGE: &str = "DATAVIZ_MAINTENANCE_API_USAGE_SECONDS";
const MAINTENANCE_GC: &str = "DATAVIZ_MAINTENANCE_GC_SECONDS";
const DEFAULT_API_USAGE_SECONDS: f64 = 604_800.0;

#[derive(Clone)]
pub struct WorkerSettings {
    pub database_url: String,
    pub s3_endpoint_url: String,
    pub s3_bucket: String,
    pub s3_access_key_id: String,
    pub s3_secret_access_key: String,
    pub s3_allow_http: bool,
    pub tenants: Option<Vec<String>>,
    pub maintenance: MaintenanceIntervals,
    pub idle_seconds: f64,
    pub lease_seconds: u32,
    pub heartbeat_seconds: u32,
    pub embedded_m_decoder_path: Option<PathBuf>,
    pub fallback_seconds: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MaintenanceIntervals {
    pub purge_seconds: Option<f64>,
    pub jobs_seconds: Option<f64>,
    pub proposals_seconds: Option<f64>,
    pub api_usage_seconds: Option<f64>,
    pub gc_seconds: Option<f64>,
}

impl fmt::Debug for WorkerSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerSettings")
            .field("tenants", &self.tenants)
            .field("maintenance", &self.maintenance)
            .field("idle_seconds", &self.idle_seconds)
            .field("fallback_seconds", &self.fallback_seconds)
            .field("lease_seconds", &self.lease_seconds)
            .field("heartbeat_seconds", &self.heartbeat_seconds)
            .finish_non_exhaustive()
    }
}

impl WorkerSettings {
    pub fn from_environment() -> Result<Self, String> {
        Self::from_lookup(&|name| std::env::var(name).ok(), &read_secret)
    }

    pub fn from_lookup(
        variable: &dyn Fn(&str) -> Option<String>,
        secret: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        let tenants = worker_tenants(&variable("DATAVIZ_WORKER_TENANTS").unwrap_or_default())?;
        let idle_seconds = match variable("DATAVIZ_WORKER_IDLE_SECONDS") {
            None => DEFAULT_IDLE_SECONDS,
            Some(raw) => parse_float(&raw)
                .ok_or_else(|| "DATAVIZ_WORKER_IDLE_SECONDS must be a number".to_owned())?,
        };
        if !(idle_seconds > 0.0 && idle_seconds <= 60.0) {
            return Err("DATAVIZ_WORKER_IDLE_SECONDS must be in (0, 60]".into());
        }
        let fallback_seconds = match variable("DATAVIZ_WORKER_FALLBACK_SECONDS") {
            None => DEFAULT_FALLBACK_SECONDS,
            Some(raw) => parse_float(&raw)
                .ok_or_else(|| "DATAVIZ_WORKER_FALLBACK_SECONDS must be a number".to_owned())?,
        };
        if !(1.0..=MAX_FALLBACK_SECONDS).contains(&fallback_seconds) {
            return Err(format!(
                "DATAVIZ_WORKER_FALLBACK_SECONDS must be in [1, {MAX_FALLBACK_SECONDS}]"
            ));
        }
        let interval = |name: &str| maintenance_interval(variable, name);
        let purge_seconds = interval("DATAVIZ_MAINTENANCE_PURGE_SECONDS")?;
        let jobs_seconds = interval("DATAVIZ_MAINTENANCE_JOBS_SECONDS")?;
        let proposals_seconds = interval("DATAVIZ_MAINTENANCE_PROPOSALS_SECONDS")?;
        let api_usage_seconds = match variable(MAINTENANCE_API_USAGE) {
            None => Some(DEFAULT_API_USAGE_SECONDS),
            Some(_) => interval(MAINTENANCE_API_USAGE)?,
        };
        let embedded_m_decoder_path = decoder_path(variable)?;
        Ok(Self {
            database_url: secret("DATAVIZ_DATABASE_URL")?,
            s3_endpoint_url: secret("DATAVIZ_S3_ENDPOINT_URL")?,
            s3_bucket: secret("DATAVIZ_S3_BUCKET")?,
            s3_access_key_id: secret("DATAVIZ_S3_ACCESS_KEY_ID")?,
            s3_secret_access_key: secret("DATAVIZ_S3_SECRET_ACCESS_KEY")?,
            s3_allow_http: variable("DATAVIZ_S3_ALLOW_HTTP")
                .is_some_and(|raw| raw.to_lowercase() == "true"),
            tenants,
            maintenance: MaintenanceIntervals {
                purge_seconds,
                jobs_seconds,
                proposals_seconds,
                api_usage_seconds,
                gc_seconds: interval(MAINTENANCE_GC)?,
            },
            idle_seconds,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            heartbeat_seconds: DEFAULT_HEARTBEAT_SECONDS,
            embedded_m_decoder_path,
            fallback_seconds,
        })
    }
}

pub fn worker_tenants(raw: &str) -> Result<Option<Vec<String>>, String> {
    if strip(raw) == "*" {
        return Ok(None);
    }
    let mut tenants: Vec<String> = Vec::new();
    for tenant in raw
        .split(',')
        .map(strip)
        .filter(|tenant| !tenant.is_empty())
    {
        if !tenants.iter().any(|known| known == tenant) {
            tenants.push(tenant.to_owned());
        }
    }
    if tenants.is_empty() || tenants.iter().any(|tenant| tenant == "*") {
        return Err(
            "DATAVIZ_WORKER_TENANTS must list tenant ids, or be * for every active tenant".into(),
        );
    }
    Ok(Some(tenants))
}

fn maintenance_interval(
    variable: &dyn Fn(&str) -> Option<String>,
    name: &str,
) -> Result<Option<f64>, String> {
    let raw = variable(name).unwrap_or_default();
    let raw = strip(&raw);
    if raw.is_empty() {
        return Ok(None);
    }
    let value = parse_float(raw).ok_or_else(|| format!("{name} must be a number"))?;
    if value < 1.0 {
        return Err(format!("{name} must be at least 1 second"));
    }
    if name == MAINTENANCE_GC && !value.is_finite() {
        return Err(format!("{name} must be finite"));
    }
    Ok(Some(value))
}

fn decoder_path(variable: &dyn Fn(&str) -> Option<String>) -> Result<Option<PathBuf>, String> {
    let name = "DATAVIZ_POWERBI_EMBEDDED_M_DECODER_PATH";
    let raw = variable(name).unwrap_or_default();
    let raw = strip(&raw);
    if raw.is_empty() {
        return Ok(None);
    }
    let path = Path::new(raw);
    if path.is_absolute() && path.is_file() {
        Ok(Some(path.to_owned()))
    } else {
        Err(format!("{name} must be an existing absolute file path"))
    }
}
