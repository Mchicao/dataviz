use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_pycompat::{casefold, truthy};
use dataviz_service_core::external_source::RowFilters;
use dataviz_service_core::{Job, ServiceError, ServiceResult, SharedObjects};
use serde_json::{Map, Value, json};

use crate::archive::ArchiveReader;
use crate::blocking::run_blocking;
use crate::connections;
use crate::connections::tableau::DataSourceFilter;
use crate::dataset::Datasets;
use crate::dispatch::JOB_TYPE_TABLEAU_TO_PBIP;
use crate::errors::{JobFailure, migration_input_error, source_security_policy_unsupported};
use crate::file_sources;
use crate::ir_compiler::{items, text};
use crate::notices::{self, MAX_LISTED_NAMES, listed};
use crate::paths::stem;
use crate::pbip_export::{self, ExportOrigin, ExportedVersion};
use crate::ports::{
    PbipProjectBuilder, RuntimeFailure, RuntimeResultsMaterializer, RuntimeResultsRequest,
    SourceAstCompiler, TableauDatasetMaterializer, TableauPackageReader,
};
use crate::powerbi_runtime::{EXTERNAL_SOURCE, data_unavailable, note_row_limits, warning};
use crate::pyjson::{ASCII_JSON, CONTRACT_JSON, sorted_json};
use crate::related_measures::{self, Compiled};
use crate::related_tables;
use crate::security;
use crate::source_ast::{SourceAst, SourceNode};
use crate::staging::{
    download_source, input_text, stage_artifacts, tableau_suffix, temporary_directory,
    validate_migration_source,
};
use crate::tableau_import::{import_tableau_with_security, open_tableau_package};
use crate::tableau_titles::FieldTitles;
use crate::worker::{
    CheckpointWriter, JobCompletion, JobHandler, VersionJobCompletion, VersionMaterialization,
};

#[derive(Clone)]
pub struct TableauDependencies {
    pub archives: Arc<dyn ArchiveReader>,
    pub packages: Arc<dyn TableauPackageReader>,
    pub compiler: Arc<dyn SourceAstCompiler>,
    pub datasets: Arc<dyn TableauDatasetMaterializer>,
    pub runtime: Arc<dyn RuntimeResultsMaterializer>,
    pub projects: Arc<dyn PbipProjectBuilder>,
}

#[derive(Debug, Clone, Copy)]
pub struct TableauLimits {
    pub max_source_bytes: u64,
    pub max_runtime_rows: usize,
}

impl Default for TableauLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 1024 * 1024 * 1024,
            max_runtime_rows: 50_000_000,
        }
    }
}

const MAX_EXPORT_CELLS: usize = 20_000_000;
const EXPORT_REFUSED: &str = "Not exported to Power BI: the Power BI project could not be generated because it uses a calculation or feature that the export does not support.";

pub struct TableauMigrationHandler {
    objects: SharedObjects,
    dependencies: TableauDependencies,
    limits: TableauLimits,
}

impl TableauMigrationHandler {
    pub fn new(
        objects: SharedObjects,
        dependencies: TableauDependencies,
        limits: TableauLimits,
    ) -> ServiceResult<Self> {
        if limits.max_source_bytes == 0 {
            return Err(ServiceError::bad_request(
                "max_source_bytes must be positive",
            ));
        }
        if limits.max_runtime_rows == 0 {
            return Err(ServiceError::bad_request(
                "max_runtime_rows must be positive",
            ));
        }
        Ok(Self {
            objects,
            dependencies,
            limits,
        })
    }
}

#[async_trait]
impl JobHandler for TableauMigrationHandler {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        let source_key = validate_migration_source(
            &job.tenant_id,
            &job.project_id,
            input.get("source_key"),
            input.get("source_actor_id"),
        )?;
        let source_name = input_text(input, "source_name");
        let suffix = tableau_suffix(&source_name)?;
        let workspace = temporary_directory("dataviz-job-")?;
        let source_path = workspace.path().join(format!("source{suffix}"));
        download_source(
            &self.objects,
            source_key,
            &source_path,
            self.limits.max_source_bytes,
        )
        .await?;
        let extraction = match suffix.as_str() {
            ".twbx" => Some(temporary_directory("dataviz-twbx-")?),
            _ => None,
        };
        let workbook = match &extraction {
            Some(directory) => Some((
                self.dependencies
                    .packages
                    .extract_twb_from_twbx(&source_path, directory.path())
                    .await?,
                directory.path().to_owned(),
            )),
            None => None,
        };
        let archives = Arc::clone(&self.dependencies.archives);
        let workspace_root = workspace.path().to_owned();
        let (package, mut source_ast, credential_report, images) = run_blocking(move || {
            let extracted = workbook
                .as_ref()
                .map(|(workbook, root)| (workbook.as_path(), root.as_path()));
            let package = open_tableau_package(&source_path, extracted)?;
            let (mut document, report) =
                import_tableau_with_security(archives.as_ref(), &package, &workspace_root)?;
            let images = crate::images::resolve(&mut document, archives.as_ref(), &source_path);
            Ok((package, document, report, images))
        })
        .await?;
        source_ast.name_after(&source_name);
        checkpoint.checkpoint(json!({"step": "source_ast"})).await?;
        let workbook = std::fs::read_to_string(&package.workbook_path).map_err(|_| {
            migration_input_error("ENCODING", "The Tableau workbook must be UTF-8 XML.")
        })?;
        file_sources::attach(&workbook, &package.data_root, &mut source_ast);
        let mut compilation = self
            .dependencies
            .compiler
            .compile_source_ast(&source_ast)
            .await?;
        checkpoint.checkpoint(json!({"step": "neutral_ir"})).await?;
        let mut security_plan = security::tableau::plan(&workbook, &compilation.semantic_model)?;
        if source_ast.has_untranslated_security() && security_plan.is_empty() {
            return Err(source_security_policy_unsupported().into());
        }
        let secured_filters = std::mem::take(&mut security_plan.secured_filters);
        let source_filters =
            connections::tableau::data_source_filters(&workbook, &secured_filters)?;
        let dataset_files = Arc::new(temporary_directory("dataviz-datasets-")?);
        let datasets = self
            .dependencies
            .datasets
            .materialize_tableau_datasets(
                &source_ast,
                &package,
                self.limits.max_runtime_rows,
                dataset_files.path(),
                &row_filters(&source_filters),
            )
            .await?;
        let titles = FieldTitles::read(&source_ast);
        let uncounted = related_measures::count_once(
            Compiled {
                semantic_model: &mut compilation.semantic_model,
                render_plan: &mut compilation.render_plan,
                presentation: &mut compilation.presentation_ir,
            },
            &related_tables::find(&workbook, &source_ast, &datasets),
            &datasets,
            &titles,
        );
        let lost = refuse_lost_visuals(
            &compilation.semantic_model,
            &mut compilation.render_plan,
            &mut compilation.presentation_ir,
            &datasets,
            &titles,
        );
        dataviz_render_plan::add_role_aggregations(
            &mut compilation.render_plan,
            &compilation.semantic_model,
        );
        let (executable, live) = split_live_visuals(&compilation.render_plan, &datasets);
        let mut runtime_results = materialize_visuals(
            self.dependencies.runtime.as_ref(),
            &executable,
            &compilation.semantic_model,
            &datasets,
        )
        .await?;
        mark_live_visuals(&mut runtime_results, &live)?;
        add_diagnostics(
            &mut runtime_results,
            file_sources::missing_data(&workbook, &package.data_root, &source_ast, &datasets),
        );
        let row_limited = items(&runtime_results, "row_limited").to_vec();
        note_row_limits(&mut runtime_results, row_limited);
        report_unmigrated(
            &compilation.capability_report,
            &titles,
            &mut runtime_results,
        );
        report_unformatted(
            &source_ast,
            &compilation.semantic_model,
            &titles,
            &mut runtime_results,
        );
        report_omitted_columns(&datasets, &mut runtime_results);
        add_diagnostics(&mut runtime_results, uncounted);
        add_diagnostics(&mut runtime_results, lost);
        report_unrecognized(&source_ast, &mut runtime_results);
        report_ignored_filters(
            &source_filters,
            &datasets,
            &mut compilation.capability_report,
            &mut runtime_results,
        );
        let serving = serving_metadata(&source_ast, &datasets);
        runtime_results
            .as_object_mut()
            .ok_or_else(|| ServiceError::internal("runtime results must be an object"))?
            .insert("serving".into(), serving.clone());
        checkpoint
            .checkpoint(json!({"step": "runtime_results"}))
            .await?;
        let display_name = match input.get("display_name").filter(|name| truthy(name)) {
            Some(_) => input_text(input, "display_name"),
            None => stem(&source_name).to_owned(),
        };
        let cells: usize = datasets
            .values()
            .map(|dataset| dataset.row_count.saturating_mul(dataset.schema.len()))
            .fold(0, usize::saturating_add);
        let exportable = items(&compilation.semantic_model, "entities")
            .iter()
            .all(|entity| datasets.contains_key(text(entity, "name")));
        let secured = security::apply(security_plan, &mut compilation.semantic_model)?;
        let sources = connections::tableau::sources(
            &workbook,
            &compilation.semantic_model,
            &secured_filters,
            |name| datasets.contains_key(name),
        )?;
        if secured.is_active() {
            security::withhold_results(&mut runtime_results)?;
        }
        security::report(&mut runtime_results, &secured.diagnostics)?;
        let mut export_status = if !exportable {
            "not_generated_external_data"
        } else if secured.is_active() {
            "not_generated_row_level_security"
        } else if cells > MAX_EXPORT_CELLS {
            "not_generated_large_data"
        } else if job.job_type != JOB_TYPE_TABLEAU_TO_PBIP {
            "not_requested"
        } else {
            "generated"
        };
        detach_unknown_fields(
            &mut compilation.semantic_model,
            &mut compilation.presentation_ir,
            &mut compilation.interaction_ir,
            &titles,
            &mut runtime_results,
        );
        let mut project = Vec::new();
        if export_status == "generated" {
            let version = ExportedVersion {
                semantic_model: &compilation.semantic_model,
                presentation: &compilation.presentation_ir,
                interaction: &compilation.interaction_ir,
                render_plan: &compilation.render_plan,
                datasets: &datasets,
                display_name: &display_name,
            };
            let origin = ExportOrigin {
                data: crate::ports::PbipData::Migration,
                tables: None,
                name: "tableau",
                relationship_strategy: tableau_relationship_strategy(&source_ast, &datasets),
                titles: &titles,
            };
            let projects = self.dependencies.projects.as_ref();
            match pbip_export::build(projects, &version, origin).await {
                Ok((files, changes)) => {
                    project = files;
                    add_diagnostics(&mut runtime_results, changes);
                }
                Err(problem) if crate::errors::is_migration_input(&problem.code) => {
                    export_status = "not_generated_unsupported";
                    add_diagnostics(
                        &mut runtime_results,
                        vec![warning("TABLEAU_FEATURE_NOT_MIGRATED", EXPORT_REFUSED)],
                    );
                }
                Err(problem) => return Err(problem.into()),
            }
        }
        let warnings = notices::lasting(items(&runtime_results, "diagnostics"));

