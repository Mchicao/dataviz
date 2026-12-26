use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use dataviz_service_core::ServiceResult;
use serde_json::{Map, Value, json};

use crate::archive::{
    decode_layout_bytes, hash_archive, open_bounded_archive, parse_json_text, read_archive_json,
    sanitize_layout, sanitize_path, validate_and_index_members,
};
use crate::custom_visuals::attach_data_roles;
use crate::decoder::decode_pbix_model_sync;
use crate::error::{
    HydrationLimits, MAX_ARCHIVE_EXPANDED_BYTES, MAX_ARCHIVE_FILES, PbixModelError, PbixResult,
};
use crate::pbir::{
    bind_embedded_report, build_partial_ast, build_tom_model_node, project_legacy_layout,
    read_embedded_report,
};
use crate::security::{sanitize_json_value, sanitize_text, verify_model_scan};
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

pub fn import_pbix_report_layout_sync(
    path: &Path,
    options: &PbixImportOptions,
    allow_pending_model_verification: bool,
) -> PbixResult<(SourceAst, CredentialScanReport)> {
    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");

    let (root, encoding, source_label, scanned, skipped, model_present) = {
        let mut archive = open_bounded_archive(
            &mut file,
            "PBIX",
            options.max_archive_files,
            options.max_expanded_bytes,
        )?;
        let (layout_idx, model_present, has_definition, total_files) =
            validate_and_index_members(&mut archive, true)?;
        let (mut projected, encoding, source_label, scanned) = if let Some(idx) = layout_idx {
            if has_definition {
                return Err(PbixModelError::invalid("Ambiguous PBIX report layouts"));
            }
            let raw = read_archive_json(&mut archive, idx)?;
            let (text, enc) = decode_layout_bytes(&raw)?;
            let node = project_legacy_layout(stem, &text)?;
            (node, enc, "Report/Layout", 1usize)
        } else {
            let (node, count) = read_embedded_report(&mut archive, stem)?;
            (node, "utf-8", "Report/definition", count)
        };
        attach_data_roles(&mut archive, &mut projected);
        let skipped = total_files.saturating_sub(scanned);
        (
            projected,
            encoding,
            source_label,
            scanned,
            skipped,
            model_present,
        )
    };
    let digest = hash_archive(&mut file)?;

    let projected_value =
        serde_json::to_value(&root).map_err(|_| PbixModelError::invalid("ValueError"))?;
    let (safe_value, mut report) = sanitize_json_value(&projected_value, source_label)?;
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
            "encoding": encoding,
            "pages": pages.len(),
            "visuals": visuals,
        }),
    );

    report.scanned_files = scanned;
    report.skipped_files = skipped;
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

pub fn import_powerbi_pbix_partial_sync(
    path: &Path,
    workspace_root: Option<&Path>,
) -> PbixResult<SourceAst> {
    if !path.exists() {
        return Err(PbixModelError::invalid("invalid_path"));
    }
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pbix"))
    {
        return Err(PbixModelError::invalid("invalid_path"));
    }

    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let artifact_hash = hash_archive(&mut file)?;
    let mut layout_data: Option<Value> = None;
    let mut data_model_present = false;
    let mut unsupported: Vec<Value> = Vec::new();
    let mut layout_meta = Map::from_iter([
        ("member_present".to_owned(), Value::Bool(false)),
        ("encoding".to_owned(), Value::Null),
        ("pages".to_owned(), Value::from(0)),
        ("visuals".to_owned(), Value::from(0)),
    ]);

    match open_bounded_archive(
        &mut file,
        "PBIX",
        MAX_ARCHIVE_FILES,
        MAX_ARCHIVE_EXPANDED_BYTES,
    ) {
        Ok(mut archive) => {
            let (layout_idx, dm_present, _, _) = validate_and_index_members(&mut archive, false)?;
            data_model_present = dm_present;
            if let Some(idx) = layout_idx {
                layout_meta.insert("member_present".to_owned(), Value::Bool(true));
                let raw = read_archive_json(&mut archive, idx)?;
                match decode_layout_bytes(&raw).and_then(|(text, enc)| {
                    layout_meta.insert("encoding".to_owned(), Value::String(enc.to_owned()));
                    let parsed = parse_json_text(&text)?;
                    if !parsed.is_object() {
                        return Err(PbixModelError::invalid("ValueError"));
                    }
                    sanitize_layout(&parsed)
                }) {
                    Ok(safe) => layout_data = Some(safe),
                    Err(_) => {
                        layout_data = None;
                        unsupported.push(json!({
                            "element": "report_layout",
                            "status": "unsupported",
                            "cause": "layout_unreadable: ValueError",
                        }));
                    }
                }
            }
        }
        Err(_) => {
            unsupported.push(json!({
                "element": "report_layout",
                "status": "unsupported",
                "cause": "bad_zip_file: BadZipFile",
            }));
        }
    }

    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    let (safe_name, _) = sanitize_text(stem, "source_name");
    let (root, raw_meta) = build_partial_ast(
        stem,
        &safe_name,
        layout_data,
        layout_meta,
        unsupported,
        data_model_present,
    )?;
    let (safe_meta_val, _) = sanitize_json_value(&Value::Object(raw_meta), "metadata")?;
    let safe_meta = safe_meta_val
        .as_object()
        .cloned()
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let (safe_path, _) = sanitize_text(&sanitize_path(path, workspace_root), "artifact_path");

    Ok(SourceAst {
        schema_version: SOURCE_AST_SCHEMA_VERSION.to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        root,
        provenance: ProvenanceRecord::power_bi(safe_path, artifact_hash),
        metadata: safe_meta,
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

pub async fn import_powerbi_pbix_partial(
    path: PathBuf,
    workspace_root: Option<PathBuf>,
) -> ServiceResult<SourceAst> {
    tokio::task::spawn_blocking(move || {
        import_powerbi_pbix_partial_sync(&path, workspace_root.as_deref())
    })
    .await
    .map_err(dataviz_service_core::ServiceError::internal)?
    .map_err(Into::into)
}
