use crate::{
    AuthorizationService, Endpoint::*, ImportAuthorization, PreparationResult, ResourceRef,
    TabularImport, http::*, router::Context,
};
use async_trait::async_trait;
use axum::{
    body::{Body, Bytes},
    http::Method,
    response::Response,
};
use chrono::{DateTime, Utc};
use dataviz_service_connector_credentials as credentials;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const TABULAR: &str = "INVALID_TABULAR_REQUEST";
const STORAGE: &str = "TABULAR_STORAGE_UNAVAILABLE";
const PG: &str = "POSTGRES_SOURCES_UNCONFIGURED";
const DATASET: &str = "INVALID_REFRESH_SCHEDULE_REQUEST";
const SCHEDULE: &str = "INVALID_REFRESH_SCHEDULE";
const SECRET: &str = "INVALID_CONNECTOR_CREDENTIAL";
const CSV_LIMIT: usize = dataviz_service_core::MAX_CSV_BYTES;
const CSV_TIME: Duration = Duration::from_secs(300);
const PREPARE_LIMIT: usize = 16 * 1024 * 1024 + 256 * 1024;
const CSV_BUDGET: &str = "Direct CSV uploads allow 64 MiB, 1,000,000 rows, 128 columns and 1 MiB per cell. Reduce the file if decoded data or time limits are exceeded.";

pub(crate) struct ImportGuard {
    authorization: Arc<AuthorizationService>,
    principal: Principal,
    resource: ResourceRef,
    manage_connections: bool,
    cancelled: AtomicBool,
}

#[async_trait]
impl ImportAuthorization for ImportGuard {
    async fn authorize(&self) -> ServiceResult<()> {
        if self.cancel() || self.principal.is_expired(Utc::now()) {
            return Err(ServiceError::access_denied());
        }
        self.principal
            .authorize(&[Scope::Write], &self.resource.tenant_id)?;
        for permission in [Permission::Author, Permission::Write].into_iter().chain(
            self.manage_connections
                .then_some(Permission::ManageConnections),
        ) {
            self.authorization
                .authorize(&self.principal, permission, &self.resource)
                .await?;
        }
        Ok(())
    }
    fn cancel(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

pub(crate) struct CancelOnDrop(Arc<ImportGuard>);
impl CancelOnDrop {
    pub(crate) fn new(guard: Arc<ImportGuard>) -> Self {
        Self(guard)
    }
}
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
    }
}

fn tabular_error(e: ServiceError, bad: &str) -> ServiceError {
    match e.code.as_str() {
        "RESOURCE_NOT_FOUND" | "ACCESS_DENIED" => denied(),
        "IDEMPOTENCY_CONFLICT" => error(409, "TABULAR_CONFLICT"),
        "RUNTIME_MATERIALIZATION_ERROR" => error(409, "TABULAR_INTEGRITY_ERROR"),
        "TABULAR_BUDGET_EXCEEDED" | "TABULAR_INPUT_TOO_LARGE" => {
            error(413, "TABULAR_INPUT_TOO_LARGE")
        }
        "SOURCE_READ_ERROR" | "POSTGRES_SOURCE_READ_FAILED" => {
            error(502, "POSTGRES_SOURCE_READ_FAILED")
        }
        "PREPARATION_UNAVAILABLE" | "DATASET_MAINTENANCE_ACTIVE" => unavailable(&e.code),
        _ => bad_input(e, bad),
    }
}

fn tabular_limit(e: ServiceError) -> ServiceError {
    if e.status == 413 {
        error(413, "TABULAR_INPUT_TOO_LARGE")
    } else {
        e
    }
}

fn schedule_valid(data: &Value) -> bool {
    matches!(data["interval_seconds"].as_u64(), Some(60..=604800))
        && data.get("enabled").is_none_or(Value::is_boolean)
        && (data["next_due_at"].is_null()
            || data["next_due_at"]
                .as_str()
                .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok()))
}