        let credential_scan = credential_report.to_value();
        let neutral = [
            ("source_ast.json", source_ast.to_json()?),
            (
                "semantic_model.json",
                sorted_json(&compilation.semantic_model, CONTRACT_JSON)?,
            ),
            (
                "capability_report.json",
                sorted_json(&compilation.capability_report, CONTRACT_JSON)?,
            ),
            (
                "presentation_ir.json",
                sorted_json(&compilation.presentation_ir, CONTRACT_JSON)?,
            ),
            (
                "interaction_ir.json",
                sorted_json(&compilation.interaction_ir, CONTRACT_JSON)?,
            ),
            (
                "render_plan.json",
                sorted_json(&compilation.render_plan, ASCII_JSON)?,
            ),
            (
                "runtime_results.json",
                sorted_json(&runtime_results, ASCII_JSON)?,
            ),
            (
                "security_scan.json",
                sorted_json(&credential_scan, ASCII_JSON)?,
            ),
        ];
        let files: Vec<(String, &[u8])> = neutral
            .iter()
            .map(|(name, content)| (format!("neutral/{name}"), content.as_bytes()))
            .chain(project.iter().map(|file| {
                (
                    format!("pbip/{}", file.relative_path),
                    file.content.as_bytes(),
                )
            }))
            .chain(
                crate::images::exported(
                    project
                        .iter()
                        .map(|file| (file.relative_path.as_str(), file.content.as_str())),
                    &images,
                )
                .into_iter()
                .map(|(path, bytes)| (format!("pbip/{path}"), bytes)),
            )
            .collect();
        let keys = stage_artifacts(&self.objects, job, &files).await?;
        checkpoint
            .checkpoint(json!({"step": "staged", "artifact_count": keys.len()}))
            .await?;
        Ok(JobCompletion::Version(Box::new(VersionJobCompletion {
            images: crate::images::referenced(images, &compilation.presentation_ir),
            result: json!({
                "artifact_keys": keys,
                "runtime_materialized": live.is_empty(),
                "serving": serving,
                "export_status": export_status,
                "security": secured.summary(),
                "sources": connections::summary(&sources),
                "warnings": warnings,
                "cache": {"kind": "idempotency_result", "resumed": resume.is_some()},
                "credential_scan": credential_scan,
            }),
            materialization: VersionMaterialization {
                render_plan: compilation.render_plan,
                runtime_results,
                datasets,
                semantic_model: compilation.semantic_model,
                presentation_ir: compilation.presentation_ir,
                interaction_ir: compilation.interaction_ir,
                credential_scan,
                sources,
                dataset_files,
            },
        })))
    }
}

fn split_live_visuals<'a>(plan: &'a Value, datasets: &Datasets) -> (Cow<'a, Value>, Vec<&'a str>) {
    let is_live = |visual: &Value| {
        visual["query"].is_object()
            && std::iter::once(text(&visual["query"], "from_datasource"))
                .chain(
                    items(visual, "blended_sources")
                        .iter()
                        .chain(items(&visual["query"], "facts"))
                        .filter_map(Value::as_str),
                )
                .any(|source| !datasets.contains_key(source))
    };
    let visuals = items(plan, "visuals");
    let live: Vec<_> = visuals
        .iter()
        .filter(|visual| is_live(visual))
        .map(|visual| text(visual, "name"))
        .collect();
    if live.is_empty() {
        return (Cow::Borrowed(plan), live);
    }
    let executable: Vec<_> = visuals.iter().filter(|visual| !is_live(visual)).collect();
    let plan = json!({
        "schema_version": plan["schema_version"],
        "visuals": executable,
        "interactions": [],
        "description": "",
    });
    (Cow::Owned(plan), live)
}

async fn materialize_visuals(
    runtime: &dyn RuntimeResultsMaterializer,
    render_plan: &Value,
    semantic_model: &Value,
    datasets: &Datasets,
) -> ServiceResult<Value> {
    let mut results = runtime
        .materialize_runtime_results(RuntimeResultsRequest {
            render_plan,
            semantic_model,
            datasets,
            query_runner: None,
            anchor: None,
            isolate_failures: true,
        })
        .await
        .map_err(RuntimeFailure::into_service_error)?;
    let names = results
        .as_object_mut()
        .and_then(|results| results.remove("failed"))
        .unwrap_or_default();
    let failed: Vec<_> = items(render_plan, "visuals")
        .iter()
        .filter(|visual| {
            names
                .as_array()
                .is_some_and(|names| names.contains(&visual["name"]))
        })
        .map(|visual| text(visual, "title"))
        .collect();
    if !failed.is_empty() {
        add_diagnostics(
            &mut results,
            vec![warning(
                "TABLEAU_FEATURE_NOT_MIGRATED",
                format!(
                    "Not migrated from Tableau: the query of {} visuals could not run ({}).",
                    failed.len(),
                    failed[..failed.len().min(MAX_LISTED_NAMES)].join(", ")
                ),
            )],
        );
    }
    Ok(results)
}

fn mark_live_visuals(runtime_results: &mut Value, live: &[&str]) -> ServiceResult<()> {
    if live.is_empty() {
        return Ok(());
    }
    let visuals = runtime_results["visuals"]
        .as_object_mut()
        .ok_or_else(|| ServiceError::internal("runtime results must list their visuals"))?;
    for name in live {
        visuals.insert((*name).to_owned(), data_unavailable(EXTERNAL_SOURCE));
    }
    add_diagnostics(
        runtime_results,
        vec![warning(
            "EXTERNAL_DATA_REQUIRED",
            "Workbook structure imported; visuals over data that is not packaged require a configured connector.",
        )],
    );
    Ok(())
}

fn row_filters(filters: &[DataSourceFilter]) -> RowFilters {
    let mut found = RowFilters::new();
    for filter in filters {
        if let Ok(rows) = &filter.rows {
            found
                .entry(filter.datasource.clone())
                .or_default()
                .extend(rows.iter().cloned());
        }
    }
    found
}

