use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde_json::{Map, Value, json};

use crate::cli::{Failure, Outcome};
use crate::engine::call_engine;
use crate::fs_util::{
    check_no_linked_ancestors, decode_utf8_strip_bom, is_symlink_or_junction, read_bounded_bytes,
    sha256_lower_hex,
};

pub const MAX_DAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TMDL_FILES: usize = 4_096;

pub fn read_json_file(path: &Path, max_bytes: usize, label: &str) -> Outcome<Value> {
    let raw = read_bounded_bytes(path, max_bytes, label)?;
    let text = decode_utf8_strip_bom(&raw, label)?;
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(format!(
            "{label}: invalid JSON in {}: {error}",
            path.display()
        ))
    })
}

pub fn encode_tagged_scalar(value: &Value) -> Outcome<Value> {
    match value {
        Value::Null => Ok(json!(["null", null])),
        Value::Bool(flag) => Ok(json!(["bool", flag])),
        Value::Number(num) => {
            let raw = num.to_string();
            if !raw.contains(['.', 'e', 'E']) {
                let normalized = if raw == "-0" { "0" } else { raw.as_str() };
                return Ok(json!(["int", normalized]));
            }
            let fval = num
                .as_f64()
                .ok_or_else(|| Failure::new("DAX scalar number is out of f64 range."))?;
            if fval.is_finite() {
                Ok(json!(["float", fval]))
            } else if fval.is_nan() {
                Ok(json!(["nonfinite", "nan"]))
            } else if fval > 0.0 {
                Ok(json!(["nonfinite", "inf"]))
            } else {
                Ok(json!(["nonfinite", "-inf"]))
            }
        }
        Value::String(text) => Ok(json!(["str", text])),
        _ => Err(Failure::new("DAX scalar type is unsupported.")),
    }
}

fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

fn encode_expr_parts(
    map: &Map<String, Value>,
    encode_child: fn(&Value) -> Outcome<Value>,
) -> Outcome<(&str, Value, Vec<Value>)> {
    let kind = str_field(map, "kind");
    let encoded_value = if kind == "literal" {
        encode_tagged_scalar(map.get("value").unwrap_or(&Value::Null))?
    } else {
        json!(["null", null])
    };
    let mut children = Vec::new();
    if let Some(raw_children) = map.get("children").and_then(Value::as_array) {
        for child in raw_children {
            children.push(encode_child(child)?);
        }
    }
    Ok((kind, encoded_value, children))
}

pub fn encode_query_expr(value: &Value) -> Outcome<Value> {
    let map = value
        .as_object()
        .ok_or_else(|| Failure::new("DAX query expression must be a JSON object."))?;
    let (kind, encoded_value, children) = encode_expr_parts(map, encode_query_expr)?;
    Ok(json!({
        "kind": kind,
        "value": encoded_value,
        "name": str_field(map, "name"),
        "entity": str_field(map, "entity"),
        "op": str_field(map, "op"),
        "children": children,
    }))
}

pub fn encode_oracle_expr(value: &Value) -> Outcome<Value> {
    let map = value
        .as_object()
        .ok_or_else(|| Failure::new("DAX oracle expression must be a JSON object."))?;
    let (kind, encoded_value, children) = encode_expr_parts(map, encode_oracle_expr)?;
    Ok(json!({
        "kind": kind,
        "value": encoded_value,
        "op": str_field(map, "op"),
        "children": children,
    }))
}

fn encode_data_roles(value: Option<&Value>) -> Outcome<Map<String, Value>> {
    let mut roles = Map::new();
    let Some(raw) = value else {
        return Ok(roles);
    };
    if raw.is_null() {
        return Ok(roles);
    }
    let map = raw
        .as_object()
        .ok_or_else(|| Failure::new("visual.data_roles must be an object."))?;
    for (k, v) in map {
        let Some(text) = v.as_str() else {
            return Err(Failure::new("visual.data_roles values must be strings."));
        };
        roles.insert(k.clone(), Value::String(text.to_owned()));
    }
    Ok(roles)
}

fn encode_forecast(value: Option<&Value>) -> Outcome<Value> {
    let Some(raw) = value else {
        return Ok(Value::Null);
    };
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let map = raw
        .as_object()
        .ok_or_else(|| Failure::new("visual.forecast must be an object or null."))?;
    let ignore_last = map
        .get("ignore_last")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        })
        .unwrap_or(0);
    Ok(json!({
        "time_field": str_field(map, "time_field"),
        "period": str_field(map, "period"),
        "ignore_last": ignore_last,
    }))
}

