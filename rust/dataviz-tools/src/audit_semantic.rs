use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use dataviz_static_semantic_audit::{
    MAX_BYTES, MAX_FILE_CONTENT_BYTES, MAX_FILES, MAX_PATH_BYTES, PROTOCOL, execute_bytes,
};
use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{
    ReadLimits, check_path_budget, is_symlink_or_junction, json_pretty, read_bounded_text,
    write_text_file,
};

const READ_LIMITS: ReadLimits<'static> = ReadLimits {
    max_total_bytes: MAX_TOTAL_FILE_BYTES,
    max_files: MAX_FILES,
    max_file_bytes: MAX_FILE_CONTENT_BYTES,
    max_path_bytes: MAX_PATH_BYTES,
    catch_os_error: false,
    catch_decode_error: false,
    label: LABEL,
};

const MAX_TOTAL_FILE_BYTES: usize = 12 * 1024 * 1024;
const LABEL: &str = "Static semantic audit";

const ARGS: &[Arg] = &[
    Arg::positional(&["migration_root"], "Migration root directory."),
    Arg::value(&["--report"], "Optional JSON report output path."),
];

fn collect_tmdl_paths(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Outcome<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current).map_err(|error| Failure::io(&current, &error))? {
            let entry = entry.map_err(|error| Failure::io(&current, &error))?;
            let path = entry.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|error| Failure::io(&path, &error))?;
            if is_symlink_or_junction(&path) {
                return Err(Failure::new(format!(
                    "{LABEL} must not traverse symlinks: {}",
                    path.display()
                )));
            }
            if metadata.is_dir() {
                if recursive {
                    stack.push(path);
                }
            } else if metadata.is_file()
                && path.extension().and_then(|ext| ext.to_str()) == Some("tmdl")
            {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(())
}

fn collect_entries(
    paths: &[PathBuf],
    anchor: &Path,
    root: &Path,
    cache: &mut HashMap<PathBuf, String>,
    total_bytes: &mut usize,
    total_files: &mut usize,
) -> Outcome<Vec<Value>> {
    if paths.len() > MAX_FILES {
        return Err(Failure::new(format!("{LABEL} file count budget exceeded.")));
    }
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let content = if let Some(cached) = cache.get(path) {
            cached.clone()
        } else {
            let (_, text) =
                read_bounded_text(path, anchor, root, total_bytes, total_files, &READ_LIMITS)?;
            cache.insert(path.clone(), text.clone());
            text
        };
        entries.push(json!({
            "path": path.to_string_lossy(),
            "content": content,
        }));
    }
    Ok(entries)
}

pub fn audit_migration_root(migration_root: &Path) -> Outcome<Value> {
    let raw_str = migration_root.to_string_lossy();
    check_path_budget(&raw_str, MAX_PATH_BYTES, LABEL)?;
    let root =
        fs::canonicalize(migration_root).map_err(|error| Failure::io(migration_root, &error))?;
    let mut semantic_models = Vec::new();
    for entry in fs::read_dir(&root).map_err(|error| Failure::io(&root, &error))? {
        let entry = entry.map_err(|error| Failure::io(&root, &error))?;
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if name.ends_with(".SemanticModel") && path.is_dir() {
            semantic_models.push(path);
        }
    }
    semantic_models.sort();
    let model_count = semantic_models.len();
    let mut model_path = String::new();
    let mut table_files = Vec::new();
    let mut all_tmdl_files = Vec::new();

    if model_count == 1 {
        let model_dir = &semantic_models[0];
        if is_symlink_or_junction(model_dir) {
            return Err(Failure::new(format!(
                "{LABEL} model directory must not be a symlink."
            )));
        }
        model_path = model_dir.to_string_lossy().into_owned();
        check_path_budget(&model_path, MAX_PATH_BYTES, LABEL)?;
        let definition_dir = model_dir.join("definition");
        if is_symlink_or_junction(&definition_dir) {
            return Err(Failure::new(format!(
                "{LABEL} definition directory must not be a symlink."
            )));
        }
        let tables_dir = definition_dir.join("tables");
        if is_symlink_or_junction(&tables_dir) {
            return Err(Failure::new(format!(
                "{LABEL} tables directory must not be a symlink."
            )));
        }
        let mut cache = HashMap::new();
        let mut total_bytes = 0usize;
        let mut total_files = 0usize;
        if tables_dir.is_dir() {
            let mut paths = Vec::new();
            collect_tmdl_paths(&tables_dir, false, &mut paths)?;
            table_files = collect_entries(
                &paths,
                &tables_dir,
                &root,
                &mut cache,
                &mut total_bytes,
                &mut total_files,
            )?;
        }
        if definition_dir.is_dir() {
            let mut paths = Vec::new();
            collect_tmdl_paths(&definition_dir, true, &mut paths)?;
            all_tmdl_files = collect_entries(
                &paths,
                &definition_dir,
                &root,
                &mut cache,
                &mut total_bytes,
                &mut total_files,
            )?;
        }
    }

    let request = serde_json::to_vec(&json!({
        "protocol": PROTOCOL,
        "semantic_model_count": model_count,
        "model_path": model_path,
        "table_files": table_files,
        "all_tmdl_files": all_tmdl_files,
    }))
    .map_err(|error| Failure::new(format!("{LABEL} request encoding failed: {error}")))?;
    if request.len() > MAX_BYTES {
        return Err(Failure::new(format!(
            "{LABEL} request exceeds byte budget."
        )));
    }
    let raw_response = execute_bytes(&request);
    let response: Value = serde_json::from_slice(&raw_response)
        .map_err(|error| Failure::new(format!("{LABEL} invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let reason = response
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(Failure::new(format!("{LABEL} rejected request: {reason}")));
    }
    response
        .get("report")
        .cloned()
        .ok_or_else(|| Failure::new(format!("{LABEL} response missing report.")))
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools audit-semantic",
        "Run static TMDL semantic model audit on a migration root.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let report = audit_migration_root(Path::new(matches.text("migration_root")))?;
    let rendered = json_pretty(&report)?;
    if let Some(report_path) = matches.get("--report") {
        write_text_file(Path::new(report_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    let ok = report.get("ok").and_then(Value::as_bool).unwrap_or(false);
    Ok(if ok { 0 } else { 1 })
}
