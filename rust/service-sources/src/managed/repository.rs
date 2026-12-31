use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Database, ServiceError, ServiceResult, TenantTransaction, Version};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ingest::csv::{MAX_IMPORT_ROWS, read_csv_batches, validate_schema};
use crate::ingest::model_csv::{ModelTable, model_tables, read_model_csv};
use crate::managed::integer;
use crate::managed::traits::{
    ImportFinalizer, LifecycleLease, NoopLifecycleLease, SnapshotStorage, SourceDirectory,
    SourceFreshness, UnrecordedFreshness, VersionRuntimeAdapter,
};
use crate::postgres::compile::PostgresSourceProfile;
use crate::types::{
    AuthorizeGuard, CancelGuard, DatasetManifest, PhysicalField, PreparedSnapshot, TypedTable,
    binding_digest, canonical_frames_digest, canonical_json_bytes, draft_version_id, is_pgsrc_id,
    is_valid_source_name, runtime_materialization_error, sha256_hex, validate_sha256,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDescriptor {
    pub id: String,
    pub name: String,
    pub row_count: u64,
    pub schema: Vec<PhysicalField>,
    pub refresh_modes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceState {
    pub base_version: i64,
    pub base_checksum: String,
    pub sources: Vec<SourceDescriptor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_tables: Vec<ModelTable>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub version: Version,
    pub replayed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_rows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_rows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_content_sha256: Option<String>,
    #[serde(skip)]
    pub checked_at: DateTime<Utc>,
}

struct Committed {
    version: Version,
    replayed: bool,
    checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceKind {
    CsvCreate,
    CsvReimport,
    PostgresImport,
    PostgresRefresh,
}

impl ImportSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CsvCreate => "csv_create_v1",
            Self::CsvReimport => "csv_reimport_v1",
            Self::PostgresImport => "postgres_import_v1",
            Self::PostgresRefresh => "postgres_refresh_v1",
        }
    }
}

pub struct CsvReimportParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub datasource: &'a str,
    pub body: &'a [u8],
    pub principal_id: &'a str,
    pub base_version: i64,
    pub base_checksum: &'a str,
    pub idempotency_key: &'a str,
    pub authorize: Arc<dyn AuthorizeGuard>,
}

pub struct CsvCreateParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub datasource: &'a str,
    pub body: &'a [u8],
    pub raw_schema: &'a Value,
    pub principal_id: &'a str,
    pub base_version: i64,
    pub base_checksum: &'a str,
    pub idempotency_key: &'a str,
    pub authorize: Arc<dyn AuthorizeGuard>,
}

pub struct CsvCommitParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub datasource: &'a str,
    pub body: &'a [u8],
    pub principal_id: &'a str,
    pub base_version: i64,
    pub base_checksum: &'a str,
    pub idempotency_key: &'a str,
    pub authorize: Arc<dyn AuthorizeGuard>,
    pub create_schema: Option<Vec<PhysicalField>>,
    pub retyped: Vec<PhysicalField>,
    pub preparation: Option<Value>,
    pub input_sha256: Option<&'a str>,
}

pub struct PostgresImportParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub directory: Arc<dyn SourceDirectory>,
    pub profile_id: &'a str,
    pub mode: &'a str,
    pub principal_id: &'a str,
    pub base_version: i64,
    pub base_checksum: &'a str,
    pub idempotency_key: &'a str,
    pub authorize: Arc<dyn AuthorizeGuard>,
    pub cancel: Arc<dyn CancelGuard>,
    pub finalizer: Option<Arc<dyn ImportFinalizer>>,
}

pub struct ImportRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub datasource: String,
    pub principal_id: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub idempotency_key: String,
    pub authorize: Arc<dyn AuthorizeGuard>,
    pub request_identity: Value,
    pub create_schema: Option<Vec<PhysicalField>>,
    pub retyped: Vec<PhysicalField>,
    pub preparation: Option<Value>,
    pub finalizer: Option<Arc<dyn ImportFinalizer>>,
    pub scheduled: bool,
}

impl ImportRequest {
    pub fn request_sha256(&self) -> ServiceResult<String> {
        compute_request_sha256(self)
    }
}

struct CheckedProfileAuthorizeGuard {
    inner: Arc<dyn AuthorizeGuard>,
    directory: Arc<dyn SourceDirectory>,
    expected_profile: PostgresSourceProfile,
    tenant_id: String,
    project_id: String,
    principal_id: String,
    profile_id: String,
    cancel: Arc<dyn CancelGuard>,
}

#[async_trait]
impl AuthorizeGuard for CheckedProfileAuthorizeGuard {
    async fn authorize(&self) -> ServiceResult<()> {
        self.inner.authorize().await?;
        let current = self.directory.resolve(
            &self.tenant_id,
            &self.project_id,
            &self.principal_id,
            &self.profile_id,
        )?;
        if current != self.expected_profile {
            return Err(ServiceError::new(
                "Configured source changed during import; retry with current configuration.",
                403,
                "ACCESS_DENIED",
            ));
        }
        if self.cancel.is_cancelled().await {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        }
        Ok(())
    }
}

pub struct ManagedSourcesService {
    db: Database,
    snapshots: Arc<dyn SnapshotStorage>,
    runtime: Arc<dyn VersionRuntimeAdapter>,
    lifecycle: Arc<dyn LifecycleLease>,
    freshness: Arc<dyn SourceFreshness>,
    max_query_rows: usize,
    has_duckdb_executor: bool,
}