fn encode_predicate(value: &Value) -> Outcome<Value> {
    let map = value
        .as_object()
        .ok_or_else(|| Failure::new("query filter predicate must be an object."))?;
    let expr = map
        .get("expression")
        .ok_or_else(|| Failure::new("query filter predicate missing expression."))?;
    let mut values = Vec::new();
    if let Some(raw_values) = map.get("values").and_then(Value::as_array) {
        for item in raw_values {
            values.push(encode_tagged_scalar(item)?);
        }
    }
    Ok(json!({
        "op": str_field(map, "op"),
        "expression": encode_query_expr(expr)?,
        "values": values,
    }))
}

fn encode_query(value: Option<&Value>) -> Outcome<Value> {
    let Some(raw) = value else {
        return Ok(Value::Null);
    };
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let map = raw
        .as_object()
        .ok_or_else(|| Failure::new("visual.query must be an object or null."))?;
    let mut select = Vec::new();
    if let Some(items) = map.get("select").and_then(Value::as_array) {
        for item in items {
            let expr = item.as_object().and_then(|obj| obj.get("expression"));
            match expr {
                Some(e) if !e.is_null() => select.push(encode_query_expr(e)?),
                _ => select.push(Value::Null),
            }
        }
    }
    let mut group_by = Vec::new();
    if let Some(items) = map.get("group_by").and_then(Value::as_array) {
        for item in items {
            group_by.push(encode_query_expr(item)?);
        }
    }
    let mut filters = Vec::new();
    if let Some(items) = map.get("filters").and_then(Value::as_array) {
        for item in items {
            filters.push(encode_predicate(item)?);
        }
    }
    Ok(json!({
        "from_datasource": str_field(map, "from_datasource"),
        "select": select,
        "group_by": group_by,
        "filters": filters,
    }))
}

pub fn encode_visuals_for_query_gen(plan: &Value) -> Outcome<Vec<Value>> {
    let visuals = plan
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("RenderPlan missing visuals list."))?;
    let mut out = Vec::with_capacity(visuals.len());
    for visual in visuals {
        let map = visual
            .as_object()
            .ok_or_else(|| Failure::new("RenderPlan visual must be an object."))?;
        out.push(json!({
            "name": str_field(map, "name"),
            "data_roles": Value::Object(encode_data_roles(map.get("data_roles"))?),
            "forecast": encode_forecast(map.get("forecast"))?,
            "query": encode_query(map.get("query"))?,
        }));
    }
    Ok(out)
}

pub fn encode_metric_names(model: &Value) -> Outcome<Vec<Value>> {
    let metrics = model
        .get("metrics")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut out = Vec::with_capacity(metrics.len());
    for metric in metrics {
        let name = metric
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new("SemanticModel metric missing name."))?;
        out.push(Value::String(name.to_owned()));
    }
    Ok(out)
}

pub fn collect_tmdl_files(pbip_root: &Path) -> Outcome<Vec<String>> {
    if !pbip_root.exists() {
        return Ok(Vec::new());
    }
    check_no_linked_ancestors(pbip_root, "PBIP root")?;
    if !pbip_root.is_dir() {
        return Ok(Vec::new());
    }
    let resolved_root =
        fs::canonicalize(pbip_root).map_err(|error| Failure::io(pbip_root, &error))?;
    let mut stack = vec![resolved_root.clone()];
    let mut paths = Vec::new();
    let mut dirs_visited = 0usize;
    while let Some(dir) = stack.pop() {
        dirs_visited += 1;
        if dirs_visited > MAX_TMDL_FILES {
            return Err(Failure::new("PBIP directory budget exceeded."));
        }
        for entry in fs::read_dir(&dir).map_err(|error| Failure::io(&dir, &error))? {
            let entry = entry.map_err(|error| Failure::io(&dir, &error))?;
            let path = entry.path();
            if is_symlink_or_junction(&path) {
                return Err(Failure::new(
                    "PBIP root must not traverse symlinks or junctions.",
                ));
            }
            let meta = fs::symlink_metadata(&path).map_err(|error| Failure::io(&path, &error))?;
            let resolved = fs::canonicalize(&path).map_err(|error| Failure::io(&path, &error))?;
            if !resolved.starts_with(&resolved_root) {
                return Err(Failure::new("PBIP entry escapes pbip root."));
            }
            if meta.is_dir() {
                stack.push(resolved);
            } else if meta.is_file()
                && resolved
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".tmdl"))
            {
                paths.push(resolved);
            }
        }
    }
    paths.sort();
    let mut contents = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = read_bounded_bytes(&path, MAX_DAX_FILE_BYTES, "TMDL file")?;
        contents.push(decode_utf8_strip_bom(&raw, "TMDL file")?);
    }
    Ok(contents)
}

