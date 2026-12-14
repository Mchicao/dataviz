mod pbir;

use pbir::{
    BindingInput, GeometryInput, VisualInput, finite_trunc_i64, page_id, render_page_json,
    render_pages_json, render_report_json, render_version_json, render_visual_json, visual_id,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const PROTOCOL: &str = "dataviz.pbip_pbir.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_ITEMS: usize = 65_536;
const DEADLINE: Duration = Duration::from_secs(8);

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_object<'a>(
    value: &'a Value,
    code: &'static str,
) -> Result<&'a Map<String, Value>, &'static str> {
    value.as_object().ok_or(code)
}

fn require_exact_keys(map: &Map<String, Value>, expected: &[&str]) -> Result<(), &'static str> {
    if map.len() != expected.len() || expected.iter().any(|k| !map.contains_key(*k)) {
        return Err("invalid_request_shape");
    }
    Ok(())
}

fn require_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or("invalid_field_type")
}

fn require_opt_str<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    match map.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        _ => Err("invalid_field_type"),
    }
}

fn require_array<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], &'static str> {
    let arr = map
        .get(key)
        .and_then(Value::as_array)
        .ok_or("invalid_field_type")?;
    if arr.len() > MAX_ITEMS {
        return Err("collection_budget");
    }
    Ok(arr.as_slice())
}

fn require_opt_array<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a [Value]>, &'static str> {
    match map.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_ITEMS {
                return Err("collection_budget");
            }
            Ok(Some(arr.as_slice()))
        }
        _ => Err("invalid_field_type"),
    }
}

fn require_f64(map: &Map<String, Value>, key: &str) -> Result<f64, &'static str> {
    let val = map
        .get(key)
        .and_then(Value::as_f64)
        .ok_or("invalid_field_type")?;
    if !val.is_finite() {
        return Err("non_finite_number");
    }
    Ok(val)
}

fn require_i64(map: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    match map.get(key) {
        Some(Value::Number(n)) => {
            if let Some(v) = n.as_i64() {
                Ok(v)
            } else if let Some(f) = n.as_f64() {
                finite_trunc_i64(f)
            } else {
                Err("int_overflow")
            }
        }
        _ => Err("invalid_field_type"),
    }
}

fn parse_escapes(value: &Value) -> Result<HashMap<char, String>, &'static str> {
    let obj = require_object(value, "invalid_field_type")?;
    if obj.len() > MAX_ITEMS {
        return Err("collection_budget");
    }
    let mut escapes = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let mut chars = k.chars();
        let ch = chars.next().ok_or("invalid_escapes")?;
        if chars.next().is_some() {
            return Err("invalid_escapes");
        }
        let esc = v.as_str().ok_or("invalid_escapes")?;
        escapes.insert(ch, esc.to_owned());
    }
    Ok(escapes)
}

fn parse_filter_objects(items: &[Value]) -> Result<(), &'static str> {
    for item in items {
        if !item.is_object() {
            return Err("invalid_field_type");
        }
    }
    Ok(())
}

fn parse_interaction_objects(items: &[Value]) -> Result<(), &'static str> {
    for item in items {
        let obj = require_object(item, "invalid_field_type")?;
        if obj.len() > MAX_ITEMS {
            return Err("collection_budget");
        }
        for val in obj.values() {
            if !val.is_string() {
                return Err("invalid_field_type");
            }
        }
    }
    Ok(())
}

fn parse_geometry(value: &Value) -> Result<GeometryInput, &'static str> {
    let obj = require_object(value, "invalid_field_type")?;
    require_exact_keys(obj, &["x", "y", "width", "height", "z_index"])?;
    Ok(GeometryInput {
        x: require_f64(obj, "x")?,
        y: require_f64(obj, "y")?,
        width: require_f64(obj, "width")?,
        height: require_f64(obj, "height")?,
        z_index: require_i64(obj, "z_index")?,
    })
}

fn parse_visual(value: &Value) -> Result<VisualInput, &'static str> {
    let obj = require_object(value, "invalid_field_type")?;
    require_exact_keys(obj, &["visual_id", "intent", "title", "geometry"])?;
    let geom_val = obj.get("geometry").ok_or("invalid_request_shape")?;
    Ok(VisualInput {
        visual_id: require_str(obj, "visual_id")?.to_owned(),
        intent: require_str(obj, "intent")?.to_owned(),
        title: require_str(obj, "title")?.to_owned(),
        geometry: parse_geometry(geom_val)?,
    })
}