impl ManagedSourcesService {
    pub fn new(
        db: Database,
        snapshots: Arc<dyn SnapshotStorage>,
        runtime: Arc<dyn VersionRuntimeAdapter>,
    ) -> Self {
        Self {
            db,
            snapshots,
            runtime,
            lifecycle: Arc::new(NoopLifecycleLease),
            freshness: Arc::new(UnrecordedFreshness),
            max_query_rows: 10_000,
            has_duckdb_executor: false,
        }
    }

    pub fn with_lifecycle(mut self, lifecycle: Arc<dyn LifecycleLease>) -> Self {
        self.lifecycle = lifecycle;
        self
    }

    pub fn with_freshness(mut self, freshness: Arc<dyn SourceFreshness>) -> Self {
        self.freshness = freshness;
        self
    }

    pub fn with_query_row_limit(
        mut self,
        max_query_rows: usize,
        has_duckdb_executor: bool,
    ) -> Self {
        self.max_query_rows = max_query_rows;
        self.has_duckdb_executor = has_duckdb_executor;
        self
    }

    pub async fn tabular_source_state(
        &self,
        tenant_id: &str,
        project_id: &str,
        creating_source: Option<&str>,
    ) -> ServiceResult<SourceState> {
        let tx = self.db.transaction(tenant_id).await?;
        let head = tx
            .query_opt(
                "SELECT id, version_number, checksum, semantic_model, presentation_ir, \
                 interaction_ir, dataset_binding_sha256, \
                 COALESCE(datasets <> '{}'::jsonb, false) AS has_legacy_data \
                 FROM versions WHERE tenant_id=$1::text AND project_id=$2::text \
                 ORDER BY version_number DESC LIMIT 1",
                &[&tenant_id, &project_id],
            )
            .await?;
        let Some(head) = head else {
            return Err(ServiceError::not_found("Project version", project_id));
        };
        let head_id: String = head.try_get("id").map_err(ServiceError::internal)?;
        let version_number: i64 = integer(&head, "version_number")?;
        let stored_checksum: String = head.try_get("checksum").map_err(ServiceError::internal)?;
        let semantic_model: Value = head
            .try_get("semantic_model")
            .map_err(ServiceError::internal)?;
        let presentation_ir: Value = head
            .try_get("presentation_ir")
            .map_err(ServiceError::internal)?;
        let interaction_ir: Value = head
            .try_get("interaction_ir")
            .map_err(ServiceError::internal)?;
        let stored_digest: Option<String> = head
            .try_get("dataset_binding_sha256")
            .map_err(ServiceError::internal)?;
        let has_legacy_data: bool = head
            .try_get("has_legacy_data")
            .map_err(ServiceError::internal)?;

        let rows = tx
            .query(
                "SELECT b.datasource, b.manifest_sha256, b.dataset_name, s.manifest \
                 FROM version_dataset_bindings b JOIN dataset_snapshots s \
                 ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256 \
                 WHERE b.tenant_id=$1::text AND b.version_id=$2::text \
                 ORDER BY b.datasource COLLATE \"C\"",
                &[&tenant_id, &head_id],
            )
            .await?;
        tx.commit().await?;

        let checksum = self.runtime.publication_version_checksum(
            &semantic_model,
            &presentation_ir,
            &interaction_ir,
        )?;
        if checksum != stored_checksum {
            return Err(runtime_materialization_error(
                "Canonical version checksum mismatch.",
            ));
        }

        let mut parsed_bindings = Vec::with_capacity(rows.len());
        for row in rows {
            let datasource: String = row.try_get("datasource").map_err(ServiceError::internal)?;
            let manifest_sha256: String = row
                .try_get("manifest_sha256")
                .map_err(ServiceError::internal)?;
            let dataset_name: String = row
                .try_get("dataset_name")
                .map_err(ServiceError::internal)?;
            let manifest_val: Value = row.try_get("manifest").map_err(ServiceError::internal)?;
            parsed_bindings.push((datasource, manifest_sha256, dataset_name, manifest_val));
        }

        if let Some(source_name) = creating_source {
            let target_folded = dataviz_pycompat::casefold(source_name);
            let exists_in_bindings = parsed_bindings
                .iter()
                .any(|(ds, _, _, _)| dataviz_pycompat::casefold(ds) == target_folded);
            if !exists_in_bindings {
                let entity_names = self.runtime.entity_names(&semantic_model)?;
                if entity_names
                    .iter()
                    .any(|name| dataviz_pycompat::casefold(name) == target_folded)
                {
                    return Err(ServiceError::idempotency_conflict("Entity already exists."));
                }
            }
        }

        let Some(expected_digest) = stored_digest else {
            let status = if has_legacy_data || !parsed_bindings.is_empty() {
                "requires_snapshot_backfill"
            } else {
                "ready"
            };
            return Ok(SourceState {
                base_version: version_number,
                base_checksum: checksum,
                sources: Vec::new(),
                model_tables: model_tables(&semantic_model),
                status: status.into(),
            });
        };

        let identity: Vec<(String, String, String)> = parsed_bindings
            .iter()
            .map(|(ds, sha, name, _)| (ds.clone(), sha.clone(), name.clone()))
            .collect();
        if binding_digest(&identity)? != expected_digest {
            return Err(runtime_materialization_error(
                "Version dataset binding digest mismatch.",
            ));
        }

        let mut sources = Vec::with_capacity(parsed_bindings.len());
        for (datasource, manifest_sha256, dataset_name, manifest_val) in parsed_bindings {
            let manifest: DatasetManifest = serde_json::from_value(manifest_val).map_err(|_| {
                runtime_materialization_error("Snapshot manifest identity mismatch.")
            })?;
            manifest.validate()?;
            if manifest.tenant_id != tenant_id
                || manifest.datasource != datasource
                || manifest.digest()? != manifest_sha256
            {
                return Err(runtime_materialization_error(
                    "Snapshot manifest identity mismatch.",
                ));
            }
            let refresh_modes = if is_pgsrc_id(&datasource) {
                Vec::new()
            } else {
                vec!["csv_reimport".into()]
            };
            sources.push(SourceDescriptor {
                id: datasource,
                name: dataset_name,
                row_count: manifest.total_rows,
                schema: manifest.schema,
                refresh_modes,
            });
        }
        Ok(SourceState {
            base_version: version_number,
            base_checksum: checksum,
            sources,
            model_tables: model_tables(&semantic_model),
            status: "ready".into(),
        })
    }

