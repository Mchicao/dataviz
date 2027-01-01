use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{
    Job, JobStatus, MemoryObjects, ServiceError, ServiceResult, SharedObjects,
};
use dataviz_service_migration::{
    CheckpointWriter, JobCompletion, JobFailure, JobHandler, VersionJobCompletion,
    VersionMaterialization, WorkerSettings,
    dataset::{Datasets, MaterializedDataset},
    dispatch::{JOB_TYPE_POWER_BI_IMPORT, JOB_TYPE_TABLEAU_TO_PBIP},
    ports::{
        LocalQueryExecutor, LocalSnapshot, LookupPlan, QueryRows, RuntimeFailure,
        RuntimeResultsMaterializer, RuntimeResultsRequest, SnapshotQuery, SnapshotQueryFailure,
        local_datasets, shared_session,
    },
};
use dataviz_service_query as q;
use dataviz_service_store as st;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json, value::RawValue};

use crate::local_tables::{LocalTables, job_tables};
use crate::worker::native_handlers_with_runtime_and_pages;

const MAX_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const UPLOADS: &str = "tenant-a/uploads/project-a/";
pub(crate) const STAGING: &str = "tenant-a/projects/project-a/versions/version-a/staging/job-a/";
const NO_PRINCIPAL: &str = "Semantic row-level security requires an authenticated principal.";

pub struct NoopCheckpoint;

#[async_trait]
impl CheckpointWriter for NoopCheckpoint {
    async fn checkpoint(&self, _value: Value) -> Result<(), JobFailure> {
        Ok(())
    }
}

pub struct LocalRuntime {
    executor: Arc<q::DuckDBQueryExecutor>,
    staging: PathBuf,
    for_jobs: bool,
}

impl LocalRuntime {
    pub fn new(work_dir: &Path) -> ServiceResult<Self> {
        let limits = q::DuckDBLimits::from_environment()?.one_at_a_time();
        let executor = Arc::new(q::DuckDBQueryExecutor::new(
            limits,
            work_dir.join("duckdb"),
        )?);
        Ok(Self {
            executor,
            staging: work_dir.join("staging"),
            for_jobs: false,
        })
    }

    pub(crate) fn for_jobs(work_dir: &Path) -> ServiceResult<Self> {
        let executor = q::DuckDBQueryExecutor::new(
            q::DuckDBLimits::from_environment()?,
            work_dir.join("duckdb"),
        )?;
        Ok(Self {
            executor: Arc::new(executor),
            staging: work_dir.join("staging"),
            for_jobs: true,
        })
    }

    fn parse<T: serde::de::DeserializeOwned>(&self, value: &Value) -> ServiceResult<T> {
        serde_json::from_value(value.clone()).map_err(|error| {
            if self.for_jobs {
                st::runtime_materialization("Invalid runtime materialization.")
            } else {
                ServiceError::internal(error)
            }
        })
    }

    fn unsecured(&self, model: &Value, refusal: &str) -> ServiceResult<()> {
        if !self.for_jobs
            || self
                .parse::<q::SemanticModel>(model)?
                .rls_intents
                .is_empty()
        {
            return Ok(());
        }
        Err(st::semantic_rls_unavailable(refusal))
    }

    fn tables(
        &self,
        sources: &Datasets,
        request: Option<&SnapshotQuery<'_>>,
        disk_cache: usize,
    ) -> ServiceResult<LocalTables> {
        if self.for_jobs {
            return job_tables(self.executor.limits(), sources, request);
        }
        let staging_directory = sources
            .values()
            .next()
            .and_then(|d| d.parquet_path.parent())
            .map_or_else(
                || self.staging.clone(),
                |parent| parent.join("query-staging"),
            );
        LocalTables::new(
            Arc::clone(&self.executor),
            q::SnapshotOptions {
                staging_directory,
                max_disk_cache_entries: disk_cache,
                ..Default::default()
            },
        )
    }

