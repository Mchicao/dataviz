use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::canonical::{canonical_json, canonical_sha256, is_sha256, sha256_hex};
use crate::store::PostgresStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetPhysicalField {
    pub name: String,
    pub physical_type: String,
    pub nullable: bool,
    #[serde(default)]
    pub precision: Option<i64>,
    #[serde(default)]
    pub scale: Option<i64>,
    #[serde(default)]
    pub time_unit: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetFileReference {
    pub reference: String,
    pub sha256: String,
    pub bytes: i64,
    pub rows: i64,
}

fn one() -> i64 {
    1
}

fn parquet() -> String {
    "parquet".to_owned()
}

fn zstd() -> String {
    "zstd".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetManifest {
    pub tenant_id: String,
    pub datasource: String,
    pub schema: Vec<DatasetPhysicalField>,
    pub logical_content_sha256: String,
    pub files: Vec<DatasetFileReference>,
    pub total_rows: i64,
    pub provenance_references: Vec<String>,
    #[serde(default = "one")]
    pub format_version: i64,
    #[serde(default = "one")]
    pub encoding_version: i64,
    #[serde(default = "one")]
    pub canonicalization_version: i64,
    #[serde(default = "parquet")]
    pub format: String,
    #[serde(default = "zstd")]
    pub codec: String,
}

impl DatasetPhysicalField {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.is_empty()
            || !matches!(
                self.physical_type.as_str(),
                "boolean" | "int64" | "float64" | "decimal" | "string" | "date" | "timestamp"
            )
        {
            return Err("Invalid physical field");
        }
        if self.physical_type == "decimal" {
            let valid = matches!(
                (self.precision, self.scale),
                (Some(precision), Some(scale))
                    if (1..=38).contains(&precision) && (0..=precision).contains(&scale)
            );
            if !valid {
                return Err("Invalid decimal precision/scale");
            }
        } else if self.precision.is_some() || self.scale.is_some() {
            return Err("Only decimal fields declare precision/scale");
        }
        if self.physical_type == "timestamp" {
            if !matches!(self.time_unit.as_deref(), Some("us" | "ns"))
                || !matches!(self.timezone.as_deref(), None | Some("UTC"))
            {
                return Err("Invalid timestamp semantics");
            }
        } else if self.time_unit.is_some() || self.timezone.is_some() {
            return Err("Only timestamps declare time unit/timezone");
        }
        Ok(())
    }
}

impl DatasetManifest {
    pub fn from_value(raw: &Value) -> ServiceResult<Self> {
        let manifest: Self = serde_json::from_value(raw.clone())
            .map_err(|_| ServiceError::bad_request("Invalid dataset manifest schema/files"))?;
        manifest.validate().map_err(ServiceError::bad_request)?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        for field in &self.schema {
            field.validate()?;
        }
        for file in &self.files {
            if !is_sha256(&file.sha256) {
                return Err("Expected lowercase SHA-256");
            }
            if file.reference.is_empty() || file.bytes <= 0 || file.rows < 0 {
                return Err("Invalid dataset file reference");
            }
        }
        if self.provenance_references.iter().any(String::is_empty) {
            return Err("Empty provenance reference");
        }
        if !is_sha256(&self.logical_content_sha256) {
            return Err("Expected lowercase SHA-256");
        }
        if [
            self.format_version,
            self.encoding_version,
            self.canonicalization_version,
        ] != [1, 1, 1]
            || self.format != "parquet"
            || !matches!(self.codec.as_str(), "zstd" | "snappy" | "uncompressed")
        {
            return Err("Unsupported dataset manifest version/encoding");
        }
        if self.tenant_id.is_empty()
            || self.datasource.is_empty()
            || self.schema.is_empty()
            || self.files.is_empty()
        {
            return Err("Dataset manifest identity/schema/files required");
        }
        let names: HashSet<&str> = self
            .schema
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        if names.len() != self.schema.len() {
            return Err("Duplicate physical field");
        }
        let rows = self
            .files
            .iter()
            .try_fold(0i64, |total, file| total.checked_add(file.rows));
        if self.total_rows < 0 || rows != Some(self.total_rows) {
            return Err("Dataset manifest row count mismatch");
        }
        Ok(())
    }

    pub fn to_value(&self) -> ServiceResult<Value> {
        serde_json::to_value(self).map_err(ServiceError::internal)
    }

    pub fn sha256(&self) -> ServiceResult<String> {
        canonical_sha256(&self.to_value()?)
    }
}

#[derive(Debug, Clone)]
pub struct PreparedSnapshot {
    pub manifest: DatasetManifest,
    pub manifest_sha256: String,
    pub manifest_key: String,
    pub dataset_name: String,
}

pub type PreparedSnapshots = BTreeMap<String, PreparedSnapshot>;

#[derive(Debug, Clone, Default)]
pub struct SnapshotScan {
    pub candidates: BTreeMap<String, DateTime<Utc>>,
    pub observed: BTreeMap<(String, DateTime<Utc>), BTreeSet<String>>,
}

#[async_trait]
pub trait BeforeDelete: Send + Sync {
    async fn before_delete(&self) -> ServiceResult<()>;
}

#[async_trait]
pub trait DatasetSnapshotStorage: Send + Sync {
    async fn prepare(
        &self,
        tenant_id: &str,
        datasource: &str,
        dataset: &Value,
    ) -> ServiceResult<PreparedSnapshot>;

    async fn load(
        &self,
        tenant_id: &str,
        manifest: &DatasetManifest,
        dataset_name: &str,
        manifest_sha256: &str,
    ) -> ServiceResult<Value>;

    async fn normalize_dataset(&self, datasource: &str, dataset: &Value) -> ServiceResult<Value>;

    async fn assert_publication_unfenced(&self, tenant_id: &str) -> ServiceResult<()>;

    async fn scan_unreachable(
        &self,
        tenant_id: &str,
        reachable: &BTreeSet<String>,
        cutoff: DateTime<Utc>,
    ) -> ServiceResult<SnapshotScan>;

    async fn begin_collection(&self, tenant_id: &str) -> ServiceResult<String>;

    async fn collect_unreachable(
        &self,
        tenant_id: &str,
        reachable: &BTreeSet<String>,
        cutoff: DateTime<Utc>,
        fence: &str,
        before_delete: &dyn BeforeDelete,
        scan: Option<&SnapshotScan>,
    ) -> ServiceResult<i64>;

    async fn finish_collection(&self, tenant_id: &str, owner: &str) -> ServiceResult<()>;

    async fn abort_collection(&self, tenant_id: &str, owner: &str);
}

#[async_trait]
pub trait TenantCache: Send + Sync {
    async fn evict_tenant(&self, tenant_id: &str) -> ServiceResult<()>;

    async fn close(&self) {}
}

#[async_trait]
pub trait RuntimeResults: Send + Sync {
    async fn materialize_runtime_results(
        &self,
        render_plan: &Value,
        semantic_model: &Value,
        datasets: &Value,
    ) -> ServiceResult<Value>;
}

pub fn snapshot_prefix(tenant_id: &str) -> ServiceResult<String> {
    let valid = (1..=128).contains(&tenant_id.len())
        && tenant_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if valid {
        Ok(format!("tenants/{tenant_id}/datasets"))
    } else {
        Err(ServiceError::bad_request("Invalid dataset tenant"))
    }
}

pub fn snapshot_binding_digest(prepared: &PreparedSnapshots) -> ServiceResult<String> {
    let identity: Vec<Value> = prepared
        .iter()
        .map(|(name, item)| json!([name, item.manifest_sha256, item.dataset_name]))
        .collect();
    canonical_sha256(&Value::Array(identity))
}

impl PostgresStore {
    pub(crate) fn storage(&self) -> Option<&Arc<dyn DatasetSnapshotStorage>> {
        self.snapshot_storage.as_ref()
    }

    pub(crate) async fn prepare_snapshots(
        &self,
        tenant_id: &str,
        datasets: Option<&Value>,
    ) -> ServiceResult<Option<PreparedSnapshots>> {
        let (Some(storage), Some(datasets)) = (self.storage(), datasets) else {
            return Ok(None);
        };
        let entries = datasets
            .as_object()
            .ok_or_else(|| ServiceError::bad_request("datasets materialization is invalid"))?;
        let mut prepared = PreparedSnapshots::new();
        for (name, dataset) in entries {
            prepared.insert(
                name.clone(),
                storage.prepare(tenant_id, name, dataset).await?,
            );
        }
        Ok(Some(prepared))
    }

    pub async fn inherit_dataset_bindings(
        &self,
        client: &Client,
        tenant_id: &str,
        source_id: &str,
        destination_id: &str,
    ) -> ServiceResult<()> {
        if self.storage().is_none() {
            return Ok(());
        }
        let source = client
            .query_opt(
                "SELECT dataset_binding_sha256,
                   COALESCE(datasets <> '{}'::jsonb, false) AS has_legacy_data
                   FROM versions WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &source_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", source_id))?;
        let binding: Option<String> = source.try_get("dataset_binding_sha256")?;
        let has_legacy_data: bool = source.try_get("has_legacy_data")?;
        if binding.is_none() && has_legacy_data {
            return Ok(());
        }
        client
            .execute(
                "INSERT INTO version_dataset_bindings
                   (tenant_id,version_id,datasource,manifest_sha256,dataset_name)
                   SELECT tenant_id,$1::text,datasource,manifest_sha256,dataset_name
                   FROM version_dataset_bindings WHERE tenant_id=$2 AND version_id=$3",
                &[&destination_id, &tenant_id, &source_id],
            )
            .await?;
        let digest = binding
            .filter(|digest| !digest.is_empty())
            .unwrap_or_else(|| sha256_hex(b"[]"));
        client
            .execute(
                "UPDATE versions SET dataset_binding_sha256=$1
                   WHERE tenant_id=$2 AND id=$3",
                &[&digest, &tenant_id, &destination_id],
            )
            .await?;
        Ok(())
    }

    pub async fn bind_prepared_snapshots(
        &self,
        client: &Client,
        tenant_id: &str,
        version_id: &str,
        prepared: &PreparedSnapshots,
    ) -> ServiceResult<()> {
        let digest = snapshot_binding_digest(prepared)?;
        let row = client
            .query_opt(
                "SELECT dataset_binding_sha256 FROM versions WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant_id, &version_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        if let Some(bound) = row.try_get::<_, Option<String>>(0)? {
            return if bound == digest {
                Ok(())
            } else {
                Err(ServiceError::idempotency_conflict(
                    "Version dataset bindings are write-once.",
                ))
            };
        }
        for (name, item) in prepared {
            let manifest = &item.manifest;
            if manifest.tenant_id != tenant_id || manifest.datasource != *name {
                return Err(ServiceError::bad_request(
                    "Snapshot binding identity mismatch",
                ));
            }
            let physical_bytes = manifest
                .files
                .iter()
                .try_fold(0i64, |total, file| total.checked_add(file.bytes))
                .ok_or_else(|| ServiceError::internal("snapshot byte count overflow"))?;
            client
                .execute(
                    "INSERT INTO dataset_snapshots
                       (tenant_id,manifest_sha256,manifest_key,manifest,logical_content_sha256,total_rows,physical_bytes)
                       VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING",
                    &[
                        &tenant_id,
                        &item.manifest_sha256,
                        &item.manifest_key,
                        &manifest.to_value()?,
                        &manifest.logical_content_sha256,
                        &manifest.total_rows,
                        &physical_bytes,
                    ],
                )
                .await?;
            client
                .execute(
                    "INSERT INTO version_dataset_bindings
                       (tenant_id,version_id,datasource,manifest_sha256,dataset_name)
                       VALUES ($1,$2,$3,$4,$5)",
                    &[
                        &tenant_id,
                        &version_id,
                        name,
                        &item.manifest_sha256,
                        &item.dataset_name,
                    ],
                )
                .await?;
        }
        client
            .execute(
                "UPDATE versions SET dataset_binding_sha256=$1 WHERE tenant_id=$2 AND id=$3",
                &[&digest, &tenant_id, &version_id],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn same_dataset_wire(left: Value, right: Value) -> ServiceResult<bool> {
        crate::ir::blocking(move || Ok(canonical_json(&left)? == canonical_json(&right)?)).await
    }
}

#[cfg(test)]
mod tests;