    pub async fn reimport_tabular_csv(
        &self,
        params: CsvReimportParams<'_>,
    ) -> ServiceResult<ImportResult> {
        self.commit_tabular_csv(CsvCommitParams {
            tenant_id: params.tenant_id,
            project_id: params.project_id,
            datasource: params.datasource,
            body: params.body,
            principal_id: params.principal_id,
            base_version: params.base_version,
            base_checksum: params.base_checksum,
            idempotency_key: params.idempotency_key,
            authorize: params.authorize,
            create_schema: None,
            retyped: Vec::new(),
            preparation: None,
            input_sha256: None,
        })
        .await
    }

    pub async fn create_tabular_csv(
        &self,
        params: CsvCreateParams<'_>,
    ) -> ServiceResult<ImportResult> {
        let schema = validate_schema(params.raw_schema)?;
        self.commit_tabular_csv(CsvCommitParams {
            tenant_id: params.tenant_id,
            project_id: params.project_id,
            datasource: params.datasource,
            body: params.body,
            principal_id: params.principal_id,
            base_version: params.base_version,
            base_checksum: params.base_checksum,
            idempotency_key: params.idempotency_key,
            authorize: params.authorize,
            create_schema: Some(schema),
            retyped: Vec::new(),
            preparation: None,
            input_sha256: None,
        })
        .await
    }

    pub async fn commit_tabular_csv(
        &self,
        params: CsvCommitParams<'_>,
    ) -> ServiceResult<ImportResult> {
        if is_pgsrc_id(params.datasource) {
            return Err(ServiceError::bad_request(
                "Configured source identities cannot be imported as CSV.",
            ));
        }
        let draft_id = draft_version_id(params.project_id, params.idempotency_key);
        let mut guard = self.lifecycle.acquire(params.tenant_id, &draft_id).await?;
        let mut identity = Map::new();
        identity.insert(
            "kind".into(),
            Value::String(
                if params.create_schema.is_some() {
                    ImportSourceKind::CsvCreate.as_str()
                } else {
                    ImportSourceKind::CsvReimport.as_str()
                }
                .into(),
            ),
        );
        identity.insert("body_sha256".into(), Value::String(sha256_hex(params.body)));
        if let Some(prep) = &params.preparation {
            identity.insert("preparation".into(), prep.clone());
            identity.insert(
                "input_sha256".into(),
                params
                    .input_sha256
                    .map_or(Value::Null, |v| Value::String(v.to_owned())),
            );
        }
        let body_owned = params.body.to_vec();
        let ds_owned = params.datasource.to_owned();
        let req = ImportRequest {
            tenant_id: params.tenant_id.to_owned(),
            project_id: params.project_id.to_owned(),
            datasource: ds_owned.clone(),
            principal_id: params.principal_id.to_owned(),
            base_version: params.base_version,
            base_checksum: params.base_checksum.to_owned(),
            idempotency_key: params.idempotency_key.to_owned(),
            authorize: params.authorize,
            request_identity: Value::Object(identity),
            create_schema: params.create_schema,
            retyped: params.retyped,
            preparation: params.preparation,
            finalizer: None,
            scheduled: false,
        };
        let result = self
            .import_source(req, |schema, max_rows| {
                let bytes = body_owned;
                let name = ds_owned.clone();
                let owned_schema = schema.to_vec();
                async move {
                    tokio::task::spawn_blocking(move || {
                        read_csv_batches(&bytes, &name, &owned_schema, max_rows)
                    })
                    .await
                    .map_err(ServiceError::internal)?
                }
            })
            .await?;
        guard.mark_finished();
        Ok(result)
    }

    pub async fn import_tabular_postgres(
        &self,
        params: PostgresImportParams<'_>,
    ) -> ServiceResult<ImportResult> {
        if !matches!(params.mode, "import" | "refresh") {
            return Err(ServiceError::bad_request(
                "Unsupported configured source operation",
            ));
        }
        let profile = params.directory.resolve(
            params.tenant_id,
            params.project_id,
            params.principal_id,
            params.profile_id,
        )?;
        let source_id = profile.source_id()?;
        let checked_authorize: Arc<dyn AuthorizeGuard> = Arc::new(CheckedProfileAuthorizeGuard {
            inner: Arc::clone(&params.authorize),
            directory: Arc::clone(&params.directory),
            expected_profile: profile.clone(),
            tenant_id: params.tenant_id.to_owned(),
            project_id: params.project_id.to_owned(),
            principal_id: params.principal_id.to_owned(),
            profile_id: params.profile_id.to_owned(),
            cancel: Arc::clone(&params.cancel),
        });

        let draft_id = draft_version_id(params.project_id, params.idempotency_key);
        let mut guard = self.lifecycle.acquire(params.tenant_id, &draft_id).await?;
        let mut identity = Map::new();
        identity.insert(
            "kind".into(),
            Value::String(
                if params.mode == "import" {
                    ImportSourceKind::PostgresImport.as_str()
                } else {
                    ImportSourceKind::PostgresRefresh.as_str()
                }
                .into(),
            ),
        );
        identity.insert("profile".into(), Value::String(profile.profile_id.clone()));

        let read_auth = Arc::clone(&checked_authorize);
        let read_dir = Arc::clone(&params.directory);
        let read_profile = profile.clone();
        let read_cancel = Arc::clone(&params.cancel);
        let req = ImportRequest {
            tenant_id: params.tenant_id.to_owned(),
            project_id: params.project_id.to_owned(),
            datasource: source_id,
            principal_id: params.principal_id.to_owned(),
            base_version: params.base_version,
            base_checksum: params.base_checksum.to_owned(),
            idempotency_key: params.idempotency_key.to_owned(),
            authorize: checked_authorize,
            request_identity: Value::Object(identity),
            create_schema: if params.mode == "import" {
                Some(profile.projection.clone())
            } else {
                None
            },
            retyped: Vec::new(),
            preparation: None,
            scheduled: params.finalizer.is_some(),
            finalizer: params.finalizer,
        };
        let result = self
            .import_source(req, |schema, max_rows| {
                let dir = Arc::clone(&read_dir);
                let prof = read_profile.clone();
                let owned_schema = schema.to_vec();
                let auth = Arc::clone(&read_auth);
                let cancel_fn = Arc::clone(&read_cancel);
                async move {
                    dir.read(&prof, &owned_schema, max_rows, auth, cancel_fn)
                        .await
                }
            })
            .await?;
        guard.mark_finished();
        Ok(result)
    }