fn report_omitted_columns(datasets: &Datasets, runtime_results: &mut Value) {
    let names: BTreeSet<&str> = datasets
        .values()
        .flat_map(|dataset| dataset.omitted_columns.iter().map(String::as_str))
        .filter(|name| related_tables::left_out_rows(name).is_none())
        .collect();
    if !names.is_empty() {
        let names: Vec<_> = names.into_iter().collect();
        add_diagnostics(
            runtime_results,
            vec![warning(
                "TABLEAU_FEATURE_NOT_MIGRATED",
                format!(
                    "Not migrated from Tableau: columns with images, map shapes or repeated names ({}).",
                    listed(&names)
                ),
            )],
        );
    }
}

fn report_unmigrated(capability_report: &Value, titles: &FieldTitles, runtime_results: &mut Value) {
    let mut names_by_reason: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for capability in items(capability_report, "capabilities") {
        if text(capability, "status") == "supported"
            || text(capability, "kind") == "source_security_policy"
        {
            continue;
        }
        let names = names_by_reason
            .entry((
                text(capability, "reason"),
                notices::unmigrated_code(text(capability, "kind")),
            ))
            .or_default();
        let name = titles.reference(text(capability, "name"));
        if !names.contains(&name) {
            names.push(name);
        }
    }
    add_diagnostics(
        runtime_results,
        names_by_reason
            .into_iter()
            .map(|((reason, code), names)| {
                let names: Vec<_> = names.iter().map(String::as_str).collect();
                warning(
                    code,
                    format!("Not migrated from Tableau: {reason} ({}).", listed(&names)),
                )
            })
            .collect(),
    );
}

fn report_unformatted(
    source_ast: &SourceAst,
    semantic_model: &Value,
    titles: &FieldTitles,
    runtime_results: &mut Value,
) {
    let unformatted: BTreeSet<(&str, &str)> = items(semantic_model, "metrics")
        .iter()
        .filter(|metric| text(metric, "format_string").is_empty())
        .map(|metric| (text(metric, "entity"), text(metric, "name")))
        .collect();
    let mut names = BTreeSet::new();
    let datasources = source_ast.root.children.iter();
    for datasource in datasources.filter(|node| node.kind == "datasource") {
        let entity = datasource.name.trim_matches(['[', ']']);
        for field in &datasource.children {
            let attribute = |key: &str| {
                let value = field.attribute(key).and_then(Value::as_str);
                value.unwrap_or_default()
            };
            if attribute("default-format").is_empty()
                || casefold(attribute("aggregation").trim()).starts_with("count")
            {
                continue;
            }
            let name = field.name.trim_matches(['[', ']']);
            if unformatted.contains(&(entity, name))
                || unformatted.contains(&(entity, format!("{entity}.{name}").as_str()))
            {
                names.insert(titles.field(name));
            }
        }
    }
    if names.is_empty() {
        return;
    }
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    add_diagnostics(
        runtime_results,
        vec![warning(
            "TABLEAU_FEATURE_NOT_MIGRATED",
            format!(
                "Not migrated from Tableau: the default format of {} measures ({}).",
                names.len(),
                listed(&names)
            ),
        )],
    );
}

fn report_unrecognized(source_ast: &SourceAst, runtime_results: &mut Value) {
    let Some(elements) = source_ast.root.attributes.get("unrecognized_elements") else {
        return;
    };
    let elements: Vec<_> = elements
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    add_diagnostics(
        runtime_results,
        vec![warning(
            notices::SETTINGS_NOT_KEPT,
            notices::lost_settings(&elements),
        )],
    );
}

fn is_blended(expression: &Value) -> bool {
    (expression["kind"] == "modify" && expression["name"] == "blend")
        || items(expression, "children").iter().any(is_blended)
}

fn calculated_field_expression<'a>(
    semantic_model: &'a Value,
    entity: &str,
    field_name: &str,
) -> Option<(String, &'a Value)> {
    for candidate in items(semantic_model, "entities") {
        let candidate_name = text(candidate, "name");
        if !entity.is_empty() && candidate_name != entity {
            continue;
        }
        if let Some(field) = items(candidate, "fields")
            .iter()
            .find(|field| text(field, "name") == field_name)
        {
            return field
                .get("expression")
                .filter(|expr| expr.is_object())
                .map(|expr| (candidate_name.to_owned(), expr));
        }
    }
    None
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Calculation {
    Metric(String),
    Field(String, String),
}

fn qualified_field<'a>(semantic_model: &'a Value, name: &str) -> Option<(&'a str, &'a str)> {
    items(semantic_model, "entities").iter().find_map(|entity| {
        let owner = text(entity, "name");
        let field_name = name.strip_prefix(owner)?.strip_prefix('.')?;
        items(entity, "fields")
            .iter()
            .map(|field| text(field, "name"))
            .find(|field| *field == field_name)
            .map(|field| (owner, field))
    })
}

struct FixedScan<'a> {
    semantic_model: &'a Value,
    blended: &'a BTreeSet<&'a str>,
    found: BTreeMap<Calculation, bool>,
    cyclic: BTreeSet<Calculation>,
    reading: BTreeSet<Calculation>,
}

impl<'a> FixedScan<'a> {
    fn new(semantic_model: &'a Value, blended: &'a BTreeSet<&'a str>) -> Self {
        Self {
            semantic_model,
            blended,
            found: BTreeMap::new(),
            cyclic: BTreeSet::new(),
            reading: BTreeSet::new(),
        }
    }

    fn has_metric(&self, name: &str) -> bool {
        items(self.semantic_model, "metrics")
            .iter()
            .any(|metric| text(metric, "name") == name)
    }

    fn uses(&mut self, calculation: Calculation) -> Option<bool> {
        let model = self.semantic_model;
        if !self.reading.insert(calculation.clone()) {
            self.cyclic.insert(calculation);
            return None;
        }
        if self.cyclic.contains(&calculation) {
            self.reading.remove(&calculation);
            return None;
        }
        let cached = self.found.get(&calculation).copied();
        let found = match cached {
            Some(found) => Some(found),
            None => {
                let expression = match &calculation {
                    Calculation::Metric(name) => items(model, "metrics")
                        .iter()
                        .find(|metric| text(metric, "name") == name)
                        .map(|metric| &metric["expression"]),
                    Calculation::Field(owner, name) => {
                        calculated_field_expression(model, owner, name).map(|(_, found)| found)
                    }
                };
                let found = match expression {
                    Some(expression) => self.walk(expression),
                    None => Some(false),
                };
                match found {
                    Some(found) => {
                        self.found.insert(calculation.clone(), found);
                    }
                    None => {
                        self.cyclic.insert(calculation.clone());
                    }
                }
                found
            }
        };
        self.reading.remove(&calculation);
        found
    }

