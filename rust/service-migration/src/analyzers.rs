use std::path::Path;

use dataviz_core_pbi_analyzers::{PROTOCOL, process};
use serde_json::{Value, json};

use crate::paths::{path_name, posix_relative};
use crate::pyjson::python_repr;

#[derive(Debug)]
pub struct AnalyzerFailure;

fn execute(operation: &str, payload: &Value) -> Result<Value, AnalyzerFailure> {
    let request = json!({"protocol": PROTOCOL, "op": operation, "payload": payload});
    let request = serde_json::to_vec(&request).map_err(|_| AnalyzerFailure)?;
    let mut response = process(&request);
    if response["status"] != "ok" {
        return Err(AnalyzerFailure);
    }
    response
        .as_object_mut()
        .and_then(|fields| fields.shift_remove("result"))
        .ok_or(AnalyzerFailure)
}

pub fn sanitize_artifact_path(
    source_path: &Path,
    workspace_root: &Path,
) -> Result<String, AnalyzerFailure> {
    let candidate = posix_relative(source_path, workspace_root)
        .filter(|relative| !relative.is_empty())
        .unwrap_or_else(|| path_name(source_path));
    let payload = json!({"path": candidate, "path_repr": python_repr(&candidate)});
    match execute("provenance_hash_and_sanitize", &payload)? {
        Value::String(path) => Ok(path),
        _ => Err(AnalyzerFailure),
    }
}