    pub async fn import_source<F, Fut>(
        &self,
        request: ImportRequest,
        read: F,
    ) -> ServiceResult<ImportResult>
    where
        F: FnOnce(&[PhysicalField], usize) -> Fut,
        Fut: std::future::Future<Output = ServiceResult<TypedTable>>,
    {
        if request.principal_id.is_empty()
            || request.idempotency_key.is_empty()
            || request.idempotency_key.len() > 255
        {
            return Err(ServiceError::bad_request(
                "Authenticated author and bounded idempotency key required.",
            ));
        }
        if request.base_version < 1 {
            return Err(ServiceError::bad_request(
                "A valid canonical authoring base is required.",
            ));
        }
        validate_sha256(&request.base_checksum)?;
        if !is_valid_source_name(&request.datasource) {
            return Err(ServiceError::bad_request(
                "A bounded source name is required.",
            ));
        }
        request.authorize.authorize().await?;

        let request_sha = compute_request_sha256(&request)?;

        if let Some(replay) = self
            .check_replay(
                &request.tenant_id,
                &request.project_id,
                &request.idempotency_key,
                &request_sha,
                &request.authorize,
                request.finalizer.as_deref(),
            )
            .await?
        {
            self.record_freshness(
                &request,
                &replay.version.id,
                replay.checked_at,
                std::slice::from_ref(&request.datasource),
            )
            .await;
            return Ok(replay);
        }

        let state = self
            .tabular_source_state(
                &request.tenant_id,
                &request.project_id,
                request
                    .create_schema
                    .as_ref()
                    .map(|_| request.datasource.as_str()),
            )
            .await?;
        if state.base_version != request.base_version
            || state.base_checksum != request.base_checksum
        {
            return Err(ServiceError::idempotency_conflict(
                "The import base is stale.",
            ));
        }
        let existing_source = state
            .sources
            .iter()
            .find(|source| source.id == request.datasource);
        if state.status != "ready" {
            return Err(ServiceError::bad_request(
                "Existing project data requires snapshot backfill first.",
            ));
        }
        let target_folded = dataviz_pycompat::casefold(&request.datasource);
        if request.create_schema.is_some()
            && state
                .sources
                .iter()
                .any(|item| dataviz_pycompat::casefold(&item.id) == target_folded)
        {
            return Err(ServiceError::idempotency_conflict("Source already exists."));
        }
        let mut retyped = false;
        let schema: Vec<PhysicalField> = if let Some(create) = &request.create_schema {
            create.clone()
        } else {
            let Some(source) = existing_source else {
                return Err(ServiceError::bad_request(
                    "Only existing managed snapshot sources can be reimported.",
                ));
            };
            let mut schema = source.schema.clone();
            for field in &mut schema {
                if let Some(typed) = request.retyped.iter().find(|typed| {
                    typed.name == field.name
                        && (typed.physical_type, typed.precision, typed.scale)
                            != (field.physical_type, field.precision, field.scale)
                }) {
                    *field = typed.clone();
                    retyped = true;
                }
            }
            schema
        };
        let max_rows = if self.has_duckdb_executor {
            MAX_IMPORT_ROWS
        } else {
            MAX_IMPORT_ROWS.min(self.max_query_rows)
        };
        let mut data = read(&schema, max_rows).await?;
        if let Some(source) = existing_source {
            data.name = source.name.clone();
        }
        request.authorize.authorize().await?;

        let (prepared, restored_rows, source_digest) = self
            .verified_snapshot(&request.tenant_id, &request.datasource, &data, &schema)
            .await?;
        request.authorize.authorize().await?;
        let changed = BTreeMap::from([(request.datasource.clone(), prepared)]);
        let Committed {
            version,
            replayed,
            checked_at,
        } = self
            .commit_draft(
                &request,
                &request_sha,
                changed,
                data.row_count,
                (retyped || request.create_schema.is_some()).then_some(schema.as_slice()),
            )
            .await?;
        self.record_freshness(
            &request,
            &version.id,
            checked_at,
            std::slice::from_ref(&request.datasource),
        )
        .await;
        Ok(ImportResult {
            version,
            replayed,
            source_rows: (!replayed).then_some(data.row_count),
            target_rows: (!replayed).then_some(restored_rows),
            logical_content_sha256: (!replayed).then_some(source_digest),
            checked_at,
        })
    }