    fn walk(&mut self, expression: &Value) -> Option<bool> {
        let model = self.semantic_model;
        if text(expression, "kind") == "lod" && text(expression, "name") == "fixed" {
            return Some(true);
        }
        let kind = text(expression, "kind");
        let name = text(expression, "name");
        let mut cyclic = false;
        if kind == "measure_ref" && !self.blended.contains(name) && self.has_metric(name) {
            match self.uses(Calculation::Metric(name.to_owned())) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        if kind == "field_ref"
            && let Some((owner, _)) =
                calculated_field_expression(model, text(expression, "entity"), name)
        {
            match self.uses(Calculation::Field(owner, name.to_owned())) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        for child in items(expression, "children") {
            match self.walk(child) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        if cyclic { None } else { Some(false) }
    }

    fn visual(&mut self, visual: &Value) -> bool {
        let model = self.semantic_model;
        let mut cyclic = false;
        for binding in items(visual, "bindings") {
            let field_name = text(binding, "field_name");
            let uses = if self.has_metric(field_name) {
                if self.blended.contains(field_name) {
                    Some(false)
                } else {
                    self.uses(Calculation::Metric(field_name.to_owned()))
                }
            } else {
                let target = qualified_field(model, field_name)
                    .map(|(owner, field)| (owner.to_owned(), field))
                    .or_else(|| {
                        calculated_field_expression(model, "", field_name)
                            .map(|(owner, _)| (owner, field_name))
                    });
                match target {
                    Some((owner, field)) => self.uses(Calculation::Field(owner, field.to_owned())),
                    None => Some(false),
                }
            };
            match uses {
                Some(true) => return true,
                None => cyclic = true,
                Some(false) => {}
            }
        }
        cyclic
    }
}

fn filter_applies_to_visual(
    filter: &Value,
    page: &Value,
    page_index: usize,
    visual_id: &str,
) -> bool {
    let scopes: Vec<&str> = items(filter, "applies_to")
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .collect();
    if scopes.is_empty() {
        return true;
    }
    let visual_cf = casefold(visual_id);
    let pid_cf = casefold(text(page, "page_id"));
    let pname_cf = casefold(text(page, "name"));
    let dname_cf = casefold(text(page, "display_name"));
    let index_text = page_index.to_string();
    scopes.into_iter().any(|scope| {
        let lowered = casefold(scope);
        if matches!(lowered.as_str(), "report" | "workbook") {
            return true;
        }
        if let Some(rest) = lowered.strip_prefix("visual:") {
            return rest.trim() == visual_cf;
        }
        let candidate = lowered
            .strip_prefix("page:")
            .map_or(lowered.as_str(), str::trim);
        candidate == pid_cf
            || candidate == pname_cf
            || candidate == dname_cf
            || candidate == index_text
    })
}

pub(crate) fn unexported(semantic_model: &Value, presentation: &Value) -> Vec<Value> {
    let names: Vec<_> = items(semantic_model, "metrics")
        .iter()
        .filter(|metric| is_blended(&metric["expression"]))
        .map(|metric| text(metric, "name"))
        .collect();
    let blended: BTreeSet<&str> = names.iter().copied().collect();
    let mut warnings = Vec::new();
    if !names.is_empty() {
        warnings.push(crate::pbip_view::export_warning(
            "blend",
            names.len(),
            &names,
            format!(
                "Not exported to Power BI: {} measures that blend two data sources ({}).",
                names.len(),
                names[..names.len().min(MAX_LISTED_NAMES)].join(", ")
            ),
        ));
    }
    let context_filters: Vec<&Value> = items(semantic_model, "filters")
        .iter()
        .filter(|filter| filter["context"] == true)
        .collect();
    if !context_filters.is_empty() {
        let mut affected = Vec::new();
        let mut scan = FixedScan::new(semantic_model, &blended);
        for (index, page) in items(presentation, "pages").iter().enumerate() {
            let page_index = index + 1;
            for visual in items(page, "visuals") {
                let visual_id = text(visual, "visual_id");
                if context_filters
                    .iter()
                    .any(|filter| filter_applies_to_visual(filter, page, page_index, visual_id))
                    && scan.visual(visual)
                {
                    let label = text(visual, "title");
                    let shown = if label.is_empty() { visual_id } else { label };
                    if !affected.contains(&shown) {
                        affected.push(shown);
                    }
                }
            }
        }
        if !affected.is_empty() {
            warnings.push(crate::pbip_view::export_warning(
                "context_filter", affected.len(), &affected,
                format!(
                    "Not exported to Power BI: context filters before FIXED totals on {} visuals ({}).",
                    affected.len(),
                    affected[..affected.len().min(MAX_LISTED_NAMES)].join(", ")
                ),
            ));
        }
    }
    warnings
}

struct LostFilters {
    positions: BTreeSet<usize>,
    names: BTreeSet<String>,
    visuals: BTreeSet<String>,
    everywhere: bool,
}
impl LostFilters {
    fn find(
        semantic_model: &Value,
        named: &BTreeSet<&str>,
        fields: &BTreeMap<String, usize>,
    ) -> Self {
        let mut lost = Self {
            positions: BTreeSet::new(),
            names: BTreeSet::new(),
            visuals: BTreeSet::new(),
            everywhere: false,
        };
        for (position, filter) in items(semantic_model, "filters").iter().enumerate() {
            let Some(name) = lost_reference(&filter["target"], named, fields) else {
                continue;
            };
            lost.positions.insert(position);
            lost.names.insert(name.to_owned());
            let scopes = items(filter, "applies_to");
            lost.everywhere |= scopes.is_empty();
            for scope in scopes.iter().filter_map(Value::as_str) {
                match scope.strip_prefix("visual:") {
                    Some(visual) => {
                        lost.visuals.insert(visual.to_owned());
                    }
                    None => lost.everywhere = true,
                }
            }
        }
        lost
    }
    fn affects(&self, visual: &str) -> bool {
        self.everywhere || self.visuals.contains(visual)
    }
}

fn lost_reference<'a>(
    expression: &'a Value,
    named: &BTreeSet<&str>,
    fields: &BTreeMap<String, usize>,
) -> Option<&'a str> {
    let name = text(expression, "name");
    let entity = text(expression, "entity");
    let known = match text(expression, "kind") {
        "field_ref" => entity.is_empty() || fields.contains_key(&format!("{entity}.{name}")),
        "lookup_map" => fields.contains_key(name),
        "measure_ref" | "parameter_ref" => named.contains(name),
        "set_membership" => named.contains(name) && fields.contains_key(entity),
        _ => true,
    };
    if !known {
        return Some(name);
    }
    items(expression, "children")
        .iter()
        .find_map(|child| lost_reference(child, named, fields))
}

struct ModelNames {
    parameters: BTreeSet<String>,
    measures: BTreeSet<String>,
    fields: BTreeSet<String>,
    entity_fields: BTreeSet<(String, String)>,
}

impl ModelNames {
    fn of(semantic_model: &Value) -> Self {
        let named = |section: &str| {
            items(semantic_model, section)
                .iter()
                .map(|item| text(item, "name").to_owned())
                .collect()
        };
        let entity_fields: BTreeSet<_> = items(semantic_model, "entities")
            .iter()
            .flat_map(|entity| {
                items(entity, "fields").iter().map(|field| {
                    (
                        text(entity, "name").to_owned(),
                        text(field, "name").to_owned(),
                    )
                })
            })
            .collect();
        Self {
            parameters: named("parameters"),
            measures: named("metrics"),
            fields: entity_fields.iter().map(|(_, name)| name.clone()).collect(),
            entity_fields,
        }
    }