    async fn run_snapshot(
        &self,
        snapshots: &BTreeMap<String, LocalSnapshot>,
        request: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure> {
        let sources = local_datasets(snapshots);
        let data = async {
            self.unsecured(request.semantic_model, NO_PRINCIPAL)?;
            shared_session(request.sessions, || {
                self.tables(&sources, Some(&request), 1024)
            })?
            .query(request.semantic_model, &sources, request.query)
            .await
        }
        .await
        .map_err(|e| {
            if matches!(
                e.code.as_str(),
                "UNSUPPORTED_QUERY" | "RUNTIME_NOT_MATERIALIZED" | "QUERY_INPUT_TOO_LARGE"
            ) {
                SnapshotQueryFailure::Execution(e.message)
            } else {
                SnapshotQueryFailure::Runtime(e.into())
            }
        })?;
        Ok(Arc::new(data))
    }
}

type QueryReq = (
    q::QuerySpec,
    tokio::sync::oneshot::Sender<ServiceResult<q::Dataset>>,
);
struct Forward {
    queries: tokio::sync::mpsc::Sender<QueryReq>,
    max_result_rows: usize,
}

#[async_trait]
impl q::VisualQueryRunner for Forward {
    async fn execute_query(&self, query: q::QuerySpec) -> ServiceResult<q::Dataset> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.queries
            .send((query, tx))
            .await
            .map_err(|_| ServiceError::internal("Query cancelled"))?;
        rx.await
            .map_err(|_| ServiceError::internal("Query cancelled"))?
    }
    fn max_result_rows(&self) -> usize {
        self.max_result_rows
    }
    fn forecasts(&self) -> Option<&dyn q::ForecastRunner> {
        Some(&crate::runtime::Forecast)
    }
}

#[async_trait]
impl RuntimeResultsMaterializer for LocalRuntime {
    async fn materialize_runtime_results(
        &self,
        r: RuntimeResultsRequest<'_>,
    ) -> Result<Value, RuntimeFailure> {
        let plan: q::RenderPlan = self.parse(r.render_plan)?;
        let model: q::SemanticModel = self.parse(r.semantic_model)?;
        let mut local = None;
        let (send, mut recv) = tokio::sync::mpsc::channel(1);
        let future = q::materialize_runtime_results(
            &plan,
            &model,
            None,
            Arc::new(Forward {
                queries: send,
                max_result_rows: self.executor.limits().max_result_rows,
            }),
            q::MaterializationOptions {
                anchor: r.anchor,
                reuse_query_results: true,
                isolate_failures: r.isolate_failures,
                ..Default::default()
            },
        );
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => return result.map_err(RuntimeFailure::from),
                Some((query, reply)) = recv.recv() => {
                    let dataset = if let Some(runner) = r.query_runner {
                        let value = serde_json::to_value(query).map_err(ServiceError::internal)?;
                        let result = runner.run_query(&value).await?;
                        let dataset = result
                            .downcast::<q::Dataset>()
                            .map_err(|_| ServiceError::internal("Invalid migration query result"))?;
                        Ok(Arc::unwrap_or_clone(dataset))
                    } else {
                        if local.is_none() {
                            self.unsecured(r.semantic_model, NO_PRINCIPAL)?;
                            local = Some(self.tables(r.datasets, None, 1024)?);
                        }
                        let tables = local
                            .as_ref()
                            .ok_or_else(|| ServiceError::internal("Missing local runner"))?;
                        let value = serde_json::to_value(query).map_err(ServiceError::internal)?;
                        tables.query(r.semantic_model, r.datasets, &value).await
                    };
                    reply.send(dataset).map_err(|_| ServiceError::internal("Query cancelled"))?;
                }
            }
        }
    }
}

