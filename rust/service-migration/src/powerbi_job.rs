use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{Job, ServiceError, ServiceResult, SharedObjects};
use serde_json::{Map, Value, json};

use crate::archive::{ArchiveLimits, ArchiveReader};
use crate::blocking::run_blocking;
use crate::connections;
use crate::dataset::Datasets;
use crate::errors::{JobFailure, embedded_m_decoder_failed, source_security_policy_unsupported};
use crate::ir_compiler::{compile_powerbi_ast, items, text};
use crate::notices;
use crate::ports::{
    DaxLowering, HydrationFailure, HydrationLimits, LocalQueryExecutor, PbixImporter,
    PowerBiDatasetHydrator, PowerBiHydration, PowerBiImport, PowerBiProjectReader,
    PowerBiRenderPlanCompiler, PowerBiSourceDiagnosis, RuntimeResultsMaterializer,
};
use crate::powerbi_import::{PowerBiImporter, pbix_failure};
use crate::powerbi_runtime::{
    hydrated_runtime, layout_only_runtime, powerbi_serving, unmaterialized_runtime,
};
use crate::pyjson::{ASCII_JSON, CONTRACT_JSON, sorted_json};
use crate::security;
use crate::source_ast::SourceAst;
use crate::staging::{
    download_source, input_text, powerbi_suffix, stage_artifacts, temporary_directory,
    validate_migration_source,
};
use crate::worker::{
    CheckpointWriter, JobCompletion, JobHandler, VersionJobCompletion, VersionMaterialization,
};

const REPLACED_SECURITY_NOTE: &str = "source security role ";
const MAX_SHOWN_TITLE: usize = 60;
const NO_PAGES: &str =
    "The Power BI file has no report pages that can be read. Only its data model was imported.";

#[derive(Clone)]
pub struct PowerBiDependencies {
    pub archives: Arc<dyn ArchiveReader>,
    pub projects: Arc<dyn PowerBiProjectReader>,
    pub diagnosis: Arc<dyn PowerBiSourceDiagnosis>,
    pub pbix: Arc<dyn PbixImporter>,
    pub dax: Arc<dyn DaxLowering>,
    pub compiler: Arc<dyn PowerBiRenderPlanCompiler>,
    pub hydrator: Arc<dyn PowerBiDatasetHydrator>,
    pub runtime: Arc<dyn RuntimeResultsMaterializer>,
    pub queries: Arc<dyn LocalQueryExecutor>,
}

#[derive(Debug, Clone, Copy)]
pub struct PowerBiLimits {
    pub max_source_bytes: u64,
    pub max_archive_files: u64,
    pub max_expanded_bytes: u64,
    pub hydration: HydrationLimits,
}

impl Default for PowerBiLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 1024 * 1024 * 1024,
            max_archive_files: 20_000,
            max_expanded_bytes: 2 * 1024 * 1024 * 1024,
            hydration: HydrationLimits::default(),
        }
    }
}

pub struct PowerBiMigrationHandler {
    objects: SharedObjects,
    dependencies: PowerBiDependencies,
    limits: PowerBiLimits,
}

impl PowerBiMigrationHandler {
    pub fn new(
        objects: SharedObjects,
        dependencies: PowerBiDependencies,
        limits: PowerBiLimits,
    ) -> ServiceResult<Self> {
        if limits.max_source_bytes == 0
            || limits.max_archive_files == 0
            || limits.max_expanded_bytes == 0
        {
            return Err(ServiceError::bad_request(
                "Power BI migration limits must be positive",
            ));
        }
        Ok(Self {
            objects,
            dependencies,
            limits,
        })
    }