    pub async fn bind_model_csv(
        &self,
        mut request: ImportRequest,
        entity: &str,
        body: bytes::Bytes,
    ) -> ServiceResult<ImportResult> {
        request.authorize.authorize().await?;
        let tx = self.db.transaction(&request.tenant_id).await?;
        let base = tx.query_opt(
            "SELECT semantic_model FROM versions WHERE tenant_id=$1 AND project_id=$2 AND version_number=$3::bigint AND checksum=$4",
            &[&request.tenant_id, &request.project_id, &request.base_version, &request.base_checksum],
        ).await?;
        tx.commit().await?;
        let model: Value = base
            .ok_or_else(|| ServiceError::idempotency_conflict("The import base is stale."))?
            .try_get("semantic_model")?;
        let target = model_tables(&model)
            .into_iter()
            .find(|t| t.entity == entity)
            .ok_or_else(|| ServiceError::bad_request("Unknown model table."))?;
        let (table, digest) = tokio::task::spawn_blocking(move || {
            read_model_csv(&body, target).map(|table| (table, sha256_hex(&body)))
        })
        .await
        .map_err(ServiceError::internal)??;
        request.request_identity =
            serde_json::json!({"kind":"model_csv_v1","entity":entity,"body_sha256":digest});
        self.bind_sources(request, vec![table]).await
    }

    pub async fn bind_sources(
        &self,
        request: ImportRequest,
        tables: Vec<TypedTable>,
    ) -> ServiceResult<ImportResult> {
        if request.principal_id.is_empty()
            || request.idempotency_key.is_empty()
            || request.idempotency_key.len() > 255
            || request.base_version < 1
            || request.create_schema.is_some()
            || !request.datasource.is_empty()
            || tables.is_empty()
        {
            return Err(ServiceError::bad_request("Invalid data source load."));
        }
        validate_sha256(&request.base_checksum)?;
        request.authorize.authorize().await?;
        let request_sha = compute_request_sha256(&request)?;
        let datasources: Vec<String> = tables.iter().map(|table| table.name.clone()).collect();
        if let Some(replay) = self
            .check_replay(
                &request.tenant_id,
                &request.project_id,
                &request.idempotency_key,
                &request_sha,
                &request.authorize,
                request.finalizer.as_deref(),
            )
            .await?
        {
            self.record_freshness(
                &request,
                &replay.version.id,
                replay.checked_at,
                &datasources,
            )
            .await;
            return Ok(replay);
        }
        let state = self
            .tabular_source_state(&request.tenant_id, &request.project_id, None)
            .await?;
        if state.base_version != request.base_version
            || state.base_checksum != request.base_checksum
        {
            return Err(ServiceError::idempotency_conflict(
                "The import base is stale.",
            ));
        }
        if state.status != "ready" {
            return Err(ServiceError::bad_request(
                "Existing project data requires snapshot backfill first.",
            ));
        }
        let draft_id = draft_version_id(&request.project_id, &request.idempotency_key);
        let mut lease = self
            .lifecycle
            .acquire(&request.tenant_id, &draft_id)
            .await?;
        let mut rows = 0_usize;
        let mut changed = BTreeMap::new();
        for mut table in tables {
            let entity = std::mem::take(&mut table.name);
            table.name = state
                .sources
                .iter()
                .find(|source| source.id == entity)
                .map_or_else(|| entity.clone(), |source| source.name.clone());
            let schema = table.schema.clone();
            let (prepared, _, _) = self
                .verified_snapshot(&request.tenant_id, &entity, &table, &schema)
                .await?;
            rows = rows.saturating_add(table.row_count);
            if changed.insert(entity, prepared).is_some() {
                return Err(ServiceError::bad_request("Invalid data source load."));
            }
            request.authorize.authorize().await?;
        }
        let Committed {
            version,
            replayed,
            checked_at,
        } = self
            .commit_draft(&request, &request_sha, changed, rows, None)
            .await?;
        self.record_freshness(&request, &version.id, checked_at, &datasources)
            .await;
        lease.mark_finished();
        Ok(ImportResult {
            version,
            replayed,
            source_rows: (!replayed).then_some(rows),
            target_rows: (!replayed).then_some(rows),
            logical_content_sha256: None,
            checked_at,
        })
    }

    async fn record_freshness(
        &self,
        request: &ImportRequest,
        version_id: &str,
        checked_at: DateTime<Utc>,
        datasources: &[String],
    ) {
        self.freshness
            .materialized(
                &request.tenant_id,
                &request.project_id,
                version_id,
                checked_at,
                datasources,
            )
            .await;
    }

    async fn verified_snapshot(
        &self,
        tenant_id: &str,
        datasource: &str,
        data: &TypedTable,
        schema: &[PhysicalField],
    ) -> ServiceResult<(PreparedSnapshot, usize, String)> {
        let prepared = self
            .snapshots
            .prepare(tenant_id, datasource, data, schema)
            .await?;
        let (target_digest, rows) = self
            .snapshots
            .stored_digest(
                tenant_id,
                &prepared.manifest,
                &prepared.manifest_sha256,
                schema,
            )
            .await?;
        let (source_digest, _) = canonical_frames_digest(schema, &data.batches)?;
        if data.row_count != rows || source_digest != target_digest {
            return Err(runtime_materialization_error(
                "Imported snapshot failed source/target integrity verification.",
            ));
        }
        Ok((prepared, rows, source_digest))
    }

