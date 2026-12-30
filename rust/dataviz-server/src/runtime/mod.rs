mod forecast;
mod http;
mod migration;
mod power_bi;
mod publication;
mod reads;
mod snapshots;
mod versions;

use async_trait::async_trait;
use dataviz_service_core::{Principal, ServiceError, ServiceResult, SharedObjects};
use dataviz_service_http as api;
use dataviz_service_migration as migration_api;
use dataviz_service_query as q;
use dataviz_service_store as st;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

pub use forecast::Forecast;

#[derive(Clone)]
pub struct Runtime {
    pub store: Arc<st::PostgresStore>,
    pub queries: Arc<q::QueryService>,
    pub executor: Arc<q::DuckDBQueryExecutor>,
    pub storage: Arc<q::DatasetSnapshotStorage>,
    bridge: Arc<Storage>,
    versions: Arc<versions::VersionCache>,
    recomputed: Arc<st::RecomputedResults>,
    issuer_scoped: Arc<std::sync::atomic::AtomicBool>,
}

struct Storage {
    storage: Arc<q::DatasetSnapshotStorage>,
    executor: Arc<q::DuckDBQueryExecutor>,
    pending: std::sync::Mutex<BTreeMap<String, q::ParquetDataset>>,
}

fn config<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    let error = || format!("Invalid {name}");
    match std::env::var(name) {
        Ok(v) => v.trim().parse().map_err(|_| error()),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(error()),
    }
}

pub fn staging_directory() -> Result<PathBuf, String> {
    config(
        "DATAVIZ_SNAPSHOT_STAGING_DIRECTORY",
        ".cache/dataset_snapshots".into(),
    )
}

pub(crate) fn snapshot_options(limits: &q::DuckDBLimits) -> Result<q::SnapshotOptions, String> {
    let mut options = q::SnapshotOptions {
        max_snapshot_bytes: config("DATAVIZ_SNAPSHOT_MAX_BYTES", 1 << 30)?,
        max_cache_bytes: config(
            "DATAVIZ_SNAPSHOT_CACHE_BYTES",
            (64 << 20).min(limits.session_cache_bytes / 8),
        )?,
        max_cache_entries: config("DATAVIZ_SNAPSHOT_CACHE_ENTRIES", 32)?,
        max_disk_cache_bytes: config("DATAVIZ_SNAPSHOT_DISK_CACHE_BYTES", 4 << 30)?,
        max_disk_cache_entries: config("DATAVIZ_SNAPSHOT_DISK_CACHE_ENTRIES", 1024)?,
        ..Default::default()
    };
    let group_rows = config("DATAVIZ_SNAPSHOT_ROW_GROUP_ROWS", 122880usize)?;
    let group_bytes = config("DATAVIZ_SNAPSHOT_ROW_GROUP_BYTES", 64usize << 20)?;
    if group_rows == 0 || group_bytes == 0 {
        return Err("Invalid snapshot row group limits".into());
    }
    options.limits.row_group_rows = Some(group_rows);
    options.limits.row_group_bytes = Some(group_bytes);
    options.limits.batch_rows = config("DATAVIZ_SNAPSHOT_BATCH_ROWS", 8192usize)?.min(group_rows);
    Ok(options)
}

pub async fn build_runtime(
    database_url: &str,
    objects: SharedObjects,
) -> Result<Arc<Runtime>, String> {
    let limits = q::DuckDBLimits::from_environment().map_err(|e| e.message)?;
    let options = q::SnapshotOptions {
        staging_directory: staging_directory()?,
        ..snapshot_options(&limits)?
    };
    let work = config("DATAVIZ_DUCKDB_WORK_DIR", ".cache/duckdb_workers".into())?;
    let storage =
        Arc::new(q::DatasetSnapshotStorage::new(objects.clone(), options).map_err(|e| e.message)?);
    let executor = Arc::new(q::DuckDBQueryExecutor::new(limits, work).map_err(|e| e.message)?);
    let bridge = Arc::new(Storage {
        storage: storage.clone(),
        executor: executor.clone(),
        pending: Default::default(),
    });
    let store = Arc::new(
        st::PostgresStore::new(
            database_url,
            st::StoreOptions {
                require_restricted_runtime_login: true,
                lifecycle: st::LifecycleSettings::from_env()?,
                image_storage: Some(objects),
                snapshot_storage: Some(bridge.clone()),
                tenant_cache: Some(bridge.clone()),
                runtime_results: Some(bridge.clone()),
                ..Default::default()
            },
        )
        .await?,
    );
    let versions = Arc::<versions::VersionCache>::default();
    let queries = Arc::new(
        q::QueryService::new(
            Arc::new(reads::Reads::new(store.clone(), versions.clone())),
            Some((*storage).clone()),
            executor.clone(),
            store.max_query_rows() as usize,
        )
        .map_err(|e| e.message)?,
    );
    Ok(Arc::new(Runtime {
        store,
        queries,
        executor,
        storage,
        bridge,
        versions,
        recomputed: Default::default(),
        issuer_scoped: Default::default(),
    }))
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ServiceError::internal)?
}

fn from_value<T: serde::de::DeserializeOwned>(value: Value) -> ServiceResult<T> {
    serde_json::from_value(value)
        .map_err(|_| st::runtime_materialization("Invalid runtime materialization."))
}

fn value<T: serde::Serialize>(v: T) -> ServiceResult<Value> {
    serde_json::to_value(v).map_err(ServiceError::internal)
}
