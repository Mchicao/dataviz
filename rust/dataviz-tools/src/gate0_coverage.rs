use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use dataviz_gate0_coverage::{MAX_INPUT_BYTES, PROTOCOL, run as run_gate0};
use roxmltree::{Document, ParsingOptions};
use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::engine::{call_engine, run_engine};
use crate::fs_util::{
    ReadLimits, check_path_budget, is_symlink_or_junction, json_pretty, lexical_within_root,
    list_dir_bounded, read_bounded_text, read_twb_xml, write_text_file,
};

const READ_LIMITS: ReadLimits<'static> = ReadLimits {
    max_total_bytes: MAX_TOTAL_FILE_BYTES,
    max_files: MAX_FILES,
    max_file_bytes: MAX_FILE_BYTES,
    max_path_bytes: MAX_PATH_BYTES,
    catch_os_error: true,
    catch_decode_error: false,
    label: LABEL,
};

const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_FILE_BYTES: usize = 20 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 128 * 1024 * 1024;
const MAX_FILES: usize = 8_192;
const MAX_ITEMS: usize = 65_536;
const MAX_PATH_BYTES: usize = 16_384;
const LABEL: &str = "Gate 0 coverage";

const ARGS: &[Arg] = &[
    Arg::append(
        &["--case"],
        "Repeatable case in SOURCE=MIGRATION_ROOT format.",
    )
    .required(),
    Arg::value(&["--json-output"], "Output path for Gate 0 JSON evidence.").required(),
    Arg::value(
        &["--markdown-output"],
        "Output path for Gate 0 Markdown evidence.",
    )
    .required(),
];

fn parse_case_pair(raw: &str) -> Outcome<(String, String)> {
    raw.split_once('=')
        .filter(|(src, dst)| !src.is_empty() && !dst.is_empty())
        .map(|(src, dst)| (src.to_owned(), dst.to_owned()))
        .ok_or_else(|| Failure::new("El caso debe usar SOURCE=MIGRATION_ROOT"))
}

fn call_calculation_extractor(file_path: &str, xml: &str) -> Outcome<Value> {
    let response = call_engine(
        "Calculation extractor",
        json!({
            "protocol": dataviz_calculation_extractor::PROTOCOL,
            "op": "extract_calculations",
            "file_path": file_path,
            "xml": xml,
        }),
        dataviz_calculation_extractor::run,
    )?;
    response
        .get("analysis")
        .cloned()
        .ok_or_else(|| Failure::new("Calculation extractor missing analysis."))
}

fn call_tableau_workbook_ir(xml: &str) -> Outcome<Value> {
    let response = call_engine(
        "Tableau parser",
        json!({
            "protocol": dataviz_tableau_parser::PROTOCOL,
            "op": "workbook_ir",
            "xml": xml,
            "typed": true,
        }),
        dataviz_tableau_parser::run,
    )?;
    response
        .get("result")
        .cloned()
        .ok_or_else(|| Failure::new("Tableau parser missing result."))
}