fn validate_secret(input: Value) -> ServiceResult<Value> {
    let mut request = json!({"protocol":credentials::PROTOCOL,"op":"validate_secret"});
    request["payload"] = input;
    let serialized = serde_json::to_vec(&request).map_err(|_| invalid(SECRET))?;
    let mut response = parse(&credentials::run(&serialized), SECRET)?;
    if response["status"] != "ok" {
        return Err(invalid(SECRET));
    }
    let mut result = response["result"].take();
    result
        .as_object_mut()
        .ok_or_else(|| invalid(SECRET))?
        .remove("hostname");
    Ok(result)
}

impl Context {
    pub(crate) fn guard(&self) -> Arc<ImportGuard> {
        Arc::new(ImportGuard {
            authorization: self.app.authorization.clone(),
            principal: self.p.clone(),
            resource: self.resource(),
            manage_connections: self.endpoint == DataSourceLoad
                || (self.endpoint == Csv && self.id("operation") == "bind"),
            cancelled: AtomicBool::new(false),
        })
    }
    fn owned(&self, value: &Value) -> bool {
        value["project_id"] == self.project()
            && value
                .get("tenant_id")
                .is_none_or(|t| t == self.p.tenant_id.as_str())
    }
    pub(crate) async fn sources(&self, body: Body) -> ServiceResult<Response> {
        match self.endpoint {
            Schedules | Schedule => self.refresh(body).await,
            Credential | Credentials => self.credentials(body).await,
            DatasetSchedules | DatasetCancel | DatasetRuns => self.dataset_refresh(body).await,
            Tabular => self.tabular_sources().await,
            CsvUpload => self.csv_upload(body).await,
            _ => self.import(body).await,
        }
    }
    async fn csv_upload(&self, body: Body) -> ServiceResult<Response> {
        let guard = self.guard();
        guard.authorize().await?;
        let _cancel = CancelOnDrop::new(guard.clone());
        if self.method == Method::DELETE {
            self.query_keys(&["key"], TABULAR)?;
            let key = self.param("key").unwrap_or_default();
            if !read_bounded_body(&self.headers, body, 0).await?.is_empty() {
                return Err(invalid(TABULAR));
            }
            return self.delete_csv_upload(key).await;
        }
        self.query_keys(&[], TABULAR)?;
        let content = header_value(&self.headers, "content-type")
            .split(';')
            .next()
            .unwrap_or_default();
        if content != "text/csv" {
            return Err(error(415, "CSV_CONTENT_TYPE_REQUIRED"));
        }
        self.uploads()?;
        let _slot = self
            .app
            .upload_slots
            .try_acquire(&self.p.tenant_id)
            .ok_or_else(|| error(429, "DATA_SOURCES_BUSY"))?;
        let stored = self
            .store_csv_upload(body, CSV_LIMIT, CSV_TIME, CSV_BUDGET, &guard)
            .await?;
        reply(
            201,
            json!({
                "upload_key": stored.key,
                "size_bytes": stored.size,
            }),
        )
        .await
    }
    async fn refresh(&self, body: Body) -> ServiceResult<Response> {
        let write = self.method == Method::POST;
        self.scope(&[if write { Scope::Write } else { Scope::Read }])?;
        let refresh = self
            .app
            .refresh
            .as_deref()
            .ok_or_else(|| unavailable("REFRESH_UNAVAILABLE"))?;
        if write {
            let mut data = self.json(body, SCHEDULE).await?;
            if !fields(
                &data,
                &[
                    "version_id",
                    "source_id",
                    "interval_seconds",
                    "enabled",
                    "next_due_at",
                ],
            ) || !text(&data["version_id"], 1, 200)
                || !text(&data["source_id"], 1, 200)
                || !schedule_valid(&data)
            {
                return Err(invalid(SCHEDULE));
            }
            if data.get("enabled").is_none() {
                data["enabled"] = json!(true);
            }
            self.admit_worker_request(data["enabled"] == true).await?;
            let result = refresh.save(&self.p, self.project(), data).await?;
            return reply(201, result).await;
        }
        self.authorize(Permission::Read).await?;
        if self.endpoint == Schedule {
            let item = refresh
                .get(&self.p.tenant_id, self.id("schedule_id"))
                .await?
                .filter(|v| self.owned(v))
                .ok_or_else(|| error(404, "RESOURCE_NOT_FOUND"))?;
            return ok(item).await;
        }
        let schedules = refresh.list(&self.p.tenant_id, self.project()).await?;
        if !schedules.iter().all(|v| self.owned(v)) {
            return Err(denied());
        }
        ok(json!({"schedules":schedules})).await
    }
    async fn credentials(&self, body: Body) -> ServiceResult<Response> {
        let write = matches!(self.method, Method::POST | Method::DELETE);
        self.scope(&[if write { Scope::Write } else { Scope::Read }])?;
        let svc = self
            .app
            .credentials
            .as_deref()
            .ok_or_else(|| unavailable("CONNECTOR_CREDENTIALS_UNAVAILABLE"))?;
        self.authorize(Permission::ManageConnections).await?;
        let t = &self.p.tenant_id;
        let project = self.project();
        let source = self.id("source_id");
        let safe = |item: &Value| {
            self.owned(item)
                && fields(
                    item,
                    &[
                        "tenant_id",
                        "project_id",
                        "source_id",
                        "key_id",
                        "created_by",
                        "created_at",
                        "updated_at",
                        "binding_generation",
                    ],
                )
                && (source.is_empty() || item["source_id"] == source)
        };
        let missing = || error(404, "RESOURCE_NOT_FOUND");
        if self.endpoint == Credentials {
            let records = svc.list(t, project).await?;
            if !records.iter().all(safe) {
                return Err(denied());
            }
            return ok(json!({"credentials":records})).await;
        }
        if self.method == Method::DELETE {
            if !self
                .write_effect(svc.delete_if_generation(
                    t,
                    project,
                    source,
                    expected_generation(&self.headers)?,
                ))
                .await?
            {
                return Err(missing());
            }
            return ok(json!({"deleted":true})).await;
        }
        if self.method == Method::POST {
            let input = self.json(body, SECRET).await?;
            let secret = blocking(move || validate_secret(input)).await?;
            let result = self
                .write_effect(svc.save_if_generation(
                    t,
                    &self.p.id,
                    project,
                    source,
                    secret,
                    expected_generation(&self.headers)?,
                ))
                .await
                .map_err(|e| match e.code.as_str() {
                    credentials::MULTI_SECRET_UNSUPPORTED => {
                        explained(e.status, credentials::MULTI_SECRET_UNSUPPORTED, e.message)
                    }
                    _ if e.status == 409 || e.status == 412 => e,
                    _ => bad_input(e, SECRET),
                })?;
            if !safe(&result) {
                return Err(denied());
            }
            return reply(201, result).await;
        }
        ok(svc
            .get(t, project, source)
            .await?
            .filter(safe)
            .ok_or_else(missing)?)
        .await
    }
    async fn dataset_refresh(&self, body: Body) -> ServiceResult<Response> {
        let write = self.method == Method::POST;
        if write {
            self.scope(&[Scope::Write])?;
        } else {
            self.scope(&[Scope::Read, Scope::Write])?;
        }
        let svc = self.app.tabular_refresh.as_deref().ok_or_else(denied)?;
        let tenant = &self.p.tenant_id;
        let project = self.project();
        let bad = || invalid(DATASET);
        let mut limit = 20;
        if self.endpoint == DatasetRuns {
            self.query_keys(&["limit"], DATASET)?;
            limit = decimal(self.param("limit").unwrap_or("20"), 3)
                .filter(|v| (1..=100).contains(v))
                .ok_or_else(bad)? as usize;
        } else {
            self.query_keys(&[], DATASET)?;
        }
        if write {
            let raw = read_bounded_body(&self.headers, body, 16384)
                .await
                .map_err(|e| if e.status == 413 { bad() } else { e })?;
            if self.endpoint == DatasetSchedules {
                let mut data = parse(&raw, DATASET)?;
                if !fields(
                    &data,
                    &[
                        "profile_id",
                        "interval_seconds",
                        "next_due_at",
                        "enabled",
                        "missed_run_policy",
                        "max_attempts",
                    ],
                ) || !schedule_valid(&data)
                    || !text(&data["profile_id"], 1, 128)
                {
                    return Err(bad());
                }
                for (k, v) in [
                    ("enabled", json!(true)),
                    ("missed_run_policy", json!("coalesce")),
                    ("max_attempts", json!(3)),
                ] {
                    if data.get(k).is_none() {
                        data[k] = v;
                    }
                }
                if !matches!(data["max_attempts"].as_u64(), Some(1..=5))
                    || !matches!(
                        data["missed_run_policy"].as_str(),
                        Some("coalesce" | "skip")
                    )
                {
                    return Err(bad());
                }
                self.admit_worker_request(data["enabled"] == true).await?;
                return ok(svc.save(&self.p, project, data).await?).await;
            }
            if !matches!(raw.trim_ascii(), b"" | b"{}") {
                return Err(bad());
            }
            self.guard().authorize().await?;
        } else {
            self.authorize(Permission::Read).await?;
            if self.endpoint == DatasetSchedules {
                let found = self.app.store.get_project(tenant, project).await?;
                if found.tenant_id != *tenant || found.id != project {
                    return Err(denied());
                }
                let items = svc.list(tenant, project).await?;
                if !items.iter().all(|v| self.owned(v)) {
                    return Err(denied());
                }
                return ok(json!({"items":items})).await;
            }
        }
        let id = self.id("schedule_id");
        let schedule = svc
            .get(tenant, id)
            .await?
            .filter(|v| self.owned(v) && v["id"] == id)
            .ok_or_else(denied)?;
        let id = schedule["id"].as_str().ok_or_else(denied)?;
        if write {
            return ok(svc
                .cancel(tenant, id)
                .await?
                .filter(|v| self.owned(v))
                .ok_or_else(denied)?)
            .await;
        }
        let items = svc.list_runs(tenant, id, limit).await?;
        if !items
            .iter()
            .all(|v| self.owned(v) && v["schedule_id"] == id)
        {
            return Err(denied());
        }
        ok(json!({"items":items})).await
    }
    async fn tabular_sources(&self) -> ServiceResult<Response> {
        self.authorize(Permission::Author).await?;
        let store = self
            .app
            .tabular_store
            .as_deref()
            .ok_or_else(|| unavailable(STORAGE))?;
        let mut data = store
            .tabular_source_state(&self.p.tenant_id, self.project())
            .await
            .map_err(|e| tabular_error(e, TABULAR))?;
        self.authorize(Permission::Author).await?;
        let profiles = match &self.app.postgres_sources {
            Some(dir) => {
                dir.available(&self.p.tenant_id, self.project(), &self.p.id)
                    .await?
            }
            None => Vec::new(),
        };
        let integrity = || error(409, "TABULAR_INTEGRITY_ERROR");
        let sources = data
            .get_mut("sources")
            .and_then(Value::as_array_mut)
            .ok_or_else(integrity)?;
        for source in sources {
            if !source.is_object() {
                return Err(integrity());
            }
            if let Some(profile) = profiles.iter().find(|v| v["source_id"] == source["id"]) {
                source["name"] = profile["name"].clone();
                source["refresh_modes"] = json!(["postgres_on_demand"]);
                source["profile_id"] = profile["id"].clone();
            }
        }
        let configured = |b| if b { "configured" } else { "unconfigured" };
        data["connectors"] = self.app.connectors.clone();
        data["remote_import_modes"] = json!(["csv_reimport", "csv_create"]);
        data["postgres_status"] = json!(configured(self.app.postgres_sources.is_some()));
        data["postgres_profiles"] = Value::Array(profiles);
        data["dataset_refresh_status"] = json!(configured(self.app.tabular_refresh.is_some()));
        data["max_import_bytes"] = json!(CSV_LIMIT);
        data["max_import_rows"] = json!(dataviz_service_core::MAX_CSV_ROWS);
        let manage = self.authorize(Permission::ManageConnections).await.is_ok();
        if !manage {
            if let Some(fields) = data.as_object_mut() {
                fields.remove("model_tables");
            }
            if let Some(service) = &self.app.external_sources {
                let pending = service.review_count(&self.p, self.project()).await?;
                if pending > 0 {
                    data["migration_review"] = json!(pending);
                } else {
                    data["migration_review_complete"] = json!(true);
                }
            }
        } else if data.get("model_tables").is_some() {
            data["remote_import_modes"] = json!(["csv_reimport", "csv_create", "csv_bind"]);
        }
        if let Some(service) = &self.app.external_sources
            && manage
        {
            let migrated = service.list(&self.p, self.project()).await?.len();
            if migrated > 0 {
                data["migrated_sources"] = json!(migrated);
            }
            let warnings = service.warnings(&self.p, self.project()).await?.len();
            if warnings > 0 {
                data["migration_warnings"] = json!(warnings);
            }
        }
        ok(data).await
    }
    async fn import(&self, body: Body) -> ServiceResult<Response> {
        let guard = self.guard();
        guard.authorize().await?;
        let _cancel = CancelOnDrop::new(guard.clone());
        let pg = self.endpoint == Postgres;
        let store = self
            .app
            .tabular_store
            .as_deref()
            .ok_or_else(|| unavailable(if pg { PG } else { STORAGE }))?;
        let content = header_value(&self.headers, "content-type")
            .split(';')
            .next()
            .unwrap_or_default();
        let make = |key, version, checksum| TabularImport {
            principal: &self.p,
            project_id: self.project(),
            idempotency_key: key,
            base_version: version,
            base_checksum: checksum,
            authorization: guard.clone(),
        };
        let bad = || invalid(TABULAR);
        let result = match self.endpoint {
            Postgres => {
                let directory = self
                    .app
                    .postgres_sources
                    .as_deref()
                    .ok_or_else(|| unavailable(PG))?;
                let key = checked_key(&self.headers, TABULAR)?;
                if content != "application/json" {
                    return Err(error(415, "JSON_CONTENT_TYPE_REQUIRED"));
                }
                let data = read_json(&self.headers, body, 4096, TABULAR)
                    .await
                    .map_err(tabular_limit)?;
                if !fields(
                    &data,
                    &["profile_id", "mode", "base_version", "base_checksum"],
                ) || !text(&data["profile_id"], 1, 128)
                {
                    return Err(bad());
                }
                let profile = data["profile_id"].as_str().ok_or_else(bad)?;
                let mode = data["mode"]
                    .as_str()
                    .filter(|s| matches!(*s, "import" | "refresh"))
                    .ok_or_else(bad)?;
                let version = data["base_version"]
                    .as_i64()
                    .filter(|v| (1..=999999999).contains(v))
                    .ok_or_else(bad)?;
                let sum = data["base_checksum"]
                    .as_str()
                    .filter(|s| checksum(s))
                    .ok_or_else(bad)?;
                store
                    .import_tabular_postgres(
                        make(key, version, sum.into()),
                        directory,
                        profile,
                        mode,
                    )
                    .await
                    .map_err(|e| tabular_error(e, "POSTGRES_SCHEMA_DRIFT"))?
            }
            Prepare => {
                if !store.supports_prepare() {
                    return Err(unavailable(STORAGE));
                }
                if !content.trim().eq_ignore_ascii_case("application/json") {
                    return Err(error(415, "JSON_CONTENT_TYPE_REQUIRED"));
                }
                let _permit = self
                    .app
                    .preparation_slots
                    .acquire()
                    .await
                    .map_err(|_| unavailable("PREPARATION_UNAVAILABLE"))?;
                let input = read_json(&self.headers, body, PREPARE_LIMIT, TABULAR).await?;
                if !input.is_object() {
                    return Err(bad());
                }
                let key = header_value(&self.headers, "idempotency-key").trim();
                match store
                    .prepare(&self.p, self.project(), key, guard.clone(), input)
                    .await
                    .map_err(|e| tabular_error(e, TABULAR))?
                {
                    PreparationResult::Success(v) => v,
                    PreparationResult::InvalidStep(detail) => return reply(400, detail).await,
                }
            }
            _ => {
                let mode = self
                    .path
                    .get("operation")
                    .map(String::as_str)
                    .unwrap_or("reimport");
                if !matches!(mode, "preview" | "create" | "reimport" | "bind") {
                    return Err(error(404, "NOT_FOUND"));
                }
                let import = if mode == "preview" {
                    None
                } else {
                    let key = checked_key(&self.headers, TABULAR)?;
                    let version = decimal(self.param("base_version").unwrap_or_default(), 9)
                        .filter(|v| *v > 0)
                        .ok_or_else(bad)?;
                    let sum = self
                        .param("base_checksum")
                        .filter(|s| checksum(s))
                        .ok_or_else(bad)?;
                    Some(make(key, version as i64, sum.into()))
                };
                let upload_key = self.param("upload_key");
                if let Some(key) = upload_key {
                    if !crate::uploads::is_own_csv_upload(
                        &self.p.tenant_id,
                        self.project(),
                        &self.p.id,
                        key,
                    ) {
                        return Err(denied());
                    }
                    if mode == "bind" {
                        self.query_keys(
                            &["source_id", "base_version", "base_checksum", "upload_key"],
                            TABULAR,
                        )?;
                    }
                } else {
                    if content != "text/csv" {
                        return Err(error(415, "CSV_CONTENT_TYPE_REQUIRED"));
                    }
                    if mode == "bind" {
                        self.query_keys(&["source_id", "base_version", "base_checksum"], TABULAR)?;
                    }
                }
                let busy = || error(429, "DATA_SOURCES_BUSY");
                let _slot = self
                    .app
                    .csv_slots
                    .try_acquire(&self.p.tenant_id)
                    .ok_or_else(busy)?;
                let _permit = self
                    .app
                    .preparation_slots
                    .try_acquire()
                    .map_err(|_| busy())?;
                let bytes = if let Some(key) = upload_key {
                    if !read_bounded_body(&self.headers, body, 0).await?.is_empty() {
                        return Err(bad());
                    }
                    let uploads = self.uploads()?;
                    let stored = uploads.objects.get(key).await.map_err(|e| {
                        if e.status == 404 {
                            error(404, "UPLOAD_NOT_FOUND")
                        } else {
                            e
                        }
                    })?;
                    if stored.is_empty() {
                        return Err(invalid("UPLOAD_EMPTY"));
                    }
                    if stored.len() > CSV_LIMIT {
                        return Err(explained(413, "TABULAR_INPUT_TOO_LARGE", CSV_BUDGET.into()));
                    }
                    Bytes::from(stored)
                } else {
                    read_paced_body(&self.headers, body, CSV_LIMIT, MAX_SILENCE, CSV_TIME)
                        .await
                        .map_err(|e| {
                            if e.status == 413 {
                                explained(413, "TABULAR_INPUT_TOO_LARGE", CSV_BUDGET.into())
                            } else {
                                e
                            }
                        })?
                };
                let source = self
                    .path
                    .get("source_id")
                    .map(String::as_str)
                    .or_else(|| self.param("source_id"))
                    .unwrap_or_default();
                match import {
                    None => store.preview_csv(bytes).await,
                    Some(import) if mode == "bind" => {
                        if source.trim().is_empty()
                            || source.chars().count() > 500
                            || source.chars().any(char::is_control)
                        {
                            return Err(bad());
                        }
                        store.bind_model_csv(import, source, bytes).await
                    }
                    Some(import) if mode == "create" => {
                        let schema = self.param("schema").unwrap_or_default();
                        if schema.chars().count() > 32768 {
                            return Err(invalid("INVALID_TABULAR_SCHEMA"));
                        }
                        let schema = parse(schema.as_bytes(), "INVALID_TABULAR_CSV")?;
                        store
                            .create_tabular_csv(import, source, bytes, schema)
                            .await
                    }
                    Some(import) => store.reimport_tabular_csv(import, source, bytes).await,
                }
                .map_err(|e| match e.code.as_str() {
                    "INVALID_MODEL_CSV" => explained(400, "INVALID_MODEL_CSV", e.message),
                    "TABULAR_BUDGET_EXCEEDED" => {
                        explained(413, "TABULAR_INPUT_TOO_LARGE", CSV_BUDGET.into())
                    }
                    _ => tabular_error(e, "INVALID_TABULAR_CSV"),
                })?
            }
        };
        guard.authorize().await?;
        let created = if self.endpoint == Prepare {
            result["replayed"] == false
        } else {
            self.id("operation") != "preview" && result["replayed"] != true
        };
        reply(if created { 201 } else { 200 }, result).await
    }
}
