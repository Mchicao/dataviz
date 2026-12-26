use std::collections::HashSet;
use std::fs;
use std::path::Path;

use dataviz_expected_sheets::normalizar;
use dataviz_validate_pbip_output::{
    MAX_BYTES, MAX_FILE_BYTES, MAX_ITEMS, MAX_PATH_BYTES, PROTOCOL, execute_bytes,
};
use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::engine::run_engine;
use crate::fs_util::{
    ReadLimits, check_no_symlink_chain, check_path_budget, is_symlink_or_junction, json_pretty,
    list_dir_bounded, read_bounded_text,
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

const VISUAL_READ_LIMITS: ReadLimits<'static> = ReadLimits {
    catch_decode_error: true,
    ..READ_LIMITS
};

const MAX_TOTAL_FILE_BYTES: usize = 12 * 1024 * 1024;
const MAX_FILES: usize = 4_096;
const LABEL: &str = "Validate PBIP output";

const ARGS: &[Arg] = &[
    Arg::positional(
        &["ruta_proyecto"],
        "PBIP project directory or .pbip file path.",
    ),
    Arg::append(&["--expected-page"], "Expected page name (repeatable)."),
    Arg::append(
        &["--expected-empty-page"],
        "Page allowed to have empty visuals (repeatable).",
    ),
    Arg::flag(
        &["--json"],
        "Emit raw validation JSON instead of summary text.",
    ),
];

fn validate_relative_report_path(report_path: &str) -> Outcome<()> {
    check_path_budget(report_path, MAX_PATH_BYTES, LABEL)?;
    if report_path.starts_with('/') || report_path.starts_with('\\') {
        return Err(Failure::new("PBIP report path must be relative."));
    }
    let rel = Path::new(report_path);
    if rel.is_absolute()
        || rel.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(Failure::new(
            "PBIP report path must not escape project root.",
        ));
    }
    Ok(())
}

fn read_page_display_name(
    page_json: &Path,
    anchor: &Path,
    resolved_root: &Path,
    total_bytes: &mut usize,
    total_files: &mut usize,
) -> Outcome<(bool, String)> {
    check_no_symlink_chain(page_json, anchor, LABEL)?;
    if !page_json.exists() {
        return Ok((false, String::new()));
    }
    let (readable, text) = read_bounded_text(
        page_json,
        anchor,
        resolved_root,
        total_bytes,
        total_files,
        &READ_LIMITS,
    )?;
    if !readable {
        return Ok((true, String::new()));
    }
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return Ok((true, String::new()));
    };
    let display_name = parsed
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Ok((true, display_name))
}

fn collect_report_candidate(
    project_dir: &Path,
    resolved_root: &Path,
    key: &str,
    is_pbip_ref: bool,
    total_bytes: &mut usize,
    total_files: &mut usize,
) -> Outcome<Value> {
    let report_dir = project_dir.join(key);
    check_no_symlink_chain(&report_dir, project_dir, LABEL)?;
    let is_dir = report_dir.is_dir();
    let pages_dir = report_dir.join("definition").join("pages");
    let pages_path_str = pages_dir.to_string_lossy().into_owned();
    check_path_budget(&pages_path_str, MAX_PATH_BYTES, LABEL)?;
    check_no_symlink_chain(&pages_dir, project_dir, LABEL)?;
    let pages_dir_exists = pages_dir.is_dir();
    let mut pages_json_exists = false;
    let mut pages = Vec::new();
    if pages_dir_exists {
        let resolved_pages =
            fs::canonicalize(&pages_dir).map_err(|error| Failure::io(&pages_dir, &error))?;
        if !resolved_pages.starts_with(resolved_root) {
            return Err(Failure::new(format!(
                "{LABEL} pages directory escapes root."
            )));
        }
        let pages_json = pages_dir.join("pages.json");
        if is_symlink_or_junction(&pages_json) {
            return Err(Failure::new(format!(
                "{LABEL} must not traverse symlinks or junctions."
            )));
        }
        pages_json_exists = pages_json.exists();
        for folder in list_dir_bounded(&pages_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)? {
            let page_path = pages_dir.join(&folder);
            if is_symlink_or_junction(&page_path) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            if !page_path.is_dir() {
                continue;
            }
            let (page_json_exists, display_name) = read_page_display_name(
                &page_path.join("page.json"),
                &page_path,
                resolved_root,
                total_bytes,
                total_files,
            )?;
            let visuals_dir = page_path.join("visuals");
            if is_symlink_or_junction(&visuals_dir) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            let visuals_dir_exists = visuals_dir.is_dir();
            let mut visuals = Vec::new();
            if visuals_dir_exists {
                for vd in list_dir_bounded(&visuals_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)? {
                    let vd_path = visuals_dir.join(&vd);
                    if is_symlink_or_junction(&vd_path) {
                        return Err(Failure::new(format!(
                            "{LABEL} must not traverse symlinks or junctions."
                        )));
                    }
                    let vd_is_dir = vd_path.is_dir();
                    let vj = vd_path.join("visual.json");
                    if is_symlink_or_junction(&vj) {
                        return Err(Failure::new(format!(
                            "{LABEL} must not traverse symlinks or junctions."
                        )));
                    }
                    let vj_exists = vj.exists();
                    let (readable, content) = if vj_exists {
                        read_bounded_text(
                            &vj,
                            &visuals_dir,
                            resolved_root,
                            total_bytes,
                            total_files,
                            &VISUAL_READ_LIMITS,
                        )?
                    } else {
                        (false, String::new())
                    };
                    visuals.push(json!({
                        "folder": vd,
                        "is_dir": vd_is_dir,
                        "visual_json_exists": vj_exists,
                        "readable": readable,
                        "content": content,
                    }));
                }
            }
            pages.push(json!({
                "folder": folder,
                "page_json_exists": page_json_exists,
                "display_name": display_name,
                "normalized_display_name": normalizar(&display_name),
                "visuals_dir_exists": visuals_dir_exists,
                "visuals": visuals,
            }));
        }
    }
    Ok(json!({
        "key": key,
        "is_pbip_ref": is_pbip_ref,
        "is_dir": is_dir,
        "pages_path": pages_path_str,
        "pages_dir_exists": pages_dir_exists,
        "pages_json_exists": pages_json_exists,
        "pages": pages,
    }))
}