fn build_source_inventory(source_path: &Path) -> Outcome<Value> {
    let max_xml =
        dataviz_calculation_extractor::MAX_XML_BYTES.min(dataviz_tableau_parser::MAX_XML_BYTES);
    let (xml, sha256_hex) = read_twb_xml(source_path, max_xml, MAX_SOURCE_BYTES)?;
    let source_str = source_path.to_string_lossy();
    let calc_analysis = call_calculation_extractor(&source_str, &xml)?;
    let workbook_ir = call_tableau_workbook_ir(&xml)?;

    let doc = Document::parse_with_options(
        &xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 2_000_000,
            entity_resolver: None,
        },
    )
    .map_err(|error| Failure::new(format!("Invalid Tableau XML: {error}")))?;

    let mut worksheet_names = Vec::new();
    let mut filter_occurrences = Vec::new();
    for node in doc.descendants() {
        if !node.is_element() || node.tag_name().name() != "worksheets" {
            continue;
        }
        for worksheet in node.children() {
            if !worksheet.is_element() || worksheet.tag_name().name() != "worksheet" {
                continue;
            }
            let Some(ws_name) = worksheet
                .attribute("name")
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            worksheet_names.push(ws_name.to_owned());
            for desc in worksheet.descendants() {
                if desc.is_element() && desc.tag_name().name() == "filter" {
                    filter_occurrences.push(json!({
                        "worksheet": ws_name,
                        "field": desc.attribute("column").unwrap_or(""),
                        "class": desc.attribute("class").unwrap_or(""),
                    }));
                }
            }
        }
    }

    let dashboards = workbook_ir
        .get("dashboards")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut dashboard_names = Vec::with_capacity(dashboards.len());
    let mut expected_page_names = Vec::new();
    for dashboard in dashboards {
        if let Some(name) = dashboard.get("name").and_then(Value::as_str) {
            dashboard_names.push(name.to_owned());
            expected_page_names.push(name.to_owned());
        }
    }
    if let Some(standalone) = workbook_ir.get("standalone").and_then(Value::as_array) {
        for item in standalone {
            if let Some(name) = item.as_str() {
                expected_page_names.push(name.to_owned());
            }
        }
    }

    let calc_fields = calc_analysis
        .get("calculated_fields")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut calculation_names = Vec::with_capacity(calc_fields.len());
    let mut calculation_kinds: BTreeMap<String, usize> = BTreeMap::new();
    for calc in calc_fields {
        if let Some(name) = calc.get("name").and_then(Value::as_str) {
            calculation_names.push(name.to_owned());
        }
        if let Some(kind) = calc.get("calc_type").and_then(Value::as_str) {
            *calculation_kinds.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }
    calculation_names.sort();

    let params = calc_analysis
        .get("parameters")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut parameter_names = Vec::with_capacity(params.len());
    for param in params {
        if let Some(name) = param.get("name").and_then(Value::as_str) {
            parameter_names.push(name.to_owned());
        }
    }
    parameter_names.sort();

    Ok(json!({
        "sha256": sha256_hex,
        "worksheetCount": worksheet_names.len(),
        "worksheetNames": worksheet_names,
        "dashboardCount": dashboard_names.len(),
        "dashboardNames": dashboard_names,
        "expectedPageCount": expected_page_names.len(),
        "expectedPageNames": expected_page_names,
        "calculationCount": calc_fields.len(),
        "calculationNames": calculation_names,
        "calculationKinds": calculation_kinds,
        "parameterCount": params.len(),
        "parameterNames": parameter_names,
        "filterOccurrenceCount": filter_occurrences.len(),
        "filterOccurrences": filter_occurrences,
    }))
}