pub fn discover_case_surrogates(pbip_root: &Path) -> Outcome<HashMap<(String, String), String>> {
    let files = collect_tmdl_files(pbip_root)?;
    if files.is_empty() {
        return Ok(HashMap::new());
    }
    let request = serde_json::to_vec(&json!({
        "protocol": dataviz_core_toolbox::PROTOCOL,
        "op": "discover_case_surrogates",
        "args": { "files": files },
    }))
    .map_err(|error| Failure::new(format!("Core toolbox request encoding failed: {error}")))?;
    let response: Value = serde_json::from_slice(&dataviz_core_toolbox::run(&request))
        .map_err(|error| Failure::new(format!("Core toolbox invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let detail = response
            .get("error")
            .or_else(|| response.get("reason"))
            .map(Value::to_string)
            .unwrap_or_else(|| "unknown".to_owned());
        return Err(Failure::new(format!(
            "discover_case_surrogates failed: {detail}"
        )));
    }
    let items = response
        .get("result")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("discover_case_surrogates response missing result."))?;
    let mut surrogates = HashMap::with_capacity(items.len());
    for item in items {
        let triple = item
            .as_array()
            .filter(|arr| arr.len() == 3)
            .ok_or_else(|| Failure::new("Invalid case surrogate triple."))?;
        let table = triple[0]
            .as_str()
            .ok_or_else(|| Failure::new("Invalid surrogate table."))?;
        let original = triple[1]
            .as_str()
            .ok_or_else(|| Failure::new("Invalid surrogate original."))?;
        let column = triple[2]
            .as_str()
            .ok_or_else(|| Failure::new("Invalid surrogate column."))?;
        surrogates.insert((table.to_owned(), original.to_owned()), column.to_owned());
    }
    Ok(surrogates)
}

pub fn generate_dax_queries(
    plan: &Value,
    model: &Value,
    case_surrogates: &HashMap<(String, String), String>,
) -> Outcome<Vec<Value>> {
    let encoded_surrogates: Vec<Value> = case_surrogates
        .iter()
        .map(|((table, field), surrogate)| json!([table, field, surrogate]))
        .collect();
    let response = call_engine(
        "DAX query generator",
        json!({
            "protocol": dataviz_dax_query_generator::PROTOCOL,
            "visuals": encode_visuals_for_query_gen(plan)?,
            "metrics": encode_metric_names(model)?,
            "case_surrogates": encoded_surrogates,
        }),
        dataviz_dax_query_generator::run,
    )?;
    response
        .get("queries")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Failure::new("DAX query generator response missing queries."))
}

pub fn extract_visual_oracles(plan: &Value, model: &Value) -> Outcome<Vec<Value>> {
    let visuals = plan
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("RenderPlan missing visuals list."))?;
    let mut encoded_visuals = Vec::with_capacity(visuals.len());
    for visual in visuals {
        let map = visual
            .as_object()
            .ok_or_else(|| Failure::new("RenderPlan visual must be an object."))?;
        encoded_visuals.push(json!({
            "name": str_field(map, "name"),
            "data_roles": Value::Object(encode_data_roles(map.get("data_roles"))?),
        }));
    }
    let metrics = model
        .get("metrics")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut encoded_metrics = Vec::with_capacity(metrics.len());
    for metric in metrics {
        let map = metric
            .as_object()
            .ok_or_else(|| Failure::new("SemanticModel metric must be an object."))?;
        let expr = map
            .get("expression")
            .ok_or_else(|| Failure::new("SemanticModel metric missing expression."))?;
        encoded_metrics.push(json!({
            "name": str_field(map, "name"),
            "expression": encode_oracle_expr(expr)?,
        }));
    }
    let response = call_engine(
        "DAX oracle",
        json!({
            "protocol": dataviz_dax_oracle::PROTOCOL,
            "visuals": encoded_visuals,
            "metrics": encoded_metrics,
        }),
        dataviz_dax_oracle::run,
    )?;
    response
        .get("oracles")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Failure::new("DAX oracle response missing oracles."))
}

