use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{MemoryObjects, ObjectBackend, ServiceError, ServiceResult, Version};
use dataviz_service_migration::dataset::{Datasets, MaterializedDataset};
use dataviz_service_migration::ports::SnapshotQuery;
use dataviz_service_query as q;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::AsyncReadExt;

use crate::runtime::snapshot_options;

const TENANT: &str = "pbix-local";
const VERSION: &str = "migration";
const MAX_QUERY_ROWS: usize = 1_000_000;
const PREPARE_DEADLINE_MS: u64 = 10 * 60 * 1000;
const MAX_SERVICES: usize = 32;

type Service = (Vec<String>, Arc<q::QueryService>);

pub(crate) fn job_tables(
    base: &q::DuckDBLimits,
    sources: &Datasets,
    request: Option<&SnapshotQuery<'_>>,
) -> ServiceResult<LocalTables> {
    let mut options = snapshot_options(base).map_err(ServiceError::bad_request)?;
    let mut limits = base.one_at_a_time();
    let work = if let Some(request) = request {
        options.max_snapshot_bytes = request.limits.max_snapshot_bytes;
        options.staging_directory = request.work_dir.join("snapshots");
        limits.deadline = Duration::try_from_secs_f64(request.limits.deadline_seconds)
            .map_err(ServiceError::internal)?;
        limits.max_result_rows =
            usize::try_from(request.limits.max_result_rows).map_err(ServiceError::internal)?;
        request.work_dir.to_owned()
    } else {
        options.max_disk_cache_entries = 0;
        if let Some(parent) = sources
            .values()
            .next()
            .and_then(|dataset| dataset.parquet_path.parent())
        {
            options.staging_directory = parent.join("query-staging");
        }
        options.staging_directory.join("queries")
    };
    LocalTables::new(
        Arc::new(q::DuckDBQueryExecutor::new(limits, work)?),
        options,
    )
}

pub(crate) struct LocalTables {
    files: Arc<LocalFiles>,
    storage: q::DatasetSnapshotStorage,
    executor: Arc<q::DuckDBQueryExecutor>,
    prepared: tokio::sync::Mutex<BTreeMap<String, q::PreparedSnapshot>>,
    services: Mutex<Vec<Service>>,
}

impl LocalTables {
    pub(crate) fn new(
        executor: Arc<q::DuckDBQueryExecutor>,
        mut options: q::SnapshotOptions,
    ) -> ServiceResult<Self> {
        options.limits.deadline_ms = PREPARE_DEADLINE_MS;
        let checked_for_links = cfg!(unix) && options.max_disk_cache_entries > 0;
        let files = Arc::new(LocalFiles {
            share_parquet: !checked_for_links,
            ..Default::default()
        });
        Ok(Self {
            storage: q::DatasetSnapshotStorage::new(files.clone(), options)?,
            files,
            executor,
            prepared: tokio::sync::Mutex::default(),
            services: Mutex::default(),
        })
    }

    async fn prepare(
        &self,
        name: &str,
        source: &MaterializedDataset,
    ) -> ServiceResult<q::PreparedSnapshot> {
        let mut prepared = self.prepared.lock().await;
        if let Some(snapshot) = prepared.get(name) {
            return Ok(snapshot.clone());
        }
        let started = std::time::Instant::now();
        let (files, path) = (self.files.clone(), source.parquet_path.clone());
        tokio::task::spawn_blocking(move || files.register(&path))
            .await
            .map_err(|_| ServiceError::internal("Local snapshot I/O failed"))??;
        let snapshot = self
            .storage
            .prepare_parquet(TENANT, name, to_parquet(source)?)
            .await?;
        tracing::info!(
            rows = source.row_count,
            columns = source.schema.len(),
            seconds = started.elapsed().as_secs(),
            "local_table_prepared"
        );
        prepared.insert(name.to_owned(), snapshot.clone());
        Ok(snapshot)
    }

    async fn service(
        &self,
        semantic: &Value,
        sources: &Datasets,
    ) -> ServiceResult<Arc<q::QueryService>> {
        let key: Vec<String> = sources.keys().cloned().collect();
        let known = |services: &[Service]| {
            services
                .iter()
                .find(|(names, _)| *names == key)
                .map(|(_, service)| service.clone())
        };
        if let Some(service) = known(&self.services.lock().unwrap_or_else(PoisonError::into_inner))
        {
            return Ok(service);
        }
        let mut snapshots = BTreeMap::new();
        for (name, source) in sources {
            snapshots.insert(name.clone(), self.prepare(name, source).await?);
        }
        let identity = Value::Array(
            snapshots
                .iter()
                .map(|(name, snapshot)| {
                    json!([name, snapshot.manifest_sha256, snapshot.dataset_name])
                })
                .collect(),
        );
        let hash = dataviz_service_store::canonical_sha256(&identity)?;
        let version = json!({
            "semantic_model": semantic,
            "runtime_revision": VERSION,
            "dataset_binding_sha256": hash,
        });
        let service = Arc::new(q::QueryService::new(
            Arc::new(LocalReads {
                version: Arc::new(q::LoadedVersion::new(version)),
                identity,
                snapshots,
            }),
            Some(self.storage.clone()),
            self.executor.clone(),
            MAX_QUERY_ROWS,
        )?);
        let mut services = self.services.lock().unwrap_or_else(PoisonError::into_inner);
        if services.len() >= MAX_SERVICES {
            services.remove(0);
        }
        services.push((key, service.clone()));
        Ok(service)
    }

