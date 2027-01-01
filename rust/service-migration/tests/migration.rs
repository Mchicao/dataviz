use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::NaiveDate;
use dataviz_service_core::external_source::RowFilters;
use dataviz_service_core::{Job, MemoryObjects, ServiceError, ServiceResult, SharedObjects};
use dataviz_service_migration::archive::{
    ArchiveDirectory, ArchiveEntry, ArchiveError, ArchiveLimits, ArchiveReader, ZIP_DEFLATED,
};
use dataviz_service_migration::dataset::{DatasetColumn, Datasets, MaterializedDataset};
use dataviz_service_migration::ports::{
    DaxBatch, DaxLowering, HydrationFailure, HydrationLimits, LocalQueryExecutor, LocalSnapshot,
    LookupPlan, PbipProject, PbipProjectBuilder, PbipProjectRequest, PbixImportFailure,
    PbixImporter, PowerBiCompilation, PowerBiDatasetHydrator, PowerBiHydration, PowerBiImport,
    PowerBiProjectReader, PowerBiRenderPlanCompiler, PowerBiSourceDiagnosis, QueryRows,
    RuntimeFailure, RuntimeResultsMaterializer, RuntimeResultsRequest, SnapshotQuery,
    SnapshotQueryFailure, SourceAstCompilation, SourceAstCompiler, SourceStatus,
    TableauDatasetMaterializer, TableauPackage, TableauPackageReader, TemplateReport,
};
use dataviz_service_migration::powerbi_runtime::{hydrated_runtime_at, powerbi_serving};
use dataviz_service_migration::source_ast::{SourceAst, SourceNode};
use dataviz_service_migration::{
    CheckpointWriter, JobCompletion, JobFailure, JobHandler, PowerBiDependencies, PowerBiLimits,
    PowerBiMigrationHandler, VersionJobCompletion,
};
use serde_json::{Map, Value, json};

fn job() -> Job {
    serde_json::from_value(json!({
        "id": "job-a",
        "tenant_id": "tenant-a",
        "project_id": "project-a",
        "version_id": "version-a",
        "job_type": "POWER_BI_IMPORT",
        "status": "RUNNING",
        "idempotency_key": "request-a",
        "created_at": "2026-01-01T00:00:00Z",
        "started_at": null,
        "completed_at": null,
        "error_code": null,
        "error_message": null,
    }))
    .unwrap()
}

fn unused<T>() -> ServiceResult<T> {
    Err(ServiceError::internal("not expected in this test"))
}

struct MemoryArchive(Vec<(String, Vec<u8>)>);

impl MemoryArchive {
    fn new(files: &[(&str, &[u8])]) -> Self {
        Self(
            files
                .iter()
                .map(|(name, content)| ((*name).to_owned(), content.to_vec()))
                .collect(),
        )
    }
}

impl ArchiveReader for MemoryArchive {
    fn directory(&self, _: &Path, _: u64, _: u64) -> Result<ArchiveDirectory, ArchiveError> {
        Ok(ArchiveDirectory {
            entries: self
                .0
                .iter()
                .map(|(name, content)| ArchiveEntry {
                    name: name.clone(),
                    original_name: name.clone(),
                    is_dir: false,
                    size: content.len() as u64,
                    encrypted: false,
                    compression_method: ZIP_DEFLATED,
                })
                .collect(),
            declared_entries: self.0.len() as u64,
            directory_bytes: 0,
        })
    }

    fn read(&self, _: &Path, index: usize, max_bytes: u64) -> Result<Vec<u8>, ArchiveError> {
        let content = self.0[index].1.clone();
        if content.len() as u64 > max_bytes {
            return Err(ArchiveError::TooLarge);
        }
        Ok(content)
    }