pub fn validate_project(
    ruta_proyecto: &str,
    expected_pages: Option<&[String]>,
    expected_empty_pages: Option<&[String]>,
) -> Outcome<Value> {
    check_path_budget(ruta_proyecto, MAX_PATH_BYTES, LABEL)?;
    let encoded_expected_pages = match expected_pages {
        Some(list) => {
            if list.len() > MAX_ITEMS {
                return Err(Failure::new("expected_pages budget exceeded."));
            }
            let mut items = Vec::with_capacity(list.len());
            for item in list {
                check_path_budget(item, MAX_PATH_BYTES, LABEL)?;
                if !item.is_empty() {
                    items.push(json!({
                        "raw": item,
                        "normalized": normalizar(item),
                    }));
                }
            }
            Value::Array(items)
        }
        None => Value::Null,
    };
    let encoded_expected_empty = match expected_empty_pages {
        Some(list) => {
            if list.len() > MAX_ITEMS {
                return Err(Failure::new("expected_empty_pages budget exceeded."));
            }
            let mut items = Vec::with_capacity(list.len());
            for item in list {
                check_path_budget(item, MAX_PATH_BYTES, LABEL)?;
                if !item.is_empty() {
                    items.push(Value::String(normalizar(item)));
                }
            }
            Value::Array(items)
        }
        None => Value::Null,
    };

    let input_path = Path::new(ruta_proyecto);
    let (selected_pbip, project_dir) = if ruta_proyecto.to_ascii_lowercase().ends_with(".pbip") {
        let file = input_path
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned);
        let dir = input_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        (file, dir)
    } else {
        (None, input_path.to_path_buf())
    };
    if is_symlink_or_junction(&project_dir) {
        return Err(Failure::new(format!(
            "{LABEL} must not traverse symlinks or junctions."
        )));
    }
    let project_exists = !project_dir.as_os_str().is_empty() && project_dir.exists();
    let mut root_entries = Vec::new();
    let mut pbip_files = Vec::new();
    let mut report_candidates = Vec::new();
    let mut semantic_model = json!({
        "found": false,
        "tables_dir_exists": false,
        "tables_entries": [],
        "tmdl_files": [],
        "model_bim_exists": false,
    });
    let mut total_bytes = 0usize;
    let mut total_files = 0usize;

    if project_exists {
        if !project_dir.is_dir() {
            return Err(Failure::new("Project path must be a directory."));
        }
        let resolved_root =
            fs::canonicalize(&project_dir).map_err(|error| Failure::io(&project_dir, &error))?;
        root_entries = list_dir_bounded(&project_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
        root_entries.sort();
        let pbip_names: Vec<String> = match &selected_pbip {
            Some(name) => vec![name.clone()],
            None => root_entries
                .iter()
                .filter(|name| name.ends_with(".pbip"))
                .cloned()
                .collect(),
        };
        let mut seen_refs = HashSet::new();
        for pbip_name in &pbip_names {
            let pbip_path = project_dir.join(pbip_name);
            if is_symlink_or_junction(&pbip_path) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            let (readable, content) = read_bounded_text(
                &pbip_path,
                &project_dir,
                &resolved_root,
                &mut total_bytes,
                &mut total_files,
                &READ_LIMITS,
            )?;
            pbip_files.push(json!({
                "filename": pbip_name,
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
                let Some(report_path) = artifact
                    .get("report")
                    .and_then(|report| report.get("path"))
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                validate_relative_report_path(report_path)?;
                if seen_refs.insert(report_path.to_owned()) {
                    let candidate_dir = project_dir.join(report_path);
                    check_no_symlink_chain(&candidate_dir, &project_dir, LABEL)?;
                    if candidate_dir.is_dir() {
                        report_candidates.push(collect_report_candidate(
                            &project_dir,
                            &resolved_root,
                            report_path,
                            true,
                            &mut total_bytes,
                            &mut total_files,
                        )?);
                    }
                }
            }
        }
        if report_candidates.is_empty()
            && let Some(item) = root_entries.iter().find(|name| name.ends_with(".Report"))
        {
            report_candidates.push(collect_report_candidate(
                &project_dir,
                &resolved_root,
                item,
                false,
                &mut total_bytes,
                &mut total_files,
            )?);
        }
        for item in &root_entries {
            if !item.ends_with(".SemanticModel") {
                continue;
            }
            let sem_dir = project_dir.join(item);
            let def_dir = sem_dir.join("definition");
            let tables_dir = def_dir.join("tables");
            if is_symlink_or_junction(&sem_dir)
                || is_symlink_or_junction(&def_dir)
                || is_symlink_or_junction(&tables_dir)
            {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            let tables_dir_exists = tables_dir.exists();
            let mut tables_entries = Vec::new();
            let mut tmdl_files = Vec::new();
            if tables_dir_exists {
                if !tables_dir.is_dir() {
                    return Err(Failure::new("Semantic tables path must be a directory."));
                }
                let resolved_tables = fs::canonicalize(&tables_dir)
                    .map_err(|error| Failure::io(&tables_dir, &error))?;
                if !resolved_tables.starts_with(&resolved_root) {
                    return Err(Failure::new(format!(
                        "{LABEL} tables directory escapes root."
                    )));
                }
                tables_entries = list_dir_bounded(&tables_dir, MAX_ITEMS, MAX_PATH_BYTES, LABEL)?;
                let mut sorted_entries = tables_entries.clone();
                sorted_entries.sort();
                for filename in sorted_entries {
                    if !filename.ends_with(".tmdl") {
                        continue;
                    }
                    let (readable, content) = read_bounded_text(
                        &tables_dir.join(&filename),
                        &tables_dir,
                        &resolved_root,
                        &mut total_bytes,
                        &mut total_files,
                        &READ_LIMITS,
                    )?;
                    tmdl_files.push(json!({
                        "filename": filename,
                        "readable": readable,
                        "content": content,
                    }));
                }
            }
            let model_bim = sem_dir.join("model.bim");
            if is_symlink_or_junction(&model_bim) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks or junctions."
                )));
            }
            semantic_model = json!({
                "found": true,
                "tables_dir_exists": tables_dir_exists,
                "tables_entries": tables_entries,
                "tmdl_files": tmdl_files,
                "model_bim_exists": model_bim.exists(),
            });
            break;
        }
    }

    let request = serde_json::to_vec(&json!({
        "protocol": PROTOCOL,
        "op": "validar_proyecto",
        "project_exists": project_exists,
        "root_entries": root_entries,
        "selected_pbip": selected_pbip,
        "pbip_files": pbip_files,
        "report_candidates": report_candidates,
        "semantic_model": semantic_model,
        "expected_pages": encoded_expected_pages,
        "expected_empty_pages": encoded_expected_empty,
    }))
    .map_err(|error| Failure::new(format!("{LABEL} request encoding failed: {error}")))?;
    if request.len() > MAX_BYTES {
        return Err(Failure::new(format!(
            "{LABEL} request exceeds byte budget."
        )));
    }
    let response = run_engine(LABEL, &request, execute_bytes)?;
    response
        .get("resultado")
        .cloned()
        .ok_or_else(|| Failure::new(format!("{LABEL} response missing resultado.")))
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-pbip",
        "Validate a PBIP output project structure and bindings.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let expected_pages = matches.all("--expected-page");
    let expected_empty = matches.all("--expected-empty-page");
    let resultado = validate_project(
        matches.text("ruta_proyecto"),
        (!expected_pages.is_empty()).then_some(expected_pages),
        (!expected_empty.is_empty()).then_some(expected_empty),
    )?;
    let exito = resultado
        .get("exito")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if matches.flag("--json") {
        let rendered = json_pretty(&resultado)?;
        writeln!(streams.out, "{rendered}")?;
    } else {
        let bar = "=".repeat(60);
        writeln!(streams.out, "\n{bar}")?;
        writeln!(
            streams.out,
            "RESULTADO: {}",
            if exito { "EXITO" } else { "FALLO" }
        )?;
        writeln!(streams.out, "{bar}")?;
        writeln!(
            streams.out,
            "Mensaje: {}",
            resultado
                .get("mensaje")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )?;
        writeln!(
            streams.out,
            "Paginas: {}",
            resultado
                .get("total_creadas")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        )?;
        writeln!(
            streams.out,
            "Visuales: {}",
            resultado
                .get("total_visuales")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        )?;
        if let Some(errores) = resultado.get("errores").and_then(Value::as_array)
            && !errores.is_empty()
        {
            let rendered_errors = serde_json::to_string(errores).unwrap_or_default();
            writeln!(streams.out, "Errores/Advertencias: {rendered_errors}")?;
        }
    }
    Ok(if exito { 0 } else { 1 })
}
