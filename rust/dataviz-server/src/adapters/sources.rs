use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Bytes;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Database, Principal, ServiceError, ServiceResult};
use dataviz_service_http::{
    ImportAuthorization, PostgresSourceDirectory as HttpPostgresSourceDirectory, PreparationResult,
    TabularImport, TabularRefreshService as HttpTabularRefreshService,
    TabularStore as HttpTabularStore,
};
use dataviz_service_sources::{
    AuthorizeGuard, CancelGuard, CsvCommitParams, CsvCreateParams, CsvReimportParams,
    ManagedSourcesService, MissedRunPolicy, PostgresImportParams,
    PostgresSourceDirectory as SourcesPostgresSourceDirectory, PreparationAction,
    PreparationRequest, PreparationResponse, SaveScheduleParams, SourceDirectory,
    TabularRefreshService as SourcesTabularRefreshService, ingest::preparation, preview_csv,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

const INVALID_SCHEDULE: &str = "INVALID_REFRESH_SCHEDULE_REQUEST";
const INVALID_TABULAR: &str = "INVALID_TABULAR_REQUEST";
const PG_UNCONFIGURED: &str = "POSTGRES_SOURCES_UNCONFIGURED";

fn bad_request(code: &str, message: &str) -> ServiceError {
    ServiceError::new(message, 400, code)
}

fn to_json<T: Serialize>(value: T) -> ServiceResult<Value> {
    serde_json::to_value(value).map_err(ServiceError::internal)
}

fn to_json_vec<T: Serialize>(items: Vec<T>) -> ServiceResult<Vec<Value>> {
    items.into_iter().map(to_json).collect()
}

pub struct PostgresSourceDirectoryAdapter {
    directory: Arc<SourcesPostgresSourceDirectory>,
}

impl PostgresSourceDirectoryAdapter {
    pub fn new(directory: Arc<SourcesPostgresSourceDirectory>) -> Self {
        Self { directory }
    }
}

#[async_trait]
impl HttpPostgresSourceDirectory for PostgresSourceDirectoryAdapter {
    async fn available(
        &self,
        tenant: &str,
        project: &str,
        principal: &str,
    ) -> ServiceResult<Vec<Value>> {
        self.directory.available(tenant, project, principal)
    }
}

pub(super) struct ImportGuardBridge {
    pub(super) inner: Arc<dyn ImportAuthorization>,
}

#[async_trait]
impl AuthorizeGuard for ImportGuardBridge {
    async fn authorize(&self) -> ServiceResult<()> {
        self.inner.authorize().await
    }
}

#[async_trait]
impl CancelGuard for ImportGuardBridge {
    async fn is_cancelled(&self) -> bool {
        self.inner.cancel()
    }
}

fn invalid_step_detail(message: &str) -> Value {
    if let Some((code, rest)) = message.rsplit_once(" (step_index=")
        && let Some((raw_index, reason)) = rest.split_once(')')
        && let Ok(index) = raw_index.parse::<usize>()
    {
        return json!({
            "error": code,
            "step_index": index,
            "message": reason.trim(),
        });
    }
    json!({
        "error": message,
    })
}

pub struct TabularStoreAdapter {
    service: Arc<ManagedSourcesService>,
    postgres_directory: Option<Arc<dyn SourceDirectory>>,
    db: Option<Database>,
}

impl TabularStoreAdapter {
    pub fn new(service: Arc<ManagedSourcesService>) -> Self {
        Self {
            service,
            postgres_directory: None,
            db: None,
        }
    }

    pub fn with_postgres_directory(mut self, directory: Arc<dyn SourceDirectory>) -> Self {
        self.postgres_directory = Some(directory);
        self
    }

    pub fn with_database(mut self, db: Database) -> Self {
        self.db = Some(db);
        self
    }
}

#[async_trait]
impl HttpTabularStore for TabularStoreAdapter {
    async fn tabular_source_state(&self, tenant: &str, project: &str) -> ServiceResult<Value> {
        let state = self
            .service
            .tabular_source_state(tenant, project, None)
            .await?;
        to_json(state)
    }

    async fn import_tabular_postgres(
        &self,
        import: TabularImport<'_>,
        _directory: &dyn HttpPostgresSourceDirectory,
        profile: &str,
        mode: &str,
    ) -> ServiceResult<Value> {
        let directory = self.postgres_directory.as_ref().ok_or_else(|| {
            ServiceError::new(
                "PostgreSQL sources are not configured.",
                503,
                PG_UNCONFIGURED,
            )
        })?;
        let guard = Arc::new(ImportGuardBridge {
            inner: Arc::clone(&import.authorization),
        });
        let result = self
            .service
            .import_tabular_postgres(PostgresImportParams {
                tenant_id: &import.principal.tenant_id,
                project_id: import.project_id,
                directory: Arc::clone(directory),
                profile_id: profile,
                mode,
                principal_id: &import.principal.id,
                base_version: import.base_version,
                base_checksum: &import.base_checksum,
                idempotency_key: &import.idempotency_key,
                authorize: Arc::clone(&guard) as Arc<dyn AuthorizeGuard>,
                cancel: guard as Arc<dyn CancelGuard>,
                finalizer: None,
            })
            .await?;
        to_json(result)
    }

    async fn create_tabular_csv(
        &self,
        import: TabularImport<'_>,
        datasource: &str,
        body: Bytes,
        schema: Value,
    ) -> ServiceResult<Value> {
        let guard: Arc<dyn AuthorizeGuard> = Arc::new(ImportGuardBridge {
            inner: Arc::clone(&import.authorization),
        });
        let result = self
            .service
            .create_tabular_csv(CsvCreateParams {
                tenant_id: &import.principal.tenant_id,
                project_id: import.project_id,
                datasource,
                body: body.as_ref(),
                raw_schema: &schema,
                principal_id: &import.principal.id,
                base_version: import.base_version,
                base_checksum: &import.base_checksum,
                idempotency_key: &import.idempotency_key,
                authorize: guard,
            })
            .await?;
        to_json(result)
    }

    async fn bind_model_csv(
        &self,
        import: TabularImport<'_>,
        entity: &str,
        body: Bytes,
    ) -> ServiceResult<Value> {
        let request = dataviz_service_sources::ImportRequest {
            tenant_id: import.principal.tenant_id.clone(),
            project_id: import.project_id.to_owned(),
            principal_id: import.principal.id.clone(),
            datasource: String::new(),
            base_version: import.base_version,
            base_checksum: import.base_checksum,
            idempotency_key: import.idempotency_key,
            authorize: Arc::new(ImportGuardBridge {
                inner: import.authorization,
            }),
            request_identity: Value::Null,
            create_schema: None,
            retyped: Vec::new(),
            preparation: None,
            finalizer: None,
        };
        to_json(self.service.bind_model_csv(request, entity, body).await?)
    }

    async fn reimport_tabular_csv(
        &self,
        import: TabularImport<'_>,
        datasource: &str,
        body: Bytes,
    ) -> ServiceResult<Value> {
        let guard: Arc<dyn AuthorizeGuard> = Arc::new(ImportGuardBridge {
            inner: Arc::clone(&import.authorization),
        });
        let result = self
            .service
            .reimport_tabular_csv(CsvReimportParams {
                tenant_id: &import.principal.tenant_id,
                project_id: import.project_id,
                datasource,
                body: body.as_ref(),
                principal_id: &import.principal.id,
                base_version: import.base_version,
                base_checksum: &import.base_checksum,
                idempotency_key: &import.idempotency_key,
                authorize: guard,
            })
            .await?;
        to_json(result)
    }

    async fn preview_csv(&self, body: Bytes) -> ServiceResult<Value> {
        tokio::task::spawn_blocking(move || Ok(preview_csv(body.as_ref())?.to_json_value()))
            .await
            .map_err(ServiceError::internal)?
    }

    fn supports_prepare(&self) -> bool {
        self.db.is_some()
    }

    async fn prepare(
        &self,
        principal: &Principal,
        project: &str,
        key: &str,
        authorize: Arc<dyn ImportAuthorization>,
        payload: Value,
    ) -> ServiceResult<PreparationResult> {
        let db = self.db.as_ref().ok_or_else(|| {
            ServiceError::new(
                "Tabular storage is unavailable.",
                503,
                "TABULAR_STORAGE_UNAVAILABLE",
            )
        })?;
        authorize.authorize().await?;
        let obj = payload
            .as_object()
            .ok_or_else(|| bad_request(INVALID_TABULAR, "Expected a JSON object."))?;
        let request = PreparationRequest::from_json_object(obj)?;
        if request.action == PreparationAction::Recipe {
            let source_id = request
                .source_id
                .as_deref()
                .ok_or_else(|| bad_request(INVALID_TABULAR, "Invalid source_id."))?;
            let recipe = preparation::fetch_recipe(
                db,
                &principal.tenant_id,
                project,
                &principal.id,
                source_id,
            )
            .await?;
            return Ok(PreparationResult::Success(to_json(recipe)?));
        }
        let key_owned = key.to_owned();
        let outcome =
            tokio::task::spawn_blocking(move || preparation::prepare(&request, &key_owned))
                .await
                .map_err(ServiceError::internal)?;
        let response = match outcome {
            Ok(resp) => resp,
            Err(err) if err.code == "INVALID_STEP" => {
                return Ok(PreparationResult::InvalidStep(invalid_step_detail(
                    &err.message,
                )));
            }
            Err(err) => return Err(err),
        };
        match response {
            PreparationResponse::Preview(preview) => {
                Ok(PreparationResult::Success(to_json(preview)?))
            }
            PreparationResponse::Recipe(recipe) => Ok(PreparationResult::Success(to_json(recipe)?)),
            PreparationResponse::Commit(commit) => {
                let guard: Arc<dyn AuthorizeGuard> =
                    Arc::new(ImportGuardBridge { inner: authorize });
                let prep_value = to_json(&commit.preparation)?;
                let result = self
                    .service
                    .commit_tabular_csv(CsvCommitParams {
                        tenant_id: &principal.tenant_id,
                        project_id: project,
                        datasource: &commit.source_id,
                        body: &commit.csv_bytes,
                        principal_id: &principal.id,
                        base_version: commit.base_version,
                        base_checksum: &commit.base_checksum,
                        idempotency_key: key,
                        authorize: guard,
                        create_schema: commit.create_schema,
                        retyped: commit.retyped,
                        preparation: Some(prep_value),
                        input_sha256: Some(&commit.input_sha256),
                    })
                    .await?;
                Ok(PreparationResult::Success(to_json(result)?))
            }
        }
    }
}

pub struct TabularRefreshServiceAdapter {
    service: Arc<SourcesTabularRefreshService>,
}

impl TabularRefreshServiceAdapter {
    pub fn new(service: Arc<SourcesTabularRefreshService>) -> Self {
        Self { service }
    }
}

fn parse_optional_utc(value: Option<&Value>) -> ServiceResult<Option<DateTime<Utc>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let parsed = DateTime::parse_from_rfc3339(raw)
                .map_err(|_| bad_request(INVALID_SCHEDULE, "Invalid next_due_at."))?;
            Ok(Some(parsed.with_timezone(&Utc)))
        }
        Some(_) => Err(bad_request(INVALID_SCHEDULE, "Invalid next_due_at.")),
    }
}

