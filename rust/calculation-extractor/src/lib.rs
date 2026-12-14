mod entities;
mod extractor;

use extractor::{
    CalculatedField, CalculationType, OrderedUsage, ParameterInfo, WorkbookCalculations,
    calculate_complexity, classify_calculation, decode_formula, extract_calculations,
    extract_referenced_columns, extract_referenced_parameters, generate_calculation_report,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.calculation_extractor.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_XML_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|key| obj.contains_key(*key)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    let Some(value) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if value.len() > MAX_STRING {
        return Err("string_budget");
    }
    Ok(value)
}

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_string_list");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    items
        .iter()
        .map(|item| match item.as_str() {
            Some(text) if text.len() <= MAX_STRING => Ok(text.to_owned()),
            Some(_) => Err("string_budget"),
            None => Err("bad_string_list"),
        })
        .collect()
}

fn req_opt_str(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() <= MAX_STRING => Ok(Some(text.clone())),
        Some(Value::String(_)) => Err("string_budget"),
        _ => Err("bad_optional_string"),
    }
}

fn req_calc_type(obj: &Map<String, Value>, key: &str) -> Result<CalculationType, &'static str> {
    CalculationType::parse(req_str(obj, key)?).ok_or("bad_calc_type")
}

fn string_list(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

fn usage_to_json(usage: &OrderedUsage) -> Value {
    let mut map = Map::new();
    for (key, values) in usage.iter() {
        map.insert(key.clone(), string_list(values));
    }
    Value::Object(map)
}

fn calculation_to_json(calculation: &CalculatedField) -> Value {
    json!({
        "name": calculation.name,
        "caption": calculation.caption,
        "formula": calculation.formula,
        "datatype": calculation.datatype,
        "calc_type": calculation.calc_type.as_str(),
        "referenced_columns": calculation.referenced_columns,
        "is_used": calculation.is_used,
        "complexity_score": calculation.complexity_score,
        "source_datasource": calculation.source_datasource,
        "used_by_worksheets": calculation.used_by_worksheets,
        "referenced_parameters": calculation.referenced_parameters,
    })
}

fn parameter_to_json(parameter: &ParameterInfo) -> Value {
    json!({
        "name": parameter.name,
        "caption": parameter.caption,
        "datatype": parameter.datatype,
        "default_value": parameter.default_value,
        "allowable_values": parameter.allowable_values,
        "min_value": parameter.min_value,
        "max_value": parameter.max_value,
        "source_datasource": parameter.source_datasource,
        "used_by_worksheets": parameter.used_by_worksheets,
        "referenced_by": parameter.referenced_by,
    })
}

fn analysis_to_json(analysis: &WorkbookCalculations) -> Value {
    json!({
        "file_path": analysis.file_path,
        "calculated_fields": analysis
            .calculated_fields
            .iter()
            .map(calculation_to_json)
            .collect::<Vec<_>>(),
        "parameters": analysis
            .parameters
            .iter()
            .map(parameter_to_json)
            .collect::<Vec<_>>(),
        "worksheet_field_usage": usage_to_json(&analysis.worksheet_field_usage),
        "unresolved_worksheet_fields": usage_to_json(&analysis.unresolved_worksheet_fields),
        "parameter_filter_usage": usage_to_json(&analysis.parameter_filter_usage),
    })
}

fn object_items<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Vec<Value>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_report_list");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    Ok(items)
}

fn parse_report_calculation(value: &Value) -> Result<CalculatedField, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_calculation_payload");
    };
    require_keys(
        obj,
        &[
            "caption",
            "formula",
            "calc_type",
            "referenced_columns",
            "complexity_score",
        ],
    )?;
    let Some(complexity_score) = obj.get("complexity_score").and_then(Value::as_i64) else {
        return Err("bad_complexity_score");
    };
    Ok(CalculatedField {
        name: String::new(),
        caption: req_str(obj, "caption")?.to_owned(),
        formula: req_str(obj, "formula")?.to_owned(),
        datatype: String::new(),
        calc_type: req_calc_type(obj, "calc_type")?,
        referenced_columns: req_str_list(obj, "referenced_columns")?,
        is_used: false,
        complexity_score,
        source_datasource: None,
        used_by_worksheets: Vec::new(),
        referenced_parameters: Vec::new(),
    })
}

fn parse_report_parameter(value: &Value) -> Result<ParameterInfo, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_parameter_payload");
    };
    require_keys(
        obj,
        &["caption", "datatype", "default_value", "allowable_values"],
    )?;
    Ok(ParameterInfo {
        name: String::new(),
        caption: req_str(obj, "caption")?.to_owned(),
        datatype: req_str(obj, "datatype")?.to_owned(),
        default_value: req_opt_str(obj, "default_value")?,
        allowable_values: req_str_list(obj, "allowable_values")?,
        min_value: None,
        max_value: None,
        source_datasource: None,
        used_by_worksheets: Vec::new(),
        referenced_by: Vec::new(),
    })
}

fn parse_report_analysis(value: &Value) -> Result<WorkbookCalculations, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_analysis_payload");
    };
    require_keys(obj, &["file_path", "calculated_fields", "parameters"])?;
    let mut analysis = WorkbookCalculations::new(req_str(obj, "file_path")?);
    for item in object_items(obj, "calculated_fields")? {
        analysis
            .calculated_fields
            .push(parse_report_calculation(item)?);
    }
    for item in object_items(obj, "parameters")? {
        analysis.parameters.push(parse_report_parameter(item)?);
    }
    Ok(analysis)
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
        "classify_calculation" => {
            require_keys(obj, &["protocol", "op", "formula"])?;
            let calc_type = classify_calculation(req_str(obj, "formula")?);
            Ok(envelope("ok", json!({"calc_type": calc_type.as_str()})))
        }
        "extract_referenced_columns" => {
            require_keys(obj, &["protocol", "op", "formula"])?;
            let columns = extract_referenced_columns(req_str(obj, "formula")?);
            Ok(envelope("ok", json!({"columns": columns})))
        }
        "extract_referenced_parameters" => {
            require_keys(obj, &["protocol", "op", "text"])?;
            let parameters = extract_referenced_parameters(req_str(obj, "text")?);
            Ok(envelope("ok", json!({"parameters": parameters})))
        }
        "calculate_complexity" => {
            require_keys(obj, &["protocol", "op", "formula", "calc_type"])?;
            let score =
                calculate_complexity(req_str(obj, "formula")?, req_calc_type(obj, "calc_type")?);
            Ok(envelope("ok", json!({"score": score})))
        }
        "decode_formula" => {
            require_keys(obj, &["protocol", "op", "formula"])?;
            let decoded = decode_formula(req_str(obj, "formula")?)?;
            Ok(envelope("ok", json!({"formula": decoded})))
        }
        "extract_calculations" => {
            require_keys(obj, &["protocol", "op", "file_path", "xml"])?;
            let analysis = extract_calculations(req_str(obj, "file_path")?, req_str(obj, "xml")?)?;
            Ok(envelope(
                "ok",
                json!({"analysis": analysis_to_json(&analysis)}),
            ))
        }
        "generate_calculation_report" => {
            require_keys(obj, &["protocol", "op", "analysis"])?;
            let Some(raw_analysis) = obj.get("analysis") else {
                return Err("bad_analysis_payload");
            };
            let report = generate_calculation_report(&parse_report_analysis(raw_analysis)?);
            Ok(envelope("ok", json!({"report": report})))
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
