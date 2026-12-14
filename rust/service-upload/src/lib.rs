mod upload;

use serde_json::{Map, Value, json};
use upload::{
    BatchEntry, DeclaredSize, FileMeta, validate_batch, validate_file_metadata, validate_filename,
    validate_stream_bounds,
};

pub const PROTOCOL: &str = "dataviz.service_upload.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;
pub const MAX_ALLOWLIST_ITEMS: usize = 16_384;
pub const MAX_BATCH_ENTRIES: usize = 100_000;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn oracle_error(message: &str) -> Value {
    envelope(
        "oracle_error",
        json!({
            "class": "UploadError",
            "message": message,
        }),
    )
}

fn meta_json(meta: &FileMeta) -> Value {
    json!({
        "filename": meta.filename,
        "content_type": meta.content_type,
        "size": meta.size,
    })
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn opt_str_value(val: &Value) -> Result<Option<&str>, &'static str> {
    match val {
        Value::String(s) => {
            if s.len() > MAX_STRING {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        Value::Null => Ok(None),
        _ => Err("bad_opt_str_field"),
    }
}

fn opt_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    opt_str_value(val)
}

fn req_i128(obj: &Map<String, Value>, key: &str) -> Result<i128, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    if let Some(v) = val.as_i64() {
        Ok(i128::from(v))
    } else if let Some(v) = val.as_u64() {
        Ok(i128::from(v))
    } else {
        Err("bad_int_field")
    }
}

fn parse_declared_size(val: &Value) -> DeclaredSize {
    if let Some(v) = val.as_i64() {
        DeclaredSize::Valid(i128::from(v))
    } else if let Some(v) = val.as_u64() {
        DeclaredSize::Valid(i128::from(v))
    } else {
        DeclaredSize::NotInteger
    }
}

fn parse_allowlist(obj: &Map<String, Value>) -> Result<Vec<&str>, &'static str> {
    let Some(Value::Array(items)) = obj.get("allowed_content_types") else {
        return Err("bad_allowlist_field");
    };
    if items.len() > MAX_ALLOWLIST_ITEMS {
        return Err("allowlist_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_allowlist_item");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s);
    }
    Ok(out)
}

fn parse_batch_entries(obj: &Map<String, Value>) -> Result<Vec<BatchEntry<'_>>, &'static str> {
    let Some(Value::Array(items)) = obj.get("entries") else {
        return Err("bad_entries_field");
    };
    if items.len() > MAX_BATCH_ENTRIES {
        return Err("entries_budget");
    }
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Null => entries.push(BatchEntry::Malformed),
            Value::Array(tuple) if tuple.len() == 3 => {
                let filename = opt_str_value(&tuple[0])?;
                let content_type = opt_str_value(&tuple[1])?;
                let declared_size = parse_declared_size(&tuple[2]);
                entries.push(BatchEntry::Item {
                    filename,
                    content_type,
                    declared_size,
                });
            }
            _ => return Err("bad_entry_item"),
        }
    }
    Ok(entries)
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "validate_filename" => {
            require_keys(obj, &["protocol", "op", "filename", "max_length"])?;
            let filename = opt_str_field(obj, "filename")?;
            let max_length = req_i128(obj, "max_length")?;
            Ok(match validate_filename(filename, max_length) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(&message),
            })
        }
        "validate_file_metadata" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "filename",
                    "content_type",
                    "declared_size",
                    "allowed_content_types",
                    "max_individual_size",
                    "max_filename_length",
                ],
            )?;
            let filename = opt_str_field(obj, "filename")?;
            let content_type = opt_str_field(obj, "content_type")?;
            let declared_size =
                parse_declared_size(obj.get("declared_size").ok_or("missing_field")?);
            let allowed = parse_allowlist(obj)?;
            let max_individual_size = req_i128(obj, "max_individual_size")?;
            let max_filename_length = req_i128(obj, "max_filename_length")?;
            Ok(
                match validate_file_metadata(
                    filename,
                    content_type,
                    declared_size,
                    &allowed,
                    max_individual_size,
                    max_filename_length,
                ) {
                    Ok(meta) => envelope("ok", json!({"meta": meta_json(&meta)})),
                    Err(message) => oracle_error(&message),
                },
            )
        }
        "validate_batch" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "entries",
                    "allowed_content_types",
                    "max_individual_size",
                    "max_total_size",
                    "max_file_count",
                    "max_filename_length",
                ],
            )?;
            let entries = parse_batch_entries(obj)?;
            let allowed = parse_allowlist(obj)?;
            let max_individual_size = req_i128(obj, "max_individual_size")?;
            let max_total_size = req_i128(obj, "max_total_size")?;
            let max_file_count = req_i128(obj, "max_file_count")?;
            let max_filename_length = req_i128(obj, "max_filename_length")?;
            Ok(
                match validate_batch(
                    &entries,
                    &allowed,
                    max_individual_size,
                    max_total_size,
                    max_file_count,
                    max_filename_length,
                ) {
                    Ok(metas) => {
                        let out: Vec<Value> = metas.iter().map(meta_json).collect();
                        envelope("ok", json!({"metas": out}))
                    }
                    Err(message) => oracle_error(&message),
                },
            )
        }
        "validate_stream_bounds" => {
            require_keys(obj, &["protocol", "op", "max_bytes", "chunk_size"])?;
            let max_bytes = req_i128(obj, "max_bytes")?;
            let chunk_size = req_i128(obj, "chunk_size")?;
            let max_bytes_i64 = i64::try_from(max_bytes).map_err(|_| "bad_int_field")?;
            let chunk_size_i64 = i64::try_from(chunk_size).map_err(|_| "bad_int_field")?;
            Ok(match validate_stream_bounds(max_bytes, chunk_size) {
                Ok(()) => envelope(
                    "ok",
                    json!({"max_bytes": max_bytes_i64, "chunk_size": chunk_size_i64}),
                ),
                Err(message) => oracle_error(&message),
            })
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