#[async_trait]
impl LocalQueryExecutor for LocalRuntime {
    async fn plan_lookups(
        &self,
        model: &Value,
        query: &Value,
    ) -> Result<Option<LookupPlan>, RuntimeFailure> {
        self.unsecured(model, "Secured query cannot be evaluated safely.")?;
        let model: q::SemanticModel = self.parse(model)?;
        let spec: q::QuerySpec = self.parse(query)?;
        let entities = q::queried_entities(&model, &spec);
        Ok((entities.len() > 1).then(|| LookupPlan {
            entities: entities.into_iter().collect(),
            contextual: false,
            plan: Arc::new(query.clone()),
        }))
    }
    async fn execute_relationships(
        &self,
        _: &LookupPlan,
        sources: &BTreeMap<String, LocalSnapshot>,
        request: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure> {
        self.run_snapshot(sources, request).await
    }
    async fn execute_snapshot(
        &self,
        source: &LocalSnapshot,
        request: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure> {
        self.run_snapshot(
            &BTreeMap::from([(source.manifest.datasource.clone(), source.clone())]),
            request,
        )
        .await
    }
    async fn execute_lookup_rows(
        &self,
        model: &Value,
        plan: &LookupPlan,
        datasets: &Datasets,
    ) -> Result<QueryRows, RuntimeFailure> {
        let query = plan
            .plan
            .downcast_ref::<Value>()
            .ok_or_else(|| ServiceError::internal("Invalid lookup query"))?;
        self.unsecured(model, NO_PRINCIPAL)?;
        Ok(Arc::new(
            self.tables(datasets, None, 0)?
                .query(model, datasets, query)
                .await?,
        ))
    }
    async fn execute_rows(
        &self,
        model: &Value,
        query: &Value,
        dataset: &MaterializedDataset,
    ) -> Result<QueryRows, RuntimeFailure> {
        let spec: q::QuerySpec = self.parse(query)?;
        self.unsecured(model, NO_PRINCIPAL)?;
        let sources = BTreeMap::from([(spec.from_datasource.clone(), dataset.clone())]);
        Ok(Arc::new(
            self.tables(&sources, None, 0)?
                .query(model, &sources, query)
                .await?,
        ))
    }
}

pub(crate) fn local_job(job_type: &str) -> Job {
    let started = DateTime::UNIX_EPOCH + chrono::TimeDelta::days(20_454);
    Job {
        id: "job-a".to_owned(),
        tenant_id: "tenant-a".to_owned(),
        project_id: "project-a".to_owned(),
        version_id: "version-a".to_owned(),
        job_type: job_type.to_owned(),
        status: JobStatus::Running,
        idempotency_key: "request-a".to_owned(),
        created_at: started,
        started_at: Some(started),
        completed_at: None,
        error_code: None,
        error_message: None,
    }
}

pub fn local_worker_settings() -> Result<WorkerSettings, String> {
    WorkerSettings::from_lookup(
        &|name| match name {
            "DATAVIZ_WORKER_TENANTS" => Some("tenant-a".to_owned()),
            _ => std::env::var(name).ok(),
        },
        &|name| match name {
            "DATAVIZ_DATABASE_URL" => Ok("postgresql://unused@127.0.0.1/unused".to_owned()),
            "DATAVIZ_S3_ENDPOINT_URL" => Ok("https://unused.test".to_owned()),
            "DATAVIZ_S3_BUCKET" => Ok("unused".to_owned()),
            "DATAVIZ_S3_ACCESS_KEY_ID" => Ok("unused".to_owned()),
            "DATAVIZ_S3_SECRET_ACCESS_KEY" => Ok("unused".to_owned()),
            _ => Err(format!("missing {name}")),
        },
    )
}

fn safe_relative_path(raw: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(format!("Unsafe artifact path: {raw}")),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(format!("Empty artifact path: {raw}"));
    }
    Ok(out)
}

fn safe_project_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(format!("Invalid project name: {raw}"));
    }
    Ok(trimmed.to_owned())
}

fn unrestricted(version: &VersionJobCompletion) -> bool {
    version.result["security"]["policies"] == 0
        && version.result["security"]["requires_review"] == 0
        && version.materialization.semantic_model["rls_intents"]
            .as_array()
            .is_some_and(Vec::is_empty)
}

fn schema_marker(project: &Value) -> Value {
    let notices: Vec<_> = project["approximations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item["category"].as_str(),
                Some("unreadable" | "formula_blank")
            )
        })
        .collect();
    json!({"status":"schema_only","contains_source_data":false,"reason":"EXTERNAL_DATA_REQUIRED","notices":notices})
}