    fn extract(
        &self,
        archive: &Path,
        index: usize,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64, ArchiveError> {
        let content = self.read(archive, index, max_bytes)?;
        fs::write(destination, &content).map_err(|_| ArchiveError::Io)?;
        Ok(content.len() as u64)
    }
}

#[derive(Default)]
struct Services {
    models: Mutex<Vec<Value>>,
    offered: Mutex<Vec<Option<Vec<u8>>>>,
    runtime_failure: Option<RuntimeFailure>,
    sources: Vec<(String, SourceStatus)>,
    render_plan: Value,
}

#[async_trait]
impl TableauPackageReader for Services {
    async fn extract_twb_from_twbx(&self, _: &Path, _: &Path) -> ServiceResult<PathBuf> {
        unused()
    }
}

#[async_trait]
impl SourceAstCompiler for Services {
    async fn compile_source_ast(&self, _: &SourceAst) -> ServiceResult<SourceAstCompilation> {
        unused()
    }
}

#[async_trait]
impl TableauDatasetMaterializer for Services {
    async fn materialize_tableau_datasets(
        &self,
        _: &SourceAst,
        _: &TableauPackage,
        _: usize,
        _: &Path,
        _: &RowFilters,
    ) -> ServiceResult<Datasets> {
        unused()
    }
}

#[async_trait]
impl PbipProjectBuilder for Services {
    async fn build_project(&self, _: PbipProjectRequest<'_>) -> ServiceResult<PbipProject> {
        unused()
    }
}

#[async_trait]
impl RuntimeResultsMaterializer for Services {
    async fn materialize_runtime_results(
        &self,
        request: RuntimeResultsRequest<'_>,
    ) -> Result<Value, RuntimeFailure> {
        assert!(request.query_runner.is_some());
        if let Some(failure) = &self.runtime_failure {
            return Err(failure.clone());
        }
        let visuals: Map<String, Value> = request.render_plan["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visual| {
                (
                    visual["name"].as_str().unwrap().to_owned(),
                    json!({"rows": []}),
                )
            })
            .collect();
        Ok(json!({"visuals": visuals, "forecast_models": {}}))
    }
}

