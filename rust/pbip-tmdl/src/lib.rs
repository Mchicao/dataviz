mod tmdl;

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tmdl::{
    DatasetInput, EntityInput, Fail, FieldInput, MeasureInput, ParameterDefInput,
    ParameterMeasureInput, RelationshipInput, render_model_tmdl, render_relationships_tmdl,
    render_table_tmdl,
};

pub const PROTOCOL: &str = "dataviz.pbip_tmdl.v1";
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 4_000_000;
pub const MAX_STRING: usize = 8 * 1024 * 1024;
pub const MAX_ITEMS: usize = 500_000;
const DEADLINE: Duration = Duration::from_secs(12);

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
) -> Result<&'a Map<String, Value>, Fail> {
    value.as_object().ok_or(Fail::Reject(code))
}

fn require_exact_keys(map: &Map<String, Value>, expected: &[&str]) -> Result<(), Fail> {
    if map.len() != expected.len() || expected.iter().any(|k| !map.contains_key(*k)) {
        return Err(Fail::Reject("invalid_request_shape"));
    }
    Ok(())
}

fn require_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, Fail> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or(Fail::Reject("invalid_field_type"))
}

fn require_opt_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Fail> {
    match map.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        _ => Err(Fail::Reject("invalid_field_type")),
    }
}

fn require_bool(map: &Map<String, Value>, key: &str) -> Result<bool, Fail> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or(Fail::Reject("invalid_field_type"))
}

fn require_array<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], Fail> {
    let arr = map
        .get(key)
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_field_type"))?;
    if arr.len() > MAX_ITEMS {
        return Err(Fail::Reject("collection_budget"));
    }
    Ok(arr.as_slice())
}

fn require_str_list(items: &[Value]) -> Result<Vec<String>, Fail> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = item.as_str().ok_or(Fail::Reject("invalid_field_type"))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_escapes(value: &Value) -> Result<HashMap<char, String>, Fail> {
    let obj = require_object(value, "invalid_field_type")?;
    if obj.len() > MAX_ITEMS {
        return Err(Fail::Reject("collection_budget"));
    }
    let mut escapes = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let mut chars = k.chars();
        let ch = chars.next().ok_or(Fail::Reject("invalid_escapes"))?;
        if chars.next().is_some() {
            return Err(Fail::Reject("invalid_escapes"));
        }
        let esc = v.as_str().ok_or(Fail::Reject("invalid_escapes"))?;
        escapes.insert(ch, esc.to_owned());
    }
    Ok(escapes)
}

fn parse_entity(value: &Value) -> Result<EntityInput, Fail> {
    let obj = require_object(value, "invalid_field_type")?;
    require_exact_keys(obj, &["name", "fields"])?;
    let name = require_str(obj, "name")?.to_owned();
    let raw_fields = require_array(obj, "fields")?;
    let mut fields = Vec::with_capacity(raw_fields.len());
    for item in raw_fields {
        let f_obj = require_object(item, "invalid_field_type")?;
        require_exact_keys(
            f_obj,
            &[
                "name",
                "data_type",
                "is_key",
                "hidden",
                "description",
                "has_expression",
                "dax",
                "dax_notes",
            ],
        )?;
        let has_expression = require_bool(f_obj, "has_expression")?;
        let dax = match require_opt_str(f_obj, "dax")? {
            Some(s) => s.to_owned(),
            None if !has_expression => String::new(),
            None => return Err(Fail::Reject("invalid_field_type")),
        };
        let dax_notes = require_str_list(require_array(f_obj, "dax_notes")?)?;
        fields.push(FieldInput {
            name: require_str(f_obj, "name")?.to_owned(),
            data_type: require_str(f_obj, "data_type")?.to_owned(),
            is_key: require_bool(f_obj, "is_key")?,
            hidden: require_bool(f_obj, "hidden")?,
            description: require_str(f_obj, "description")?.to_owned(),
            has_expression,
            dax,
            dax_notes,
        });
    }
    Ok(EntityInput { name, fields })
}

fn parse_dataset(value: &Value) -> Result<DatasetInput, Fail> {
    let obj = require_object(value, "invalid_field_type")?;
    require_exact_keys(obj, &["columns", "rows"])?;
    let columns = require_str_list(require_array(obj, "columns")?)?;
    let raw_rows = require_array(obj, "rows")?;
    let mut rows = Vec::with_capacity(raw_rows.len());
    for item in raw_rows {
        let arr = item.as_array().ok_or(Fail::Reject("invalid_field_type"))?;
        if arr.len() != columns.len() {
            return Err(Fail::Reject("invalid_row_width"));
        }
        rows.push(arr.clone());
    }
    Ok(DatasetInput { columns, rows })
}

fn parse_measures(items: &[Value]) -> Result<Vec<MeasureInput>, Fail> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = require_object(item, "invalid_field_type")?;
        require_exact_keys(
            obj,
            &["name", "format_string", "hidden", "dax", "dax_notes"],
        )?;
        out.push(MeasureInput {
            name: require_str(obj, "name")?.to_owned(),
            format_string: require_str(obj, "format_string")?.to_owned(),
            hidden: require_bool(obj, "hidden")?,
            dax: require_str(obj, "dax")?.to_owned(),
            dax_notes: require_str_list(require_array(obj, "dax_notes")?)?,
        });
    }
    Ok(out)
}

fn parse_parameters(items: &[Value]) -> Result<Vec<ParameterMeasureInput>, Fail> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = require_object(item, "invalid_field_type")?;
        require_exact_keys(obj, &["name", "default_dax"])?;
        out.push(ParameterMeasureInput {
            name: require_str(obj, "name")?.to_owned(),
            default_dax: require_str(obj, "default_dax")?.to_owned(),
        });
    }
    Ok(out)
}