    async fn import_source(
        &self,
        source: &Path,
        suffix: &str,
        workspace: &Path,
        output_dir: &Path,
    ) -> ServiceResult<(PowerBiImport, Option<PathBuf>)> {
        let archive = ArchiveLimits {
            max_files: self.limits.max_archive_files,
            max_expanded_bytes: self.limits.max_expanded_bytes,
        };
        if suffix == ".pbix" {
            return self
                .dependencies
                .pbix
                .import_pbix_with_security(
                    source,
                    workspace,
                    archive,
                    &self.limits.hydration,
                    output_dir,
                )
                .await
                .map(|import| (import, None))
                .map_err(pbix_failure);
        }
        let importer = PowerBiImporter {
            archives: Arc::clone(&self.dependencies.archives),
            pbix: Arc::clone(&self.dependencies.pbix),
            projects: Arc::clone(&self.dependencies.projects),
            diagnosis: Arc::clone(&self.dependencies.diagnosis),
            limits: archive,
        };
        let (source, suffix, workspace) =
            (source.to_owned(), suffix.to_owned(), workspace.to_owned());
        run_blocking(move || importer.import_source(&source, &suffix, &workspace)).await
    }

    async fn hydrate(
        &self,
        source_ast: &SourceAst,
        model_cache: Option<&Path>,
        output_dir: &Path,
    ) -> ServiceResult<PowerBiHydration> {
        let failed = |failure| match failure {
            HydrationFailure::DecoderUnavailable => embedded_m_decoder_failed(),
            HydrationFailure::Service(error) => error,
        };
        let limits = &self.limits.hydration;
        let hydration = self
            .dependencies
            .hydrator
            .hydrate_powerbi_datasets(source_ast, limits, output_dir)
            .await
            .map_err(failed)?;
        self.dependencies
            .hydrator
            .hydrate_pbip_model_cache(source_ast, model_cache, hydration, limits, output_dir)
            .await
            .map_err(failed)
    }
}

pub fn use_stored_calculations(source_ast: &mut SourceAst, datasets: &Datasets) {
    let mut pending = vec![&mut source_ast.root];
    while let Some(node) = pending.pop() {
        let stored = datasets
            .get(&node.name)
            .filter(|_| node.origin_tag == "table");
        if let Some(dataset) = stored {
            let calculated_table = node.children.iter().any(|child| {
                child.origin_tag == "partition"
                    && child.attribute("source_kind").and_then(Value::as_str) == Some("calculated")
            }) || node
                .raw_payload
                .as_ref()
                .and_then(|payload| payload.get("partitions"))
                .and_then(Value::as_array)
                .is_some_and(
                    |parts| matches!(parts.as_slice(),[p] if p["source"]["type"]=="calculated"),
                );
            for column in &mut node.children {
                let derived = column.origin_tag == "calculated_column";
                if !(derived || calculated_table && column.origin_tag == "column")
                    || !dataset.schema.iter().any(|field| field.name == column.name)
                {
                    continue;
                }
                column
                    .attributes
                    .insert("source_column".into(), column.name.clone().into());
                if derived {
                    column.kind = "field".into();
                    column.origin_tag = "column".into();
                    column
                        .attributes
                        .insert("materialized_calculation".into(), true.into());
                }
            }
        }
        pending.extend(&mut node.children);
    }
}

fn visual_places(presentation: &Value) -> HashMap<&str, String> {
    let mut places = HashMap::new();
    for page in items(presentation, "pages") {
        let page_name = match text(page, "display_name") {
            "" => text(page, "name"),
            name => name,
        };
        for visual in items(page, "visuals") {
            let title = match text(visual, "title") {
                "" => text(&visual["properties"], "pbir_visual_type"),
                title => title,
            };
            let first_line = title.lines().next().unwrap_or_default();
            let mut shown: String = first_line.chars().take(MAX_SHOWN_TITLE).collect();
            if shown.len() < title.len() {
                shown.push('…');
            }
            let place = format!("{page_name} · {shown}");
            places.insert(text(visual, "visual_id"), place);
        }
    }
    places
}

fn located(note: &str, places: &HashMap<&str, String>) -> String {
    note.split_once(": ")
        .and_then(|(id, rest)| Some(format!("{}: {rest}", places.get(id)?)))
        .unwrap_or_else(|| note.to_owned())
}