#[async_trait]
impl PbixImporter for Services {
    fn read_template_report(
        &self,
        _: &Path,
        _: ArchiveLimits,
        model: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>> {
        assert_eq!(model.unwrap().origin_tag, "data_model");
        let mut report = SourceNode::power_bi("sn_report".into(), "datasource", "report", "source");
        let page = SourceNode::power_bi("sn_page".into(), "page", "page", "Overview");
        report.children.push(page);
        Ok(Some(TemplateReport {
            report,
            visual_calculations: Vec::new(),
        }))
    }

    fn read_project_report(
        &self,
        _: &Path,
        _: ArchiveLimits,
        _: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>> {
        unreachable!("no project of this suite has a report")
    }

    async fn import_pbix_with_security(
        &self,
        _: &Path,
        _: &Path,
        _: ArchiveLimits,
        _: &HydrationLimits,
        _: &Path,
    ) -> Result<PowerBiImport, PbixImportFailure> {
        Err(PbixImportFailure::Model {
            reason: "pbix_model_security".into(),
        })
    }
}

impl PowerBiProjectReader for Services {
    fn read_semantic_model(&self, _: &Path) -> ServiceResult<SourceNode> {
        Ok(SourceNode::power_bi(
            "sn_model".into(),
            "datasource",
            "semantic_model",
            "Sales",
        ))
    }
}

impl PowerBiSourceDiagnosis for Services {
    fn diagnose_sources(&self, _: &SourceNode) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
}

impl DaxLowering for Services {
    fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>> {
        assert_eq!(batch.formulas, ["SUM(Sales[Amount])"]);
        assert_eq!(batch.measures, [("total".to_owned(), "Total".to_owned())]);
        let types: Vec<_> = batch
            .references
            .iter()
            .map(|reference| (reference.name_key.as_str(), reference.data_type))
            .collect();
        assert_eq!(
            types,
            [
                ("region", Some("string")),
                ("amount", Some("decimal")),
                ("total", None),
            ]
        );
        Ok(vec![Some(sum_of_amount())])
    }

    fn lower_context(
        &self,
        model: Value,
        notes: Vec<String>,
        _: Option<&str>,
    ) -> ServiceResult<(Value, Vec<String>)> {
        Ok((model, notes))
    }
}

#[async_trait]
impl PowerBiRenderPlanCompiler for Services {
    async fn compile_native(
        &self,
        _: &SourceAst,
        semantic_model: Value,
        notes: Vec<String>,
    ) -> ServiceResult<PowerBiCompilation> {
        self.models.lock().unwrap().push(semantic_model.clone());
        Ok(PowerBiCompilation {
            semantic_model,
            presentation_ir: presentation(),
            interaction_ir: interaction(),
            render_plan: self.render_plan.clone(),
            notes,
        })
    }
}

#[async_trait]
impl PowerBiDatasetHydrator for Services {
    async fn hydrate_powerbi_datasets(
        &self,
        _: &SourceAst,
        _: &HydrationLimits,
        _: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure> {
        Ok(PowerBiHydration {
            sources: self.sources.clone(),
            ..PowerBiHydration::default()
        })
    }

    async fn hydrate_pbip_model_cache(
        &self,
        _: &SourceAst,
        model_cache: Option<&Path>,
        hydration: PowerBiHydration,
        _: &HydrationLimits,
        _: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure> {
        let cache = model_cache.map(|path| fs::read(path).unwrap());
        self.offered.lock().unwrap().push(cache);
        Ok(hydration)
    }
}

#[async_trait]
impl LocalQueryExecutor for Services {
    async fn plan_lookups(
        &self,
        _: &Value,
        _: &Value,
    ) -> Result<Option<LookupPlan>, RuntimeFailure> {
        Ok(None)
    }

    async fn execute_relationships(
        &self,
        _: &LookupPlan,
        _: &BTreeMap<String, LocalSnapshot>,
        _: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure> {
        Err(SnapshotQueryFailure::Unsupported)
    }

    async fn execute_snapshot(
        &self,
        _: &LocalSnapshot,
        _: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure> {
        Err(SnapshotQueryFailure::Unsupported)
    }

    async fn execute_lookup_rows(
        &self,
        _: &Value,
        _: &LookupPlan,
        _: &Datasets,
    ) -> Result<QueryRows, RuntimeFailure> {
        Ok(Arc::new(()))
    }

    async fn execute_rows(
        &self,
        _: &Value,
        _: &Value,
        _: &MaterializedDataset,
    ) -> Result<QueryRows, RuntimeFailure> {
        Ok(Arc::new(()))
    }
}

#[derive(Default)]
struct Checkpoints(Mutex<Vec<Value>>);

impl Checkpoints {
    fn steps(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|checkpoint| checkpoint["step"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[async_trait]
impl CheckpointWriter for Checkpoints {
    async fn checkpoint(&self, payload: Value) -> Result<(), JobFailure> {
        self.0.lock().unwrap().push(payload);
        Ok(())
    }
}

fn powerbi(
    objects: &SharedObjects,
    archive: MemoryArchive,
    services: &Arc<Services>,
) -> PowerBiMigrationHandler {
    PowerBiMigrationHandler::new(
        objects.clone(),
        PowerBiDependencies {
            archives: Arc::new(archive),
            projects: services.clone(),
            diagnosis: services.clone(),
            pbix: services.clone(),
            dax: services.clone(),
            compiler: services.clone(),
            hydrator: services.clone(),
            runtime: services.clone(),
            queries: services.clone(),
        },
        PowerBiLimits::default(),
    )
    .unwrap()
}

async fn migrate(
    handler: &dyn JobHandler,
    objects: &SharedObjects,
    source_name: &str,
    source: &[u8],
    resume: Option<&Value>,
) -> (Result<VersionJobCompletion, ServiceError>, Vec<String>) {
    let key = format!("tenant-a/uploads/project-a/{source_name}");
    objects.put_if_absent(&key, source).await.unwrap();
    let input = Map::from_iter([
        ("source_key".to_owned(), json!(key)),
        ("source_name".to_owned(), json!(source_name)),
    ]);
    let checkpoints = Checkpoints::default();
    let outcome = match handler.handle(&job(), &input, &checkpoints, resume).await {
        Ok(JobCompletion::Version(completion)) => Ok(*completion),
        Ok(_) => panic!("a migration must complete a version"),
        Err(JobFailure::Service(error)) => Err(error),
        Err(JobFailure::LeaseLost(message)) => panic!("{message}"),
    };
    (outcome, checkpoints.steps())
}

fn sum_of_amount() -> Value {
    json!({
        "kind": "agg", "value": null, "data_type": "unknown", "name": "sum", "entity": "",
        "op": "", "distinct": false, "children": [{
            "kind": "field_ref", "value": null, "data_type": "unknown", "name": "Amount",
            "entity": "Sales", "op": "", "distinct": false, "children": []
        }]
    })
}

fn expected_model() -> Value {
    json!({
        "schema_version": "2.0.0",
        "name": "source",
        "description": "Compiled from Power BI Source AST (best-effort).",
        "entities": [{
            "name": "Sales", "description": "", "grain": null, "hidden": false,
            "fields": [
                {
                    "name": "Region", "data_type": "string", "description": "",
                    "expression": null, "hidden": false, "is_key": false, "nullable": true,
                    "source_column": "Region"
                },
                {
                    "name": "Amount", "data_type": "decimal", "description": "",
                    "expression": null, "hidden": true, "is_key": false, "nullable": true,
                    "source_column": "Amount"
                }
            ]
        }],
        "relationships": [],
        "metrics": [{
            "name": "Total", "entity": "Sales", "data_type": "decimal", "description": "",
            "format_string": "#,0", "hidden": false, "expression": sum_of_amount()
        }],
        "parameters": [],
        "filters": [],
        "rls_intents": []
    })
}

fn visual(id: &str, intent: &str, title: &str, field: &str) -> Value {
    json!({
        "visual_id": id, "intent": intent, "title": title, "is_visible": true,
        "geometry": {
            "x": 0, "y": 0, "width": 10, "height": 10, "z_index": 0, "layout_mode": "tiled"
        },
        "properties": {},
        "bindings": [{
            "binding_id": format!("{id}-b"), "field_name": field, "role": "value",
            "aggregation": null, "sort_order": null, "format_string": null
        }]
    })
}

fn presentation() -> Value {
    json!({"schema_version": "1.0.0", "doc_id": "doc", "pages": [{
        "page_id": "p1", "name": "Overview", "display_name": "",
        "visuals": [
            visual("total", "kpi_card", "Total", "Total"),
            visual("regions", "table", "Regions", "Sales.Region")
        ]
    }]})
}

fn interaction() -> Value {
    json!({"schema_version": "1.1.0", "doc_id": "doc", "global_filters": [], "pages": []})
}

fn expected_plan() -> Value {
    let geometry = json!({
        "x": 0, "y": 0, "width": 10, "height": 10, "z_index": 0, "layout_mode": "tiled"
    });
    let measure = json!({
        "kind": "measure_ref", "value": null, "data_type": "unknown", "name": "Total",
        "entity": "", "op": "", "distinct": false, "children": []
    });
    let region = json!({
        "kind": "field_ref", "value": null, "data_type": "unknown", "name": "Region",
        "entity": "Sales", "op": "", "distinct": false, "children": []
    });
    json!({
        "schema_version": "2.1.0",
        "visuals": [
            {
                "name": "total", "kind": "kpi", "data_roles": {"value": "measure:Total"},
                "page": "p1", "title": "Total", "geometry": geometry,
                "query": {
                    "from_datasource": "Sales",
                    "select": [{"expression": measure, "alias": "Total"}],
                    "filters": [], "group_by": [], "sort_by": [], "limit": null,
                    "parameters": {}, "selections": []
                },
                "forecast": null
            },
            {
                "name": "regions", "kind": "table", "data_roles": {"value": "field:Sales.Region"},
                "page": "p1", "title": "Regions", "geometry": geometry,
                "query": {
                    "from_datasource": "Sales",
                    "select": [{"expression": region, "alias": "Sales.Region"}],
                    "filters": [], "group_by": [region], "sort_by": [], "limit": null,
                    "parameters": {}, "selections": []
                },
                "forecast": null
            }
        ],
        "interactions": [],
        "description": "DataVIZ render plan derived from the durable three-IR snapshot",
        "metadata": {"derivation": "semantic+presentation+interaction"}
    })
}

fn schema(extra: Value) -> Vec<u8> {
    let mut model = json!({"tables": [{
        "name": "Sales",
        "columns": [
            {"name": "Region", "dataType": "string"},
            {"name": "Amount", "dataType": "double", "summarizeBy": "none", "isHidden": true}
        ],
        "measures": [{
            "name": "Total", "expression": "SUM(Sales[Amount])", "formatString": "#,0"
        }],
        "hierarchies": [{"name": "Geo", "levels": [{"name": "Region", "column": "Region"}]}]
    }]});
    for (key, value) in extra.as_object().unwrap() {
        model[key] = value.clone();
    }
    json!({"model": model}).to_string().into_bytes()
}

fn unavailable_services() -> Arc<Services> {
    Arc::new(Services {
        sources: vec![(
            "Sales".into(),
            SourceStatus {
                status: "data_unavailable".into(),
                reason: Some("decoder_not_configured".into()),
                rows: None,
                partitions: 1,
            },
        )],
        render_plan: expected_plan(),
        ..Services::default()
    })
}

fn node_summary(node: &Value, rows: &mut Vec<(String, String, String)>) {
    let text = |key: &str| node[key].as_str().unwrap().to_owned();
    rows.push((text("node_id"), text("origin_tag"), text("name")));
    for child in node["children"].as_array().unwrap() {
        node_summary(child, rows);
    }
}

#[test]
fn archive_limits_distinguish_file_count_from_size() {
    let archive = MemoryArchive::new(&[("one", b"ab"), ("two", b"c")]);
    for (max_files, max_expanded_bytes, code) in [
        (1, 3, "MIGRATION_INPUT_TOO_MANY_FILES"),
        (2, 2, "MIGRATION_INPUT_TOO_LARGE"),
    ] {
        let limits = ArchiveLimits {
            max_files,
            max_expanded_bytes,
        };
        let error = dataviz_service_migration::archive::validate_pbit_archive(
            &archive,
            Path::new("report.pbit"),
            limits,
        )
        .unwrap_err();
        assert_eq!((error.status, error.code.as_str()), (422, code));
        assert!(dataviz_service_migration::errors::is_migration_input(
            &error.code
        ));
    }
}

#[tokio::test]
async fn pbit_import_matches_the_reference_and_can_be_replayed() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let services = unavailable_services();
    let archive = MemoryArchive::new(&[
        ("DataModelSchema", &schema(json!({}))),
        ("Report/Layout", b"{}"),
    ]);
    let handler = powerbi(&objects, archive, &services);
    let (outcome, steps) = migrate(&handler, &objects, "source.pbit", b"template", None).await;
    let completion = outcome.unwrap();
    assert_eq!(
        steps,
        ["source_ast", "neutral_ir", "runtime_results", "staged"]
    );
    assert_eq!(services.models.lock().unwrap()[0], expected_model());

    let result = &completion.result;
    assert_eq!(result["runtime_materialized"], false);
    assert_eq!(result["export_status"], "not_generated_external_data");
    assert_eq!(result["serving"]["mode"], "external_data_required");
    assert_eq!(result["cache"]["resumed"], false);
    assert_eq!(result["credential_scan"]["status"], "incomplete");
    assert_eq!(result["credential_scan"]["skipped_file_count"], 2);
    let prefix = "tenant-a/projects/project-a/versions/version-a/staging/job-a/neutral";
    let names = [
        "source_ast",
        "semantic_model",
        "presentation_ir",
        "interaction_ir",
        "render_plan",
        "runtime_results",
        "migration_diagnostics",
        "security_scan",
    ];
    let keys = names.map(|name| format!("{prefix}/{name}.json"));
    assert_eq!(result["artifact_keys"], json!(keys));

    let source_ast: Value = serde_json::from_slice(&objects.get(&keys[0]).await.unwrap()).unwrap();
    assert_eq!(source_ast["provenance"]["artifact_path"], "source.pbit");
    assert_eq!(
        source_ast["metadata"],
        json!({"source_name": "source", "data_sources": []})
    );
    let mut rows = Vec::new();
    node_summary(&source_ast["root"], &mut rows);
    let rows: Vec<_> = rows
        .iter()
        .map(|(id, tag, name)| (id.as_str(), tag.as_str(), name.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("sn_c7fe7f15af252cb4", "pbit", "source"),
            ("sn_7cbc063ba3b3be4d", "data_model", "DataModelSchema"),
            ("sn_f4d50708815f1c8d", "table", "Sales"),
            ("sn_fdba81d5249914a3", "column", "Region"),
            ("sn_3f22b874900c48f0", "column", "Amount"),
            ("sn_5594a6e069dadbb3", "measure", "Total"),
            ("sn_ded1966a11af3a39", "hierarchy", "Geo"),
            ("sn_report", "report", "source"),
            ("sn_page", "page", "Overview"),
        ]
    );

    let resume = json!({"step": "neutral_ir"});
    let (replayed, _) = migrate(
        &handler,
        &objects,
        "source.pbit",
        b"template",
        Some(&resume),
    )
    .await;
    let replayed = replayed.unwrap();
    assert_eq!(replayed.result["artifact_keys"], result["artifact_keys"]);
    assert_eq!(replayed.result["cache"]["resumed"], true);
}

#[tokio::test]
async fn staged_artifacts_are_never_replaced() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let key =
        "tenant-a/projects/project-a/versions/version-a/staging/job-a/neutral/source_ast.json";
    objects.put_if_absent(key, b"other").await.unwrap();
    let archive = MemoryArchive::new(&[("DataModelSchema", &schema(json!({})))]);
    let handler = powerbi(&objects, archive, &unavailable_services());
    let (outcome, steps) = migrate(&handler, &objects, "source.pbit", b"template", None).await;
    let completion = outcome.unwrap();
    assert!(steps.contains(&"staged".to_owned()));
    assert_eq!(objects.get(key).await.unwrap(), b"other");
    let keys = completion.result["artifact_keys"].as_array().unwrap();
    assert!(!keys.is_empty());
    for key in keys {
        assert!(key.as_str().unwrap().contains("/staging/job-a/retry-"));
    }
}

#[tokio::test]
async fn migrated_roles_protect_the_stored_version() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let roles = json!({"roles": [{"name": "West", "modelPermission": "read", "tablePermissions": [
        {"name": "Sales", "filterExpression": "[Region] = \"West\""}
    ]}]});
    let archive = MemoryArchive::new(&[
        ("DataModelSchema", &schema(roles)),
        ("Report/Layout", b"{}"),
    ]);
    let services = unavailable_services();
    let handler = powerbi(&objects, archive, &services);
    let (outcome, _) = migrate(&handler, &objects, "rls.pbit", b"source", None).await;
    let completion = outcome.unwrap();
    assert_eq!(
        completion.result["security"],
        json!({"policies": 1, "roles": ["West"], "requires_review": 0})
    );
    assert_eq!(
        completion.result["warnings"],
        json!([{
            "code": "SECURITY_ROLES_REQUIRE_MEMBERS",
            "message": "Assign members to the migrated roles before sharing: West.",
        }])
    );
    let stored = |name: &str| {
        completion.result["artifact_keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .find(|key| key.ends_with(name))
            .unwrap()
            .to_owned()
    };
    let read = |key: String| {
        let objects = objects.clone();
        async move { serde_json::from_slice::<Value>(&objects.get(&key).await.unwrap()).unwrap() }
    };
    let model = read(stored("semantic_model.json")).await;
    assert_eq!(model["rls_intents"].as_array().unwrap().len(), 1);
    assert_eq!(model["rls_intents"][0]["entity"], "Sales");
    let results = read(stored("runtime_results.json")).await;
    for state in results["visuals"].as_object().unwrap().values() {
        assert_eq!(state["status"], "data_unavailable");
    }
}

#[tokio::test]
async fn unreadable_model_security_is_blocked_before_any_checkpoint() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let services = unavailable_services();
    let handler = powerbi(&objects, MemoryArchive::new(&[]), &services);
    let (outcome, steps) = migrate(&handler, &objects, "rls.pbix", b"source", None).await;
    assert_eq!(
        outcome.unwrap_err().code,
        "SOURCE_SECURITY_POLICY_UNSUPPORTED"
    );
    assert!(steps.is_empty());
    assert!(services.models.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unsupported_or_unsafe_sources_are_rejected() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let archive = MemoryArchive::new(&[("../escape.txt", b"unsafe")]);
    let handler = powerbi(&objects, archive, &unavailable_services());
    for (name, message, code) in [
        ("unsafe.zip", "unsafe path", "MIGRATION_INPUT_UNSAFE_PATH"),
        ("unsafe.pbit", "unsafe path", "MIGRATION_INPUT_UNSAFE_PATH"),
        (
            "report.twb",
            "Power BI imports require",
            "MIGRATION_INPUT_FORMAT",
        ),
    ] {
        let (outcome, steps) = migrate(&handler, &objects, name, b"source", None).await;
        let error = outcome.unwrap_err();
        assert_eq!((error.status, error.code.as_str()), (422, code));
        assert!(error.message.contains(message));
        assert!(steps.is_empty());
    }
}

#[tokio::test]
async fn projects_offer_their_model_cache_to_hydration() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let archive = MemoryArchive::new(&[
        ("Sales/Sales.pbip", b"{}"),
        ("Sales/Sales.SemanticModel/.pbi/cache.abf", b"model-cache"),
        (
            "Sales/Sales.SemanticModel/definition/model.tmdl",
            b"model Model",
        ),
    ]);
    let services = unavailable_services();
    let handler = powerbi(&objects, archive, &services);
    let (outcome, _) = migrate(&handler, &objects, "cached.zip", b"project", None).await;
    outcome.unwrap();
    assert_eq!(
        *services.offered.lock().unwrap(),
        [Some(b"model-cache".to_vec())]
    );
}

fn hydrated(directory: &Path) -> (PowerBiCompilation, PowerBiHydration) {
    let parquet_path = directory.join("sales.parquet");
    fs::write(&parquet_path, b"parquet").unwrap();
    let column = |name: &str, data_type: &str| DatasetColumn {
        name: name.into(),
        data_type: data_type.into(),
        nullable: true,
    };
    let dataset = MaterializedDataset {
        name: "Sales".into(),
        parquet_path,
        schema: vec![column("Region", "string"), column("Amount", "float64")],
        row_count: 2,
        aliases: BTreeMap::new(),
        omitted_columns: Vec::new(),
    };
    let compilation = PowerBiCompilation {
        semantic_model: expected_model(),
        presentation_ir: presentation(),
        interaction_ir: interaction(),
        render_plan: json!({"visuals": [{"name": "regions"}, {"name": "total"}]}),
        notes: Vec::new(),
    };
    let hydration = PowerBiHydration {
        datasets: Datasets::from([("Sales".to_owned(), dataset)]),
        sources: vec![(
            "Sales".into(),
            SourceStatus {
                status: "materialized".into(),
                reason: None,
                rows: Some(2),
                partitions: 1,
            },
        )],
        ..PowerBiHydration::default()
    };
    (compilation, hydration)
}

async fn evaluate(
    compilation: &PowerBiCompilation,
    hydration: &PowerBiHydration,
    services: Services,
) -> (Value, Value) {
    let services = Arc::new(services);
    hydrated_runtime_at(
        compilation,
        hydration,
        &*services,
        services.clone(),
        NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn hydrated_reports_use_the_plan_derived_from_the_three_documents() {
    let directory = tempfile::tempdir().unwrap();
    let (compilation, hydration) = hydrated(directory.path());
    let (plan, runtime) = evaluate(&compilation, &hydration, Services::default()).await;
    let mut expected = expected_plan();
    expected["visuals"][0]["format_string"] = json!("#,0");
    expected["visuals"][0]["role_aggregations"] = json!({"measure:Total": "sum"});
    assert_eq!(plan, expected);
    assert_eq!(runtime["diagnostics"], json!([]));
    assert!(runtime.get("as_of").is_none());
    let serving = powerbi_serving(&hydration, &runtime, false);
    assert_eq!(serving["mode"], "extract");
    assert_eq!(
        serving["visuals"],
        json!({"total": 2, "data_unavailable": 0})
    );
}

#[tokio::test]
async fn failed_queries_stay_unavailable_instead_of_failing_the_job() {
    let directory = tempfile::tempdir().unwrap();
    let (compilation, hydration) = hydrated(directory.path());
    for (failure, reason, code) in [
        (
            RuntimeFailure::Runtime("too large".into()),
            "query_execution_unavailable",
            "QUERY_EXECUTION_UNAVAILABLE",
        ),
        (
            RuntimeFailure::OpaqueDax,
            "opaque_dax_execution_unavailable",
            "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
        ),
        (
            RuntimeFailure::Service(ServiceError::new(
                "period",
                422,
                "QUERY_INVALID_SHIFT_PERIOD",
            )),
            "invalid_shift_period",
            "QUERY_INVALID_SHIFT_PERIOD",
        ),
        (
            RuntimeFailure::Service(ServiceError::new(
                "context",
                422,
                "QUERY_EXPANDED_FILTER_CONTEXT",
            )),
            "expanded_filter_context",
            "QUERY_EXPANDED_FILTER_CONTEXT",
        ),
    ] {
        let services = Services {
            runtime_failure: Some(failure),
            ..Services::default()
        };
        let (_, runtime) = evaluate(&compilation, &hydration, services).await;
        assert_eq!(runtime["visuals"]["total"]["reason"], reason);
        assert_eq!(runtime["diagnostics"][0]["code"], code);
        assert_eq!(runtime["diagnostics"].as_array().unwrap().len(), 1);
        let serving = powerbi_serving(&hydration, &runtime, false);
        assert_eq!(serving["mode"], "partial");
        assert_eq!(
            serving["unavailable_visuals_by_reason"][reason],
            serving["visuals"]["data_unavailable"]
        );
        assert!(
            serving["unavailable_datasources"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn plans_that_do_not_match_the_imported_visuals_are_not_executed() {
    let directory = tempfile::tempdir().unwrap();
    let (mut compilation, hydration) = hydrated(directory.path());
    compilation.render_plan = json!({"visuals": [{"name": "other", "data_roles": {}}]});
    let (plan, runtime) = evaluate(&compilation, &hydration, Services::default()).await;
    assert_eq!(plan, compilation.render_plan);
    assert_eq!(
        runtime["diagnostics"][1]["code"],
        "RENDER_PLAN_DERIVATION_MISMATCH"
    );
    assert_eq!(runtime["visuals"]["other"]["status"], "data_unavailable");
}
