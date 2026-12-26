use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use dataviz_semantic_oracle::{PROTOCOL, run as run_oracle};
use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{
    check_no_linked_ancestors, decode_utf8_strip_bom, is_symlink_or_junction, json_pretty,
    lexical_absolute, read_bounded_bytes, semantic_data_directory, write_text_file,
};

const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const LABEL: &str = "Semantic oracle";

const ARGS: &[Arg] = &[
    Arg::value(&["--oracle"], "Semantic oracle JSON path.").required(),
    Arg::value(&["--migration-root"], "Migration root directory.").required(),
    Arg::value(&["--report"], "Optional JSON report output path."),
];

fn checked_path(raw: &Path) -> Outcome<PathBuf> {
    let abs = lexical_absolute(raw)?;
    check_no_linked_ancestors(&abs, LABEL)?;
    fs::canonicalize(&abs).map_err(|error| Failure::io(raw, &error))
}

fn inside(root: &Path, candidate: &Path) -> Outcome<PathBuf> {
    let rel = candidate
        .strip_prefix(root)
        .map_err(|_| Failure::new(format!("{LABEL} input escapes its root directory.")))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        current.push(component.as_os_str());
        if is_symlink_or_junction(&current) {
            return Err(Failure::new(format!(
                "{LABEL} input must not traverse links."
            )));
        }
    }
    Ok(current)
}

fn read_text(path: &Path) -> Outcome<String> {
    let raw = read_bounded_bytes(path, MAX_FILE_BYTES, LABEL)?;
    decode_utf8_strip_bom(&raw, LABEL)
}

fn call_oracle(request: &Value) -> Outcome<Value> {
    let encoded = serde_json::to_vec(request)
        .map_err(|error| Failure::new(format!("{LABEL} request encoding failed: {error}")))?;
    let response: Value = serde_json::from_slice(&run_oracle(&encoded))
        .map_err(|error| Failure::new(format!("{LABEL} invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let message = response
            .get("message")
            .or_else(|| response.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let class = response.get("class").and_then(Value::as_str);
        return match class {
            Some(cls) => Err(Failure::raised(cls, message)),
            None => Err(Failure::new(format!("{LABEL} rejected: {message}"))),
        };
    }
    Ok(response)
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-semantic",
        "Evalua medidas Python generadas contra resultados semanticos fijados.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let oracle_path = checked_path(Path::new(matches.text("--oracle")))?;
    let migration_root = checked_path(Path::new(matches.text("--migration-root")))?;
    let oracle_text = read_text(&oracle_path)?;
    let measures_dir = migration_root.join("PythonMeasures");
    let manifest_result = inside(
        &migration_root,
        &measures_dir.join("measures.manifest.json"),
    )
    .and_then(|path| read_text(&path));
    let manifest_text = match &manifest_result {
        Ok(text) => Some(text.as_str()),
        Err(_) => None,
    };
    let plan = call_oracle(&json!({
        "protocol": PROTOCOL,
        "op": "plan",
        "oracle": oracle_text,
        "manifest": manifest_text,
    }))?;
    let manifest_text = manifest_result?;
    let executions_plan = plan
        .get("executions")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("{LABEL} plan missing executions.")))?;
    let pending_python = executions_plan
        .iter()
        .filter(|item| !item.is_null())
        .count();
    if pending_python > 0 {
        return Err(Failure::new(format!(
            "validate-semantic cannot execute {pending_python} generated Python measure(s) from PythonMeasures/measures.py without the Python/pandas runtime; use scripts/validate_semantic_oracle.py."
        )));
    }
    let data_dir = inside(&migration_root, &semantic_data_directory(&migration_root)?)?;
    let tables_dir = inside(
        &migration_root,
        &data_dir
            .parent()
            .ok_or_else(|| Failure::new("Invalid semantic data directory."))?
            .join("definition")
            .join("tables"),
    )?;
    let dax_tables = plan
        .get("daxTables")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut files: Vec<String> = Vec::new();
    let mut positions: HashMap<PathBuf, usize> = HashMap::new();
    let mut tables: Vec<Vec<usize>> = Vec::with_capacity(dax_tables.len());
    for table in dax_tables {
        let table_name = table.as_str().unwrap_or_default();
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut candidates = vec![tables_dir.join(format!("{table_name}.tmdl"))];
        if tables_dir.is_dir() {
            let mut extra = Vec::new();
            for entry in
                fs::read_dir(&tables_dir).map_err(|error| Failure::io(&tables_dir, &error))?
            {
                let entry = entry.map_err(|error| Failure::io(&tables_dir, &error))?;
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("tmdl") {
                    extra.push(path);
                }
            }
            extra.sort();
            candidates.extend(extra);
        }
        for path in candidates {
            if !seen.insert(path.clone()) || !path.is_file() {
                continue;
            }
            let pos = if let Some(&existing) = positions.get(&path) {
                existing
            } else {
                let text = read_text(&inside(&tables_dir, &path)?)?;
                let idx = files.len();
                files.push(text);
                positions.insert(path, idx);
                idx
            };
            order.push(pos);
        }
        tables.push(order);
    }
    let null_executions: Vec<Value> = vec![Value::Null; executions_plan.len()];
    let response = call_oracle(&json!({
        "protocol": PROTOCOL,
        "op": "report",
        "oracle": oracle_text,
        "manifest": manifest_text,
        "executions": null_executions,
        "tables": tables,
        "files": files,
        "oraclePath": oracle_path.to_string_lossy(),
        "migrationRoot": migration_root.to_string_lossy(),
    }))?;
    let report = response
        .get("report")
        .ok_or_else(|| Failure::new(format!("{LABEL} response missing report.")))?;
    let rendered = json_pretty(report)?;
    if let Some(report_path) = matches.get("--report") {
        write_text_file(Path::new(report_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    let success = report
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(if success { 0 } else { 1 })
}