fn left_out_notes(source_ast: &SourceAst) -> Vec<String> {
    let note = |key: &str, what: &str, effect: &str| {
        let names: Vec<&str> = source_ast
            .metadata
            .get(key)?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        (!names.is_empty()).then(|| {
            format!(
                "Not migrated from Power BI: {what} ({}). {effect}",
                notices::listed(&names)
            )
        })
    };
    let has_pages = source_ast
        .root
        .walk()
        .into_iter()
        .any(|node| node.kind == "page");
    [
        (!has_pages).then(|| NO_PAGES.to_owned()),
        note(
            "calculation_groups",
            "calculation groups",
            "Measures that apply one of their items are converted when the item can be written into them; the others are unavailable. Slicers or filters on them do not change the other visuals.",
        ),
        note(
            "visual_calculations",
            "visual calculations",
            "Their visuals show the other fields.",
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn with_page_titles(mut plan: Value, presentation: &Value) -> ServiceResult<Value> {
    let titles: Map<String, Value> = items(presentation, "pages")
        .iter()
        .map(|page| {
            let title = match text(page, "display_name") {
                "" => text(page, "name"),
                title => title,
            };
            (text(page, "page_id").to_owned(), title.into())
        })
        .collect();
    let metadata = plan
        .as_object_mut()
        .map(|plan| plan.entry("metadata").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ServiceError::internal("render plan metadata must be an object"))?;
    metadata.insert("origin".into(), "power_bi".into());
    metadata.insert("page_titles".into(), titles.into());
    Ok(plan)
}

#[async_trait]
impl JobHandler for PowerBiMigrationHandler {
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
        let suffix = powerbi_suffix(&source_name)?;
        let workspace = temporary_directory("dataviz-job-")?;
        let dataset_files = Arc::new(temporary_directory("dataviz-datasets-")?);
        let source_path = workspace.path().join(format!("source{suffix}"));
        download_source(
            &self.objects,
            source_key,
            &source_path,
            self.limits.max_source_bytes,
        )
        .await?;
        let (import, model_cache) = self
            .import_source(
                &source_path,
                &suffix,
                workspace.path(),
                dataset_files.path(),
            )
            .await?;
        let PowerBiImport {
            mut source_ast,
            credential_report,
            hydration,
        } = import;
        source_ast.name_after(&source_name);
        let layout_only = source_ast
            .metadata
            .get("mode")
            .is_some_and(|mode| mode == "layout_only");
        checkpoint.checkpoint(json!({"step": "source_ast"})).await?;

        let hydration = match hydration {
            None if !layout_only => {
                let hydration = self
                    .hydrate(&source_ast, model_cache.as_deref(), dataset_files.path())
                    .await?;
                use_stored_calculations(&mut source_ast, &hydration.datasets);
                Some(hydration)
            }
            hydration => hydration,
        };

        let dax = Arc::clone(&self.dependencies.dax);
        let archives = Arc::clone(&self.dependencies.archives);
        let (source_ast, model, notes, images) = run_blocking(move || {
            let images = crate::images::resolve(&mut source_ast, archives.as_ref(), &source_path);
            let (model, notes) = compile_powerbi_ast(&source_ast, dax.as_ref())?;
            Ok((source_ast, model, notes, images))
        })
        .await?;
        let mut compilation = self
            .dependencies
            .compiler
            .compile_native(&source_ast, model, notes)
            .await?;
        checkpoint.checkpoint(json!({"step": "neutral_ir"})).await?;
        let security_plan = security::powerbi::plan(&source_ast, &compilation.semantic_model);
        if source_ast.has_untranslated_security() && security_plan.is_empty() && !layout_only {
            return Err(source_security_policy_unsupported().into());
        }

        let (mut render_plan, mut runtime_results, serving, datasets) = if layout_only {
            let (results, serving) = layout_only_runtime(&compilation.render_plan)?;
            (
                compilation.render_plan.clone(),
                results,
                serving,
                Datasets::new(),
            )
        } else {
            let hydration = hydration.unwrap_or_default();
            let (plan, results) = if hydration.datasets.is_empty() {
                let decoder_missing = hydration
                    .sources
                    .iter()
                    .any(|(_, status)| status.reason.as_deref() == Some("decoder_not_configured"));
                let results = unmaterialized_runtime(
                    &compilation.render_plan,
                    &compilation.semantic_model,
                    decoder_missing,
                );
                (compilation.render_plan.clone(), results)
            } else {
                hydrated_runtime(
                    &compilation,
                    &hydration,
                    self.dependencies.runtime.as_ref(),
                    Arc::clone(&self.dependencies.queries),
                )
                .await?
            };
            let serving = powerbi_serving(&hydration, &results, suffix == ".pbix");
            (plan, results, serving, hydration.datasets)
        };
        let secured = security::apply(security_plan, &mut compilation.semantic_model)?;
        if secured.is_active() {
            security::withhold_results(&mut runtime_results)?;
        }
        security::report(&mut runtime_results, &secured.diagnostics)?;
        let sources = connections::powerbi::sources(&source_ast, &compilation.semantic_model);
        if suffix == ".pbix" {
            render_plan = with_page_titles(render_plan, &compilation.presentation_ir)?;
        }
        checkpoint
            .checkpoint(json!({"step": "runtime_results"}))
            .await?;

        let left_out = left_out_notes(&source_ast);
        let places = visual_places(&compilation.presentation_ir);
        let diagnostics: Vec<Value> = left_out
            .iter()
            .chain(&compilation.notes)
            .filter(|note| !note.starts_with(REPLACED_SECURITY_NOTE))
            .map(|note| {
                let message = located(note, &places);
                json!({"code": "POWER_BI_IMPORT_NOTE", "severity": "warning", "message": message})
            })
            .chain(items(&runtime_results, "diagnostics").iter().cloned())
            .collect();
        let diagnostic_count = diagnostics.len();
        let warnings = notices::lasting(&diagnostics);
        let credential_scan = credential_report.to_value();
        let neutral = [
            ("source_ast.json", source_ast.to_json()?),
            (
                "semantic_model.json",
                sorted_json(&compilation.semantic_model, CONTRACT_JSON)?,
            ),
            (
                "presentation_ir.json",
                sorted_json(&compilation.presentation_ir, CONTRACT_JSON)?,
            ),
            (
                "interaction_ir.json",
                sorted_json(&compilation.interaction_ir, CONTRACT_JSON)?,
            ),
            ("render_plan.json", sorted_json(&render_plan, ASCII_JSON)?),
            (
                "runtime_results.json",
                sorted_json(&runtime_results, ASCII_JSON)?,
            ),
            (
                "migration_diagnostics.json",
                sorted_json(&Value::Array(diagnostics), ASCII_JSON)?,
            ),
            (
                "security_scan.json",
                sorted_json(&credential_scan, ASCII_JSON)?,
            ),
        ];
        let files: Vec<(String, &[u8])> = neutral
            .iter()
            .map(|(name, content)| (format!("neutral/{name}"), content.as_bytes()))
            .collect();
        let keys = stage_artifacts(&self.objects, job, &files).await?;
        checkpoint
            .checkpoint(json!({"step": "staged", "artifact_count": keys.len()}))
            .await?;

        let materialized = serving["mode"] == "extract";
        let export_status = if materialized {
            "not_generated"
        } else if layout_only {
            "not_generated_layout_only"
        } else if serving["mode"] == "partial"
            && serving["unavailable_datasources"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            "not_generated_unsupported"
        } else {
            "not_generated_external_data"
        };
        Ok(JobCompletion::Version(Box::new(VersionJobCompletion {
            images: crate::images::referenced(images, &compilation.presentation_ir),
            result: json!({
                "artifact_keys": keys,
                "runtime_materialized": materialized,
                "serving": serving,
                "diagnostic_count": diagnostic_count,
                "export_status": export_status,
                "security": secured.summary(),
                "sources": connections::summary(&sources),
                "warnings": warnings,
                "cache": {"kind": "idempotency_result", "resumed": resume.is_some()},
                "credential_scan": credential_scan,
            }),
            materialization: VersionMaterialization {
                render_plan,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{DatasetColumn, MaterializedDataset};
    use crate::source_ast::SourceNode;

    #[test]
    fn a_calculated_column_with_stored_values_is_read_like_any_other() {
        let mut table = SourceNode::power_bi("t".into(), "datasource", "table", "Sales");
        for name in ["Band", "Lost"] {
            table.children.push(SourceNode::power_bi(
                name.into(),
                "calculation",
                "calculated_column",
                name,
            ));
        }
        let mut document = SourceAst {
            origin_kind: crate::source_ast::POWER_BI.into(),
            root: table,
            provenance: None,
            metadata: Map::new(),
        };
        let dataset = MaterializedDataset {
            name: "Sales".into(),
            parquet_path: "rows.parquet".into(),
            schema: vec![DatasetColumn {
                name: "Band".into(),
                data_type: "string".into(),
                nullable: true,
            }],
            row_count: 1,
            aliases: Default::default(),
            omitted_columns: Vec::new(),
        };
        use_stored_calculations(&mut document, &[("Sales".to_owned(), dataset)].into());
        let tags: Vec<_> = document
            .root
            .children
            .iter()
            .map(|column| (column.kind.as_str(), column.origin_tag.as_str()))
            .collect();
        assert_eq!(
            tags,
            [("field", "column"), ("calculation", "calculated_column")]
        );
    }

    #[test]
    fn calculations_that_were_left_out_are_named() {
        let mut document = SourceAst::from_value(json!({
            "schema_version": "2.0.0",
            "origin_kind": "power_bi",
            "root": {
                "node_id": "n", "kind": "document", "origin_kind": "power_bi",
                "origin_tag": "pbix", "name": "r", "attributes": {}, "children": [{
                    "node_id": "p", "kind": "page", "origin_kind": "power_bi",
                    "origin_tag": "page", "name": "p", "attributes": {}, "children": [],
                }],
            },
            "metadata": {},
        }))
        .unwrap();
        assert!(left_out_notes(&document).is_empty());
        document
            .metadata
            .insert("calculation_groups".into(), json!(["Time"]));
        document
            .metadata
            .insert("visual_calculations".into(), json!(["Moving average"]));
        assert_eq!(
            left_out_notes(&document),
            [
                "Not migrated from Power BI: calculation groups (Time). Measures that apply one of their items are converted when the item can be written into them; the others are unavailable. Slicers or filters on them do not change the other visuals.",
                "Not migrated from Power BI: visual calculations (Moving average). Their visuals show the other fields.",
            ]
        );
        document.metadata.clear();
        document.root.children.clear();
        assert_eq!(left_out_notes(&document), [NO_PAGES]);
    }

    #[test]
    fn notes_name_the_page_and_the_visual() {
        let presentation = json!({"pages": [
            {"page_id": "p1", "name": "p1", "display_name": "Overview", "visuals": [
                {"visual_id": "p1::a", "title": "Sales"},
                {"visual_id": "p1::b", "title": "", "properties": {"pbir_visual_type": "pivotTable"}},
                {"visual_id": "p1::c", "title": "Rates\nAll of them"},
                {"visual_id": "p1::d", "title": "é".repeat(61)},
            ]},
        ]});
        let long = format!("Overview · {}…: lost", "é".repeat(60));
        let places = visual_places(&presentation);
        for (note, shown) in [
            ("p1::a: lost: here", "Overview · Sales: lost: here"),
            ("p1::b: lost", "Overview · pivotTable: lost"),
            ("p1::c: lost", "Overview · Rates…: lost"),
            ("p1::d: lost", &long),
            ("measure 'X': lost", "measure 'X': lost"),
            ("p1::a", "p1::a"),
        ] {
            assert_eq!(located(note, &places), shown);
        }
    }

    #[test]
    fn page_titles_extend_the_plan_metadata() {
        let presentation = json!({"pages": [
            {"page_id": "p1", "name": "one", "display_name": "First"},
            {"page_id": "p2", "name": "two", "display_name": ""}
        ]});
        let plan = with_page_titles(json!({"metadata": {"kept": 1}}), &presentation).unwrap();
        assert_eq!(
            plan,
            json!({"metadata": {
                "kept": 1,
                "origin": "power_bi",
                "page_titles": {"p1": "First", "p2": "two"}
            }})
        );
    }
}