    pub(crate) async fn query(
        &self,
        semantic: &Value,
        sources: &Datasets,
        query: &Value,
    ) -> ServiceResult<q::Dataset> {
        let query = serde_json::from_value(query.clone()).map_err(ServiceError::internal)?;
        self.service(semantic, sources)
            .await?
            .execute_query(TENANT, VERSION, query, None, None)
            .await
    }
}

#[derive(Default)]
struct LocalFiles {
    metadata: MemoryObjects,
    parquet: Mutex<BTreeMap<String, (PathBuf, u64)>>,
    share_parquet: bool,
}

impl LocalFiles {
    fn known(&self, key: &str) -> Option<(PathBuf, u64)> {
        self.parquet
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn register(&self, path: &Path) -> ServiceResult<()> {
        let (hash, size) = dataviz_service_migration::dataset::file_identity(path)?;
        let key = format!(
            "tenants/{TENANT}/datasets/blobs/sha256/{}/{hash}.parquet",
            &hash[..2]
        );
        self.parquet
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, (path.to_owned(), size));
        Ok(())
    }
}

#[async_trait]
impl ObjectBackend for LocalFiles {
    async fn put_if_absent(&self, k: &str, data: &[u8]) -> ServiceResult<bool> {
        self.metadata.put_if_absent(k, data).await
    }
    async fn get(&self, k: &str) -> ServiceResult<Vec<u8>> {
        self.metadata.get(k).await
    }
    async fn exists(&self, k: &str) -> ServiceResult<bool> {
        Ok(self.known(k).is_some() || self.metadata.exists(k).await?)
    }
    async fn delete(&self, _: &str) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
    async fn list(&self, _: &str) -> ServiceResult<Vec<String>> {
        Err(ServiceError::access_denied())
    }
    async fn list_uploaded(&self, _: &str) -> ServiceResult<BTreeMap<String, DateTime<Utc>>> {
        Err(ServiceError::access_denied())
    }
    async fn put_file_if_absent(&self, k: &str, _: &Path, size: u64) -> ServiceResult<bool> {
        if self.known(k).is_some_and(|(_, n)| n == size) {
            Ok(false)
        } else {
            Err(dataviz_service_store::runtime_materialization(
                "Local Parquet identity changed.",
            ))
        }
    }
    async fn download_to(&self, k: &str, dest: &Path, cap: u64) -> ServiceResult<u64> {
        let Some((path, size)) = self.known(k) else {
            return self.metadata.download_to(k, dest, cap).await;
        };
        if size > cap {
            return Err(ServiceError::bad_request("Object exceeds download budget"));
        }
        if self.share_parquet
            && dest.extension().is_some_and(|s| s == "parquet")
            && tokio::fs::hard_link(&path, dest).await.is_ok()
        {
            return Ok(size);
        }
        let mut source = tokio::fs::File::open(path)
            .await
            .map_err(|_| ServiceError::internal("Local snapshot I/O failed"))?
            .take(size);
        let mut out = tokio::fs::File::create_new(dest)
            .await
            .map_err(|_| ServiceError::internal("Local snapshot I/O failed"))?;
        tokio::io::copy(&mut source, &mut out)
            .await
            .map_err(|_| ServiceError::internal("Local snapshot I/O failed"))
    }
    async fn ready(&self) -> bool {
        true
    }
}

struct LocalReads {
    version: Arc<q::LoadedVersion>,
    identity: Value,
    snapshots: BTreeMap<String, q::PreparedSnapshot>,
}