pub fn compare_dax_corpus(
    oracles: &[Value],
    queries: &[Value],
    results: &Map<String, Value>,
) -> Outcome<Vec<Value>> {
    let response = call_engine(
        "DAX comparator",
        json!({
            "protocol": dataviz_dax_result_comparator::PROTOCOL,
            "op": "compare_corpus",
            "oracles": oracles,
            "queries": queries,
            "results": results,
        }),
        dataviz_dax_result_comparator::run,
    )?;
    response
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Failure::new("DAX comparator response missing results."))
}

pub fn executable_demo_payloads(inventory: &Value, root: &Path) -> BTreeMap<String, PathBuf> {
    let mut paths = BTreeMap::new();
    let Some(artifacts) = inventory.get("artifacts").and_then(Value::as_array) else {
        return paths;
    };
    for artifact in artifacts {
        let Some(obj) = artifact.as_object() else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("web_payload")
            || obj.get("executable").and_then(Value::as_bool) != Some(true)
        {
            continue;
        }
        let Some(case_id) = obj.get("case_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_path) = obj.get("path").and_then(Value::as_str) else {
            continue;
        };
        let candidate = Path::new(raw_path);
        let full = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        };
        let case_dir = if full.file_name().and_then(|n| n.to_str()) == Some("payload.json") {
            full.parent().map(Path::to_path_buf).unwrap_or(full)
        } else {
            full
        };
        paths.insert(case_id.to_owned(), case_dir);
    }
    paths
}

fn resolve_source_path(source: Option<&str>, root: &Path) -> Option<PathBuf> {
    let raw = source?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(raw);
    let candidates = if path.is_absolute() {
        vec![path.to_path_buf()]
    } else {
        vec![root.join(path), path.to_path_buf()]
    };
    candidates
        .into_iter()
        .find(|candidate| !is_symlink_or_junction(candidate) && candidate.is_file())
}

fn call_web_numeric_oracle(request: Value) -> Outcome<Value> {
    let response = call_engine(
        "Web numeric oracle",
        request,
        dataviz_web_numeric_oracle::handle,
    )?;
    response
        .get("result")
        .cloned()
        .ok_or_else(|| Failure::new("Web numeric oracle response missing result."))
}

pub fn evaluate_web_numeric_corpus(
    case_paths: &BTreeMap<String, PathBuf>,
    root: &Path,
) -> Outcome<Value> {
    let mut cases = Vec::with_capacity(case_paths.len());
    for (case_id, case_dir) in case_paths {
        if is_symlink_or_junction(case_dir) {
            return Err(Failure::new(
                "Web numeric oracle refuses symlinked or junction case directory.",
            ));
        }
        let payload_path = case_dir.join("payload.json");
        let context_path = case_dir.join("query_context.json");
        let case_req = if !payload_path.is_file() || !context_path.is_file() {
            json!({
                "case_id": case_id,
                "missing": true,
            })
        } else {
            let payload_raw = read_bounded_bytes(
                &payload_path,
                dataviz_web_numeric_oracle::MAX_REQUEST_BYTES,
                "Web numeric oracle payload",
            )?;
            let context_raw = read_bounded_bytes(
                &context_path,
                dataviz_web_numeric_oracle::MAX_REQUEST_BYTES,
                "Web numeric oracle context",
            )?;
            let payload_text = decode_utf8_strip_bom(&payload_raw, "Web numeric oracle payload")?;
            let context_text = decode_utf8_strip_bom(&context_raw, "Web numeric oracle context")?;
            let payload: Value = serde_json::from_str(&payload_text).map_err(|error| {
                Failure::new(format!(
                    "Invalid JSON in {}: {error}",
                    payload_path.display()
                ))
            })?;
            let context: Value = serde_json::from_str(&context_text).map_err(|error| {
                Failure::new(format!(
                    "Invalid JSON in {}: {error}",
                    context_path.display()
                ))
            })?;
            let summary_path = case_dir.join("summary.json");
            let summary: Value = if summary_path.is_file() && !is_symlink_or_junction(&summary_path)
            {
                read_bounded_bytes(
                    &summary_path,
                    dataviz_web_numeric_oracle::MAX_REQUEST_BYTES,
                    "Web numeric oracle summary",
                )
                .ok()
                .and_then(|raw| String::from_utf8(raw).ok())
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_else(|| json!({}))
            } else {
                json!({})
            };
            let source_artifact = summary.get("source").cloned().unwrap_or(Value::Null);
            let source_sha256 = resolve_source_path(source_artifact.as_str(), root)
                .and_then(|src| fs::read(src).ok())
                .map(|bytes| Value::String(sha256_lower_hex(&bytes)))
                .unwrap_or(Value::Null);
            json!({
                "case_id": case_id,
                "missing": false,
                "payload_path": payload_path.to_string_lossy(),
                "payload_sha256": sha256_lower_hex(&payload_raw),
                "query_context_sha256": sha256_lower_hex(&context_raw),
                "source_artifact": source_artifact,
                "source_sha256": source_sha256,
                "payload": payload,
                "context": context,
            })
        };
        let evaluated = call_web_numeric_oracle(json!({
            "protocol": dataviz_web_numeric_oracle::PROTOCOL,
            "op": "evaluate_case",
            "case": case_req,
        }))?;
        cases.push(evaluated);
    }
    call_web_numeric_oracle(json!({
        "protocol": dataviz_web_numeric_oracle::PROTOCOL,
        "op": "summarize_corpus",
        "generated_at": Local::now().to_rfc3339(),
        "cases": cases,
    }))
}