    async fn commit_draft(
        &self,
        request: &ImportRequest,
        request_sha: &str,
        changed: BTreeMap<String, PreparedSnapshot>,
        source_rows: usize,
        entity_schema: Option<&[PhysicalField]>,
    ) -> ServiceResult<Committed> {
        let tx = self.db.transaction(&request.tenant_id).await?;
        let project_row = tx
            .query_opt(
                "SELECT id FROM projects WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&request.tenant_id, &request.project_id],
            )
            .await?;
        if project_row.is_none() {
            return Err(ServiceError::not_found("Project", &request.project_id));
        }
        let replay_row = tx
            .query_opt(
                "SELECT request_sha256, result_version_id, created_at FROM authoring_mutations \
                 WHERE tenant_id=$1::text AND project_id=$2::text AND idempotency_key=$3::text",
                &[
                    &request.tenant_id,
                    &request.project_id,
                    &request.idempotency_key,
                ],
            )
            .await?;
        if let Some(replay) = replay_row {
            let stored_sha: String = replay
                .try_get("request_sha256")
                .map_err(ServiceError::internal)?;
            if stored_sha != request_sha {
                return Err(ServiceError::idempotency_conflict(
                    "Import idempotency key has different content.",
                ));
            }
            let version_id: String = replay
                .try_get("result_version_id")
                .map_err(ServiceError::internal)?;
            let checked_at = replay
                .try_get("created_at")
                .map_err(ServiceError::internal)?;
            let version_row = tx
                .query_one(
                    "SELECT id, project_id, version_number, checksum, is_active, created_at \
                     FROM versions WHERE tenant_id=$1::text AND id=$2::text",
                    &[&request.tenant_id, &version_id],
                )
                .await?;
            request.authorize.authorize().await?;
            let version = row_to_version(&version_row)?;
            if let Some(finalizer) = &request.finalizer {
                finalizer.finalize(&tx, &version, None).await?;
            }
            tx.commit().await?;
            return Ok(Committed {
                version,
                replayed: true,
                checked_at,
            });
        }

        let head = tx
            .query_opt(
                "SELECT id, project_id, version_number, checksum, is_active, created_at, semantic_model, \
                 presentation_ir, interaction_ir, render_plan \
                 FROM versions WHERE tenant_id=$1::text AND project_id=$2::text \
                 ORDER BY version_number DESC LIMIT 1 FOR UPDATE",
                &[&request.tenant_id, &request.project_id],
            )
            .await?;
        let Some(head) = head else {
            return Err(ServiceError::idempotency_conflict(
                "The import base is stale.",
            ));
        };
        let head_id: String = head.try_get("id").map_err(ServiceError::internal)?;
        let head_number: i64 = integer(&head, "version_number")?;
        let head_checksum: String = head.try_get("checksum").map_err(ServiceError::internal)?;
        if head_number != request.base_version || head_checksum != request.base_checksum {
            return Err(ServiceError::idempotency_conflict(
                "The import base is stale.",
            ));
        }
        request.authorize.authorize().await?;

        let draft_id = draft_version_id(&request.project_id, &request.idempotency_key);
        let unchanged = request.scheduled
            && entity_schema.is_none()
            && head_holds(&tx, &request.tenant_id, &head_id, &changed).await?;
        let version_row = if unchanged {
            head
        } else if let Some(entity_schema) = entity_schema {
            let semantic_model: Value = head
                .try_get("semantic_model")
                .map_err(ServiceError::internal)?;
            let presentation_ir: Value = head
                .try_get("presentation_ir")
                .map_err(ServiceError::internal)?;
            let interaction_ir: Value = head
                .try_get("interaction_ir")
                .map_err(ServiceError::internal)?;
            let authoritative = self.runtime.publication_version_checksum(
                &semantic_model,
                &presentation_ir,
                &interaction_ir,
            )?;
            if authoritative != request.base_checksum {
                return Err(ServiceError::idempotency_conflict(
                    "Canonical import base mismatch.",
                ));
            }
            let existing_entities = self.runtime.entity_names(&semantic_model)?;
            let target_folded = dataviz_pycompat::casefold(&request.datasource);
            if request.create_schema.is_some()
                && existing_entities
                    .iter()
                    .any(|name| dataviz_pycompat::casefold(name) == target_folded)
            {
                return Err(ServiceError::idempotency_conflict("Entity already exists."));
            }
            let render_plan: Option<Value> = head
                .try_get("render_plan")
                .map_err(ServiceError::internal)?;
            let derived = self.runtime.put_entity_and_plan(
                &semantic_model,
                &presentation_ir,
                &interaction_ir,
                render_plan.as_ref(),
                &request.datasource,
                entity_schema,
            )?;
            tx.query_one(
                "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active, \
                 semantic_model, presentation_ir, interaction_ir, parent_version_id, created_by, message, \
                 created_at, render_plan, runtime_results, datasets, credential_scan) \
                 SELECT tenant_id, project_id, $1::text, version_number+1, $2::text, true, \
                 $3::jsonb, $4::jsonb, $5::jsonb, id, $6::text, $10::text, now(), \
                 $7::jsonb, NULL, '{}'::jsonb, credential_scan \
                 FROM versions WHERE tenant_id=$8::text AND id=$9::text \
                 RETURNING id, project_id, version_number, checksum, is_active, created_at",
                &[
                    &draft_id,
                    &derived.checksum,
                    &derived.semantic_model,
                    &derived.presentation_ir,
                    &derived.interaction_ir,
                    &request.principal_id,
                    &derived.render_plan,
                    &request.tenant_id,
                    &head_id,
                    &if request.create_schema.is_some() {
                        "Managed source creation"
                    } else {
                        "Managed source refresh"
                    },
                ],
            )
            .await?
        } else {
            let semantic_model: Value = head
                .try_get("semantic_model")
                .map_err(ServiceError::internal)?;
            let entities = self.runtime.entity_names(&semantic_model)?;
            if request.datasource.is_empty() && changed.keys().any(|name| !entities.contains(name))
            {
                return Err(ServiceError::bad_request(
                    "The report no longer uses this data source.",
                ));
            }
            tx.query_one(
                "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active, \
                 semantic_model, presentation_ir, interaction_ir, parent_version_id, created_by, message, \
                 created_at, render_plan, runtime_results, datasets, credential_scan) \
                 SELECT tenant_id, project_id, $1::text, version_number+1, checksum, true, \
                 semantic_model, presentation_ir, interaction_ir, id, $2::text, 'Managed source refresh', \
                 now(), render_plan, NULL, '{}'::jsonb, credential_scan \
                 FROM versions WHERE tenant_id=$3::text AND id=$4::text \
                 RETURNING id, project_id, version_number, checksum, is_active, created_at",
                &[&draft_id, &request.principal_id, &request.tenant_id, &head_id],
            )
            .await?
        };
        let version = row_to_version(&version_row)?;

        let observed: Vec<_> = changed.keys().cloned().collect();
        if !unchanged {
            bind_draft(&tx, &request.tenant_id, &head_id, &version.id, changed).await?;
        }

        let mutation = tx.query_one(
            "INSERT INTO authoring_mutations(tenant_id, project_id, idempotency_key, request_sha256, \
             base_version, base_checksum, result_version_id, created_by, preparation) \
             VALUES ($1::text, $2::text, $3::text, $4::text, $5::bigint, $6::text, $7::text, $8::text, $9::jsonb) \
             RETURNING created_at",
            &[
                &request.tenant_id,
                &request.project_id,
                &request.idempotency_key,
                &request_sha,
                &request.base_version,
                &request.base_checksum,
                &version.id,
                &request.principal_id,
                &request.preparation,
            ],
        )
        .await?;
        let checked_at = mutation
            .try_get("created_at")
            .map_err(ServiceError::internal)?;
        for datasource in observed {
            tx.execute(
                "INSERT INTO pending_source_observations(tenant_id,version_id,datasource,checked_at)
                 VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                &[&request.tenant_id, &version.id, &datasource, &checked_at],
            ).await?;
        }
        request.authorize.authorize().await?;
        if let Some(finalizer) = &request.finalizer {
            finalizer.finalize(&tx, &version, Some(source_rows)).await?;
        }
        tx.commit().await?;
        Ok(Committed {
            version,
            replayed: false,
            checked_at,
        })
    }