fn schema_only_project(
    data: &VersionMaterialization,
    images: &BTreeMap<String, Vec<u8>>,
    name: &str,
) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    let mut datasets = Map::new();
    for entity in data.semantic_model["entities"]
        .as_array()
        .ok_or("Missing entities")?
    {
        let table = entity["name"].as_str().ok_or("Missing table name")?;
        let columns: Vec<_> = entity["fields"]
            .as_array()
            .ok_or("Missing fields")?
            .iter()
            .filter(|field| field["expression"].is_null())
            .map(|field| &field["name"])
            .collect();
        if columns.is_empty() {
            return Err("Schema-only export requires physical columns".into());
        }
        datasets.insert(
            table.to_owned(),
            json!({"name":table,"columns":columns,"rows":[]}),
        );
    }
    let request = json!({
        "protocol":pbip_exporter::model::PROTOCOL,"operation":"build_project","origin":"tableau",
        "display_name":name,"model":data.semantic_model,"datasets":datasets,
        "presentation":dataviz_service_migration::pbip_view::exported(&data.presentation_ir, &data.render_plan),
        "interaction":data.interaction_ir
    });
    let bytes = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    let result: Value =
        serde_json::from_slice(&pbip_exporter::process_bytes(&bytes)).map_err(|e| e.to_string())?;
    let files = result["project"]["files"]
        .as_array()
        .ok_or("Schema-only PBIP export failed")?;
    let files = files
        .iter()
        .map(|file| {
            Ok((
                file["relative_path"]
                    .as_str()
                    .ok_or("Invalid project path")?,
                file["content"].as_str().ok_or("Invalid project content")?,
            ))
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let mut out = Vec::new();
    for (path, content) in &files {
        out.push((
            Path::new("pbip").join(safe_relative_path(path)?),
            content.as_bytes().to_vec(),
        ));
    }
    for (path, bytes) in dataviz_service_migration::images::exported(files, images) {
        out.push((
            Path::new("pbip").join(safe_relative_path(&path)?),
            bytes.to_vec(),
        ));
    }
    if !out
        .iter()
        .any(|(path, _)| path.extension().is_some_and(|ext| ext == "pbip"))
    {
        return Err("Missing schema-only PBIP entry point".into());
    }
    out.push((
        PathBuf::from("pbip/schema-only.json"),
        schema_marker(&result["project"]).to_string().into_bytes(),
    ));
    Ok(out)
}

fn write_json(out: &mut Vec<u8>, value: &impl Serialize) -> Option<()> {
    serde_json::to_writer(out, value).ok()
}

fn write_validation_field(out: &mut Vec<u8>, field: &Field) -> Option<()> {
    match field {
        Field::Null => write_json(out, &()),
        Field::Bool(v) => write_json(out, v),
        Field::Int(v) => write_json(out, v),
        Field::Long(v) => write_json(out, v),
        Field::Double(v) if v.is_finite() => write_json(out, v),
        Field::Float(v) if v.is_finite() => write_json(out, v),
        Field::Str(v) => write_json(out, v),
        Field::Date(v) => write_json(
            out,
            &chrono::NaiveDate::from_num_days_from_ce_opt(v.checked_add(719_163)?)?,
        ),
        Field::TimestampMillis(v) => write_json(
            out,
            &DateTime::<Utc>::from_timestamp_millis(*v)?.naive_utc(),
        ),
        Field::TimestampMicros(v) => write_json(
            out,
            &DateTime::<Utc>::from_timestamp_micros(*v)?.naive_utc(),
        ),
        Field::Decimal(_) => write_json(
            out,
            &serde_json::from_str::<Value>(&field.to_string()).ok()?,
        ),
        _ => None,
    }
}

fn validation_rows(ds: &MaterializedDataset, remaining: &mut usize) -> Option<Box<RawValue>> {
    let reader = SerializedFileReader::new(fs::File::open(&ds.parquet_path).ok()?).ok()?;
    let mut out = b"{\"rows\":[".to_vec();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut count = 0usize;
    for row in reader.get_row_iter(None).ok()? {
        let row = row.ok()?;
        if count == 0 {
            let mut seen = HashSet::new();
            for (name, _) in row.get_column_iter() {
                if !seen.insert(name.as_str()) {
                    return None;
                }
                let mut key = Vec::new();
                write_json(&mut key, name)?;
                key.push(b':');
                keys.push(key);
            }
        } else {
            out.push(b',');
        }
        let start = out.len();
        out.push(b'{');
        for (index, (key, (_, field))) in keys.iter().zip(row.get_column_iter()).enumerate() {
            if index > 0 {
                out.push(b',');
            }
            out.extend_from_slice(key);
            write_validation_field(&mut out, field)?;
        }
        out.push(b'}');
        *remaining = remaining.checked_sub(out.len() - start + 1)?;
        count += 1;
    }
    out.extend_from_slice(b"]}");
    if count != ds.row_count {
        return None;
    }
    RawValue::from_string(String::from_utf8(out).ok()?).ok()
}

struct ValidationTables(Vec<(String, Box<RawValue>)>);

impl Serialize for ValidationTables {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(name, rows)| (name, rows)))
    }
}

