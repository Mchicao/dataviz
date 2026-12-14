mod analyzer;

use analyzer::{FilterAnalysis, FilterInfo, analyze_twb_xml, get_common_date_filters};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.filter_analyzer.v1";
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

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_string_list");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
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

fn filter_info_to_json(info: &FilterInfo) -> Value {
    json!({
        "column": info.column,
        "filter_type": info.filter_type,
        "values": info.values,
        "min_value": info.min_value,
        "max_value": info.max_value,
        "sheets_using": info.sheets_using,
    })
}

fn filter_analysis_to_json(analysis: &FilterAnalysis) -> Value {
    json!({
        "datasource_name": analysis.datasource_name,
        "filters": analysis.filters.iter().map(filter_info_to_json).collect::<Vec<_>>(),
        "suggested_where": analysis.suggested_where,
        "potential_reduction": analysis.potential_reduction,
    })
}

fn parse_filter_info(value: &Value) -> Result<FilterInfo, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_filter_info_payload");
    };
    require_keys(
        obj,
        &[
            "column",
            "filter_type",
            "values",
            "min_value",
            "max_value",
            "sheets_using",
        ],
    )?;
    Ok(FilterInfo {
        column: req_str(obj, "column", MAX_STRING)?.to_owned(),
        filter_type: req_str(obj, "filter_type", MAX_STRING)?.to_owned(),
        values: req_str_list(obj, "values")?,
        min_value: req_str(obj, "min_value", MAX_STRING)?.to_owned(),
        max_value: req_str(obj, "max_value", MAX_STRING)?.to_owned(),
        sheets_using: req_str_list(obj, "sheets_using")?,
    })
}

fn parse_filter_analysis(value: &Value) -> Result<FilterAnalysis, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_analysis_payload");
    };
    require_keys(
        obj,
        &[
            "datasource_name",
            "filters",
            "suggested_where",
            "potential_reduction",
        ],
    )?;
    let Some(raw_filters) = obj.get("filters").and_then(Value::as_array) else {
        return Err("bad_filters_list");
    };
    if raw_filters.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut filters = Vec::with_capacity(raw_filters.len());
    for item in raw_filters {
        filters.push(parse_filter_info(item)?);
    }
    Ok(FilterAnalysis {
        datasource_name: req_str(obj, "datasource_name", MAX_STRING)?.to_owned(),
        filters,
        suggested_where: req_str(obj, "suggested_where", MAX_STRING)?.to_owned(),
        potential_reduction: req_str(obj, "potential_reduction", MAX_STRING)?.to_owned(),
    })
}

fn parse_analyses_list(value: &Value) -> Result<Vec<FilterAnalysis>, &'static str> {
    let Some(raw_analyses) = value.as_array() else {
        return Err("bad_analyses_list");
    };
    if raw_analyses.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut analyses = Vec::with_capacity(raw_analyses.len());
    for item in raw_analyses {
        analyses.push(parse_filter_analysis(item)?);
    }
    Ok(analyses)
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
        "analyze_twb_xml" => {
            require_keys(obj, &["protocol", "op", "xml"])?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let analyses = analyze_twb_xml(xml)?;
            Ok(envelope(
                "ok",
                json!({
                    "analyses": analyses.iter().map(filter_analysis_to_json).collect::<Vec<_>>()
                }),
            ))
        }
        "get_common_date_filters" => {
            require_keys(obj, &["protocol", "op", "analyses"])?;
            let Some(raw_analyses) = obj.get("analyses") else {
                return Err("bad_analyses_list");
            };
            let analyses = parse_analyses_list(raw_analyses)?;
            let common = get_common_date_filters(&analyses);
            let mut date_map = Map::new();
            for (col, vals) in common {
                date_map.insert(
                    col,
                    Value::Array(vals.into_iter().map(Value::String).collect()),
                );
            }
            Ok(envelope(
                "ok",
                json!({"date_filters": Value::Object(date_map)}),
            ))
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