fn parse_parameter_def(value: &Value) -> Result<Option<ParameterDefInput>, Fail> {
    if value.is_null() {
        return Ok(None);
    }
    let obj = require_object(value, "invalid_field_type")?;
    require_exact_keys(
        obj,
        &[
            "name",
            "data_type",
            "is_set",
            "default_value",
            "allowed_values",
            "description",
        ],
    )?;
    let default_value = obj
        .get("default_value")
        .cloned()
        .ok_or(Fail::Reject("invalid_request_shape"))?;
    let allowed_values = require_array(obj, "allowed_values")?.to_vec();
    Ok(Some(ParameterDefInput {
        name: require_str(obj, "name")?.to_owned(),
        data_type: require_str(obj, "data_type")?.to_owned(),
        is_set: require_bool(obj, "is_set")?,
        default_value,
        allowed_values,
        description: require_str(obj, "description")?.to_owned(),
    }))
}

fn parse_relationships(items: &[Value]) -> Result<Vec<RelationshipInput>, Fail> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = require_object(item, "invalid_field_type")?;
        require_exact_keys(
            obj,
            &[
                "name",
                "from_entity",
                "from_fields",
                "to_entity",
                "to_fields",
                "cardinality",
                "cross_filter",
                "active",
                "join_key_mode",
            ],
        )?;
        out.push(RelationshipInput {
            name: require_str(obj, "name")?.to_owned(),
            from_entity: require_str(obj, "from_entity")?.to_owned(),
            from_fields: require_str_list(require_array(obj, "from_fields")?)?,
            to_entity: require_str(obj, "to_entity")?.to_owned(),
            to_fields: require_str_list(require_array(obj, "to_fields")?)?,
            cardinality: require_str(obj, "cardinality")?.to_owned(),
            cross_filter: require_str(obj, "cross_filter")?.to_owned(),
            active: require_bool(obj, "active")?,
            join_key_mode: require_str(obj, "join_key_mode")?.to_owned(),
        });
    }
    Ok(out)
}

fn execute(input: &[u8], deadline: Instant) -> Result<Value, Fail> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Fail::Reject("input_budget"));
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let root = dataviz_json::parse(input, &limits).map_err(Fail::Reject)?;
    if Instant::now() > deadline {
        return Err(Fail::Reject("deadline"));
    }
    let req = require_object(&root, "invalid_request_shape")?;
    let proto = req.get("protocol").and_then(Value::as_str);
    if proto != Some(PROTOCOL) {
        return Err(Fail::Reject("protocol_mismatch"));
    }
    let op = req
        .get("op")
        .and_then(Value::as_str)
        .ok_or(Fail::Reject("unknown_op"))?;
    let payload = match op {
        "render_table_tmdl" => {
            require_exact_keys(
                req,
                &[
                    "protocol",
                    "op",
                    "entity",
                    "dataset",
                    "measures",
                    "parameters",
                    "parameter_definition",
                    "escapes",
                ],
            )?;
            let entity = parse_entity(
                req.get("entity")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let dataset = parse_dataset(
                req.get("dataset")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let measures = parse_measures(require_array(req, "measures")?)?;
            let parameters = parse_parameters(require_array(req, "parameters")?)?;
            let parameter_definition = parse_parameter_def(
                req.get("parameter_definition")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let escapes = parse_escapes(
                req.get("escapes")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let (tmdl_text, notes) = render_table_tmdl(
                &entity,
                &dataset,
                &measures,
                &parameters,
                parameter_definition.as_ref(),
                &escapes,
            )?;
            json!({ "tmdl": tmdl_text, "notes": notes })
        }
        "render_relationships_tmdl" => {
            require_exact_keys(req, &["protocol", "op", "relationships", "escapes"])?;
            let relationships = parse_relationships(require_array(req, "relationships")?)?;
            let escapes = parse_escapes(
                req.get("escapes")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let (tmdl_text, notes) = render_relationships_tmdl(&relationships, &escapes)?;
            json!({ "tmdl": tmdl_text, "notes": notes })
        }
        "render_model_tmdl" => {
            require_exact_keys(
                req,
                &[
                    "protocol",
                    "op",
                    "entity_names",
                    "has_relationships",
                    "extra_table_names",
                    "relationship_strategy",
                    "escapes",
                ],
            )?;
            let entity_names = require_str_list(require_array(req, "entity_names")?)?;
            let has_relationships = require_bool(req, "has_relationships")?;
            let extra_table_names = require_str_list(require_array(req, "extra_table_names")?)?;
            let relationship_strategy = require_str(req, "relationship_strategy")?;
            let escapes = parse_escapes(
                req.get("escapes")
                    .ok_or(Fail::Reject("invalid_request_shape"))?,
            )?;
            let (tmdl_text, notes) = render_model_tmdl(
                &entity_names,
                has_relationships,
                &extra_table_names,
                relationship_strategy,
                &escapes,
            )?;
            json!({ "tmdl": tmdl_text, "notes": notes })
        }
        _ => return Err(Fail::Reject("unknown_op")),
    };
    if Instant::now() > deadline {
        return Err(Fail::Reject("deadline"));
    }
    Ok(envelope("ok", payload))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(Fail::Oracle { class, message }) => {
            envelope("oracle_error", json!({"class": class, "message": message}))
        }
        Err(Fail::Reject(code)) => envelope("rejected", json!({ "reason": code })),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
