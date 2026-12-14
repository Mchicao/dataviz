mod builders;
mod mapper;
mod py;
mod text;

use mapper::{Mapper, map_visual_type};
use py::Res;
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.visual_creator.v1";
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 2_000_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_ITEMS: usize = 65_536;

const TEXTBOX_KEYS: [&str; 12] = [
    "protocol",
    "op",
    "visual_id",
    "text",
    "x",
    "y",
    "width",
    "height",
    "z",
    "font_size",
    "background",
    "show",
];
const SLICER_KEYS: [&str; 12] = [
    "protocol",
    "op",
    "visual_id",
    "table",
    "field",
    "title",
    "selected_value",
    "x",
    "y",
    "width",
    "height",
    "z",
];
const VISUAL_KEYS: [&str; 10] = [
    "protocol",
    "op",
    "mapper",
    "visual_id",
    "x",
    "y",
    "width",
    "height",
    "z",
    "filter_names",
];
const MAPPER_KEYS: [&str; 6] = [
    "sheet",
    "tabla_pbi",
    "columnas_map",
    "measures_map",
    "pbi_type",
    "dropped_fields",
];

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Res<()> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn object<'a>(obj: &'a Map<String, Value>, key: &str) -> Res<&'a Map<String, Value>> {
    obj.get(key)
        .and_then(Value::as_object)
        .ok_or("bad_object_field")
}

fn string_map<'a>(obj: &'a Map<String, Value>, key: &str) -> Res<&'a Map<String, Value>> {
    let map = object(obj, key)?;
    if map.len() > MAX_ITEMS || !map.values().all(Value::is_string) {
        return Err("bad_string_map");
    }
    Ok(map)
}

fn string_list(obj: &Map<String, Value>, key: &str) -> Res<Vec<String>> {
    let items = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or("bad_string_list")?;
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or("bad_string_list"))
        .collect()
}

fn build_mapper<'a>(state: &'a Map<String, Value>, names: Vec<String>) -> Res<Mapper<'a>> {
    require_keys(state, &MAPPER_KEYS)?;
    let tabla_pbi = match state.get("tabla_pbi") {
        Some(Value::Null) => None,
        Some(Value::String(table)) => Some(table.as_str()),
        _ => return Err("bad_tabla_pbi"),
    };
    let pbi_type = state
        .get("pbi_type")
        .and_then(Value::as_str)
        .ok_or("bad_pbi_type")?;
    Ok(Mapper::new(
        object(state, "sheet")?,
        tabla_pbi,
        string_map(state, "columnas_map")?,
        string_map(state, "measures_map")?,
        pbi_type,
        string_list(state, "dropped_fields")?,
        names,
    ))
}

fn execute(input: &[u8]) -> Res<Value> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let policy = dataviz_json::Policy {
        big_int: dataviz_json::BigInt::Reject("json_integer_budget"),
        negative_zero: dataviz_json::NegativeZero::Reject("json_integer_budget"),
        ..dataviz_json::Policy::DEFAULT
    };
    let value = dataviz_json::parse_with(input, &limits, &policy)?;
    let request = value.as_object().ok_or("bad_request")?;
    if request.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    match request
        .get("op")
        .and_then(Value::as_str)
        .ok_or("missing_op")?
    {
        "map_visual_type" => {
            require_keys(request, &["protocol", "op", "sheet"])?;
            let pbi_type = map_visual_type(object(request, "sheet")?)?;
            Ok(envelope("ok", json!({"pbi_type": pbi_type})))
        }
        "get_pbi_field_name" => {
            require_keys(request, &["protocol", "op", "mapper", "tableau_field"])?;
            let field = request
                .get("tableau_field")
                .and_then(Value::as_str)
                .ok_or("bad_tableau_field")?;
            let mut mapper = build_mapper(object(request, "mapper")?, Vec::new())?;
            let resolved = mapper.get_pbi_field_name(field)?;
            Ok(envelope(
                "ok",
                json!({"field": resolved, "dropped_fields": mapper.dropped_fields}),
            ))
        }
        "get_visual_json" => {
            require_keys(request, &VISUAL_KEYS)?;
            let names = string_list(request, "filter_names")?;
            let mut mapper = build_mapper(object(request, "mapper")?, names)?;
            let position = ["x", "y", "width", "height", "z"].map(|key| &request[key]);
            let visual = mapper.get_visual_json(&request["visual_id"], position)?;
            Ok(envelope(
                "ok",
                json!({
                    "visual": visual,
                    "all_filters": mapper.all_filters,
                    "dropped_fields": mapper.dropped_fields,
                }),
            ))
        }
        "build_textbox_json" => {
            require_keys(request, &TEXTBOX_KEYS)?;
            let visual = builders::build_textbox_json(request)?;
            Ok(envelope("ok", json!({"visual": visual})))
        }
        "build_slicer_json" => {
            require_keys(request, &SLICER_KEYS)?;
            let visual = builders::build_slicer_json(request)?;
            Ok(envelope("ok", json!({"visual": visual})))
        }
        _ => Err("unsupported_op"),
    }
}

fn rejected(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&envelope("rejected", json!({"reason": reason}))).unwrap_or_default()
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => return rejected(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(encoded) if encoded.len() <= MAX_OUTPUT_BYTES => encoded,
        Ok(_) => rejected("output_budget"),
        Err(_) => rejected("encode_error"),
    }
}
