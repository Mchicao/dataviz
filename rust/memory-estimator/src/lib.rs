mod estimator;

use estimator::{
    ColumnInput, ColumnMemoryEstimate, MemoryEstimate, TableMemoryEstimate, estimate_column_size,
    estimate_table_memory, format_bytes,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.memory_estimator.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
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

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("bad_int_field");
    };
    if let Some(i) = val.as_i64() {
        return Ok(i);
    }
    if let Some(u) = val.as_u64() {
        return i64::try_from(u).map_err(|_| "int_range");
    }
    Err("bad_int_field")
}

fn req_opt_i64(obj: &Map<String, Value>, key: &str) -> Result<Option<i64>, &'static str> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => req_i64(obj, key).map(Some),
    }
}

fn req_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, &'static str> {
    let Some(Value::Number(num)) = obj.get(key) else {
        return Err("bad_float_field");
    };
    let Some(f) = num.as_f64() else {
        return Err("bad_float_field");
    };
    if !f.is_finite() {
        return Err("non_finite_float");
    }
    Ok(f)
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

fn parse_column_input(value: &Value) -> Result<ColumnInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_column_payload");
    };
    if !obj
        .keys()
        .all(|k| matches!(k.as_str(), "name" | "datatype" | "cardinality"))
    {
        return Err("bad_column_keys");
    }
    let name = if obj.contains_key("name") {
        req_str(obj, "name", MAX_STRING)?.to_owned()
    } else {
        "Unknown".to_owned()
    };
    let datatype = if obj.contains_key("datatype") {
        req_str(obj, "datatype", MAX_STRING)?.to_owned()
    } else {
        "string".to_owned()
    };
    let cardinality = req_opt_i64(obj, "cardinality")?;
    Ok(ColumnInput {
        name,
        datatype,
        cardinality,
    })
}

fn estimate_to_json(est: &MemoryEstimate) -> Value {
    json!({
        "data_bytes": est.data_bytes,
        "dictionary_bytes": est.dictionary_bytes,
        "hierarchy_bytes": est.hierarchy_bytes,
        "total_bytes": est.total_bytes,
    })
}

fn column_estimate_to_json(col: &ColumnMemoryEstimate) -> Value {
    json!({
        "column_name": col.column_name,
        "data_type": col.data_type,
        "cardinality": col.cardinality,
        "row_count": col.row_count,
        "estimated_mb": col.estimated_mb,
        "details": estimate_to_json(&col.details),
    })
}

fn table_estimate_to_json(table: &TableMemoryEstimate) -> Value {
    json!({
        "table_name": table.table_name,
        "row_count": table.row_count,
        "columns": table.columns.iter().map(column_estimate_to_json).collect::<Vec<_>>(),
        "total_mb": table.total_mb,
    })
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
        "estimate_column_size" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "data_type",
                    "row_count",
                    "cardinality",
                    "avg_length",
                ],
            )?;
            let data_type = req_str(obj, "data_type", MAX_STRING)?;
            let row_count = req_i64(obj, "row_count")?;
            let cardinality = req_i64(obj, "cardinality")?;
            let avg_length = req_i64(obj, "avg_length")?;
            let est = estimate_column_size(data_type, row_count, cardinality, avg_length)?;
            Ok(envelope("ok", json!({"estimate": estimate_to_json(&est)})))
        }
        "format_bytes" => {
            require_keys(obj, &["protocol", "op", "size"])?;
            let size = req_f64(obj, "size")?;
            let formatted = format_bytes(size)?;
            Ok(envelope("ok", json!({"formatted": formatted})))
        }
        "estimate_table_memory" => {
            require_keys(
                obj,
                &["protocol", "op", "table_name", "row_count", "columns"],
            )?;
            let table_name = req_str(obj, "table_name", MAX_STRING)?;
            let row_count = req_i64(obj, "row_count")?;
            let raw_columns = req_array(obj, "columns")?;
            let mut columns = Vec::with_capacity(raw_columns.len());
            for item in raw_columns {
                columns.push(parse_column_input(item)?);
            }
            let table = estimate_table_memory(table_name, row_count, &columns)?;
            Ok(envelope(
                "ok",
                json!({"table": table_estimate_to_json(&table)}),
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