#[async_trait]
impl q::QueryReads for LocalReads {
    async fn lifecycle_lease(&self, t: &str) -> ServiceResult<Box<dyn Send + Sync>> {
        if t != TENANT {
            return Err(ServiceError::access_denied());
        }
        Ok(Box::new(()))
    }
    async fn version_state(&self, t: &str, _: &str, v: &str) -> ServiceResult<q::VersionState> {
        Ok(q::VersionState {
            revision: self.runtime_revision(t, v).await?,
            readable: false,
        })
    }
    async fn query_version_row(
        &self,
        t: &str,
        v: &str,
        _: Option<&str>,
    ) -> ServiceResult<Arc<q::LoadedVersion>> {
        if t != TENANT || v != VERSION {
            return Err(ServiceError::access_denied());
        }
        Ok(self.version.clone())
    }
    async fn snapshot_query_metadata(
        &self,
        t: &str,
        v: &str,
        name: &str,
        _: Option<&str>,
    ) -> ServiceResult<Option<q::SnapshotBinding>> {
        let loaded = self.query_version_row(t, v, None).await?;
        let Some(s) = self.snapshots.get(name) else {
            return Ok(None);
        };
        Ok(Some(q::SnapshotBinding {
            runtime_revision: VERSION.into(),
            checksum: None,
            dataset_binding_sha256: loaded.row["dataset_binding_sha256"]
                .as_str()
                .map(str::to_owned),
            binding_identity: self.identity.clone(),
            snapshot: Some(q::BoundSnapshot {
                manifest: serde_json::to_value(&s.manifest).map_err(ServiceError::internal)?,
                manifest_sha256: s.manifest_sha256.clone(),
                dataset_name: s.dataset_name.clone(),
            }),
        }))
    }
    async fn snapshot_query_metadata_batch(
        &self,
        t: &str,
        v: &str,
        names: &[String],
        _: Option<&str>,
    ) -> ServiceResult<Vec<ServiceResult<Option<q::SnapshotBinding>>>> {
        let mut found = Vec::with_capacity(names.len());
        for name in names {
            found.push(self.snapshot_query_metadata(t, v, name, None).await);
        }
        Ok(found)
    }
    async fn query_dataset(&self, _: &str, _: &str, _: &str, _: usize) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn get_version(&self, _: &str, _: &str) -> ServiceResult<Version> {
        Err(ServiceError::access_denied())
    }
    async fn authorization_grants(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> ServiceResult<BTreeSet<String>> {
        Err(ServiceError::access_denied())
    }
    async fn runtime_revision(&self, t: &str, v: &str) -> ServiceResult<Option<String>> {
        Ok((t == TENANT && v == VERSION).then(|| VERSION.into()))
    }
}

pub(crate) fn to_parquet(source: &MaterializedDataset) -> ServiceResult<q::ParquetDataset> {
    let schema = source
        .schema
        .iter()
        .map(|col| {
            let mut field = q::PhysicalField {
                name: col.name.clone(),
                nullable: col.nullable,
                physical_type: q::PhysicalType::String,
                precision: None,
                scale: None,
                time_unit: None,
                timezone: None,
            };
            field.physical_type = match col.data_type.as_str() {
                "boolean" => q::PhysicalType::Boolean,
                "int64" => q::PhysicalType::Int64,
                "float64" => q::PhysicalType::Float64,
                "date" => q::PhysicalType::Date,
                "string" => q::PhysicalType::String,
                "timestamp" | "datetime" | "timestamp[us]" | "timestamp[ns]"
                | "timestamptz(UTC)" => {
                    field.time_unit = Some(if col.data_type == "timestamp[ns]" {
                        q::TimestampUnit::Ns
                    } else {
                        q::TimestampUnit::Us
                    });
                    if col.data_type == "timestamptz(UTC)" {
                        field.timezone = Some("UTC".into());
                    }
                    q::PhysicalType::Timestamp
                }
                s if s.starts_with("decimal(") && s.ends_with(')') => {
                    let (precision, scale) = s[8..s.len() - 1]
                        .split_once(',')
                        .ok_or_else(|| ServiceError::internal("Invalid decimal field"))?;
                    field.precision = precision.trim().parse().ok();
                    field.scale = scale.trim().parse().ok();
                    q::PhysicalType::Decimal
                }
                _ => return Err(ServiceError::internal("Invalid physical field")),
            };
            Ok(field)
        })
        .collect::<ServiceResult<_>>()?;
    Ok(q::ParquetDataset {
        name: source.name.clone(),
        parquet_path: source.parquet_path.clone(),
        schema,
        row_count: source.row_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{ArrayRef, Int64Array, RecordBatch};
    use dataviz_service_migration::dataset::DatasetColumn;

    #[tokio::test]
    async fn a_cached_local_table_can_be_queried_again() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let parquet_path = dir.path().join("table.parquet");
        let batch = RecordBatch::try_from_iter_with_nullable([(
            "n",
            Arc::new(Int64Array::from(vec![1, 2, 3])) as ArrayRef,
            true,
        )])?;
        let mut writer = parquet::arrow::ArrowWriter::try_new(
            std::fs::File::create(&parquet_path)?,
            batch.schema(),
            None,
        )?;
        writer.write(&batch)?;
        writer.close()?;
        let source = MaterializedDataset {
            name: "table".into(),
            parquet_path,
            schema: vec![DatasetColumn {
                name: "n".into(),
                data_type: "int64".into(),
                nullable: true,
            }],
            row_count: 3,
            aliases: BTreeMap::new(),
            omitted_columns: Vec::new(),
        };
        for max_disk_cache_entries in [0, 1024] {
            let staging_directory = dir.path().join(format!("staging-{max_disk_cache_entries}"));
            let tables = LocalTables::new(
                Arc::new(q::DuckDBQueryExecutor::new(
                    q::DuckDBLimits::default(),
                    dir.path().join("queries"),
                )?),
                q::SnapshotOptions {
                    staging_directory,
                    max_disk_cache_entries,
                    ..Default::default()
                },
            )?;
            let snapshot = tables.prepare("table", &source).await?;
            for _ in 0..2 {
                tables
                    .storage
                    .stage(TENANT, &snapshot.manifest, &snapshot.manifest_sha256, true)
                    .await?;
            }
        }
        Ok(())
    }
}