fn parse_i64_field(obj: &Map<String, Value>, field: &str) -> ServiceResult<i64> {
    obj.get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| bad_request(INVALID_SCHEDULE, &format!("Invalid {field}.")))
}

#[async_trait]
impl HttpTabularRefreshService for TabularRefreshServiceAdapter {
    async fn save(&self, p: &Principal, project: &str, payload: Value) -> ServiceResult<Value> {
        let obj = payload
            .as_object()
            .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Expected a JSON object."))?;
        let profile_id = obj
            .get("profile_id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Invalid profile_id."))?;
        let interval_seconds = parse_i64_field(obj, "interval_seconds")?;
        let next_due_at = parse_optional_utc(obj.get("next_due_at"))?;
        let enabled = match obj.get("enabled") {
            None => true,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(bad_request(INVALID_SCHEDULE, "Invalid enabled.")),
        };
        let missed_run_policy = match obj.get("missed_run_policy") {
            None => MissedRunPolicy::Coalesce,
            Some(Value::String(raw)) => MissedRunPolicy::parse(raw)
                .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Invalid missed_run_policy."))?,
            Some(_) => return Err(bad_request(INVALID_SCHEDULE, "Invalid missed_run_policy.")),
        };
        let max_attempts = match obj.get("max_attempts") {
            None => 3,
            Some(val) => val
                .as_i64()
                .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Invalid max_attempts."))?,
        };
        let schedule = self
            .service
            .scheduler
            .save(
                p,
                SaveScheduleParams {
                    project_id: project,
                    profile_id,
                    interval_seconds,
                    next_due_at,
                    enabled,
                    missed_run_policy,
                    max_attempts,
                },
            )
            .await?;
        to_json(schedule)
    }

    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        let items = self.service.scheduler.list(tenant, Some(project)).await?;
        to_json_vec(items)
    }

    async fn get(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>> {
        let item = self.service.scheduler.get(tenant, schedule).await?;
        item.map(to_json).transpose()
    }

    async fn cancel(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>> {
        let item = self
            .service
            .scheduler
            .cancel(tenant, schedule, None)
            .await?;
        item.map(to_json).transpose()
    }

    async fn list_runs(
        &self,
        tenant: &str,
        schedule: &str,
        limit: usize,
    ) -> ServiceResult<Vec<Value>> {
        let runs = self
            .service
            .repository
            .list_runs(tenant, Some(schedule), limit)
            .await?;
        to_json_vec(runs)
    }
}