    async fn check_replay(
        &self,
        tenant_id: &str,
        project_id: &str,
        idempotency_key: &str,
        request_sha: &str,
        authorize: &Arc<dyn AuthorizeGuard>,
        finalizer: Option<&dyn ImportFinalizer>,
    ) -> ServiceResult<Option<ImportResult>> {
        let tx = self.db.transaction(tenant_id).await?;
        let replay = tx
            .query_opt(
                "SELECT request_sha256, result_version_id, created_at FROM authoring_mutations \
                 WHERE tenant_id=$1::text AND project_id=$2::text AND idempotency_key=$3::text",
                &[&tenant_id, &project_id, &idempotency_key],
            )
            .await?;
        let Some(replay) = replay else {
            tx.commit().await?;
            return Ok(None);
        };
        let stored_sha: String = replay
            .try_get("request_sha256")
            .map_err(ServiceError::internal)?;
        if stored_sha != request_sha {
            return Err(ServiceError::idempotency_conflict(
                "Import idempotency key has different content.",
            ));
        }
        authorize.authorize().await?;
        let version_id: String = replay
            .try_get("result_version_id")
            .map_err(ServiceError::internal)?;
        let checked_at = replay
            .try_get("created_at")
            .map_err(ServiceError::internal)?;
        let version_row = tx
            .query_one(
                "SELECT id, project_id, version_number, checksum, is_active, created_at \
                 FROM versions WHERE tenant_id=$1::text AND id=$2::text",
                &[&tenant_id, &version_id],
            )
            .await?;
        let version = row_to_version(&version_row)?;
        if let Some(finalizer) = finalizer {
            finalizer.finalize(&tx, &version, None).await?;
        }
        tx.commit().await?;
        Ok(Some(ImportResult {
            version,
            replayed: true,
            source_rows: None,
            target_rows: None,
            logical_content_sha256: None,
            checked_at,
        }))
    }
}

fn compute_request_sha256(request: &ImportRequest) -> ServiceResult<String> {
    let mut map = match &request.request_identity {
        Value::Object(obj) => obj.clone(),
        _ => Map::new(),
    };
    map.insert("source".into(), Value::String(request.datasource.clone()));
    if let Some(create_schema) = &request.create_schema {
        let schema_json: Vec<Value> = create_schema
            .iter()
            .map(PhysicalField::to_full_json)
            .collect();
        map.insert("schema".into(), Value::Array(schema_json));
    }
    map.insert(
        "principal".into(),
        Value::String(request.principal_id.clone()),
    );
    map.insert("base_version".into(), Value::from(request.base_version));
    map.insert(
        "base_checksum".into(),
        Value::String(request.base_checksum.clone()),
    );
    let bytes = canonical_json_bytes(&Value::Object(map))?;
    Ok(sha256_hex(&bytes))
}

async fn head_holds(
    tx: &TenantTransaction,
    tenant_id: &str,
    head_id: &str,
    changed: &BTreeMap<String, PreparedSnapshot>,
) -> ServiceResult<bool> {
    let bound = tx
        .query(
            "SELECT datasource, manifest_sha256, dataset_name FROM version_dataset_bindings \
             WHERE tenant_id=$1::text AND version_id=$2::text AND datasource=ANY($3::text[])",
            &[
                &tenant_id,
                &head_id,
                &changed.keys().cloned().collect::<Vec<String>>(),
            ],
        )
        .await?;
    for row in &bound {
        let datasource: String = row.try_get("datasource").map_err(ServiceError::internal)?;
        let sha: String = row
            .try_get("manifest_sha256")
            .map_err(ServiceError::internal)?;
        let name: String = row
            .try_get("dataset_name")
            .map_err(ServiceError::internal)?;
        if !changed
            .get(&datasource)
            .is_some_and(|new| new.manifest_sha256 == sha && new.dataset_name == name)
        {
            return Ok(false);
        }
    }
    Ok(bound.len() == changed.len())
}

