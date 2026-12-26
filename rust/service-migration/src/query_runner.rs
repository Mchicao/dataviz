use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::dataset::{Datasets, MaterializedDataset, file_identity};
use crate::ports::{
    LocalManifest, LocalQueryExecutor, LocalSnapshot, LookupPlan, ManifestField, ManifestFile,
    QueryLimits, QueryRows, QueryRunner, RuntimeFailure, SessionCache, SnapshotQuery,
    SnapshotQueryFailure,
};
use crate::pyjson::{CANONICAL_JSON, python_repr, sorted_json};

const TENANT_ID: &str = "pbix-local";
const MAX_FALLBACK_ROWS: usize = 1_000_000;
const MIN_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub struct ParquetQueryRunner {
    executor: Arc<dyn LocalQueryExecutor>,
    semantic_model: Value,
    datasets: Datasets,
    snapshots: BTreeMap<String, LocalSnapshot>,
    limits: QueryLimits,
    work_dir: PathBuf,
    sessions: SessionCache,
}

impl ParquetQueryRunner {
    pub fn new(
        executor: Arc<dyn LocalQueryExecutor>,
        semantic_model: Value,
        datasets: Datasets,
        work_dir: PathBuf,
    ) -> ServiceResult<Self> {
        let mut snapshots = BTreeMap::new();
        let mut max_snapshot_bytes = MIN_SNAPSHOT_BYTES;
        for (name, dataset) in &datasets {
            let snapshot = local_snapshot(name, dataset)?;
            max_snapshot_bytes = snapshot
                .manifest
                .files
                .iter()
                .map(|file| file.bytes)
                .fold(max_snapshot_bytes, u64::max);
            snapshots.insert(name.clone(), snapshot);
        }
        Ok(Self {
            executor,
            semantic_model,
            datasets,
            snapshots,
            limits: QueryLimits {
                deadline_seconds: 60.0,
                max_result_rows: 50_000,
                max_snapshot_bytes,
            },
            work_dir,
            sessions: SessionCache::default(),
        })
    }

    fn snapshot_query<'a>(&'a self, query: &'a Value) -> SnapshotQuery<'a> {
        SnapshotQuery {
            sessions: &self.sessions,
            semantic_model: &self.semantic_model,
            query,
            limits: &self.limits,
            work_dir: &self.work_dir,
        }
    }

    async fn run_relationships(
        &self,
        query: &Value,
        lookup: &LookupPlan,
    ) -> Result<QueryRows, RuntimeFailure> {
        let mut rows = 0_usize;
        let mut sources = BTreeMap::new();
        for entity in &lookup.entities {
            let (Some(dataset), Some(snapshot)) =
                (self.datasets.get(entity), self.snapshots.get(entity))
            else {
                continue;
            };
            rows = rows.saturating_add(dataset.row_count);
            sources.insert(entity.clone(), snapshot.clone());
        }
        match self
            .executor
            .execute_relationships(lookup, &sources, self.snapshot_query(query))
            .await
        {
            Ok(result) => return Ok(result),
            Err(SnapshotQueryFailure::Unsupported) if lookup.contextual => {
                return Err(ServiceError::internal("contextual query is not supported").into());
            }
            Err(SnapshotQueryFailure::Unsupported) => {}
            Err(failure) => return Err(execution_failure(failure)),
        }
        if rows > MAX_FALLBACK_ROWS {
            return Err(RuntimeFailure::Runtime(
                "Relationship query outside DuckDB subset exceeds row fallback limit.".into(),
            ));
        }
        self.executor
            .execute_lookup_rows(&self.semantic_model, lookup, &self.datasets)
            .await
    }
}

#[async_trait]
impl QueryRunner for ParquetQueryRunner {
    async fn run_query(&self, query: &Value) -> Result<QueryRows, RuntimeFailure> {
        let name = query["from_datasource"].as_str().unwrap_or_default();
        let (Some(dataset), Some(snapshot)) = (self.datasets.get(name), self.snapshots.get(name))
        else {
            return Err(RuntimeFailure::Runtime(format!(
                "Datasource {} is not materialized",
                python_repr(name)
            )));
        };
        if let Some(lookup) = self
            .executor
            .plan_lookups(&self.semantic_model, query)
            .await?
        {
            return self.run_relationships(query, &lookup).await;
        }
        match self
            .executor
            .execute_snapshot(snapshot, self.snapshot_query(query))
            .await
        {
            Ok(result) => return Ok(result),
            Err(SnapshotQueryFailure::Unsupported) => {}
            Err(failure) => return Err(execution_failure(failure)),
        }
        if dataset.row_count > MAX_FALLBACK_ROWS {
            return Err(RuntimeFailure::Runtime(
                "Query outside DuckDB subset exceeds row fallback limit.".into(),
            ));
        }
        self.executor
            .execute_rows(&self.semantic_model, query, dataset)
            .await
    }
}

fn execution_failure(failure: SnapshotQueryFailure) -> RuntimeFailure {
    match failure {
        SnapshotQueryFailure::Unsupported => {
            RuntimeFailure::Runtime("The query is not supported.".into())
        }
        SnapshotQueryFailure::Execution(message) => RuntimeFailure::Runtime(message),
        SnapshotQueryFailure::Runtime(failure) => failure,
    }
}

const PHYSICAL_TYPES: [&str; 5] = ["boolean", "int64", "float64", "string", "date"];

fn local_snapshot(name: &str, dataset: &MaterializedDataset) -> ServiceResult<LocalSnapshot> {
    let schema = dataset
        .schema
        .iter()
        .map(|column| {
            let physical_type = PHYSICAL_TYPES
                .into_iter()
                .find(|kind| *kind == column.data_type)
                .ok_or_else(|| ServiceError::internal("Invalid physical field"))?;
            Ok(ManifestField {
                name: column.name.clone(),
                physical_type,
                nullable: true,
                precision: None,
                scale: None,
                time_unit: None,
                timezone: None,
            })
        })
        .collect::<ServiceResult<Vec<_>>>()?;
    let (sha256, bytes) = file_identity(&dataset.parquet_path)?;
    let rows = dataset.row_count as u64;
    let prefix = sha256
        .get(..2)
        .ok_or_else(|| ServiceError::internal("Expected lowercase SHA-256"))?;
    let manifest = LocalManifest {
        tenant_id: TENANT_ID,
        datasource: name.to_owned(),
        schema,
        logical_content_sha256: sha256.clone(),
        files: [ManifestFile {
            reference: format!(
                "tenants/{TENANT_ID}/datasets/blobs/sha256/{prefix}/{sha256}.parquet"
            ),
            sha256: sha256.clone(),
            bytes,
            rows,
        }],
        total_rows: rows,
        provenance_references: [],
        format_version: 1,
        encoding_version: 1,
        canonicalization_version: 1,
        format: "parquet",
        codec: "zstd",
    };
    let canonical = sorted_json(
        &serde_json::to_value(&manifest).map_err(ServiceError::internal)?,
        CANONICAL_JSON,
    )?;
    Ok(LocalSnapshot {
        manifest,
        manifest_sha256: hex::encode(Sha256::digest(canonical.as_bytes())),
        parquet_path: dataset.parquet_path.clone(),
    })
}
