mod dialect;
mod unicode;

use dialect::{OracleError, SqlDialect, format_sql_select, get_dialect};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.sql_dialect.v1";
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 500_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

enum Fail {
    Reject(&'static str),
    Oracle(OracleError),
}

impl From<&'static str> for Fail {
    fn from(reason: &'static str) -> Self {
        Self::Reject(reason)
    }
}

impl From<OracleError> for Fail {
    fn from(err: OracleError) -> Self {
        Self::Oracle(err)
    }
}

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

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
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

fn parse_dialect(value: &Value) -> Result<SqlDialect, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_dialect_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "code",
            "open_quote",
            "close_quote",
            "supports_ilike",
            "date_format",
        ],
    )?;
    Ok(SqlDialect {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        code: req_str(obj, "code", MAX_STRING)?.to_owned(),
        open_quote: req_str(obj, "open_quote", MAX_STRING)?.to_owned(),
        close_quote: req_str(obj, "close_quote", MAX_STRING)?.to_owned(),
        supports_ilike: req_bool(obj, "supports_ilike")?,
        date_format: req_str(obj, "date_format", MAX_STRING)?.to_owned(),
    })
}

fn parse_opt_dialect(value: &Value) -> Result<Option<SqlDialect>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    parse_dialect(value).map(Some)
}

fn dialect_to_json(dialect: &SqlDialect) -> Value {
    json!({
        "name": dialect.name,
        "code": dialect.code,
        "open_quote": dialect.open_quote,
        "close_quote": dialect.close_quote,
        "supports_ilike": dialect.supports_ilike,
        "date_format": dialect.date_format,
    })
}

fn execute(input: &[u8]) -> Result<Value, Fail> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Fail::Reject("input_budget"));
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err(Fail::Reject("bad_request"));
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(Fail::Reject("protocol_mismatch"));
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err(Fail::Reject("missing_op"));
    };
    match op {
        "get_dialect" => {
            require_keys(obj, &["protocol", "op", "connection_class", "strict"])?;
            let connection_class = req_opt_str(obj, "connection_class", MAX_STRING)?;
            let strict = req_bool(obj, "strict")?;
            let dialect = get_dialect(connection_class.as_deref(), strict)?;
            Ok(envelope(
                "ok",
                json!({"dialect": dialect_to_json(&dialect)}),
            ))
        }
        "quote_identifier" => {
            require_keys(obj, &["protocol", "op", "dialect", "identifier"])?;
            let dialect = parse_dialect(obj.get("dialect").ok_or("bad_dialect_payload")?)?;
            let Some(identifier) = req_opt_str(obj, "identifier", MAX_STRING)? else {
                return Err(Fail::Oracle(OracleError::EmptyIdentifier));
            };
            let quoted = dialect.quote_identifier(&identifier)?;
            Ok(envelope("ok", json!({"result": quoted})))
        }
        "quote_qualified_name" => {
            require_keys(obj, &["protocol", "op", "dialect", "parts"])?;
            let dialect = parse_dialect(obj.get("dialect").ok_or("bad_dialect_payload")?)?;
            let parts = req_str_list(obj, "parts")?;
            let quoted = dialect.quote_qualified_name(&parts)?;
            Ok(envelope("ok", json!({"result": quoted})))
        }
        "format_column_list" => {
            require_keys(obj, &["protocol", "op", "dialect", "columns", "indent"])?;
            let dialect = parse_dialect(obj.get("dialect").ok_or("bad_dialect_payload")?)?;
            let columns = req_str_list(obj, "columns")?;
            let indent = req_str(obj, "indent", MAX_STRING)?;
            let formatted = dialect.format_column_list(&columns, indent);
            Ok(envelope("ok", json!({"result": formatted})))
        }
        "format_sql_select" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "columns",
                    "schema",
                    "table",
                    "where_clause",
                    "dialect",
                    "comment_header",
                ],
            )?;
            let columns = req_str_list(obj, "columns")?;
            let schema = req_str(obj, "schema", MAX_STRING)?;
            let table = req_str(obj, "table", MAX_STRING)?;
            let where_clause = req_opt_str(obj, "where_clause", MAX_STRING)?;
            let dialect = parse_opt_dialect(obj.get("dialect").ok_or("bad_dialect_payload")?)?;
            let comment_header = req_opt_str(obj, "comment_header", MAX_STRING)?;
            let sql = format_sql_select(
                &columns,
                schema,
                table,
                where_clause.as_deref(),
                dialect.as_ref(),
                comment_header.as_deref(),
            )?;
            Ok(envelope("ok", json!({"result": sql})))
        }
        _ => Err(Fail::Reject("unsupported_op")),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(Fail::Oracle(err)) => envelope(
            "oracle_error",
            json!({
                "code": err.code(),
                "message": err.message(),
            }),
        ),
        Err(Fail::Reject(reason)) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
