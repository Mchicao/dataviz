use std::any::Any;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::NaiveDate;
use dataviz_service_core::external_source::RowFilters;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::Serialize;
use serde_json::Value;

use crate::archive::ArchiveLimits;
use crate::credentials::CredentialScanReport;
use crate::dataset::{DatasetColumn, Datasets, MaterializedDataset};
use crate::source_ast::{SourceAst, SourceNode};

#[derive(Debug, Clone)]
pub struct TableauPackage {
    pub source_path: PathBuf,
    pub workbook_path: PathBuf,
    pub data_root: PathBuf,
    pub artifact_hash: String,
}

#[derive(Debug, Clone)]
pub struct SourceAstCompilation {
    pub semantic_model: Value,
    pub capability_report: Value,
    pub presentation_ir: Value,
    pub interaction_ir: Value,
    pub render_plan: Value,
}

#[derive(Debug, Clone)]
pub struct PbipFile {
    pub relative_path: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct PbipNote {
    pub category: String,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct PbipProject {
    pub files: Vec<PbipFile>,
    pub notes: Vec<PbipNote>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PbipData {
    Migration,
    Summary,
    Download,
}

pub trait TableFiles: Send {
    fn create(&mut self, path: &str) -> io::Result<&mut dyn io::Write>;
}

pub type SharedTables = Arc<Mutex<dyn TableFiles>>;

pub struct PbipProjectRequest<'a> {
    pub data: PbipData,
    pub tables: Option<SharedTables>,
    pub semantic_model: &'a Value,
    pub datasets: &'a Datasets,
    pub origin: &'a str,
    pub presentation: &'a Value,
    pub interaction: &'a Value,
    pub display_name: &'a str,
    pub relationship_strategy: &'a str,
}

#[async_trait]
pub trait TableauPackageReader: Send + Sync {
    async fn extract_twb_from_twbx(
        &self,
        source: &Path,
        destination: &Path,
    ) -> ServiceResult<PathBuf>;
}

#[async_trait]
pub trait SourceAstCompiler: Send + Sync {
    async fn compile_source_ast(
        &self,
        source_ast: &SourceAst,
    ) -> ServiceResult<SourceAstCompilation>;
}

#[async_trait]
pub trait TableauDatasetMaterializer: Send + Sync {
    async fn materialize_tableau_datasets(
        &self,
        source_ast: &SourceAst,
        package: &TableauPackage,
        max_rows: usize,
        output_dir: &Path,
        row_filters: &RowFilters,
    ) -> ServiceResult<Datasets>;
}

#[async_trait]
pub trait PbipProjectBuilder: Send + Sync {
    async fn build_project(&self, request: PbipProjectRequest<'_>) -> ServiceResult<PbipProject>;
}

#[derive(Debug, Clone)]
pub enum RuntimeFailure {
    OpaqueDax,
    Runtime(String),
    Service(ServiceError),
}

impl RuntimeFailure {
    pub fn concerns_one_query(&self) -> bool {
        match self {
            Self::OpaqueDax | Self::Runtime(_) => true,
            Self::Service(error) => error.concerns_one_query(),
        }
    }

    pub fn into_service_error(self) -> ServiceError {
        match self {
            Self::OpaqueDax => ServiceError::internal("opaque DAX execution is unavailable"),
            Self::Runtime(_) => ServiceError::internal("runtime results could not be computed"),
            Self::Service(error) => error,
        }
    }
}

impl From<ServiceError> for RuntimeFailure {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

pub type QueryRows = Arc<dyn Any + Send + Sync>;

#[async_trait]
pub trait QueryRunner: Send + Sync {
    async fn run_query(&self, query: &Value) -> Result<QueryRows, RuntimeFailure>;
}

pub struct RuntimeResultsRequest<'a> {
    pub render_plan: &'a Value,
    pub semantic_model: &'a Value,
    pub datasets: &'a Datasets,
    pub query_runner: Option<&'a dyn QueryRunner>,
    pub anchor: Option<NaiveDate>,
    pub isolate_failures: bool,
}

#[async_trait]
pub trait RuntimeResultsMaterializer: Send + Sync {
    async fn materialize_runtime_results(
        &self,
        request: RuntimeResultsRequest<'_>,
    ) -> Result<Value, RuntimeFailure>;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceStatus {
    pub status: String,
    pub reason: Option<String>,
    pub rows: Option<u64>,
    pub partitions: u64,
}

impl SourceStatus {
    pub fn is_materialized(&self) -> bool {
        self.status == "materialized"
    }
}

#[derive(Debug, Clone, Default)]
pub struct PowerBiHydration {
    pub datasets: Datasets,
    pub sources: Vec<(String, SourceStatus)>,
    pub decoder_sha256: Option<String>,
    pub decoder_versions: Option<Value>,
}

impl PowerBiHydration {
    pub fn source(&self, name: &str) -> Option<&SourceStatus> {
        self.sources
            .iter()
            .find(|(source, _)| source == name)
            .map(|(_, status)| status)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HydrationLimits {
    pub max_rows: u64,
    pub max_cells: u64,
    pub max_decoder_calls: u64,
    pub max_output_bytes: u64,
    pub max_seconds: f64,
}

impl Default for HydrationLimits {
    fn default() -> Self {
        Self {
            max_rows: 50_000_000,
            max_cells: 2_000_000_000,
            max_decoder_calls: 256,
            max_output_bytes: 4 * 1024 * 1024 * 1024,
            max_seconds: 300.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum HydrationFailure {
    DecoderUnavailable,
    Service(ServiceError),
}

impl From<ServiceError> for HydrationFailure {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

#[async_trait]
pub trait PowerBiDatasetHydrator: Send + Sync {
    async fn hydrate_powerbi_datasets(
        &self,
        source_ast: &SourceAst,
        limits: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure>;

    async fn hydrate_pbip_model_cache(
        &self,
        source_ast: &SourceAst,
        model_cache: Option<&Path>,
        hydration: PowerBiHydration,
        limits: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure>;
}

#[derive(Debug)]
pub struct PowerBiImport {
    pub source_ast: SourceAst,
    pub credential_report: CredentialScanReport,
    pub hydration: Option<PowerBiHydration>,
}

#[derive(Debug, Clone)]
pub enum PbixImportFailure {
    AnalyzerUnavailable,
    Model { reason: String },
    Invalid,
    Service(ServiceError),
}

#[derive(Debug)]
pub struct TemplateReport {
    pub report: SourceNode,
    pub visual_calculations: Vec<String>,
}

#[async_trait]
pub trait PbixImporter: Send + Sync {
    fn read_template_report(
        &self,
        source: &Path,
        archive: ArchiveLimits,
        model: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>>;

    fn read_project_report(
        &self,
        folder: &Path,
        archive: ArchiveLimits,
        model: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>>;

    async fn import_pbix_with_security(
        &self,
        source: &Path,
        workspace_root: &Path,
        archive: ArchiveLimits,
        hydration: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiImport, PbixImportFailure>;
}

pub trait PowerBiProjectReader: Send + Sync {
    fn read_semantic_model(&self, folder: &Path) -> ServiceResult<SourceNode>;
}

pub trait PowerBiSourceDiagnosis: Send + Sync {
    fn diagnose_sources(&self, root: &SourceNode) -> ServiceResult<Vec<Value>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedReference {
    pub table_key: String,
    pub name_key: String,
    pub kind: &'static str,
    pub entity: String,
    pub name: String,
    pub data_type: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct DaxBatch {
    pub formulas: Vec<String>,
    pub measures: Vec<(String, String)>,
    pub references: Vec<QualifiedReference>,
}

pub trait DaxLowering: Send + Sync {
    fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>>;

    fn lower_context(
        &self,
        semantic_model: Value,
        notes: Vec<String>,
        culture: Option<&str>,
    ) -> ServiceResult<(Value, Vec<String>)>;
}

#[derive(Debug, Clone)]
pub struct PowerBiCompilation {
    pub semantic_model: Value,
    pub presentation_ir: Value,
    pub interaction_ir: Value,
    pub render_plan: Value,
    pub notes: Vec<String>,
}

#[async_trait]
pub trait PowerBiRenderPlanCompiler: Send + Sync {
    async fn compile_native(
        &self,
        source_ast: &SourceAst,
        semantic_model: Value,
        notes: Vec<String>,
    ) -> ServiceResult<PowerBiCompilation>;
}

#[derive(Debug, Clone)]
pub struct LookupPlan {
    pub entities: Vec<String>,
    pub contextual: bool,
    pub plan: QueryRows,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestField {
    pub name: String,
    pub physical_type: &'static str,
    pub nullable: bool,
    pub precision: Option<u32>,
    pub scale: Option<u32>,
    pub time_unit: Option<&'static str>,
    pub timezone: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestFile {
    pub reference: String,
    pub sha256: String,
    pub bytes: u64,
    pub rows: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalManifest {
    pub tenant_id: &'static str,
    pub datasource: String,
    pub schema: Vec<ManifestField>,
    pub logical_content_sha256: String,
    pub files: [ManifestFile; 1],
    pub total_rows: u64,
    pub provenance_references: [String; 0],
    pub format_version: u32,
    pub encoding_version: u32,
    pub canonicalization_version: u32,
    pub format: &'static str,
    pub codec: &'static str,
}

#[derive(Debug, Clone)]
pub struct LocalSnapshot {
    pub manifest: LocalManifest,
    pub manifest_sha256: String,
    pub parquet_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueryLimits {
    pub deadline_seconds: f64,
    pub max_result_rows: u64,
    pub max_snapshot_bytes: u64,
}

#[derive(Debug, Clone)]
pub enum SnapshotQueryFailure {
    Unsupported,
    Execution(String),
    Runtime(RuntimeFailure),
}

pub type SessionCache = std::sync::OnceLock<Arc<dyn Any + Send + Sync>>;

pub fn shared_session<T: Send + Sync + 'static>(
    cache: &SessionCache,
    build: impl FnOnce() -> ServiceResult<T>,
) -> ServiceResult<Arc<T>> {
    let session = match cache.get() {
        Some(session) => session,
        None => {
            let built = Arc::new(build()?);
            cache.get_or_init(|| built)
        }
    };
    Arc::clone(session)
        .downcast()
        .map_err(|_| ServiceError::internal("Unexpected local session"))
}

pub fn local_datasets(snapshots: &BTreeMap<String, LocalSnapshot>) -> Datasets {
    snapshots
        .iter()
        .map(|(name, snapshot)| {
            let schema = snapshot
                .manifest
                .schema
                .iter()
                .map(|field| DatasetColumn {
                    name: field.name.clone(),
                    data_type: field.physical_type.into(),
                    nullable: field.nullable,
                })
                .collect();
            (
                name.clone(),
                MaterializedDataset {
                    name: name.clone(),
                    parquet_path: snapshot.parquet_path.clone(),
                    row_count: snapshot.manifest.total_rows as usize,
                    schema,
                    aliases: Default::default(),
                    omitted_columns: Vec::new(),
                },
            )
        })
        .collect()
}

pub struct SnapshotQuery<'a> {
    pub sessions: &'a SessionCache,
    pub semantic_model: &'a Value,
    pub query: &'a Value,
    pub limits: &'a QueryLimits,
    pub work_dir: &'a Path,
}

#[async_trait]
pub trait LocalQueryExecutor: Send + Sync {
    async fn plan_lookups(
        &self,
        semantic_model: &Value,
        query: &Value,
    ) -> Result<Option<LookupPlan>, RuntimeFailure>;

    async fn execute_relationships(
        &self,
        plan: &LookupPlan,
        sources: &BTreeMap<String, LocalSnapshot>,
        query: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure>;

    async fn execute_snapshot(
        &self,
        source: &LocalSnapshot,
        query: SnapshotQuery<'_>,
    ) -> Result<QueryRows, SnapshotQueryFailure>;

    async fn execute_lookup_rows(
        &self,
        semantic_model: &Value,
        plan: &LookupPlan,
        datasets: &Datasets,
    ) -> Result<QueryRows, RuntimeFailure>;

    async fn execute_rows(
        &self,
        semantic_model: &Value,
        query: &Value,
        dataset: &MaterializedDataset,
    ) -> Result<QueryRows, RuntimeFailure>;
}
