mod analyzer;

use std::collections::{BTreeMap, BTreeSet};

use analyzer::{FileEntry, ReportUsageInput, analyze_usage, scan_visuals, usage_to_dict};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.report_usage_analyzer.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 128;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_PBIR_DEPTH: usize = 128;
pub const MAX_PBIR_NODES: usize = 1_000_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_opt_str(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(s) = val.as_str() else {
        return Err("bad_string_field");
    };
    if s.len() > max_len {
        return Err("string_budget");
    }
    Ok(Some(s.to_owned()))
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    Ok(items)
}

fn req_str_vec(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let items = req_array(obj, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn req_str_map(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<BTreeMap<String, String>, &'static str> {
    let Some(map) = obj.get(key).and_then(Value::as_object) else {
        return Err("bad_object_field");
    };
    if map.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if k.len() > MAX_STRING {
            return Err("string_budget");
        }
        let Some(s) = v.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn parse_file_entry(value: &Value) -> Result<FileEntry, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_file_entry_payload");
    };
    require_keys(obj, &["path", "readable", "content", "error"])?;
    Ok(FileEntry {
        path: req_str(obj, "path", MAX_STRING)?.to_owned(),
        readable: req_bool(obj, "readable")?,
        content: req_str(obj, "content", MAX_STRING)?.to_owned(),
        error: req_opt_str(obj, "error", MAX_STRING)?,
    })
}

fn parse_usage_input(value: &Value) -> Result<ReportUsageInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_usage_payload");
    };
    require_keys(
        obj,
        &[
            "report_name",
            "used_columns",
            "used_measures",
            "scanned_files",
            "errors",
            "evidence",
        ],
    )?;
    let raw_evidence = req_array(obj, "evidence")?;
    let mut evidence = Vec::with_capacity(raw_evidence.len());
    for item in raw_evidence {
        if !item.is_object() {
            return Err("bad_evidence_item");
        }
        evidence.push(item.clone());
    }
    Ok(ReportUsageInput {
        report_name: req_str(obj, "report_name", MAX_STRING)?.to_owned(),
        used_columns: req_str_vec(obj, "used_columns")?,
        used_measures: req_str_vec(obj, "used_measures")?,
        scanned_files: req_str_vec(obj, "scanned_files")?,
        errors: req_str_vec(obj, "errors")?,
        evidence,
    })
}

fn dispatch(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let root = dataviz_json::parse(input, &limits)?;
    let Some(obj) = root.as_object() else {
        return Err("request_not_object");
    };
    if req_str(obj, "protocol", 64)? != PROTOCOL {
        return Err("bad_protocol");
    }
    match req_str(obj, "op", 64)? {
        "analyze_usage" => {
            require_keys(obj, &["protocol", "op", "files"])?;
            let raw_files = req_array(obj, "files")?;
            let mut files = Vec::with_capacity(raw_files.len());
            for item in raw_files {
                files.push(parse_file_entry(item)?);
            }
            let usage = analyze_usage(&files);
            Ok(envelope("ok", json!({ "usage": usage })))
        }
        "scan_visuals" => {
            require_keys(obj, &["protocol", "op", "node", "source_entities"])?;
            let Some(node) = obj.get("node") else {
                return Err("missing_node");
            };
            let source_entities = req_str_map(obj, "source_entities")?;
            let mut cols = BTreeSet::new();
            let mut measures = BTreeSet::new();
            scan_visuals(
                node,
                &source_entities,
                &mut cols,
                &mut measures,
                MAX_PBIR_DEPTH,
            );
            let used_columns: Vec<String> = cols.into_iter().collect();
            let used_measures: Vec<String> = measures.into_iter().collect();
            Ok(envelope(
                "ok",
                json!({ "used_columns": used_columns, "used_measures": used_measures }),
            ))
        }
        "to_dict" => {
            require_keys(obj, &["protocol", "op", "usage", "local_only", "cwd"])?;
            let Some(usage_val) = obj.get("usage") else {
                return Err("missing_usage");
            };
            let usage = parse_usage_input(usage_val)?;
            let local_only = req_bool(obj, "local_only")?;
            let cwd = req_str(obj, "cwd", MAX_STRING)?;
            let result = usage_to_dict(&usage, local_only, cwd);
            Ok(envelope("ok", json!({ "result": result })))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({ "reason": reason })),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
