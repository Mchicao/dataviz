use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

use dataviz_service_core::ServiceResult;
use serde_json::{Map, Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::archive::{
    decode_layout_bytes, hash_archive, open_bounded_archive, read_archive_json, sanitize_path,
    validate_and_index_members,
};
use crate::custom_visuals::attach_data_roles;
use crate::decoder::decode_pbix_model_sync;
use crate::error::{
    HydrationLimits, MAX_ARCHIVE_EXPANDED_BYTES, MAX_ARCHIVE_FILES, PbixModelError, PbixResult,
};
use crate::pbir::{
    bind_embedded_report, build_tom_model_node, project_legacy_layout, read_embedded_report,
};
use crate::security::{sanitize_json_value, verify_model_scan};
use crate::themes::attach_report_theme;
use crate::types::{
    CredentialScanReport, InvalidMeasureSummary, OmittedColumnSummary, POWER_BI_ORIGIN,
    PbixModelHydration, ProvenanceRecord, SOURCE_AST_SCHEMA_VERSION, SourceAst, SourceNode,
};

pub struct PbixImportOptions {
    pub workspace_root: Option<PathBuf>,
    pub max_archive_files: usize,
    pub max_expanded_bytes: u64,
    pub limits: HydrationLimits,
}

impl Default for PbixImportOptions {
    fn default() -> Self {
        Self {
            workspace_root: None,
            max_archive_files: MAX_ARCHIVE_FILES,
            max_expanded_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            limits: HydrationLimits::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PbixImportOutput {
    pub ast: SourceAst,
    pub scan: CredentialScanReport,
    pub hydration: PbixModelHydration,
}

pub struct TemplateReport {
    pub report: SourceNode,
    pub visual_calculations: Vec<String>,
}

struct ProjectedReport {
    root: SourceNode,
    encoding: &'static str,
    source_label: &'static str,
    scanned: usize,
}

fn project_report<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    layout: Option<usize>,
    has_definition: bool,
    stem: &str,
) -> PbixResult<ProjectedReport> {
    let (mut root, encoding, source_label, scanned, legacy_text) = if let Some(index) = layout {
        if has_definition {
            return Err(PbixModelError::invalid("Ambiguous PBIX report layouts"));
        }
        let raw = read_archive_json(archive, index)?;
        let (text, encoding) = decode_layout_bytes(&raw)?;
        let node = project_legacy_layout(stem, &text)?;
        (node, encoding, "Report/Layout", 1, Some(text))
    } else {
        let (node, count) = read_embedded_report(archive, stem)?;
        (node, "utf-8", "Report/definition", count, None)
    };
    attach_data_roles(archive, &mut root);
    attach_report_theme(archive, &mut root, legacy_text.as_deref());
    Ok(ProjectedReport {
        root,
        encoding,
        source_label,
        scanned,
    })
}

pub fn import_template_report_sync(
    path: &Path,
    options: &PbixImportOptions,
    model: Option<&SourceNode>,
) -> PbixResult<Option<TemplateReport>> {
    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    read_report(&mut file, "PBIT", stem, options, model)
}

pub fn import_project_report_sync(
    folder: &Path,
    options: &PbixImportOptions,
    model: Option<&SourceNode>,
) -> PbixResult<Option<TemplateReport>> {
    let stem = folder
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("report");
    let mut package = Cursor::new(package_report(folder, options)?);
    read_report(&mut package, "PBIP", stem, options, model)
}

fn package_report(folder: &Path, options: &PbixImportOptions) -> PbixResult<Vec<u8>> {
    let unreadable = |_| PbixModelError::invalid("IOError");
    let mut package = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut remaining = options.max_expanded_bytes.min(MAX_ARCHIVE_EXPANDED_BYTES);
    let mut add = |path: &Path, member: String| -> PbixResult<()> {
        let size = std::fs::metadata(path).map_err(unreadable)?.len();
        remaining = remaining
            .checked_sub(size)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;
        let content = std::fs::read(path).map_err(unreadable)?;
        package
            .start_file(member, stored)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        package.write_all(&content).map_err(unreadable)
    };
    let mut pending = Vec::new();
    for part in ["definition", "StaticResources", "CustomVisuals"] {
        let path = folder.join(part);
        if path.is_dir() {
            pending.push((path, format!("Report/{part}")));
        }
    }
    let layout = folder.join("report.json");
    if !folder.join("definition").is_dir() && layout.is_file() {
        add(&layout, "Report/Layout".to_owned())?;
    }
    while let Some((directory, member)) = pending.pop() {
        for entry in std::fs::read_dir(directory).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let kind = entry.file_type().map_err(unreadable)?;
            let member = format!("{member}/{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                pending.push((entry.path(), member));
            } else if kind.is_file() && member.to_ascii_lowercase().ends_with(".json") {
                add(&entry.path(), member)?;
            }
        }
    }
    package
        .finish()
        .map(Cursor::into_inner)
        .map_err(|_| PbixModelError::invalid("BadZipFile"))
}

fn read_report<R: Read + Seek>(
    stream: &mut R,
    label: &str,
    stem: &str,
    options: &PbixImportOptions,
    model: Option<&SourceNode>,
) -> PbixResult<Option<TemplateReport>> {
    let mut archive = open_bounded_archive(
        stream,
        label,
        options.max_archive_files,
        options.max_expanded_bytes,
    )?;
    let (layout, _, has_definition, _) = validate_and_index_members(&mut archive, true)?;
    if layout.is_none() && !has_definition {
        return Ok(None);
    }
    let projected = project_report(&mut archive, layout, has_definition, stem)?;
    let mut bound = bind_embedded_report(projected.root, model)?;
    let report = bound
        .root
        .children
        .pop()
        .ok_or_else(|| PbixModelError::invalid("Missing projected report layout"))?;
    Ok(Some(TemplateReport {
        report,
        visual_calculations: bound.visual_calculations,
    }))
}

pub fn import_pbix_report_layout_sync(
    path: &Path,
    options: &PbixImportOptions,
    allow_pending_model_verification: bool,
) -> PbixResult<(SourceAst, CredentialScanReport)> {
    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");

    let (projected, total_files, model_present) = {
        let mut archive = open_bounded_archive(
            &mut file,
            "PBIX",
            options.max_archive_files,
            options.max_expanded_bytes,
        )?;
        let (layout, model_present, has_definition, total_files) =
            validate_and_index_members(&mut archive, false)?;
        let projected = project_report(&mut archive, layout, has_definition, stem)?;
        (projected, total_files, model_present)
    };
    let digest = hash_archive(&mut file)?;

    let projected_value =
        serde_json::to_value(&projected.root).map_err(|_| PbixModelError::invalid("ValueError"))?;
    let (safe_value, mut report) = sanitize_json_value(&projected_value, projected.source_label)?;
    let safe_root: SourceNode =
        serde_json::from_value(safe_value).map_err(|_| PbixModelError::invalid("ValueError"))?;

    if safe_root.children.len() != 1
        || !matches!(
            safe_root.children[0].origin_tag.as_str(),
            "report_layout" | "report"
        )
    {
        return Err(PbixModelError::invalid("Missing projected report layout"));
    }
    let pages: Vec<&SourceNode> = safe_root.children[0]
        .children
        .iter()
        .filter(|n| n.kind == "page")
        .collect();
    let page_ids: BTreeSet<&str> = pages
        .iter()
        .filter_map(|p| p.attributes.get("page_id").and_then(Value::as_str))
        .collect();
    if pages.is_empty() || page_ids.len() != pages.len() {
        return Err(PbixModelError::invalid("Missing or ambiguous PBIX pages"));
    }
    let visuals: usize = pages
        .iter()
        .map(|p| p.children.iter().filter(|c| c.kind == "visual").count())
        .sum();
    if visuals == 0 && !(allow_pending_model_verification && model_present) {
        return Err(PbixModelError::invalid(
            "Empty PBIX report layout requires a verified embedded model",
        ));
    }

    let mut metadata = Map::new();
    metadata.insert(
        "source_name".to_owned(),
        Value::String(safe_root.name.clone()),
    );
    metadata.insert("format".to_owned(), Value::String("pbix".to_owned()));
    metadata.insert("mode".to_owned(), Value::String("layout_only".to_owned()));
    metadata.insert(
        "data_model_member_present".to_owned(),
        Value::Bool(model_present),
    );
    metadata.insert(
        "layout".to_owned(),
        json!({
            "encoding": projected.encoding,
            "pages": pages.len(),
            "visuals": visuals,
        }),
    );

    report.scanned_files = projected.scanned;
    report.skipped_files = total_files.saturating_sub(projected.scanned);
    let ast = SourceAst {
        schema_version: SOURCE_AST_SCHEMA_VERSION.to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        root: safe_root,
        provenance: ProvenanceRecord::power_bi(
            sanitize_path(path, options.workspace_root.as_deref()),
            digest,
        ),
        metadata,
    };
    Ok((ast, report))
}

fn note_visual_calculations(metadata: &mut Map<String, Value>, names: Vec<String>) {
    if !names.is_empty() {
        metadata.insert("visual_calculations".to_owned(), names.into());
    }
}

pub fn import_pbix_with_security_sync(
    path: &Path,
    options: &PbixImportOptions,
    staging_dir: Option<&Path>,
) -> PbixResult<PbixImportOutput> {
    if !path.is_file()
        || !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pbix"))
    {
        return Err(PbixModelError::invalid("invalid_path"));
    }
    let (mut ast, mut report) = import_pbix_report_layout_sync(path, options, true)?;
    let model_present = ast
        .metadata
        .get("data_model_member_present")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !model_present {
        let bound = bind_embedded_report(ast.root, None)?;
        ast.root = bound.root;
        note_visual_calculations(&mut ast.metadata, bound.visual_calculations);
        return Ok(PbixImportOutput {
            ast,
            scan: report,
            hydration: PbixModelHydration::empty(),
        });
    }

    let decoded = decode_pbix_model_sync(path, &options.limits, staging_dir)?;
    let (mut safe_model, scan) = verify_model_scan(&decoded.model, &decoded.hydration.model_scan)?;
    let mut invalid_measures = Vec::new();
    let mut omitted_columns = Vec::new();
    let calculation_groups = safe_model
        .as_object_mut()
        .and_then(|model| model.shift_remove("calculationGroups"));
    if let Some(tables) = safe_model.get_mut("tables").and_then(Value::as_array_mut) {
        for table in tables {
            let tname = table
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if let Some(measures) = table.get("measures").and_then(Value::as_array) {
                for m in measures {
                    if let (Some(mname), Some(reason)) = (
                        m.get("name").and_then(Value::as_str),
                        m.get("invalidReason").and_then(Value::as_str),
                    ) {
                        invalid_measures.push(InvalidMeasureSummary {
                            table: tname.clone(),
                            name: mname.to_owned(),
                            reason: reason.to_owned(),
                        });
                    }
                }
            }
            if let Some(Value::Array(omitted)) = table
                .as_object_mut()
                .and_then(|table| table.shift_remove("omittedColumns"))
            {
                for column in omitted {
                    if let (Some(name), Some(data_type)) = (
                        column.get("name").and_then(Value::as_str),
                        column.get("dataType").and_then(Value::as_str),
                    ) {
                        omitted_columns.push(OmittedColumnSummary {
                            table: tname.clone(),
                            name: name.to_owned(),
                            data_type: data_type.to_owned(),
                        });
                    }
                }
            }
            let Some(dataset) = decoded.hydration.datasets.get(&tname) else {
                continue;
            };
            if let Some(cols) = table.get_mut("columns").and_then(Value::as_array_mut) {
                for col in cols {
                    let is_dt = col.get("dataType").and_then(Value::as_str) == Some("dateTime");
                    if is_dt
                        && let Some(cname) = col.get("name").and_then(Value::as_str)
                        && dataset.whole_day_columns.contains(cname)
                        && let Some(obj) = col.as_object_mut()
                    {
                        obj.insert("snapshotWholeDays".to_owned(), Value::Bool(true));
                    }
                }
            }
        }
    }

    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    let model_node = build_tom_model_node(stem, safe_model)?;
    let bound = bind_embedded_report(ast.root, Some(&model_node))?;
    note_visual_calculations(&mut ast.metadata, bound.visual_calculations);
    let mut bound = bound.root;
    bound.children.push(model_node);
    bound
        .attributes
        .insert("mode".to_owned(), Value::String("vertipaq".to_owned()));
    ast.root = bound;
    ast.metadata
        .insert("mode".to_owned(), Value::String("vertipaq".to_owned()));
    if let Some(groups) = calculation_groups {
        ast.metadata.insert("calculation_groups".to_owned(), groups);
    }
    if !invalid_measures.is_empty() {
        let val = serde_json::to_value(invalid_measures)
            .map_err(|_| PbixModelError::invalid("ValueError"))?;
        ast.metadata.insert("invalid_measures".to_owned(), val);
    }
    if !omitted_columns.is_empty() {
        let val = serde_json::to_value(omitted_columns)
            .map_err(|_| PbixModelError::invalid("ValueError"))?;
        ast.metadata.insert("omitted_columns".to_owned(), val);
    }

    let mut seen_findings = HashSet::new();
    let mut combined_findings = Vec::new();
    for f in report.findings.into_iter().chain(scan.findings) {
        if seen_findings.insert(f.clone()) {
            combined_findings.push(f);
        }
    }
    report = CredentialScanReport {
        findings: combined_findings,
        scanned_files: report.scanned_files + 1,
        redactions: report.redactions + scan.redactions,
        skipped_files: report.skipped_files.saturating_sub(1),
    };

    Ok(PbixImportOutput {
        ast,
        scan: report,
        hydration: decoded.hydration,
    })
}

pub async fn import_pbix_with_security(
    path: PathBuf,
    options: PbixImportOptions,
    staging_dir: Option<PathBuf>,
) -> ServiceResult<PbixImportOutput> {
    tokio::task::spawn_blocking(move || {
        import_pbix_with_security_sync(&path, &options, staging_dir.as_deref())
    })
    .await
    .map_err(dataviz_service_core::ServiceError::internal)?
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = "Report/CustomVisuals/gantt1/resources/gantt1.pbiviz.json";
    const BASE_THEME: &str = "Report/StaticResources/SharedResources/BaseThemes/T.json";
    const BUILT_IN_THEME: &str = "Report/StaticResources/SharedResources/BuiltInThemes/T.json";
    const PAGES: &str = "Report/definition/pages/pages.json";

    fn package(path: &Path, members: &[(&str, String)]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, body) in members {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn template(
        members: &[(&str, String)],
        options: &PbixImportOptions,
        model: Option<&SourceNode>,
    ) -> PbixResult<Option<TemplateReport>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.pbit");
        package(&path, members);
        import_template_report_sync(&path, options, model)
    }

    fn config() -> Value {
        json!({"themeCollection": {"baseTheme": {"name": "T", "type": 2}}})
    }

    fn legacy_members() -> Vec<(&'static str, String)> {
        let visual = json!({"name": "v1", "singleVisual": {"visualType": "gantt1"}});
        let layout = json!({"config": config().to_string(), "sections": [{
            "name": "p1", "displayName": "First",
            "visualContainers": [{"x": 1, "config": visual.to_string()}],
        }]});
        vec![("Report/Layout", layout.to_string())]
    }

    fn embedded_members() -> Vec<(&'static str, String)> {
        let total = json!({"field": {"Measure": {
            "Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"}}});
        let visual = json!({"name": "v1", "position": {"x": 1}, "visual": {
            "visualType": "gantt1",
            "query": {"queryState": {"task": {"projections": [total]}}},
        }});
        vec![
            (
                "Report/definition/pages/p1/page.json",
                json!({"name": "p1", "displayName": "First"}).to_string(),
            ),
            (
                "Report/definition/pages/p1/visuals/v1/visual.json",
                visual.to_string(),
            ),
            ("Report/definition/report.json", config().to_string()),
            (PAGES, json!({"pageOrder": ["p1"]}).to_string()),
        ]
    }

    fn page(report: &SourceNode) -> &SourceNode {
        report
            .children
            .iter()
            .find(|node| node.kind == "page")
            .unwrap()
    }

    #[test]
    fn a_template_report_is_read_as_the_same_report_in_a_pbix() {
        for mut members in [legacy_members(), embedded_members()] {
            let roles = json!([{"name": "task", "kind": "Grouping"}]);
            let hidden = json!([{"show": false}]);
            members.extend([
                (
                    MANIFEST,
                    json!({"capabilities": {"dataRoles": roles}}).to_string(),
                ),
                (BASE_THEME, "{".to_owned()),
                (
                    BUILT_IN_THEME,
                    json!({"visualStyles": {"actionButton": {"*": {"background": hidden}}}})
                        .to_string(),
                ),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("sample.pbix");
            package(&path, &members);
            let pbix = import_pbix_with_security_sync(&path, &Default::default(), None).unwrap();
            members.push(("DataModelSchema", "{}".to_owned()));
            let found = template(&members, &Default::default(), None)
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::to_value(&found.report).unwrap(),
                serde_json::to_value(&pbix.ast.root.children[0]).unwrap()
            );
            let page = page(&found.report);
            assert_eq!(page.name, "First");
            assert_eq!(
                page.children[0].raw_payload.as_ref().unwrap()["dataRoles"],
                roles
            );
            let theme = &found.report.raw_payload.as_ref().unwrap()["pbix_theme"];
            assert_eq!(theme["visual_backgrounds"]["actionButton"]["show"], false);
        }
    }

    #[test]
    fn a_template_binds_its_new_format_visuals_to_its_own_model() {
        let bound = |measure: &str| {
            let model = json!({"tables": [{
                "name": "Sales", "measures": [{"name": measure, "expression": "1"}],
            }]});
            let model = build_tom_model_node("sample", model).unwrap();
            let found = template(&embedded_members(), &Default::default(), Some(&model))
                .unwrap()
                .unwrap();
            page(&found.report).children[0].raw_payload.clone().unwrap()
        };
        assert_eq!(
            bound("Total")["config"]["singleVisual"]["projections"],
            json!({"task": [{"queryRef": "'Sales'[Total]"}]})
        );
        assert_eq!(bound("Other")["pbix_bindings"], json!([]));
    }

    #[test]
    fn a_template_is_empty_only_when_it_has_no_report() {
        let read = |members: &[(&str, String)]| template(members, &Default::default(), None);
        let schema = [("DataModelSchema", "{}".to_owned())];
        assert!(read(&schema).unwrap().is_none());

        let mut empty = embedded_members();
        empty.retain(|(name, _)| !name.contains("/pages/"));
        let mut ambiguous = embedded_members();
        ambiguous.extend(legacy_members());
        for members in [
            empty,
            ambiguous,
            vec![("Report/Layout", "{".to_owned())],
            vec![("Report/Layout", r#"{"sections":[]}"#.to_owned())],
        ] {
            let error = read(&members).err().unwrap();
            assert_eq!(error.code.as_code(), "invalid");
        }

        for options in [
            PbixImportOptions {
                max_archive_files: 3,
                ..Default::default()
            },
            PbixImportOptions {
                max_expanded_bytes: 10,
                ..Default::default()
            },
        ] {
            let error = template(&embedded_members(), &options, None).err().unwrap();
            assert_eq!(error.code.as_code(), "budget");
        }
    }
}