    fn resolves(&self, expression: &Value) -> bool {
        let (name, entity) = (text(expression, "name"), text(expression, "entity"));
        let is_known = match text(expression, "kind") {
            "parameter_ref" => self.parameters.contains(name),
            "measure_ref" => self.measures.contains(name),
            "lookup_map" => self.fields.contains(name),
            "field_ref" if entity.is_empty() => self.fields.contains(name),
            "field_ref" => self
                .entity_fields
                .contains(&(entity.to_owned(), name.to_owned())),
            "set_membership" => {
                self.fields.contains(entity)
                    && (self.parameters.contains(name) || self.measures.contains(name))
            }
            _ => true,
        };
        is_known
            && items(expression, "children")
                .iter()
                .all(|child| self.resolves(child))
    }
}

const LOST_FIELD: &str = "the data source no longer has a field that this visual uses";
const AMBIGUOUS_FIELD: &str =
    "a field this visual uses has the same name in more than one data source";

fn refuse_lost_visuals(
    semantic_model: &Value,
    render_plan: &mut Value,
    presentation: &mut Value,
    datasets: &Datasets,
    titles: &FieldTitles,
) -> Vec<Value> {
    let mut loaded = json!({
        "entities": semantic_model["entities"],
        "metrics": semantic_model["metrics"],
        "parameters": semantic_model["parameters"],
    });
    for entity in loaded["entities"].as_array_mut().into_iter().flatten() {
        let Some(dataset) = datasets.get(text(entity, "name")) else {
            continue;
        };
        let columns: BTreeSet<&str> = dataset
            .schema
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        if let Some(fields) = entity["fields"].as_array_mut() {
            fields.retain(|field| {
                field["expression"].is_object() || columns.contains(text(field, "name"))
            });
        }
    }
    drop_orphan_calculations(&mut loaded);
    let names = ModelNames::of(&loaded);
    let mut lost = BTreeSet::new();
    for visual in render_plan["visuals"].as_array_mut().into_iter().flatten() {
        let query = &visual["query"];
        if !datasets.contains_key(text(query, "from_datasource")) {
            continue;
        }
        let nested = ["select", "filters", "sort_by"]
            .into_iter()
            .flat_map(|part| items(query, part))
            .map(|item| &item["expression"]);
        if !nested
            .chain(items(query, "group_by"))
            .all(|expression| names.resolves(expression))
        {
            visual["query"] = Value::Null;
            lost.insert(text(visual, "name").to_owned());
        }
    }
    if lost.is_empty() {
        return Vec::new();
    }
    for visual in presentation["pages"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(|page| page.get_mut("visuals")?.as_array_mut())
        .flatten()
        .filter(|visual| lost.contains(text(visual, "visual_id")))
    {
        if visual["properties"]["query_unavailable_reason"].is_null() {
            visual["properties"]["query_unavailable_reason"] = json!(LOST_FIELD);
        }
    }
    let shown: Vec<String> = lost.iter().map(|name| titles.reference(name)).collect();
    let shown: Vec<_> = shown.iter().map(String::as_str).collect();
    vec![warning(
        "TABLEAU_FEATURE_NOT_MIGRATED",
        format!(
            "Not migrated from Tableau: sheets that use a field that could not be loaded or converted are not shown ({}).",
            listed(&shown)
        ),
    )]
}

fn drop_orphan_calculations(semantic_model: &mut Value) {
    loop {
        let names = ModelNames::of(semantic_model);
        let mut is_smaller = false;
        let mut keep_resolved = |owner: &mut Value, section: &str| {
            if let Some(found) = owner.get_mut(section).and_then(Value::as_array_mut) {
                let count = found.len();
                found.retain(|item| names.resolves(&item["expression"]));
                is_smaller |= found.len() != count;
            }
        };
        keep_resolved(semantic_model, "metrics");
        for entity in semantic_model
            .get_mut("entities")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            keep_resolved(entity, "fields");
        }
        if !is_smaller {
            return;
        }
    }
}

fn detach_unknown_fields(
    semantic_model: &mut Value,
    presentation: &mut Value,
    interaction: &mut Value,
    titles: &FieldTitles,
    runtime_results: &mut Value,
) {
    drop_orphan_calculations(semantic_model);
    let named: BTreeSet<&str> = ["metrics", "parameters"]
        .into_iter()
        .flat_map(|section| items(semantic_model, section))
        .map(|item| text(item, "name"))
        .collect();
    let mut fields: BTreeMap<String, usize> = BTreeMap::new();
    for entity in items(semantic_model, "entities") {
        for field in items(entity, "fields") {
            let name = text(field, "name");
            *fields
                .entry(format!("{}.{name}", text(entity, "name")))
                .or_default() += 1;
            *fields.entry(name.to_owned()).or_default() += 1;
        }
    }
    let uses = |name: &str| fields.get(name).copied().unwrap_or_default();
    let mut lost_filters = LostFilters::find(semantic_model, &named, &fields);
    let mut missing = std::mem::take(&mut lost_filters.names);
    let mut hidden = 0_usize;
    for visual in presentation["pages"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(|page| page["visuals"].as_array_mut())
        .flatten()
    {
        let unfiltered = lost_filters.affects(text(visual, "visual_id"));
        let Some(bindings) = visual["bindings"].as_array_mut() else {
            continue;
        };
        if unfiltered {
            bindings.clear();
            hidden += 1;
            visual["properties"]["query_unavailable_reason"] =
                json!("a filter of this visual uses a field that could not be migrated");
            continue;
        }
        let count = bindings.len();
        let (mut lost, mut ambiguous) = (false, false);
        bindings.retain(|binding| {
            let name = text(binding, "field_name");
            let known = name.is_empty() || named.contains(name) || uses(name) == 1;
            if !known && uses(name) == 0 {
                missing.insert(name.to_owned());
                lost = true;
            }
            ambiguous |= !known && uses(name) > 1;
            known
        });
        if bindings.len() == count {
            continue;
        }
        hidden += usize::from(lost);
        let properties = &mut visual["properties"];
        if properties.get("query_unavailable_reason").is_none() {
            properties["query_unavailable_reason"] = json!(if ambiguous {
                AMBIGUOUS_FIELD
            } else {
                LOST_FIELD
            });
        }
    }
    for page in interaction["pages"].as_array_mut().into_iter().flatten() {
        if let Some(filters) = page["filters"].as_array_mut() {
            filters.retain(|filter| {
                let target = text(filter, "target_field");
                let name = match target.strip_prefix("measure:") {
                    Some(measure) => {
                        return named.iter().any(|name| {
                            measure
                                .strip_suffix(name)
                                .is_some_and(|owner| owner.ends_with('.'))
                        });
                    }
                    None => dataviz_render_plan::aggregate_filter(target)
                        .map_or(target, |(_, field)| field),
                };
                name.is_empty() || named.contains(name) || uses(name) > 0
            });
        }
    }
    if let Some(filters) = semantic_model["filters"].as_array_mut() {
        let mut position = 0;
        filters.retain(|_| {
            position += 1;
            !lost_filters.positions.contains(&(position - 1))
        });
    }
    if hidden > 0 {
        let names: BTreeSet<_> = missing.iter().map(|name| titles.field(name)).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        add_diagnostics(
            runtime_results,
            vec![warning(
                "TABLEAU_FEATURE_NOT_MIGRATED",
                format!(
                    "{hidden} visuals or filters use fields that their data source no longer has ({}).",
                    listed(&names)
                ),
            )],
        );
    }
}

fn add_diagnostics(runtime_results: &mut Value, warnings: Vec<Value>) {
    if warnings.is_empty() {
        return;
    }
    match runtime_results["diagnostics"].as_array_mut() {
        Some(diagnostics) => diagnostics.extend(warnings),
        None => runtime_results["diagnostics"] = Value::Array(warnings),
    }
}

fn report_ignored_filters(
    filters: &[DataSourceFilter],
    datasets: &Datasets,
    capability_report: &mut Value,
    runtime_results: &mut Value,
) {
    let mut warnings = Vec::new();
    for filter in filters {
        let Some(dataset) = datasets.get(&filter.datasource) else {
            continue;
        };
        let Some(reason) =
            filter.obstacle(|name| dataset.schema.iter().any(|column| column.name == name))
        else {
            continue;
        };
        let named = |capability: &Value| {
            capability["kind"] == "filter" && capability["name"] == filter.column.as_str()
        };
        let alone = items(capability_report, "capabilities")
            .iter()
            .filter(|capability| named(capability))
            .count()
            == 1;
        if alone
            && let Some(capability) = capability_report["capabilities"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .find(|capability| named(capability) && capability["status"] == "supported")
        {
            capability["status"] = json!("unsupported");
            capability["reason"] = json!(reason);
        }
        warnings.push(warning(
            "DATA_SOURCE_FILTER_NOT_APPLIED",
            format!(
                "The data source filter on {} in \"{}\" was not applied because {reason}. \
                 Results can include rows that Tableau hides.",
                filter.column, filter.label
            ),
        ));
    }
    add_diagnostics(runtime_results, warnings);
}

pub fn tableau_relationship_strategy(source_ast: &SourceAst, datasets: &Datasets) -> &'static str {
    let mut joined = source_ast
        .root
        .children
        .iter()
        .filter(|node| {
            node.kind == "datasource"
                && node.attribute("federation").is_some_and(|federation| {
                    match federation["kind"] == "files" {
                        true => federation["root"]["kind"] == "join",
                        false => federation["kind"] == "join",
                    }
                })
        })
        .peekable();
    if joined.peek().is_some() && joined.all(|node| datasets.contains_key(&node.name)) {
        "materialized_federation"
    } else {
        ""
    }
}

fn is_packaged(node: &&SourceNode) -> bool {
    node.name != "Parameters" && node.has_truthy("packaged_files")
}

pub fn serving_metadata(source_ast: &SourceAst, datasets: &Datasets) -> Value {
    let packaged: BTreeSet<&str> = source_ast
        .root
        .children
        .iter()
        .filter(is_packaged)
        .map(|node| node.name.as_str())
        .collect();
    let unavailable: Vec<_> = packaged
        .into_iter()
        .filter(|name| !datasets.contains_key(*name))
        .collect();
    json!({
        "mode": tableau_serving_mode(source_ast, datasets),
        "materialized_datasources": datasets.keys().collect::<Vec<_>>(),
        "unavailable_datasources": unavailable,
        "cache": "idempotency_result",
    })
}

fn tableau_serving_mode(source_ast: &SourceAst, datasets: &Datasets) -> &'static str {
    let datasources: BTreeMap<&str, bool> = source_ast
        .root
        .children
        .iter()
        .filter(|node| node.kind == "datasource" && node.name != "Parameters")
        .map(|node| (node.name.as_str(), node.has_truthy("packaged_files")))
        .collect();
    let packaged = datasources.values().filter(|packaged| **packaged).count();
    let available = datasources
        .iter()
        .filter(|(name, packaged)| **packaged && datasets.contains_key(**name))
        .count();
    if available < packaged {
        return if available > 0 {
            "partial"
        } else {
            "unavailable"
        };
    }
    match (packaged > 0, datasources.len() > packaged) {
        (true, true) => "mixed",
        (true, false) => "extract",
        (false, _) => "live",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::MaterializedDataset;

    fn datasource(name: &str, attributes: Value) -> SourceNode {
        let Value::Object(attributes) = attributes else {
            panic!("attributes must be an object");
        };
        SourceNode {
            node_id: format!("sn_{name}"),
            kind: "datasource".into(),
            origin_kind: "tableau".into(),
            origin_tag: "datasource".into(),
            name: name.into(),
            attributes,
            raw_payload: None,
            children: Vec::new(),
        }
    }

    fn document(children: Vec<SourceNode>) -> SourceAst {
        SourceAst {
            origin_kind: "tableau".into(),
            root: SourceNode {
                kind: "document".into(),
                children,
                ..datasource("root", json!({}))
            },
            provenance: None,
            metadata: Map::new(),
        }
    }

    #[test]
    fn blended_visuals_need_every_source_and_are_reported_when_not_exported() {
        let datasets = materialized(&["Sales"]);
        let plan = json!({"visuals": [
            {"name": "plain", "query": {"from_datasource": "Sales"}},
            {"name": "blended", "query": {"from_datasource": "Sales"}, "blended_sources": ["Targets"]},
        ]});
        let (packaged, live) = split_live_visuals(&plan, &datasets);
        assert_eq!(live, ["blended"]);
        assert_eq!(packaged["visuals"][0]["name"], "plain");

        let model = json!({"metrics": [
            {"name": "Amount", "expression": {"kind": "agg", "name": "sum", "children": []}},
            {"name": "Attainment", "expression": {"kind": "binary", "op": "div", "children": [
                {"kind": "modify", "name": "blend", "entity": "Targets", "children": []}]}},
        ]});
        let mut results = json!({});
        add_diagnostics(&mut results, unexported(&model, &json!({})));
        let message = results["diagnostics"][0]["message"].as_str().unwrap();
        assert!(message.contains("1 measures"), "{message}");
        assert!(message.contains("Attainment"), "{message}");
    }

    #[test]
    fn measures_that_lose_their_default_format_are_named() {
        let field = |name: &str, attributes: Value| SourceNode {
            kind: "field".into(),
            ..datasource(name, attributes)
        };
        let mut source = datasource("[sales]", json!({}));
        source.children = vec![
            field("[Amount]", json!({"default-format": "n#,##0"})),
            field(
                "[Hours]",
                json!({"default-format": "*00:00", "caption": "Worked hours"}),
            ),
            field("[Code]", json!({"default-format": "*000"})),
            field(
                "[Orders]",
                json!({"default-format": "n0", "aggregation": "CountD"}),
            ),
            field("[Day]", json!({"default-format": "*yyyy"})),
            field("[Plain]", json!({})),
        ];
        let ast = document(vec![source]);
        let metric = |name: &str, format: &str| json!({"name": name, "entity": "sales", "format_string": format});
        let model = json!({"metrics": [
            metric("Amount", "#,##0"), metric("Hours", ""), metric("sales.Code", ""),
            metric("Orders", ""), metric("Plain", ""),
        ]});
        let mut results = json!({});
        report_unformatted(&ast, &model, &FieldTitles::read(&ast), &mut results);
        assert_eq!(
            results["diagnostics"][0]["message"],
            "Not migrated from Tableau: the default format of 2 measures (Code, Worked hours)."
        );
        let mut results = json!({});
        report_unformatted(&ast, &json!({}), &FieldTitles::read(&ast), &mut results);
        assert_eq!(results, json!({}));
    }

    #[test]
    fn omitted_columns_are_named_once() {
        let mut datasets = materialized(&["Sales", "Targets"]);
        let mut results = json!({});
        report_omitted_columns(&datasets, &mut results);
        assert_eq!(results, json!({}));
        for dataset in datasets.values_mut() {
            dataset.omitted_columns = vec![
                "Shape".into(),
                "Photo".into(),
                "[Año].[unmatched rows]".into(),
            ];
        }
        report_omitted_columns(&datasets, &mut results);
        assert_eq!(
            results["diagnostics"][0]["message"],
            "Not migrated from Tableau: columns with images, map shapes or repeated names (Photo, Shape)."
        );
    }

    #[test]
    fn context_filters_warn_only_for_visuals_with_fixed_totals() {
        let fixed = json!({"kind": "lod", "name": "fixed", "children": [
            {"kind": "agg", "name": "sum", "children": [
                {"kind": "field_ref", "entity": "Sales", "name": "Amount", "children": []}
            ]}
        ]});
        let model = json!({
            "entities": [{"name": "Sales", "fields": [
                {"name": "Region"},
                {"name": "Amount"},
                {"name": "FixedCalc", "expression": fixed},
            ]}],
            "metrics": [
                {"name": "Total", "expression": {"kind": "agg", "name": "sum", "children": []}},
                {"name": "FixedSales", "expression": fixed},
                {"name": "Share", "expression": {"kind": "measure_ref", "name": "FixedSales", "children": []}},
            ],
            "filters": [
                {"name": "ctx", "context": true, "applies_to": ["visual:v_fixed", "visual:v_plain", "visual:v_calc", "visual:v_ref"]},
                {"name": "reg", "context": false, "applies_to": ["visual:v_regular"]},
            ],
        });
        let presentation = json!({"pages": [{
            "page_id": "p1",
            "name": "Overview",
            "visuals": [
                {"visual_id": "v_fixed", "title": "Fixed Chart", "bindings": [{"field_name": "FixedSales"}]},
                {"visual_id": "v_ref", "title": "Share Chart", "bindings": [{"field_name": "Share"}]},
                {"visual_id": "v_calc", "title": "", "bindings": [{"field_name": "FixedCalc"}]},
                {"visual_id": "v_plain", "title": "Plain Chart", "bindings": [{"field_name": "Total"}]},
                {"visual_id": "v_regular", "title": "Regular Filter Chart", "bindings": [{"field_name": "FixedSales"}]},
                {"visual_id": "v_other", "title": "Other Fixed Chart", "bindings": [{"field_name": "FixedSales"}]},
            ],
        }]});
        let mut results = json!({});
        add_diagnostics(&mut results, unexported(&model, &presentation));
        let diagnostics = items(&results, "diagnostics");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0]["code"], "TABLEAU_FEATURE_NOT_MIGRATED");
        let message = text(&diagnostics[0], "message");
        assert!(message.contains("3 visuals"), "{message}");
        assert!(
            message.contains("Fixed Chart, Share Chart, v_calc"),
            "{message}"
        );
        assert!(!message.contains("Plain Chart"));
        assert!(!message.contains("Regular Filter Chart"));
        assert!(!message.contains("Other Fixed Chart"));

        let no_ctx = json!({
            "entities": model["entities"],
            "metrics": model["metrics"],
            "filters": [{"name": "reg", "context": false, "applies_to": ["visual:v_fixed"]}],
        });
        let mut clean = json!({});
        add_diagnostics(&mut clean, unexported(&no_ctx, &presentation));
        assert!(items(&clean, "diagnostics").is_empty());
    }

