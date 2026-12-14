mod path_traversal;

use path_traversal::{
    ZipEntry, check_containment, safe_join_prepare, sanitize_relative_path, validate_zip_entries,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_path_traversal.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;
pub const MAX_ZIP_ENTRIES: usize = 100_000;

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
            "class": "PathTraversalError",
            "message": message,
        }),
    )
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    let Some(Value::String(s)) = obj.get(key) else {
        return Err("bad_str_field");
    };
    if s.len() > MAX_STRING {
        return Err("string_budget");
    }
    Ok(s.as_str())
}

fn opt_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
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

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
}

fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, &'static str> {
    obj.get(key).and_then(Value::as_u64).ok_or("bad_uint_field")
}

fn req_finite_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_f64) else {
        return Err("bad_float_field");
    };
    if !val.is_finite() {
        return Err("non_finite_float");
    }
    Ok(val)
}

fn parse_zip_entries<'a>(obj: &'a Map<String, Value>) -> Result<Vec<ZipEntry<'a>>, &'static str> {
    let Some(Value::Array(items)) = obj.get("entries") else {
        return Err("bad_entries_field");
    };
    if items.len() > MAX_ZIP_ENTRIES {
        return Err("entries_budget");
    }
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let Some(entry_obj) = item.as_object() else {
            return Err("bad_entry_item");
        };
        require_keys(
            entry_obj,
            &["filename", "external_attr", "file_size", "compress_size"],
        )?;
        entries.push(ZipEntry {
            filename: req_str(entry_obj, "filename")?,
            external_attr: req_u64(entry_obj, "external_attr")?,
            file_size: req_u64(entry_obj, "file_size")?,
            compress_size: req_u64(entry_obj, "compress_size")?,
        });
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
        "sanitize_relative_path" => {
            require_keys(obj, &["protocol", "op", "path"])?;
            let path = opt_str_field(obj, "path")?;
            Ok(match sanitize_relative_path(path) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(&message),
            })
        }
        "safe_join" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "base_dir",
                    "target_path",
                    "resolved_target",
                    "is_windows",
                ],
            )?;
            let base_dir = req_str(obj, "base_dir")?;
            if base_dir.is_empty() {
                return Err("bad_base_dir");
            }
            let target_path = opt_str_field(obj, "target_path")?;
            let resolved_target = opt_str_field(obj, "resolved_target")?;
            let is_windows = req_bool(obj, "is_windows")?;
            if let Some(resolved) = resolved_target {
                Ok(match check_containment(base_dir, resolved, is_windows) {
                    Ok(()) => envelope("ok", json!({"contained": true})),
                    Err(message) => oracle_error(&message),
                })
            } else {
                Ok(match safe_join_prepare(base_dir, target_path, is_windows) {
                    Ok(cleaned_rel) => envelope("ok", json!({"cleaned_rel": cleaned_rel})),
                    Err(message) => oracle_error(&message),
                })
            }
        }
        "validate_zip_archive" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "entries",
                    "max_uncompressed_bytes",
                    "max_files",
                    "max_ratio",
                ],
            )?;
            let entries = parse_zip_entries(obj)?;
            let max_uncompressed_bytes = req_i64(obj, "max_uncompressed_bytes")?;
            let max_files = req_i64(obj, "max_files")?;
            let max_ratio = req_finite_f64(obj, "max_ratio")?;
            Ok(
                match validate_zip_entries(&entries, max_uncompressed_bytes, max_files, max_ratio) {
                    Ok(safe_entries) => envelope("ok", json!({"result": safe_entries})),
                    Err(message) => oracle_error(&message),
                },
            )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn call(req: Value) -> Value {
        let raw = serde_json::to_vec(&req).unwrap();
        serde_json::from_slice(&run(&raw)).unwrap()
    }

    #[test]
    fn rejects_duplicate_keys_and_trailing_data() {
        let dup = br#"{"protocol":"dataviz.service_path_traversal.v1","op":"sanitize_relative_path","path":"a.txt","op":"sanitize_relative_path"}"#;
        let out: Value = serde_json::from_slice(&run(dup)).unwrap();
        assert_eq!(out["status"], "rejected");
        assert_eq!(out["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_path_traversal.v1","op":"sanitize_relative_path","path":"a.txt"}{}"#;
        let out_trailing: Value = serde_json::from_slice(&run(trailing)).unwrap();
        assert_eq!(out_trailing["status"], "rejected");
        assert_eq!(out_trailing["reason"], "json_trailing_data");
    }

    #[test]
    fn sanitizes_relative_paths_and_rejects_traversal() {
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "  sub\\./folder/file.twbx  ",
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"], "sub/folder/file.twbx");

        let dot_only = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "./.",
        }));
        assert_eq!(dot_only["status"], "ok");
        assert_eq!(dot_only["result"], "");

        let unc = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "\x2f\x2fserver/share/file",
        }));
        assert_eq!(unc["status"], "oracle_error");
        assert_eq!(unc["class"], "PathTraversalError");
        assert_eq!(unc["message"], "UNC and device paths are forbidden.");

        let drive = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "C:\\Users\\test.txt",
        }));
        assert_eq!(drive["status"], "oracle_error");
        assert_eq!(drive["message"], "Absolute paths are forbidden.");

        let dotdot = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "a\\..\\b",
        }));
        assert_eq!(dotdot["status"], "oracle_error");
        assert_eq!(
            dotdot["message"],
            "Directory traversal ('..') is forbidden."
        );

        let reserved = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "dir/con.txt",
        }));
        assert_eq!(reserved["status"], "oracle_error");
        assert_eq!(
            reserved["message"],
            "Reserved device name 'con.txt' is forbidden."
        );

        let nul = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": "file\0.txt",
        }));
        assert_eq!(nul["status"], "oracle_error");
        assert_eq!(nul["message"], "Null bytes in path are forbidden.");

        let empty = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": null,
        }));
        assert_eq!(empty["status"], "oracle_error");
        assert_eq!(empty["message"], "Path must not be empty.");
    }

    #[test]
    fn validates_safe_join_containment() {
        let prep = call(json!({
            "protocol": PROTOCOL,
            "op": "safe_join",
            "base_dir": "C:\\base\\dir",
            "target_path": "sub\\file.txt",
            "resolved_target": null,
            "is_windows": true,
        }));
        assert_eq!(prep["status"], "ok");
        assert_eq!(prep["cleaned_rel"], "sub/file.txt");

        let contained = call(json!({
            "protocol": PROTOCOL,
            "op": "safe_join",
            "base_dir": "C:\\Base\\Dir",
            "target_path": "sub/file.txt",
            "resolved_target": "c:\\base\\dir\\sub\\file.txt",
            "is_windows": true,
        }));
        assert_eq!(contained["status"], "ok");
        assert_eq!(contained["contained"], true);

        let escaped = call(json!({
            "protocol": PROTOCOL,
            "op": "safe_join",
            "base_dir": "C:\\Base\\Dir",
            "target_path": "sub/file.txt",
            "resolved_target": "C:\\Base\\Dir2\\file.txt",
            "is_windows": true,
        }));
        assert_eq!(escaped["status"], "oracle_error");
        assert_eq!(escaped["message"], "Path resolves outside base directory.");
    }

    #[test]
    fn validates_zip_entries_and_bombs() {
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_zip_archive",
            "entries": [
                {"filename": "folder\\data.csv", "external_attr": 0, "file_size": 100, "compress_size": 50}
            ],
            "max_uncompressed_bytes": 100_000_000,
            "max_files": 1000,
            "max_ratio": 100.0,
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"], json!(["folder/data.csv"]));

        let symlink = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_zip_archive",
            "entries": [
                {"filename": "link.txt", "external_attr": 0o120777_u64 << 16, "file_size": 10, "compress_size": 10}
            ],
            "max_uncompressed_bytes": 100_000_000,
            "max_files": 1000,
            "max_ratio": 100.0,
        }));
        assert_eq!(symlink["status"], "oracle_error");
        assert_eq!(
            symlink["message"],
            "Symbolic links in ZIP archives are forbidden."
        );

        let bomb = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_zip_archive",
            "entries": [
                {"filename": "big.txt", "external_attr": 0, "file_size": 2_000_000, "compress_size": 100}
            ],
            "max_uncompressed_bytes": 100_000_000,
            "max_files": 1000,
            "max_ratio": 100.0,
        }));
        assert_eq!(bomb["status"], "oracle_error");
        assert_eq!(
            bomb["message"],
            "Zip bomb detected (excessive compression ratio)."
        );
    }
}
