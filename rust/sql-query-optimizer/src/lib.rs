mod json;
mod optimizer;

use optimizer::{
    AuditColumnInput, CreateViewInput, DatasourceAuditInput, DialectSpec, OptimizedQueryOutput,
    generate_create_view_sql, generate_optimized_queries, rewrite_select_star,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.sql_query_optimizer.v1";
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

fn req_opt_str(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max_len {
                return Err("string_budget");
            }
            Ok(Some(s.clone()))
        }
        _ => Err("bad_optional_string"),
    }
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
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

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let items = req_array(obj, key)?;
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

fn parse_dialect(value: &Value) -> Result<DialectSpec, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_dialect_payload");
    };
    require_keys(obj, &["name", "code", "open_quote", "close_quote"])?;
    let name = req_str(obj, "name", 128)?;
    let code = req_str(obj, "code", 64)?;
    let open_quote = req_str(obj, "open_quote", 16)?;
    let close_quote = req_str(obj, "close_quote", 16)?;
    if name.is_empty() || code.is_empty() || open_quote.is_empty() || close_quote.is_empty() {
        return Err("bad_dialect_payload");
    }
    Ok(DialectSpec {
        name: name.to_owned(),
        code: code.to_owned(),
        open_quote: open_quote.to_owned(),
        close_quote: close_quote.to_owned(),
    })
}

fn parse_opt_dialect(value: &Value) -> Result<Option<DialectSpec>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    parse_dialect(value).map(Some)
}

fn parse_column(value: &Value) -> Result<AuditColumnInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_column_payload");
    };
    require_keys(obj, &["name", "is_used", "is_calculated"])?;
    Ok(AuditColumnInput {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        is_used: req_bool(obj, "is_used")?,
        is_calculated: req_bool(obj, "is_calculated")?,
    })
}

fn parse_datasource(value: &Value) -> Result<DatasourceAuditInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_datasource_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "caption",
            "table",
            "schema",
            "connection_class",
            "used_columns",
            "total_columns",
            "usage_percent",
            "columns",
            "dialect",
            "filter_sql",
        ],
    )?;
    let raw_columns = req_array(obj, "columns")?;
    let mut columns = Vec::with_capacity(raw_columns.len());
    for item in raw_columns {
        columns.push(parse_column(item)?);
    }
    let dialect = parse_opt_dialect(obj.get("dialect").ok_or("bad_dialect_payload")?)?;
    Ok(DatasourceAuditInput {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        caption: req_str(obj, "caption", MAX_STRING)?.to_owned(),
        table: req_opt_str(obj, "table", MAX_STRING)?,
        schema: req_opt_str(obj, "schema", MAX_STRING)?,
        connection_class: req_opt_str(obj, "connection_class", MAX_STRING)?,
        used_columns: req_i64(obj, "used_columns")?,
        total_columns: req_i64(obj, "total_columns")?,
        usage_percent: req_f64(obj, "usage_percent")?,
        columns,
        dialect,
        filter_sql: req_opt_str(obj, "filter_sql", MAX_STRING)?,
    })
}

fn parse_create_view_input(obj: &Map<String, Value>) -> Result<CreateViewInput, &'static str> {
    let Some(query_obj) = obj.get("query").and_then(Value::as_object) else {
        return Err("bad_query_payload");
    };
    require_keys(
        query_obj,
        &[
            "table",
            "schema",
            "columns",
            "original_columns",
            "used_columns",
            "savings_percent",
            "dialect",
        ],
    )?;
    let dialect = parse_dialect(query_obj.get("dialect").ok_or("bad_dialect_payload")?)?;
    Ok(CreateViewInput {
        table: req_str(query_obj, "table", MAX_STRING)?.to_owned(),
        schema: req_str(query_obj, "schema", MAX_STRING)?.to_owned(),
        columns: req_str_list(query_obj, "columns")?,
        original_columns: req_i64(query_obj, "original_columns")?,
        used_columns: req_i64(query_obj, "used_columns")?,
        savings_percent: req_f64(query_obj, "savings_percent")?,
        dialect,
        view_suffix: req_str(obj, "view_suffix", MAX_STRING)?.to_owned(),
    })
}

fn query_to_json(query: &OptimizedQueryOutput) -> Value {
    json!({
        "source_index": query.source_index,
        "datasource_name": query.datasource_name,
        "schema": query.schema,
        "table": query.table,
        "original_columns": query.original_columns,
        "used_columns": query.used_columns,
        "columns": query.columns,
        "sql": query.sql,
        "savings_percent": query.savings_percent,
        "datasource_id": query.datasource_id,
        "db_type": query.db_type,
    })
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
    };
    let value = json::parse(input, &limits)?;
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
        "generate_optimized_queries" => {
            require_keys(obj, &["protocol", "op", "datasources"])?;
            let raw_ds = req_array(obj, "datasources")?;
            let mut datasources = Vec::with_capacity(raw_ds.len());
            for item in raw_ds {
                datasources.push(parse_datasource(item)?);
            }
            let queries = generate_optimized_queries(&datasources)?;
            let serialized: Vec<Value> = queries.iter().map(query_to_json).collect();
            Ok(envelope("ok", json!({"queries": serialized})))
        }
        "generate_create_view_sql" => {
            require_keys(obj, &["protocol", "op", "query", "view_suffix"])?;
            let input = parse_create_view_input(obj)?;
            let sql = generate_create_view_sql(&input)?;
            Ok(envelope("ok", json!({"sql": sql})))
        }
        "rewrite_select_star" => {
            require_keys(obj, &["protocol", "op", "sql_query", "used_columns"])?;
            let sql_query = req_str(obj, "sql_query", MAX_STRING)?;
            let used_columns = req_str_list(obj, "used_columns")?;
            let sql = rewrite_select_star(sql_query, &used_columns);
            Ok(envelope("ok", json!({"sql": sql})))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    let encoded = serde_json::to_vec(&response)
        .unwrap_or_else(|_| br#"{"protocol":"dataviz.sql_query_optimizer.v1","status":"rejected","reason":"encode_error"}"#.to_vec());
    if encoded.len() > MAX_OUTPUT_BYTES {
        return br#"{"protocol":"dataviz.sql_query_optimizer.v1","status":"rejected","reason":"output_budget"}"#.to_vec();
    }
    encoded
}