pub fn build_pending_dax_report(case_paths: &BTreeMap<String, PathBuf>) -> Outcome<Value> {
    let mut cases = Vec::with_capacity(case_paths.len());
    for (case_id, case_dir) in case_paths {
        let payload_path = case_dir.join("payload.json");
        let context_path = case_dir.join("query_context.json");
        let payload_bytes = if payload_path.is_file() {
            Some(read_bounded_bytes(
                &payload_path,
                MAX_DAX_FILE_BYTES,
                "DAX pending payload",
            )?)
        } else {
            None
        };
        let context_bytes = if context_path.is_file() {
            Some(read_bounded_bytes(
                &context_path,
                MAX_DAX_FILE_BYTES,
                "DAX pending query_context",
            )?)
        } else {
            None
        };
        let payload_sha256 = payload_bytes
            .as_ref()
            .map(|raw| Value::String(sha256_lower_hex(raw)))
            .unwrap_or(Value::Null);
        let (Some(p_bytes), Some(c_bytes)) = (payload_bytes, context_bytes) else {
            cases.push(json!({
                "case_id": case_id,
                "state": "missing",
                "payload_sha256": payload_sha256,
                "error": null,
                "visuals": [],
                "metrics": [],
                "case_surrogates": [],
                "tmdl_files": [],
            }));
            continue;
        };
        let parsed = (|| -> Result<(Vec<Value>, Vec<Value>), String> {
            let p_text =
                decode_utf8_strip_bom(&p_bytes, "payload.json").map_err(|e| format!("{e:?}"))?;
            let c_text = decode_utf8_strip_bom(&c_bytes, "query_context.json")
                .map_err(|e| format!("{e:?}"))?;
            let payload: Value =
                serde_json::from_str(&p_text).map_err(|error| error.to_string())?;
            let context: Value =
                serde_json::from_str(&c_text).map_err(|error| error.to_string())?;
            let plan = payload
                .get("plan")
                .ok_or_else(|| "missing plan".to_owned())?;
            let model = context
                .get("semantic_model")
                .ok_or_else(|| "missing semantic_model".to_owned())?;
            let visuals =
                encode_visuals_for_query_gen(plan).map_err(|error| format!("{error:?}"))?;
            let metrics = encode_metric_names(model).map_err(|error| format!("{error:?}"))?;
            Ok((visuals, metrics))
        })();
        match parsed {
            Ok((visuals, metrics)) => {
                cases.push(json!({
                    "case_id": case_id,
                    "state": "ready",
                    "payload_sha256": payload_sha256,
                    "error": null,
                    "visuals": visuals,
                    "metrics": metrics,
                    "case_surrogates": [],
                    "tmdl_files": [],
                }));
            }
            Err(err) => {
                cases.push(json!({
                    "case_id": case_id,
                    "state": "error",
                    "payload_sha256": payload_sha256,
                    "error": format!("error generando: {err}"),
                    "visuals": [],
                    "metrics": [],
                    "case_surrogates": [],
                    "tmdl_files": [],
                }));
            }
        }
    }
    let response = call_engine(
        "DAX pending corpus",
        json!({
            "protocol": dataviz_dax_pending_corpus::PROTOCOL,
            "op": "build_pending_dax_report",
            "generated_at": Local::now().to_rfc3339(),
            "cases": cases,
        }),
        dataviz_dax_pending_corpus::run,
    )?;
    response
        .get("report")
        .cloned()
        .ok_or_else(|| Failure::new("DAX pending corpus response missing report."))
}