fn parse_bindings(items: &[Value]) -> Result<Vec<BindingInput>, &'static str> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = require_object(item, "invalid_field_type")?;
        let kind = require_str(obj, "kind")?;
        if matches!(kind, "column" | "measure" | "aggregation") {
            require_exact_keys(obj, &["kind", "table", "name", "aggregation"])?;
            out.push(BindingInput {
                kind: kind.to_owned(),
                table: require_str(obj, "table")?.to_owned(),
                name: require_str(obj, "name")?.to_owned(),
                aggregation: require_opt_str(obj, "aggregation")?.map(str::to_owned),
            });
        } else {
            require_exact_keys(obj, &["kind"])?;
            out.push(BindingInput {
                kind: kind.to_owned(),
                table: String::new(),
                name: String::new(),
                aggregation: None,
            });
        }
    }
    Ok(out)
}

fn execute(input: &[u8], deadline: Instant) -> Result<Value, &'static str> {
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
    if Instant::now() > deadline {
        return Err("deadline");
    }
    let req = require_object(&root, "invalid_request_shape")?;
    let proto = req.get("protocol").and_then(Value::as_str);
    if proto != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let op = req.get("op").and_then(Value::as_str).ok_or("unknown_op")?;
    let payload = match op {
        "page_id" => {
            require_exact_keys(req, &["protocol", "op", "page_name"])?;
            let page_name = require_str(req, "page_name")?;
            json!({ "id": page_id(page_name) })
        }
        "visual_id" => {
            require_exact_keys(req, &["protocol", "op", "page_name", "visual_id"])?;
            let page_name = require_str(req, "page_name")?;
            let vid_val = require_str(req, "visual_id")?;
            json!({ "id": visual_id(page_name, vid_val) })
        }
        "render_version_json" => {
            require_exact_keys(req, &["protocol", "op"])?;
            json!({ "doc": render_version_json() })
        }
        "render_report_json" => {
            require_exact_keys(req, &["protocol", "op", "filters_annotation"])?;
            let filters = require_array(req, "filters_annotation")?;
            parse_filter_objects(filters)?;
            json!({ "doc": render_report_json(filters) })
        }
        "render_pages_json" => {
            require_exact_keys(req, &["protocol", "op", "page_ids"])?;
            let raw_ids = require_array(req, "page_ids")?;
            let mut ids = Vec::with_capacity(raw_ids.len());
            for item in raw_ids {
                ids.push(item.as_str().ok_or("invalid_field_type")?.to_owned());
            }
            json!({ "doc": render_pages_json(&ids) })
        }
        "render_page_json" => {
            require_exact_keys(
                req,
                &[
                    "protocol",
                    "op",
                    "page",
                    "pid",
                    "bridge_filters",
                    "visual_interactions",
                ],
            )?;
            let page_val = req.get("page").ok_or("invalid_request_shape")?;
            let page_obj = require_object(page_val, "invalid_field_type")?;
            require_exact_keys(page_obj, &["name", "display_name", "width", "height"])?;
            let name = require_str(page_obj, "name")?;
            let display_name = require_str(page_obj, "display_name")?;
            let width = finite_trunc_i64(require_f64(page_obj, "width")?)?;
            let height = finite_trunc_i64(require_f64(page_obj, "height")?)?;
            let pid = require_str(req, "pid")?;
            let bridge_filters = require_opt_array(req, "bridge_filters")?;
            if let Some(items) = bridge_filters {
                parse_filter_objects(items)?;
            }
            let visual_interactions = require_opt_array(req, "visual_interactions")?;
            if let Some(items) = visual_interactions {
                parse_interaction_objects(items)?;
            }
            json!({
                "doc": render_page_json(
                    name,
                    display_name,
                    width,
                    height,
                    pid,
                    bridge_filters,
                    visual_interactions,
                )
            })
        }
        "render_visual_json" => {
            require_exact_keys(
                req,
                &[
                    "protocol",
                    "op",
                    "page_name",
                    "visual",
                    "resolved_bindings",
                    "filters",
                    "escapes",
                ],
            )?;
            let page_name = require_str(req, "page_name")?;
            let visual_val = req.get("visual").ok_or("invalid_request_shape")?;
            let visual = parse_visual(visual_val)?;
            let raw_bindings = require_array(req, "resolved_bindings")?;
            let bindings = parse_bindings(raw_bindings)?;
            let filters = require_opt_array(req, "filters")?;
            if let Some(items) = filters {
                parse_filter_objects(items)?;
            }
            let escapes_val = req.get("escapes").ok_or("invalid_request_shape")?;
            let escapes = parse_escapes(escapes_val)?;
            let (doc, notes) =
                render_visual_json(page_name, &visual, &bindings, filters, &escapes)?;
            json!({ "doc": doc, "notes": notes })
        }
        _ => return Err("unknown_op"),
    };
    if Instant::now() > deadline {
        return Err("deadline");
    }
    Ok(envelope("ok", payload))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(code) => envelope("rejected", json!({ "reason": code })),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