#[derive(Serialize)]
struct ValidationContext<'a> {
    datasets: ValidationTables,
    cases: &'a [Value],
    import_compile_ms: f64,
}

fn filtered_ir(
    data: &VersionMaterialization,
    field: &str,
    selection: &Value,
) -> Result<st::CanonicalIr, String> {
    let mut semantic = data.semantic_model.clone();
    let mut interaction = data.interaction_ir.clone();
    let entities = semantic["entities"].as_array().ok_or("Missing entities")?;
    let [entity] = entities.as_slice() else {
        return Err("Validation selections require a single entity".into());
    };
    let qualified = format!(
        "{}.{field}",
        entity["name"].as_str().ok_or("Missing entity name")?
    );
    semantic["filters"]
        .as_array_mut()
        .ok_or("Missing model filters")?
        .retain(|f| f["target"]["kind"] != "field_ref" || f["target"]["name"] != field);
    let preserve =
        |f: &Value| f["target_field"] != field && f["target_field"] != qualified.as_str();
    for page in interaction["pages"].as_array_mut().ok_or("Missing pages")? {
        page["filters"]
            .as_array_mut()
            .ok_or("Missing page filters")?
            .retain(preserve);
    }
    let filters = interaction["global_filters"]
        .as_array_mut()
        .ok_or("Missing global filters")?;
    filters.retain(preserve);
    if !selection.is_null() {
        filters.push(json!({"filter_id":"validation_selection","name":field,"target_field":field,"operator":"in","scope":"workbook","target_visual_ids":[],"values":[selection]}));
    }
    st::CanonicalIr::parse(&semantic, &data.presentation_ir, &interaction)
}

async fn validation_cases(
    data: &VersionMaterialization,
    runtime: &LocalRuntime,
    request: &Value,
) -> Result<Vec<Value>, String> {
    let field = request["field"]
        .as_str()
        .ok_or("Missing validation field")?;
    let values = request["values"]
        .as_array()
        .filter(|v| (1..=10).contains(&v.len()))
        .ok_or("Invalid validation values")?;
    let repetitions = request["repetitions"]
        .as_u64()
        .filter(|n| (1..=100).contains(n))
        .ok_or("Invalid validation repetitions")?;
    let mut cases = Vec::new();
    for value in values {
        let mut first = None;
        let mut timings = Vec::new();
        for _ in 0..repetitions {
            let start = std::time::Instant::now();
            let ir = filtered_ir(data, field, value)?;
            let plan = st::compile_render_plan(&ir).map_err(|e| e.message)?;
            let results = runtime
                .materialize_runtime_results(RuntimeResultsRequest {
                    render_plan: &plan,
                    semantic_model: &ir.semantic.to_value(),
                    datasets: &data.datasets,
                    query_runner: None,
                    anchor: None,
                    isolate_failures: false,
                })
                .await
                .map_err(|e| e.into_service_error().message)?;
            timings.push(start.elapsed().as_secs_f64() * 1000.0);
            let snapshot = json!({"plan":plan,"results":results});
            if first.as_ref().is_some_and(|prior| prior != &snapshot) {
                return Err("Inconsistent repeated runtime results".into());
            }
            first.get_or_insert(snapshot);
        }
        cases.push(json!({"value":value,"runtime":first,"milliseconds":timings}));
    }
    Ok(cases)
}