    #[test]
    fn fixed_totals_are_found_in_tables_with_dots_in_their_name() {
        let model = json!({
            "entities": [{"name": "sales.north", "fields": [
                {"name": "Fixed", "expression": {"kind": "lod", "name": "fixed", "children": []}},
                {"name": "Plain"},
            ]}],
            "filters": [{"name": "ctx", "context": true, "applies_to": ["report"]}],
        });
        let presentation = json!({"pages": [{"visuals": [
            {"visual_id": "a", "title": "Fixed", "bindings": [{"field_name": "sales.north.Fixed"}]},
            {"visual_id": "b", "title": "Plain", "bindings": [{"field_name": "sales.north.Plain"}]},
        ]}]});
        let mut results = json!({});
        add_diagnostics(&mut results, unexported(&model, &presentation));
        assert_eq!(
            items(&results, "diagnostics")[0]["message"],
            "Not exported to Power BI: context filters before FIXED totals on 1 visuals (Fixed)."
        );
    }

    #[test]
    fn chained_calculations_are_read_once_when_looking_for_fixed_totals() {
        let reference = |name: &str| json!({"kind": "measure_ref", "name": name, "children": []});
        let mut metrics = vec![
            json!({"name": "C0", "expression": {"kind": "agg", "name": "sum", "children": [
            {"kind": "field_ref", "entity": "Sales", "name": "Amount", "children": []}]}}),
        ];
        for level in 1..=34u32 {
            metrics.push(json!({"name": format!("C{level}"), "expression": {"kind": "binary", "op": "add", "children": [
                reference(&format!("C{}", level - 1)), reference(&format!("C{}", level - 1))]}}));
        }
        let presentation = json!({"pages": [{"visuals": [{"visual_id": "v_chain", "title": "Chain", "bindings": [
            {"field_name": "C34"}, {"field_name": "No Fixed"}, {"field_name": "Sales.Total"},
        ]}]}]});
        let model = json!({
            "metrics": metrics,
            "filters": [{"name": "ctx", "context": true, "applies_to": ["visual:v_chain"]}],
        });
        let mut results = json!({});
        add_diagnostics(&mut results, unexported(&model, &presentation));
        assert_eq!(results, json!({}));
    }

