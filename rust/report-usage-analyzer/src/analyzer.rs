use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use dataviz_json as strict_json;
use dataviz_pycompat::truthy as is_truthy;

use crate::{MAX_INPUT_BYTES, MAX_PBIR_DEPTH, MAX_PBIR_NODES};

pub const ANALYZER_VERSION: &str = "1.1.0";
pub const REDACTED_PATH: &str = "[REDACTED_PATH]";

pub struct FileEntry {
    pub path: String,
    pub readable: bool,
    pub content: String,
    pub error: Option<String>,
}

pub struct ReportUsageInput {
    pub report_name: String,
    pub used_columns: Vec<String>,
    pub used_measures: Vec<String>,
    pub scanned_files: Vec<String>,
    pub errors: Vec<String>,
    pub evidence: Vec<Value>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn file_basename(file_path: &str) -> String {
    Path::new(file_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_owned()
}

fn safe_locator(file_path: &str, local_only: bool) -> String {
    if !local_only {
        return file_basename(file_path);
    }
    if file_path.is_empty() {
        return ".".to_owned();
    }
    let normalized: PathBuf = Path::new(file_path).components().collect();
    let s = normalized.to_string_lossy().into_owned();
    if s.is_empty() { ".".to_owned() } else { s }
}

fn first_truthy<'a>(first: Option<&'a Value>, second: Option<&'a Value>) -> Option<&'a Value> {
    match first {
        Some(val) if is_truthy(val) => Some(val),
        _ => second,
    }
}

fn py_scalar_str(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Bool(true) => Some("True".to_owned()),
        Value::Bool(false) => Some("False".to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn field_table(
    descriptor: &Map<String, Value>,
    source_entities: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(direct) = first_truthy(descriptor.get("Entity"), descriptor.get("Table"))
        && let Some(s) = direct.as_str()
        && !s.is_empty()
    {
        return Some(s.to_owned());
    }
    let expression = descriptor.get("Expression")?.as_object()?;
    let source_ref = expression.get("SourceRef")?.as_object()?;
    let source = first_truthy(source_ref.get("Source"), source_ref.get("Entity"))?;
    let source_str = source.as_str()?;
    Some(
        source_entities
            .get(source_str)
            .cloned()
            .unwrap_or_else(|| source_str.to_owned()),
    )
}

fn scan_field(
    field_node: &Map<String, Value>,
    source_entities: &BTreeMap<String, String>,
    columns: &mut BTreeSet<String>,
    measures: &mut BTreeSet<String>,
    remaining_depth: usize,
) {
    if remaining_depth == 0 {
        return;
    }
    for (kind, is_measure) in [("Column", false), ("Measure", true)] {
        let Some(descriptor) = field_node.get(kind).and_then(Value::as_object) else {
            continue;
        };
        let name = first_truthy(descriptor.get("Property"), descriptor.get("Name"));
        let table = field_table(descriptor, source_entities);
        if let (Some(Value::String(name_str)), Some(table_str)) = (name, table)
            && !name_str.is_empty()
            && !table_str.is_empty()
        {
            let entry = format!("{table_str}[{name_str}]");
            if is_measure {
                measures.insert(entry);
            } else {
                columns.insert(entry);
            }
        }
    }

    if let Some(aggregation) = field_node.get("Aggregation").and_then(Value::as_object) {
        if let Some(expression) = aggregation.get("Expression").and_then(Value::as_object) {
            scan_field(
                expression,
                source_entities,
                columns,
                measures,
                remaining_depth - 1,
            );
        } else {
            let name = first_truthy(aggregation.get("Property"), aggregation.get("Name"));
            let table = field_table(aggregation, source_entities);
            if let (Some(Value::String(name_str)), Some(table_str)) = (name, table)
                && !name_str.is_empty()
                && !table_str.is_empty()
            {
                columns.insert(format!("{table_str}[{name_str}]"));
            }
        }
    }
}

pub fn scan_visuals(
    json_node: &Value,
    source_entities: &BTreeMap<String, String>,
    columns: &mut BTreeSet<String>,
    measures: &mut BTreeSet<String>,
    remaining_depth: usize,
) {
    if remaining_depth == 0 {
        return;
    }
    match json_node {
        Value::Object(map) => {
            let mut updated_entities: Option<BTreeMap<String, String>> = None;
            if let Some(Value::Array(from_list)) = map.get("From") {
                for item in from_list {
                    if let Some(item_obj) = item.as_object() {
                        let alias = item_obj.get("Name");
                        let entity = first_truthy(item_obj.get("Entity"), item_obj.get("Table"));
                        if let (Some(Value::String(a)), Some(Value::String(e))) = (alias, entity) {
                            let entities =
                                updated_entities.get_or_insert_with(|| source_entities.clone());
                            entities.insert(a.clone(), e.clone());
                        }
                    }
                }
            }
            let active_entities = updated_entities.as_ref().unwrap_or(source_entities);

            let table = first_truthy(map.get("Entity"), map.get("Table"));
            let measure = first_truthy(map.get("Measure"), map.get("MeasureName"));
            if let (Some(Value::String(m_str)), Some(t_val)) = (measure, table)
                && is_truthy(t_val)
                && let Some(t_str) = py_scalar_str(t_val)
            {
                measures.insert(format!("{t_str}[{m_str}]"));
            }

            let has_prop_or_col = map.contains_key("Property") || map.contains_key("Column");
            let measure_is_truthy = measure.is_some_and(is_truthy);
            if let Some(t_val) = table
                && is_truthy(t_val)
                && has_prop_or_col
                && !measure_is_truthy
            {
                let col = first_truthy(map.get("Property"), map.get("Column"));
                if let Some(Value::String(c_str)) = col
                    && !c_str.is_empty()
                    && let Some(t_str) = py_scalar_str(t_val)
                {
                    columns.insert(format!("{t_str}[{c_str}]"));
                }
            }

            if let Some(field_node) = map.get("field").and_then(Value::as_object) {
                scan_field(
                    field_node,
                    active_entities,
                    columns,
                    measures,
                    remaining_depth - 1,
                );
            }

            if let Some(Value::String(config_str)) = map.get("config") {
                let config_limits = strict_json::Limits {
                    max_depth: remaining_depth,
                    max_nodes: MAX_PBIR_NODES,
                    max_string: MAX_INPUT_BYTES,
                    max_number_len: 4400,
                };
                if let Ok(config_data) = strict_json::parse(config_str.as_bytes(), &config_limits) {
                    let empty = BTreeMap::new();
                    scan_visuals(&config_data, &empty, columns, measures, remaining_depth - 1);
                }
            }

            for value in map.values() {
                scan_visuals(
                    value,
                    active_entities,
                    columns,
                    measures,
                    remaining_depth - 1,
                );
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_visuals(
                    item,
                    source_entities,
                    columns,
                    measures,
                    remaining_depth - 1,
                );
            }
        }
        _ => {}
    }
}

pub fn analyze_usage(files: &[FileEntry]) -> Value {
    let mut used_cols = BTreeSet::new();
    let mut used_measures = BTreeSet::new();
    let mut scanned_files = Vec::new();
    let mut errors = Vec::new();
    let mut evidence = Vec::new();

    let pbir_limits = strict_json::Limits {
        max_depth: MAX_PBIR_DEPTH,
        max_nodes: MAX_PBIR_NODES,
        max_string: MAX_INPUT_BYTES,
        max_number_len: 4400,
    };
    let empty_entities = BTreeMap::new();

    for entry in files {
        if !entry.readable {
            let err_msg = entry.error.as_deref().unwrap_or("unreadable file");
            errors.push(format!("{}: {}", entry.path, err_msg));
            continue;
        }
        match strict_json::parse(entry.content.as_bytes(), &pbir_limits) {
            Ok(data) => {
                scan_visuals(
                    &data,
                    &empty_entities,
                    &mut used_cols,
                    &mut used_measures,
                    MAX_PBIR_DEPTH,
                );
                scanned_files.push(entry.path.clone());
                evidence.push(json!({
                    "artifact_hash": sha256_hex(entry.content.as_bytes()),
                    "locator": file_basename(&entry.path),
                    "diagnostic": "PBIR definition scanned",
                    "analyzer_version": ANALYZER_VERSION,
                }));
            }
            Err(err) => {
                errors.push(format!("{}: {}", entry.path, err));
            }
        }
    }

    let used_columns: Vec<String> = used_cols.into_iter().collect();
    let used_measures: Vec<String> = used_measures.into_iter().collect();

    json!({
        "report_name": "Analyzed Report",
        "used_columns": used_columns,
        "used_measures": used_measures,
        "scanned_files": scanned_files,
        "errors": errors,
        "evidence": evidence,
    })
}

pub fn usage_to_dict(usage: &ReportUsageInput, local_only: bool, cwd: &str) -> Value {
    let mut used_columns = usage.used_columns.clone();
    used_columns.sort();
    used_columns.dedup();

    let mut used_measures = usage.used_measures.clone();
    used_measures.sort();
    used_measures.dedup();

    let mut scanned_files: Vec<String> = usage
        .scanned_files
        .iter()
        .map(|file_path| safe_locator(file_path, local_only))
        .collect();
    scanned_files.sort();

    let errors: Vec<String> = usage
        .errors
        .iter()
        .map(|error| {
            if local_only || cwd.is_empty() {
                error.clone()
            } else {
                error.replace(cwd, REDACTED_PATH)
            }
        })
        .collect();

    json!({
        "report_name": usage.report_name,
        "used_columns": used_columns,
        "used_measures": used_measures,
        "scanned_files": scanned_files,
        "errors": errors,
        "coverage": {
            "status": "incomplete",
            "complete": false,
            "scanned_files": usage.scanned_files.len(),
            "reason": "Only discoverable PBIR JSON definitions were scanned."
        },
        "evidence": usage.evidence,
    })
}