async fn validation_context(
    version: &VersionJobCompletion,
    runtime: &LocalRuntime,
    output: &Path,
    import_compile_ms: f64,
) -> Result<(), String> {
    let data = &version.materialization;
    let mut datasets = Vec::new();
    let mut cases = Vec::new();
    if unrestricted(version) {
        let mut bytes = 64 * 1024 * 1024;
        let mut cells = 2_000_000usize;
        for (name, ds) in &data.datasets {
            let needed = ds.row_count.saturating_mul(ds.schema.len());
            if ds.row_count <= 100_000 && needed <= cells {
                cells -= needed;
                if let Some(rows) = validation_rows(ds, &mut bytes) {
                    datasets.push((name.clone(), rows));
                }
            }
        }
        if let Ok(raw) = std::env::var("DATAVIZ_LOCAL_FILTER_CASES") {
            let request = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            cases = validation_cases(data, runtime, &request).await?;
        }
    }
    let file = fs::File::create_new(output.join("validation.json")).map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(
        &mut writer,
        &ValidationContext {
            datasets: ValidationTables(datasets),
            cases: &cases,
            import_compile_ms,
        },
    )
    .map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

pub async fn migrate_workbook(
    source: &Path,
    output: &Path,
    project_name: Option<&str>,
) -> Result<Value, String> {
    migrate_workbook_pages(source, output, project_name, &[]).await
}

pub async fn migrate_workbook_pages(
    source: &Path,
    output: &Path,
    project_name: Option<&str>,
    pages: &[String],
) -> Result<Value, String> {
    let meta = fs::symlink_metadata(source).map_err(|e| format!("Cannot stat source: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Source must be a regular non-symlink file".to_owned());
    }
    if meta.len() > MAX_SOURCE_BYTES {
        return Err("Source exceeds byte limit".to_owned());
    }
    let source_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Source filename must be valid UTF-8")?
        .to_owned();
    let lower_name = source_name.to_ascii_lowercase();
    let is_tableau = lower_name.ends_with(".twb") || lower_name.ends_with(".twbx");
    let is_powerbi = lower_name.ends_with(".pbix")
        || lower_name.ends_with(".pbit")
        || lower_name.ends_with(".zip");
    if !is_tableau && !is_powerbi {
        return Err("Supported sources: .twb, .twbx, .pbix, .pbit, .zip".to_owned());
    }
    if is_powerbi && !pages.is_empty() {
        return Err(
            "Page selection (--page) is only supported for Tableau sources (.twb, .twbx)."
                .to_owned(),
        );
    }
    let default_name = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("migrated");
    let target_name = safe_project_name(project_name.unwrap_or(default_name))?;
    let target_dir = output.join(&target_name);
    let bytes = fs::read(source).map_err(|e| format!("Cannot read source: {e}"))?;

    let work = tempfile::tempdir().map_err(|e| format!("Cannot create work dir: {e}"))?;
    let runtime = Arc::new(LocalRuntime::new(work.path()).map_err(|e| e.message)?);
    let key = format!("{UPLOADS}{source_name}");
    let objects = MemoryObjects::default();
    objects
        .insert_if_absent(&key, bytes)
        .map_err(|e| e.message)?;
    let objects: SharedObjects = Arc::new(objects);
    local_worker_settings()?;
    let dispatcher = native_handlers_with_runtime_and_pages(
        &objects,
        runtime.clone(),
        runtime.clone(),
        None,
        pages,
    )
    .map_err(|e| e.message)?;

    let job = local_job(if is_tableau {
        JOB_TYPE_TABLEAU_TO_PBIP
    } else {
        JOB_TYPE_POWER_BI_IMPORT
    });
    let mut input = Map::new();
    input.insert("source_key".to_owned(), Value::String(key));
    input.insert("source_name".to_owned(), Value::String(source_name));

    let started = std::time::Instant::now();
    let completion = dispatcher
        .handle(&job, &input, &NoopCheckpoint, None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let JobCompletion::Version(version) = completion else {
        return Err("Expected Version completion from migration handler".to_owned());
    };
    let stored = &version.materialization;
    dataviz_service_store::canonical_ir_snapshot(
        Some(&stored.semantic_model),
        Some(&stored.presentation_ir),
        Some(&stored.interaction_ir),
    )
    .map_err(|error| error.message)?;
    let validation =
        std::env::var_os("DATAVIZ_LOCAL_VALIDATION_DIR").as_deref() == Some(output.as_os_str());
    let import_compile_ms = started.elapsed().as_secs_f64() * 1000.0;
    let schema_only = !validation
        && is_tableau
        && version.result["export_status"] == "not_generated_external_data"
        && version.materialization.datasets.is_empty()
        && unrestricted(&version);
    let mut export_status = version.result["export_status"].clone();
    if validation {
        validation_context(&version, &runtime, output, import_compile_ms).await?;
    }
    let pbip = target_dir.join("pbip");
    if (schema_only && pbip.try_exists().map_err(|e| e.to_string())?)
        || pbip
            .join("schema-only.json")
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Err(
            "Use a new project directory to keep schema-only and data-bearing exports separate"
                .into(),
        );
    }
    let artifact_keys = version.result["artifact_keys"]
        .as_array()
        .ok_or("Migration result missing artifact_keys")?;
    let mut written = Vec::with_capacity(artifact_keys.len());
    for (digest, bytes) in &version.images {
        if !st::is_sha256(digest) || st::sha256_hex(bytes) != *digest {
            return Err("Invalid dashboard image digest".into());
        }
        let relative = format!("images/{digest}");
        let directory = target_dir.join("images");
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        if fs::symlink_metadata(&directory)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("Invalid image directory".into());
        }
        let destination = target_dir.join(&relative);
        match fs::File::create_new(&destination) {
            Ok(mut file) => {
                std::io::Write::write_all(&mut file, bytes).map_err(|e| e.to_string())?
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&destination)
                        .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
                    && fs::read(&destination).is_ok_and(|data| data == *bytes) => {}
            Err(e) => return Err(e.to_string()),
        }
        written.push(relative);
    }
    for entry in artifact_keys {
        let full_key = entry.as_str().ok_or("Artifact key must be a string")?;
        let rel_raw = full_key
            .strip_prefix(STAGING)
            .ok_or("Unexpected artifact key layout")?;
        let rel = safe_relative_path(rel_raw)?;
        let dest = target_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Cannot create dir: {e}"))?;
        }
        let data = objects.get(full_key).await.map_err(|e| e.message)?;
        fs::write(&dest, data).map_err(|e| format!("Cannot write artifact: {e}"))?;
        written.push(rel.to_string_lossy().into_owned());
    }
    if schema_only
        && let Ok(files) =
            schema_only_project(&version.materialization, &version.images, default_name)
    {
        for (rel, content) in files {
            let dest = target_dir.join(&rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::write(dest, content).map_err(|e| e.to_string())?;
            written.push(rel.to_string_lossy().into_owned());
        }
        export_status = json!("schema_only");
    }
    let rows: BTreeMap<String, usize> = version
        .materialization
        .datasets
        .iter()
        .map(|(k, v)| (k.clone(), v.row_count))
        .collect();
    let mut summary = json!({
        "ok": true,
        "output_dir": target_dir.to_string_lossy(),
        "project_name": target_name,
        "files_written": written.len(),
        "files": written,
        "datasets": rows,
        "export_status":export_status,
        "runtime_materialized":version.result["runtime_materialized"],
    });
    if is_powerbi {
        let serving = &version.result["serving"];
        summary["serving"] = json!({
            "mode":serving["mode"],
            "visuals":serving["visuals"],
            "unavailable_visuals_by_reason":serving["unavailable_visuals_by_reason"],
            "unavailable_datasources":serving["unavailable_datasources"].as_array().map_or(0,Vec::len),
        });
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_marker_retains_omission_notices() {
        let note = json!({"category":"unreadable","source":"v","detail":"unsupported calculation"});
        let marker = schema_marker(&json!({"approximations":[note,{"category":"pbip_entry"}]}));
        assert_eq!(marker["notices"], json!([note]));
    }

    #[tokio::test]
    async fn dashboard_images_survive_packaged_workbooks_and_layout_only_reports() {
        use zip::{ZipWriter, write::SimpleFileOptions};

        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><circle r="1"/></svg>"#;
        let digest = st::sha256_hex(svg);
        let twb = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../Demos/migration_showcase/RetailOperations.twb"),
        )
        .unwrap()
        .replacen(
            "<zones>",
            r#"<zones>
            <zone id="81" type-v2="bitmap" param="Image/logo.png" alt-text="Logo" x="0" y="0" w="4000" h="5000"/>
            <zone id="82" type-v2="web" param="https://example.org/" x="0" y="5000" w="5000" h="5000"/>"#,
            1,
        );
        let behind = |name: &str, transparency: &str| {
            json!({"objects": {"background": [{"properties": {
                "transparency": {"expr": {"Literal": {"Value": transparency}}},
                "image": {"image": {
                    "scaling": {"expr": {"Literal": {"Value": "'Fill'"}}},
                    "url": {"expr": {"ResourcePackageItem": {
                        "PackageName": "RegisteredResources", "PackageType": 1, "ItemName": name
                    }}}
                }}
            }}]}})
        };
        let layout = json!({"sections":[{"name":"lost","displayName":"Lost","visualContainers":[],
            "config":behind("lost.png", "0D")
        },{"name":"page","config":behind("logo.png", "20D"),"visualContainers":[{
            "x":0,"y":0,"width":80,"height":50,
            "config":{"name":"logo","singleVisual":{"visualType":"image","objects":{
                "general":[{"properties":{"imageUrl":{"expr":{"ResourcePackageItem":{
                    "PackageName":"RegisteredResources","ItemName":"logo.png"
                }}}}}]
            }}}
        }]}]});
        for (extension, report, body, image) in [
            ("twbx", "test.twb", twb, "Image/logo.png"),
            (
                "pbix",
                "Report/Layout",
                layout.to_string(),
                "Report/StaticResources/RegisteredResources/logo.png",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join(format!("test.{extension}"));
            let mut zip = ZipWriter::new(fs::File::create(&source).unwrap());
            zip.start_file(report, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body.as_bytes()).unwrap();
            zip.start_file(image, SimpleFileOptions::default()).unwrap();
            zip.write_all(svg).unwrap();
            zip.finish().unwrap();
            let summary = migrate_workbook(&source, directory.path(), Some("bundle"))
                .await
                .unwrap();
            if extension == "pbix" {
                assert_eq!(summary["serving"]["mode"], "layout_only");
                assert_eq!(summary["serving"]["visuals"]["data_unavailable"], 0);
            } else {
                assert!(summary.get("serving").is_none());
            }
            let root = directory.path().join("bundle");
            assert_eq!(
                fs::read(root.join("images").join(&digest)).unwrap(),
                svg.as_slice()
            );
            let read = |name: &str| -> Value {
                serde_json::from_slice(&fs::read(root.join("neutral").join(name)).unwrap()).unwrap()
            };
            let plan = read("render_plan.json");
            let visuals = plan["visuals"].as_array().unwrap();
            let logo = visuals
                .iter()
                .find(|v| v["image"]["sha256"] == digest)
                .unwrap();
            assert_eq!(logo["kind"], "image");
            assert_eq!(logo["image"]["content_type"], "image/svg+xml");
            assert!(logo["query"].is_null());
            let presentation = read("presentation_ir.json");
            let matches = presentation["pages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|page| page["visuals"].as_array().unwrap())
                .any(|v| v["intent"] == "image" && v["properties"]["image"] == logo["image"]);
            assert!(matches);
            if extension == "pbix" {
                assert_eq!(
                    presentation["pages"][1]["properties"]["image"],
                    json!({"alt": "", "fit": "cover", "sha256": digest, "content_type": "image/svg+xml", "opacity": 0.8})
                );
                assert_eq!(
                    presentation["pages"][0]["properties"],
                    json!({"page_id": "lost"})
                );
                let diagnostics = read("migration_diagnostics.json");
                assert!(diagnostics.as_array().unwrap().iter().any(|item| {
                    item["message"].as_str().is_some_and(|text| {
                        text.starts_with("page 'Lost': its background picture is missing")
                    })
                }));
            }
            if extension == "twbx" {
                assert_eq!(
                    fs::read(root.join(format!(
                        "pbip/test.Report/StaticResources/RegisteredResources/{digest}.svg"
                    )))
                    .unwrap(),
                    svg.as_slice()
                );
                assert_eq!(logo["image"]["alt"], "Logo");
                assert!(
                    visuals
                        .iter()
                        .any(|v| v["image"]["href"] == "https://example.org/")
                );
            }
        }
    }

    #[tokio::test]
    async fn workbooks_without_packaged_data_keep_their_structure() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Demos/migration_showcase/RetailOperations.twb");
        let output = tempfile::tempdir().unwrap();
        let summary = migrate_workbook(&source, output.path(), Some("retail"))
            .await
            .unwrap();
        assert_eq!(summary["datasets"], json!({}));
        assert_eq!(summary["export_status"], "schema_only");
        assert_eq!(summary["runtime_materialized"], false);
        let project = output.path().join("retail/pbip");
        assert!(project.join("RetailOperations.pbip").is_file());
        assert!(project.join("schema-only.json").is_file());
        let table = fs::read_to_string(
            project.join("RetailOperations.SemanticModel/definition/tables/Orders.tmdl"),
        )
        .unwrap();
        assert!(table.contains("Table.FromColumns(Columns,") && table.contains("Revenue"));
        let results: Value = serde_json::from_slice(
            &fs::read(output.path().join("retail/neutral/runtime_results.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(results["diagnostics"][0]["code"], "EXTERNAL_DATA_REQUIRED");
        let visuals = results["visuals"].as_object().unwrap();
        assert!(!visuals.is_empty());
        assert!(
            visuals
                .values()
                .all(|state| state["status"] == "data_unavailable")
        );
    }
}