    #[test]
    fn circular_calculations_are_reported_as_fixed_totals() {
        let model = json!({"metrics": [
            {"name": "A", "expression": {"kind": "measure_ref", "name": "B", "children": []}},
            {"name": "B", "expression": {"kind": "binary", "op": "add", "children": [
                {"kind": "measure_ref", "name": "A", "children": []},
                {"kind": "field_ref", "entity": "Sales", "name": "Amount", "children": []}]}},
            {"name": "Total", "expression": {"kind": "agg", "name": "sum", "children": []}},
        ], "filters": [{"name": "ctx", "context": true, "applies_to": [
            "visual:v_cycle", "visual:v_cycle_again", "visual:v_plain",
        ]}]});
        let presentation = json!({"pages": [{"visuals": [
            {"visual_id": "v_cycle", "title": "Cycle", "bindings": [{"field_name": "A"}]},
            {"visual_id": "v_cycle_again", "title": "Cycle again", "bindings": [{"field_name": "A"}]},
            {"visual_id": "v_plain", "title": "Plain", "bindings": [{"field_name": "Total"}]},
        ]}]});
        let mut results = json!({});
        add_diagnostics(&mut results, unexported(&model, &presentation));
        let diagnostics = items(&results, "diagnostics");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            text(&diagnostics[0], "message"),
            "Not exported to Power BI: context filters before FIXED totals on 2 visuals (Cycle, Cycle again)."
        );
    }

    #[test]
    fn a_filter_on_a_removed_field_does_not_block_the_report() {
        let mut model = json!({
            "entities": [
                {"name": "Sales", "fields": [{"name": "Region"}, {"name": "Amount"}]},
                {"name": "Targets", "fields": [{"name": "Region"}]},
            ],
            "metrics": [{"name": "Total"}],
        });
        let visual = |id: &str, fields: &[&str]| {
            let bindings: Vec<_> = fields
                .iter()
                .map(|name| json!({"field_name": name}))
                .collect();
            json!({"visual_id": id, "bindings": bindings, "properties": {}})
        };
        let mut presentation = json!({"pages": [{"visuals": [
            visual("bar", &["Sales.Region", "Amount", "Total"]),
            visual("gone", &["Removed"]),
            visual("unclear", &["Region"]),
        ]}]});
        let mut interaction = json!({"pages": [{"filters": [
            {"target_field": "Removed"}, {"target_field": "Region"},
            {"target_field": "measure:Sales.Total"}, {"target_field": "measure:Sales.Removed"},
            {"target_field": "aggregate:avg:Sales.Amount"}, {"target_field": "aggregate:avg:Sales.Removed"},
        ]}]});
        let mut results = json!({});
        detach_unknown_fields(
            &mut model,
            &mut presentation,
            &mut interaction,
            &FieldTitles::default(),
            &mut results,
        );
        let visuals = &presentation["pages"][0]["visuals"];
        assert_eq!(items(&visuals[0], "bindings").len(), 3);
        assert_eq!(visuals[0]["properties"], json!({}));
        for index in [1, 2] {
            assert!(items(&visuals[index], "bindings").is_empty());
            assert!(visuals[index]["properties"]["query_unavailable_reason"].is_string());
        }
        assert_eq!(
            visuals[1]["properties"]["query_unavailable_reason"],
            LOST_FIELD
        );
        assert_eq!(
            visuals[2]["properties"]["query_unavailable_reason"],
            AMBIGUOUS_FIELD
        );
        assert_eq!(
            interaction["pages"][0]["filters"],
            json!([
                {"target_field": "Region"},
                {"target_field": "measure:Sales.Total"},
                {"target_field": "aggregate:avg:Sales.Amount"},
            ])
        );
        let messages = items(&results, "diagnostics");
        assert_eq!(messages.len(), 1);
        assert!(text(&messages[0], "message").starts_with("1 visuals"));
        assert!(text(&messages[0], "message").contains("Removed"));
    }

    #[test]
    fn visuals_over_lost_fields_are_refused_before_they_run() {
        let field =
            |name: &str| json!({"kind": "field_ref", "name": name, "entity": "", "children": []});
        let measure = |name: &str| json!({"kind": "measure_ref", "name": name, "children": []});
        let total = |name: &str| json!({"kind": "agg", "name": "sum", "children": [field(name)]});
        let model = json!({
            "entities": [{"name": "Sales", "fields": [
                {"name": "Region", "expression": null}, {"name": "Photo", "expression": null},
                {"name": "Label", "expression": field("Photo")},
            ]}],
            "metrics": [
                {"name": "Total", "expression": total("Region")},
                {"name": "Broken", "expression": total("Unconverted")},
                {"name": "Deep", "expression": measure("Broken")},
            ],
            "parameters": [{"name": "Chosen"}],
        });
        let set =
            json!({"kind": "set_membership", "name": "Chosen", "entity": "Photo", "children": []});
        let visual = |name: &str, shown: Value, source: &str| {
            json!({"name": name, "query": {"from_datasource": source,
                "select": [{"alias": "a", "expression": shown}], "group_by": [], "filters": [], "sort_by": []}})
        };
        let mut plan = json!({"visuals": [
            visual("good", measure("Total"), "Sales"),
            visual("photo", field("Photo"), "Sales"),
            visual("label", field("Label"), "Sales"),
            visual("deep", measure("Deep"), "Sales"),
            visual("live", field("Photo"), "Elsewhere"),
            visual("set", set, "Sales"),
        ]});
        let shown: Vec<_> = ["good", "photo", "label", "deep", "live", "set"]
            .map(|id| json!({"visual_id": id, "properties": {}}))
            .into();
        let mut presentation = json!({"pages": [{"name": "empty"}, {"visuals": shown}]});
        let mut datasets = materialized(&["Sales"]);
        datasets.get_mut("Sales").unwrap().schema = vec![crate::dataset::DatasetColumn {
            name: "Region".to_owned(),
            data_type: "string".to_owned(),
            nullable: true,
        }];
        let found = refuse_lost_visuals(
            &model,
            &mut plan,
            &mut presentation,
            &datasets,
            &FieldTitles::default(),
        );
        for (index, is_kept) in [true, false, false, false, true, false]
            .into_iter()
            .enumerate()
        {
            assert_eq!(plan["visuals"][index]["query"].is_object(), is_kept);
            let reason = &presentation["pages"][1]["visuals"][index]["properties"]["query_unavailable_reason"];
            assert_eq!(reason.is_null(), is_kept);
        }
        assert!(presentation["pages"][0].get("visuals").is_none());
        assert_eq!(found.len(), 1);
        assert!(text(&found[0], "message").contains("deep, label, photo"));
    }

    #[test]
    fn a_visual_never_shows_data_without_its_lost_filter() {
        let reference = |kind: &str, entity: &str, name: &str| json!({"kind": kind, "entity": entity, "name": name, "children": []});
        let filter = |name: &str, target: Value, visual: &str| json!({"name": name, "target": target, "applies_to": [format!("visual:{visual}")]});
        let nested = json!({"kind": "func", "name": "not_empty", "children": [
            reference("measure_ref", "", "Gone")]});
        let mut model = json!({
            "entities": [{"name": "Sales", "fields": [{"name": "Region"}]}],
            "metrics": [{"name": "Total"}],
            "filters": [
                filter("kept", reference("field_ref", "Sales", "Region"), "good"),
                filter("set", reference("field_ref", "Sales", "Best customers"), "bad"),
                filter("deep", nested, "worse"),
            ],
        });
        let visual = |id: &str| json!({"visual_id": id, "bindings": [{"field_name": "Total"}], "properties": {}});
        let mut presentation =
            json!({"pages": [{"visuals": [visual("good"), visual("bad"), visual("worse")]}]});
        let mut interaction = json!({"pages": []});
        let mut results = json!({});
        detach_unknown_fields(
            &mut model,
            &mut presentation,
            &mut interaction,
            &FieldTitles::default(),
            &mut results,
        );
        let kept: Vec<_> = items(&model, "filters")
            .iter()
            .map(|filter| text(filter, "name"))
            .collect();
        assert_eq!(kept, ["kept"]);
        let visuals = &presentation["pages"][0]["visuals"];
        assert_eq!(visuals[0], visual("good"));
        for index in [1, 2] {
            assert!(items(&visuals[index], "bindings").is_empty());
            assert!(visuals[index]["properties"]["query_unavailable_reason"].is_string());
        }
        let message = text(&items(&results, "diagnostics")[0], "message");
        assert!(message.starts_with("2 visuals"), "{message}");
        assert!(message.contains("Best customers, Gone"), "{message}");
    }

    #[test]
    fn an_ignored_data_source_filter_is_reported_once() {
        let filter = |datasource: &str| DataSourceFilter {
            datasource: datasource.into(),
            label: "Sales".into(),
            column: "[Day]".into(),
            rows: Err("a data source filter is too complex".into()),
        };
        let filters = [filter("orders"), filter("external")];
        let mut report = json!({"capabilities": [
            {"kind": "filter", "name": "[Region]", "status": "supported", "reason": ""},
            {"kind": "filter", "name": "[Day]", "status": "supported", "reason": ""},
        ]});
        let mut results = json!({"visuals": {}});
        report_ignored_filters(
            &filters,
            &materialized(&["orders"]),
            &mut report,
            &mut results,
        );
        assert_eq!(report["capabilities"][0]["status"], "supported");
        assert_eq!(report["capabilities"][1]["status"], "unsupported");
        let diagnostics = results["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0]["code"], "DATA_SOURCE_FILTER_NOT_APPLIED");
        assert!(row_filters(&filters).is_empty());
    }

    #[test]
    fn a_filter_column_shared_by_two_capabilities_is_left_supported() {
        let filter = |datasource: &str| DataSourceFilter {
            datasource: datasource.into(),
            label: "Sales".into(),
            column: "[Day]".into(),
            rows: Err("a data source filter is too complex".into()),
        };
        let filters = [filter("orders"), filter("external")];
        let mut report = json!({"capabilities": [
            {"kind": "filter", "name": "[Day]", "status": "supported", "reason": ""},
            {"kind": "filter", "name": "[Day]", "status": "supported", "reason": ""},
        ]});
        let mut results = json!({"visuals": {}});
        report_ignored_filters(
            &filters,
            &materialized(&["orders"]),
            &mut report,
            &mut results,
        );
        assert_eq!(report["capabilities"][0]["status"], "supported");
        assert_eq!(report["capabilities"][1]["status"], "supported");
        assert_eq!(items(&results, "diagnostics").len(), 1);
    }

    #[test]
    fn shortened_lists_say_how_many_names_are_left_out() {
        let settings: Vec<_> = (1..=10).map(|at| format!("setting{at}")).collect();
        let mut source = document(vec![]);
        source
            .root
            .attributes
            .insert("unrecognized_elements".into(), json!(settings));
        let mut results = json!({});
        report_unrecognized(&source, &mut results);
        assert_eq!(
            text(&items(&results, "diagnostics")[0], "message"),
            "Not kept from Tableau: internal settings of Tableau (10). Compare the sheets with the original and adjust them in the editor."
        );

        let fields: Vec<_> = (1..=10)
            .map(|at| json!({"field_name": format!("Gone{at}")}))
            .collect();
        let mut model = json!({
            "entities": [{"name": "Sales", "fields": [{"name": "Region"}]}],
            "metrics": [{"name": "Total"}],
        });
        let mut presentation = json!({"pages": [{"visuals": [{"visual_id": "gone", "bindings": fields, "properties": {}}]}]});
        let mut interaction = json!({"pages": []});
        let mut results = json!({});
        detach_unknown_fields(
            &mut model,
            &mut presentation,
            &mut interaction,
            &FieldTitles::default(),
            &mut results,
        );
        assert_eq!(
            text(&items(&results, "diagnostics")[0], "message"),
            "1 visuals or filters use fields that their data source no longer has (Gone1, Gone10, Gone2, Gone3, Gone4, Gone5, Gone6, Gone7 and 2 more)."
        );
    }

    fn materialized(names: &[&str]) -> Datasets {
        names
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    MaterializedDataset {
                        name: (*name).to_owned(),
                        parquet_path: "unused.parquet".into(),
                        schema: Vec::new(),
                        row_count: 1,
                        aliases: BTreeMap::new(),
                        omitted_columns: Vec::new(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn relationship_strategy_requires_a_materialized_join() {
        let source = document(vec![datasource(
            "Sales",
            json!({"federation": {"kind": "join", "join": "left"}}),
        )]);
        assert_eq!(
            tableau_relationship_strategy(&source, &materialized(&[])),
            ""
        );
        assert_eq!(
            tableau_relationship_strategy(&source, &materialized(&["Sales"])),
            "materialized_federation"
        );
    }

    #[test]
    fn only_visuals_without_packaged_data_are_left_unavailable() {
        let visual = |name: &str, source: Option<&str>| json!({"name": name, "query": source.map(|name| json!({"from_datasource": name}))});
        let plan = json!({
            "schema_version": "1.0.0",
            "visuals": [visual("a", Some("Sales")), visual("b", Some("Live")), visual("t", None)],
            "interactions": [{"source": "b", "target": "a"}],
        });
        let (complete, live) = split_live_visuals(&plan, &materialized(&["Sales", "Live"]));
        assert_eq!(*complete, plan);
        assert!(live.is_empty());

        let (executable, live) = split_live_visuals(&plan, &materialized(&["Sales"]));
        assert_eq!(live, ["b"]);
        assert_eq!(
            executable["visuals"],
            json!([visual("a", Some("Sales")), visual("t", None)])
        );
        assert_eq!(executable["interactions"], json!([]));
        let mut results = json!({"visuals": {"a": {"measure:Sales": 1}, "t": {}}});
        mark_live_visuals(&mut results, &live).unwrap();
        assert_eq!(results["visuals"]["a"], json!({"measure:Sales": 1}));
        assert_eq!(results["visuals"]["b"], data_unavailable(EXTERNAL_SOURCE));
        assert_eq!(results["diagnostics"][0]["code"], "EXTERNAL_DATA_REQUIRED");
    }

    #[test]
    fn serving_mode_reports_what_was_really_materialized() {
        let packaged = json!({"packaged_files": ["Data/sales.hyper"]});
        let source = document(vec![
            datasource("Sales", packaged.clone()),
            datasource("Returns", packaged),
            datasource("Parameters", json!({})),
        ]);
        let mode = |names: &[&str]| tableau_serving_mode(&source, &materialized(names));
        assert_eq!(mode(&["Sales", "Returns"]), "extract");
        assert_eq!(mode(&["Sales"]), "partial");
        assert_eq!(mode(&[]), "unavailable");
        assert_eq!(
            serving_metadata(&source, &materialized(&["Sales"])),
            json!({
                "mode": "partial",
                "materialized_datasources": ["Sales"],
                "unavailable_datasources": ["Returns"],
                "cache": "idempotency_result",
            })
        );
        let live = document(vec![datasource("Warehouse", json!({}))]);
        assert_eq!(tableau_serving_mode(&live, &materialized(&[])), "live");
        let mut mixed = source;
        mixed.root.children.extend(live.root.children);
        let mode = |names: &[&str]| tableau_serving_mode(&mixed, &materialized(names));
        assert_eq!(mode(&["Sales", "Returns"]), "mixed");
        assert_eq!(mode(&["Sales"]), "partial");
    }

    #[test]
    fn calculations_with_missing_references_are_removed_with_their_dependents() {
        let mut model: Value = serde_json::from_str(r#"{"parameters":[{"name":"Known"}],"metrics":[{"name":"Kept","expression":{"kind":"agg","name":"sum","children":[{"kind":"parameter_ref","name":"Known"}]}},{"name":"Lost","expression":{"kind":"agg","name":"sum","children":[{"kind":"parameter_ref","name":"Gone"}]}},{"name":"Ratio","expression":{"kind":"measure_ref","name":"Lost"}}],"entities":[{"name":"Sales","fields":[{"name":"Region","expression":null},{"name":"Zone","expression":{"kind":"parameter_ref","name":"Gone"}},{"name":"Zone (group)","expression":{"kind":"lookup_map","name":"Zone","value":{}}}]}]}"#).unwrap();
        let expected: Value = serde_json::from_str(r#"{"parameters":[{"name":"Known"}],"metrics":[{"name":"Kept","expression":{"kind":"agg","name":"sum","children":[{"kind":"parameter_ref","name":"Known"}]}}],"entities":[{"name":"Sales","fields":[{"name":"Region","expression":null}]}]}"#).unwrap();
        drop_orphan_calculations(&mut model);
        assert_eq!(model, expected);
        drop_orphan_calculations(&mut model);
        assert_eq!(model, expected);
    }
}