async fn bind_draft(
    tx: &TenantTransaction,
    tenant_id: &str,
    head_id: &str,
    draft_id: &str,
    changed: BTreeMap<String, PreparedSnapshot>,
) -> ServiceResult<()> {
    let inherited = tx
        .query(
            "SELECT b.datasource, b.manifest_sha256, b.dataset_name, s.manifest, s.manifest_key \
             FROM version_dataset_bindings b JOIN dataset_snapshots s \
             ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256 \
             WHERE b.tenant_id=$1::text AND b.version_id=$2::text \
             AND b.datasource<>ALL($3::text[])",
            &[
                &tenant_id,
                &head_id,
                &changed.keys().cloned().collect::<Vec<String>>(),
            ],
        )
        .await?;
    let mut snapshots = BTreeMap::new();
    for row in inherited {
        let ds: String = row.try_get("datasource").map_err(ServiceError::internal)?;
        let sha: String = row
            .try_get("manifest_sha256")
            .map_err(ServiceError::internal)?;
        let name: String = row
            .try_get("dataset_name")
            .map_err(ServiceError::internal)?;
        let manifest_val: Value = row.try_get("manifest").map_err(ServiceError::internal)?;
        let key: String = row
            .try_get("manifest_key")
            .map_err(ServiceError::internal)?;
        let manifest: DatasetManifest =
            serde_json::from_value(manifest_val).map_err(ServiceError::internal)?;
        snapshots.insert(
            ds,
            PreparedSnapshot {
                manifest,
                manifest_sha256: sha,
                manifest_key: key,
                dataset_name: name,
            },
        );
    }
    snapshots.extend(changed);
    bind_prepared_snapshots(tx, tenant_id, draft_id, &snapshots).await
}

pub async fn bind_prepared_snapshots(
    tx: &TenantTransaction,
    tenant_id: &str,
    version_id: &str,
    prepared: &BTreeMap<String, PreparedSnapshot>,
) -> ServiceResult<()> {
    let items: Vec<(String, String, String)> = prepared
        .iter()
        .map(|(ds, snap)| {
            (
                ds.clone(),
                snap.manifest_sha256.clone(),
                snap.dataset_name.clone(),
            )
        })
        .collect();
    let digest = binding_digest(&items)?;
    let row = tx
        .query_opt(
            "SELECT dataset_binding_sha256 FROM versions \
             WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
            &[&tenant_id, &version_id],
        )
        .await?;
    let Some(row) = row else {
        return Err(ServiceError::not_found("Version", version_id));
    };
    let existing: Option<String> = row
        .try_get("dataset_binding_sha256")
        .map_err(ServiceError::internal)?;
    if let Some(existing_digest) = existing {
        if existing_digest != digest {
            return Err(ServiceError::idempotency_conflict(
                "Version dataset bindings are write-once.",
            ));
        }
        return Ok(());
    }
    for (name, item) in prepared {
        if item.manifest.tenant_id != tenant_id || item.manifest.datasource != *name {
            return Err(ServiceError::bad_request(
                "Snapshot binding identity mismatch",
            ));
        }
        let manifest_json = serde_json::to_value(&item.manifest).map_err(ServiceError::internal)?;
        let total_rows = i64::try_from(item.manifest.total_rows).unwrap_or(i64::MAX);
        let physical_bytes: i64 = item.manifest.files.iter().fold(0_i64, |acc, file| {
            acc.saturating_add(i64::try_from(file.bytes).unwrap_or(i64::MAX))
        });
        tx.execute(
            "INSERT INTO dataset_snapshots \
             (tenant_id, manifest_sha256, manifest_key, manifest, logical_content_sha256, total_rows, physical_bytes) \
             VALUES ($1::text, $2::text, $3::text, $4::jsonb, $5::text, $6::bigint, $7::bigint) \
             ON CONFLICT DO NOTHING",
            &[
                &tenant_id,
                &item.manifest_sha256,
                &item.manifest_key,
                &manifest_json,
                &item.manifest.logical_content_sha256,
                &total_rows,
                &physical_bytes,
            ],
        )
        .await?;
        tx.execute(
            "INSERT INTO version_dataset_bindings \
             (tenant_id, version_id, datasource, manifest_sha256, dataset_name) \
             VALUES ($1::text, $2::text, $3::text, $4::text, $5::text)",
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
    tx.execute(
        "UPDATE versions SET dataset_binding_sha256=$1::text \
         WHERE tenant_id=$2::text AND id=$3::text",
        &[&digest, &tenant_id, &version_id],
    )
    .await?;
    Ok(())
}

fn row_to_version(row: &tokio_postgres::Row) -> ServiceResult<Version> {
    let created_at: DateTime<Utc> = row.try_get("created_at").map_err(ServiceError::internal)?;
    Ok(Version {
        id: row.try_get("id").map_err(ServiceError::internal)?,
        project_id: row.try_get("project_id").map_err(ServiceError::internal)?,
        version_number: integer(row, "version_number")?,
        checksum: row.try_get("checksum").map_err(ServiceError::internal)?,
        is_active: row.try_get("is_active").map_err(ServiceError::internal)?,
        created_at,
    })
}