fn collect_report_candidate(
    report_dir: &Path,
    resolved_root: &Path,
    key: &str,
    total_bytes: &mut usize,
    total_files: &mut usize,
) -> Outcome<Value> {
    let pages_dir = report_dir.join("definition").join("pages");
    if is_symlink_or_junction(&report_dir.join("definition")) || is_symlink_or_junction(&pages_dir)
    {
        return Err(Failure::new(format!(
            "{LABEL} must not traverse symlinks or junctions."
        )));
    }
    if !pages_dir.is_dir() {
        return Ok(json!({
            "key": key,
            "pages_dir_exists": false,
            "pages": [],
        }));
    }
    let resolved_pages =
        fs::canonicalize(&pages_dir).map_err(|error| Failure::io(&pages_dir, &error))?;
    if !resolved_pages.starts_with(resolved_root) {
        return Err(Failure::new(format!(
            "{LABEL} pages directory escapes root."
        )));
    }
    let mut page_entries = list_dir_bounded(&pages_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
    page_entries.sort();
    let mut pages = Vec::new();
    for page_folder in page_entries {
        let page_path = pages_dir.join(&page_folder);
        if is_symlink_or_junction(&page_path) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        if !page_path.is_dir() {
            continue;
        }
        let page_json = page_path.join("page.json");
        if is_symlink_or_junction(&page_json) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        let (page_json_readable, page_json_content) = if page_json.exists() {
            read_bounded_text(
                &page_json,
                &page_path,
                resolved_root,
                total_bytes,
                total_files,
                &READ_LIMITS,
            )?
        } else {
            (false, String::new())
        };
        let visuals_dir = page_path.join("visuals");
        if is_symlink_or_junction(&visuals_dir) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        let visuals_dir_exists = visuals_dir.is_dir();
        let mut visuals = Vec::new();
        if visuals_dir_exists {
            let resolved_visuals = fs::canonicalize(&visuals_dir)
                .map_err(|error| Failure::io(&visuals_dir, &error))?;
            if !resolved_visuals.starts_with(resolved_root) {
                return Err(Failure::new(format!(
                    "{LABEL} visuals directory escapes root."
                )));
            }
            let mut vis_entries = list_dir_bounded(&visuals_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
            vis_entries.sort();
            for vis_folder in vis_entries {
                let vis_dir = visuals_dir.join(&vis_folder);
                if is_symlink_or_junction(&vis_dir) {
                    return Err(Failure::new(format!(
                        "{LABEL} must not traverse symlinks or junctions."
                    )));
                }
                if !vis_dir.is_dir() {
                    continue;
                }
                let vis_json = vis_dir.join("visual.json");
                if is_symlink_or_junction(&vis_json) {
                    return Err(Failure::new(format!(
                        "{LABEL} must not traverse symlinks or junctions."
                    )));
                }
                if vis_json.exists() {
                    let (readable, content) = read_bounded_text(
                        &vis_json,
                        &vis_dir,
                        resolved_root,
                        total_bytes,
                        total_files,
                        &READ_LIMITS,
                    )?;
                    visuals.push(json!({
                        "folder": vis_folder,
                        "readable": readable,
                        "content": content,
                    }));
                }
            }
        }
        pages.push(json!({
            "folder": page_folder,
            "page_json_readable": page_json_readable,
            "page_json_content": page_json_content,
            "visuals_dir_exists": visuals_dir_exists,
            "visuals": visuals,
        }));
    }
    Ok(json!({
        "key": key,
        "pages_dir_exists": true,
        "pages": pages,
    }))
}

fn invoke_gate0(request: &Value) -> Outcome<Value> {
    let encoded = serde_json::to_vec(request)
        .map_err(|error| Failure::new(format!("{LABEL} request encoding failed: {error}")))?;
    if encoded.len() > MAX_INPUT_BYTES {
        return Err(Failure::new(format!(
            "{LABEL} request exceeds byte budget."
        )));
    }
    run_engine(LABEL, &encoded, run_gate0)
}

fn analyze_case(source_path: &Path, migration_root: &Path) -> Outcome<Value> {
    let src_str = source_path.to_string_lossy();
    let root_str = migration_root.to_string_lossy();
    check_path_budget(&src_str, MAX_PATH_BYTES, LABEL)?;
    check_path_budget(&root_str, MAX_PATH_BYTES, LABEL)?;
    if is_symlink_or_junction(source_path) || is_symlink_or_junction(migration_root) {
        return Err(Failure::new(format!(
            "{LABEL} must not traverse symlinks or junctions."
        )));
    }
    let resolved_source =
        fs::canonicalize(source_path).map_err(|error| Failure::io(source_path, &error))?;
    let resolved_root =
        fs::canonicalize(migration_root).map_err(|error| Failure::io(migration_root, &error))?;
    if !resolved_source.is_file() {
        return Err(Failure::new(format!(
            "Source is not a regular file: {}",
            resolved_source.display()
        )));
    }
    if !resolved_root.is_dir() {
        return Err(Failure::new(format!(
            "Migration root is not a directory: {}",
            resolved_root.display()
        )));
    }
    let source_inv = build_source_inventory(&resolved_source)?;
    let mut total_bytes = 0usize;
    let mut total_files = 0usize;
    let mut root_entries = list_dir_bounded(&resolved_root, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
    root_entries.sort();

    let mut pbip_files = Vec::new();
    let mut resolved_pbip_dirs: HashMap<String, String> = HashMap::new();
    let mut report_candidates_map: BTreeMap<String, Value> = BTreeMap::new();

    for entry in &root_entries {
        if !entry.ends_with(".pbip") {
            continue;
        }
        let pbip_path = resolved_root.join(entry);
        if is_symlink_or_junction(&pbip_path) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        let (readable, content) = read_bounded_text(
            &pbip_path,
            &resolved_root,
            &resolved_root,
            &mut total_bytes,
            &mut total_files,
            &READ_LIMITS,
        )?;
        pbip_files.push(json!({
            "filename": entry,
            "readable": readable,
            "content": content,
        }));
        if !readable {
            continue;
        }
        let Ok(parsed_pbip) = serde_json::from_str::<Value>(&content) else {
            continue;
        };
        let Some(artifacts) = parsed_pbip.get("artifacts").and_then(Value::as_array) else {
            continue;
        };
        for artifact in artifacts {
            let Some(rp) = artifact
                .get("report")
                .and_then(|report| report.get("path"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            if resolved_pbip_dirs.contains_key(rp) {
                continue;
            }
            check_path_budget(rp, MAX_PATH_BYTES, LABEL)?;
            let Some(lexical_candidate) = lexical_within_root(&resolved_root, rp) else {
                continue;
            };
            if is_symlink_or_junction(&lexical_candidate) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            let Ok(resolved_candidate) = fs::canonicalize(&lexical_candidate) else {
                continue;
            };
            if !resolved_candidate.starts_with(&resolved_root) || !resolved_candidate.is_dir() {
                continue;
            }
            let Ok(rel_path) = resolved_candidate.strip_prefix(&resolved_root) else {
                continue;
            };
            let rel_key = rel_path.to_string_lossy().replace('\\', "/");
            resolved_pbip_dirs.insert(rp.to_owned(), rel_key.clone());
            if let std::collections::btree_map::Entry::Vacant(entry) =
                report_candidates_map.entry(rel_key)
            {
                let candidate = collect_report_candidate(
                    &resolved_candidate,
                    &resolved_root,
                    entry.key(),
                    &mut total_bytes,
                    &mut total_files,
                )?;
                entry.insert(candidate);
            }
        }
    }

    let mut root_report_folders = Vec::new();
    for entry in &root_entries {
        if !entry.ends_with(".Report") {
            continue;
        }
        let cand_path = resolved_root.join(entry);
        if is_symlink_or_junction(&cand_path) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        if cand_path.is_dir() {
            root_report_folders.push(entry.clone());
            if !report_candidates_map.contains_key(entry) {
                let candidate = collect_report_candidate(
                    &cand_path,
                    &resolved_root,
                    entry,
                    &mut total_bytes,
                    &mut total_files,
                )?;
                report_candidates_map.insert(entry.clone(), candidate);
            }
        }
    }

    let mut tmdl_files = Vec::new();
    for entry in &root_entries {
        if !entry.ends_with(".SemanticModel") {
            continue;
        }
        let sem_dir = resolved_root.join(entry);
        if is_symlink_or_junction(&sem_dir) || !sem_dir.is_dir() {
            continue;
        }
        let tables_dir = sem_dir.join("definition").join("tables");
        if is_symlink_or_junction(&sem_dir.join("definition"))
            || is_symlink_or_junction(&tables_dir)
        {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        if !tables_dir.is_dir() {
            continue;
        }
        let resolved_tables =
            fs::canonicalize(&tables_dir).map_err(|error| Failure::io(&tables_dir, &error))?;
        if !resolved_tables.starts_with(&resolved_root) {
            return Err(Failure::new(format!(
                "{LABEL} tables directory escapes root."
            )));
        }
        let mut names = list_dir_bounded(&tables_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
        names.sort();
        for fname in names {
            if !fname.ends_with(".tmdl") {
                continue;
            }
            let tmdl_path = tables_dir.join(&fname);
            let (readable, content) = read_bounded_text(
                &tmdl_path,
                &tables_dir,
                &resolved_root,
                &mut total_bytes,
                &mut total_files,
                &READ_LIMITS,
            )?;
            tmdl_files.push(json!({
                "filename": format!("{entry}/{fname}"),
                "readable": readable,
                "content": content,
            }));
        }
    }

    let pm_dir = resolved_root.join("PythonMeasures");
    let manifest_path = pm_dir.join("measures.manifest.json");
    if is_symlink_or_junction(&pm_dir) || is_symlink_or_junction(&manifest_path) {
        return Err(Failure::new(format!(
            "{LABEL} must not traverse symlinks or junctions."
        )));
    }
    let manifest = if manifest_path.exists() {
        let (readable, content) = read_bounded_text(
            &manifest_path,
            &resolved_root,
            &resolved_root,
            &mut total_bytes,
            &mut total_files,
            &READ_LIMITS,
        )?;
        json!({"readable": readable, "content": content})
    } else {
        json!({"readable": false, "content": ""})
    };

    let source_file = resolved_source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let migration_run = resolved_root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let candidates: Vec<Value> = report_candidates_map.into_values().collect();
    let response = invoke_gate0(&json!({
        "protocol": PROTOCOL,
        "op": "analyze_gate0_case",
        "source_file": source_file,
        "migration_run": migration_run,
        "source": source_inv,
        "pbip_files": pbip_files,
        "resolved_pbip_dirs": resolved_pbip_dirs,
        "root_report_folders": root_report_folders,
        "report_candidates": candidates,
        "tmdl_files": tmdl_files,
        "manifest": manifest,
    }))?;
    response
        .get("report")
        .cloned()
        .ok_or_else(|| Failure::new(format!("{LABEL} response missing report.")))
}

fn render_case_payload(case: &Value) -> Outcome<Value> {
    let source = case
        .get("source")
        .ok_or_else(|| Failure::new("Gate 0 case missing source."))?;
    let target = case
        .get("target")
        .ok_or_else(|| Failure::new("Gate 0 case missing target."))?;
    let comparison = case
        .get("comparison")
        .ok_or_else(|| Failure::new("Gate 0 case missing comparison."))?;
    let omissions = case
        .get("omissions")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("Gate 0 case missing omissions."))?;
    let len_of = |key: &str| {
        comparison
            .get(key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let num_of = |obj: &Value, key: &str| obj.get(key).and_then(Value::as_u64).unwrap_or(0);
    Ok(json!({
        "sourceFile": case.get("sourceFile").and_then(Value::as_str).unwrap_or_default(),
        "worksheetCount": num_of(source, "worksheetCount"),
        "dashboardCount": num_of(source, "dashboardCount"),
        "expectedPageCount": num_of(source, "expectedPageCount"),
        "calculationCount": num_of(source, "calculationCount"),
        "parameterCount": num_of(source, "parameterCount"),
        "filterOccurrenceCount": num_of(source, "filterOccurrenceCount"),
        "visualCount": num_of(target, "visualCount"),
        "slicerCount": num_of(target, "slicerCount"),
        "filterContractEntryCount": num_of(target, "filterContractEntryCount"),
        "matchedExpectedPageCount": len_of("matchedExpectedPages"),
        "representedCalculationCount": len_of("representedCalculations"),
        "unsupportedCalculationCount": len_of("unsupportedCalculations"),
        "unrepresentedCalculationCount": len_of("unrepresentedCalculations"),
        "parameterStatusTraceableCount": len_of("parameterStatusTraceable"),
        "omissions": omissions,
    }))
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools gate0-coverage",
        "Genera evidencia JSON y Markdown para la matriz Gate 0.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let mut cases = Vec::new();
    for raw_case in matches.all("--case") {
        let (source, migration) = parse_case_pair(raw_case)?;
        cases.push(analyze_case(Path::new(&source), Path::new(&migration))?);
    }
    let json_output = matches.text("--json-output");
    let markdown_output = matches.text("--markdown-output");
    let payload = json!({
        "schemaVersion": 1,
        "cases": cases,
    });
    let rendered_json = json_pretty(&payload)?;
    let render_cases: Vec<Value> = cases
        .iter()
        .map(render_case_payload)
        .collect::<Outcome<Vec<_>>>()?;
    let md_response = invoke_gate0(&json!({
        "protocol": PROTOCOL,
        "op": "render_gate0_markdown",
        "cases": render_cases,
    }))?;
    let markdown = md_response
        .get("markdown")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(format!("{LABEL} response missing markdown.")))?;
    write_text_file(Path::new(json_output), &format!("{rendered_json}\n"))?;
    write_text_file(Path::new(markdown_output), markdown)?;
    writeln!(
        streams.out,
        "COV-CLI-03: casos={} json={} markdown={}",
        cases.len(),
        json_output,
        markdown_output
    )?;
    Ok(0)
}
