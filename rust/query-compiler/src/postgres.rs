use dataviz_pycompat::{casefold, py_lower, strip};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{MAX_OUTPUT, MAX_SCALAR, array, bounded, object, text};

const PROTOCOL: &str = "dataviz.query_compiler.postgres.v1";
const MAX_ITEMS: usize = 65_536;
const MAX_PARAMS: usize = MAX_OUTPUT / 20;

enum Error {
    Rejected(&'static str),
    Query(&'static str),
    QueryReason(&'static str, Value),
    Admission(&'static str),
    AdmissionReason(&'static str, Value),
    UnknownPhysicalType(String),
}

impl From<&'static str> for Error {
    fn from(reason: &'static str) -> Self {
        Self::Rejected(reason)
    }
}

type Result<T> = std::result::Result<T, Error>;

pub(super) fn compile_bytes(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(result) => json!({"status": "ok", "result": result}),
        Err(Error::Rejected(reason)) => json!({"status": "rejected", "reason": reason}),
        Err(Error::Query(message)) => {
            json!({"status": "error", "class": "PostgresUnsupportedQueryError", "message": message})
        }
        Err(Error::QueryReason(reason, subject)) => {
            json!({"status": "error", "class": "PostgresUnsupportedQueryError", "reason": reason, "subject": subject})
        }
        Err(Error::Admission(message)) => {
            json!({"status": "error", "class": "ValueError", "message": message})
        }
        Err(Error::AdmissionReason(reason, subject)) => {
            json!({"status": "error", "class": "ValueError", "reason": reason, "subject": subject})
        }
        Err(Error::UnknownPhysicalType(name)) => {
            json!({"status": "error", "class": "KeyError", "reason": "physical_type", "subject": name})
        }
    };
    let mut response = response;
    response["protocol"] = json!(PROTOCOL);
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT)
}

fn execute(input: &[u8]) -> Result<Value> {
    let request = dataviz_json::parse(
        input,
        &dataviz_json::Limits {
            max_depth: 32,
            max_nodes: MAX_ITEMS,
            max_string: MAX_SCALAR,
            max_number_len: 4400,
        },
    )?;
    bounded(&request)?;
    if text(&request, "protocol")? != PROTOCOL {
        return Err("protocol_mismatch".into());
    }
    if object(&request)?.len() != 3 {
        return Err("invalid".into());
    }
    let args = &request["args"];
    object(args)?;
    match text(&request, "op")? {
        "compile" => compile(args),
        "neutral_type" => neutral_types(args),
        "schema_drift" => schema_drift(args),
        "profile_admission" => profile_admission(args),
        _ => Err("unsupported_op".into()),
    }
}

fn valid_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn quote_table(name: &str) -> Result<String> {
    if !name.split('.').all(valid_identifier) {
        return Err(Error::QueryReason("invalid_datasource", json!(name)));
    }
    Ok(format!("\"{}\"", name.replace('.', "\".\"")))
}

fn quote_column(name: &str) -> Result<String> {
    if name.contains('.') {
        return Err(Error::QueryReason("qualified_column", json!(name)));
    }
    if !valid_identifier(name) {
        return Err(Error::QueryReason("invalid_column", json!(name)));
    }
    Ok(format!("\"{name}\""))
}

fn is_field(expression: &Value) -> Result<bool> {
    Ok(text(expression, "kind")? == "field_ref"
        && !expression["has_children"].as_bool().ok_or("invalid")?)
}

fn output_name(item: &Value) -> Result<&str> {
    let alias = text(item, "alias")?;
    let expression = &item["expression"];
    Ok(if !alias.is_empty() {
        alias
    } else if is_field(expression)? {
        text(expression, "name")?
    } else {
        "column"
    })
}

fn like_pattern(op: &str, value: &str) -> String {
    let mut pattern = String::new();
    if !op.ends_with("starts_with") {
        pattern.push('%');
    }
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    if !op.ends_with("ends_with") {
        pattern.push('%');
    }
    pattern
}

enum PredicateSql {
    Compare(&'static str),
    Set(&'static str),
    Between,
    Null(&'static str),
    Like(&'static str),
}

fn predicate_sql(op: &str) -> Result<PredicateSql> {
    use PredicateSql::{Between, Compare, Like, Null, Set};
    Ok(match op {
        "eq" => Compare("="),
        "ne" => Compare("<>"),
        "gt" => Compare(">"),
        "gte" => Compare(">="),
        "lt" => Compare("<"),
        "lte" => Compare("<="),
        "in" => Set("IN"),
        "not_in" => Set("NOT IN"),
        "between" => Between,
        "is_null" => Null("IS NULL"),
        "is_not_null" => Null("IS NOT NULL"),
        "contains" | "starts_with" | "ends_with" => Like("LIKE"),
        "not_contains" | "not_starts_with" | "not_ends_with" => Like("NOT LIKE"),
        _ => return Err(Error::QueryReason("unknown_operator", json!(op))),
    })
}

fn compile_predicate(item: &Value, index: usize, params: &mut Vec<Value>) -> Result<String> {
    let op = text(item, "op")?;
    let predicate = predicate_sql(op)?;
    let expression = &item["expression"];
    if !is_field(expression)? {
        return Err(Error::Query("predicates must reference a plain field_ref"));
    }
    let column = quote_column(text(expression, "name")?)?;
    let count = item["value_count"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .ok_or("invalid")?;
    let fragment = match predicate {
        PredicateSql::Null(symbol) => return Ok(format!("{column} {symbol}")),
        PredicateSql::Like(symbol) => {
            let value = item["like_text"]
                .as_str()
                .filter(|_| count == 1)
                .ok_or_else(|| Error::QueryReason("like_arity", json!(index)))?;
            params.push(json!({"like": like_pattern(op, value)}));
            return Ok(format!("{column} {symbol} %s ESCAPE '\\'"));
        }
        PredicateSql::Between => {
            if count != 2 {
                return Err(Error::Query("between requires exactly two values"));
            }
            format!("{column} BETWEEN %s AND %s")
        }
        PredicateSql::Compare(symbol) => format!("{column} {symbol} %s"),
        PredicateSql::Set(symbol) => {
            let remaining = count
                .checked_sub(1)
                .ok_or(Error::Query("set membership requires at least one value"))?;
            if count > MAX_PARAMS.saturating_sub(params.len()) {
                return Err("output_budget".into());
            }
            format!("{column} {symbol} (%s{})", ", %s".repeat(remaining))
        }
    };
    if count > MAX_PARAMS.saturating_sub(params.len()) {
        return Err("output_budget".into());
    }
    params.extend((0..count).map(|value| json!({"pred": index, "value": value})));
    Ok(fragment)
}

fn limit_text(limit: &Value) -> Result<String> {
    if let Some(number) = limit.as_u64() {
        return Ok(number.to_string());
    }
    if let Some(text) = limit.as_str()
        && text.len() >= 20
        && !text.starts_with('0')
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && text.parse::<u64>().is_err()
    {
        return Ok(text.to_owned());
    }
    Err("invalid".into())
}

fn effective_limit(args: &Value) -> Result<&Value> {
    let limit = args.get("limit").ok_or("invalid")?;
    let cap = &args["row_cap"];
    if limit == &Value::Bool(false) {
        return Err(Error::QueryReason("invalid_limit", Value::Null));
    }
    if cap.is_null() {
        if !limit.is_null() {
            limit_text(limit)?;
        }
        return Ok(limit);
    }
    let cap_digits = limit_text(cap)?;
    if limit.is_null() {
        return Ok(cap);
    }
    let digits = limit_text(limit)?;
    Ok(if (digits.len(), digits) > (cap_digits.len(), cap_digits) {
        cap
    } else {
        limit
    })
}

fn compile(args: &Value) -> Result<Value> {
    let table = quote_table(text(args, "datasource")?)?;
    let select = array(args, "select", MAX_ITEMS)?;
    if select.is_empty() {
        return Err(Error::Query(
            "policy requires an explicit select list (SELECT * is not allowed)",
        ));
    }
    let names = select.iter().map(output_name).collect::<Result<Vec<_>>>()?;
    if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return Err(Error::Query("duplicate output column labels"));
    }
    if names
        .iter()
        .any(|name| name.len() > 63 || name.contains('\0'))
    {
        return Err(Error::Query(
            "output labels must contain no NUL and be at most 63 UTF-8 bytes",
        ));
    }
    let mut select_sql = Vec::new();
    for item in select {
        let expression = &item["expression"];
        if !is_field(expression)? {
            return Err(Error::Query(
                "only plain field_ref select items are supported (aggregations and expressions are fail-closed unsupported)",
            ));
        }
        let mut column = quote_column(text(expression, "name")?)?;
        let alias = text(item, "alias")?;
        if !alias.is_empty() {
            column += &format!(" AS \"{}\"", alias.replace('"', "\"\"").replace('%', "%%"));
        }
        select_sql.push(column);
    }

    let mut sql = format!("SELECT {} FROM {table}", select_sql.join(", "));
    let mut params = Vec::new();
    for (index, predicate) in array(args, "predicates", MAX_ITEMS)?.iter().enumerate() {
        sql += if index == 0 { " WHERE " } else { " AND " };
        sql += &compile_predicate(predicate, index, &mut params)?;
        if sql.len() > MAX_OUTPUT {
            return Err("output_budget".into());
        }
    }
    if args["group_by"].as_bool().ok_or("invalid")? {
        return Err(Error::Query(
            "group_by is fail-closed unsupported (aggregation pushdown=false)",
        ));
    }
    for (index, key) in array(args, "sort_by", MAX_ITEMS)?.iter().enumerate() {
        let expression = &key["expression"];
        if !is_field(expression)? {
            return Err(Error::Query("sort_by must reference a plain field_ref"));
        }
        let direction = if text(key, "direction")? == "asc" {
            "ASC"
        } else {
            "DESC"
        };
        let column = quote_column(text(expression, "name")?)?;
        sql += if index == 0 { " ORDER BY " } else { ", " };
        sql += &format!("{column} {direction}");
    }
    let limit = effective_limit(args)?;
    if !limit.is_null() {
        sql += " LIMIT %s";
        params.push(json!({"limit": limit}));
    }
    Ok(json!({"sql": sql, "params": params, "output_names": names}))
}

fn neutral_types(args: &Value) -> Result<Value> {
    let types = array(args, "sources", MAX_ITEMS)?
        .iter()
        .map(|value| {
            Ok(match strip(&py_lower(value.as_str().ok_or("invalid")?)) {
                "boolean" => "boolean",
                "bigint" | "integer" | "smallint" | "serial" | "bigserial" => "integer",
                "numeric" | "decimal" => "decimal",
                "real" | "double precision" => "float",
                "date" => "date",
                "timestamp without time zone"
                | "timestamp with time zone"
                | "time without time zone" => "datetime",
                "bytea" => "binary",
                _ => "string",
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!(types))
}

fn schema_drift(args: &Value) -> Result<Value> {
    let mut discovered = BTreeMap::new();
    for column in array(args, "columns", MAX_ITEMS)? {
        discovered.insert(text(column, "name")?, column);
    }
    let drift = || Error::Admission("Configured source schema drift detected.");
    for field in array(args, "projection", MAX_ITEMS)? {
        let column = discovered.get(text(field, "name")?).ok_or_else(drift)?;
        let physical = text(field, "physical_type")?;
        let neutral = match physical {
            "int64" => "integer",
            "string" => "string",
            "decimal" => "decimal",
            "boolean" => "boolean",
            "date" => "date",
            "timestamp" => "datetime",
            _ => return Err(Error::UnknownPhysicalType(physical.to_owned())),
        };
        if text(column, "neutral_type")? != neutral
            || column["nullable"] != field["nullable"]
            || (physical == "decimal"
                && (column["precision"] != field["precision"] || column["scale"] != field["scale"]))
            || (physical == "timestamp"
                && text(column, "source_type")?
                    != if field["has_timezone"].as_bool().ok_or("invalid")? {
                        "timestamp with time zone"
                    } else {
                        "timestamp without time zone"
                    })
        {
            return Err(drift());
        }
    }
    Ok(Value::Null)
}

fn profile_identifier(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| name.len() <= 128 && valid_identifier(name))
}

fn profile_label(value: &Value) -> bool {
    value.as_str().is_some_and(|label| {
        !strip(label).is_empty()
            && label.chars().count() <= 128
            && !label.chars().any(|ch| ch < ' ')
    })
}

fn in_budget(value: &Value, ceiling: &Value) -> Result<bool> {
    let ceiling = ceiling.as_u64().ok_or("invalid")?;
    Ok(value
        .as_u64()
        .is_some_and(|value| (1..=ceiling).contains(&value)))
}

fn timing_in_budget(args: &Value) -> Result<bool> {
    let timing = &args["timing"];
    Ok(match text(timing, "kind")? {
        "invalid" => false,
        "checked" => timing["valid"].as_bool().ok_or("invalid")?,
        "conversion_error" => return Err(Error::AdmissionReason("budget_conversion", Value::Null)),
        "numeric" => {
            let seconds = timing["seconds"].as_f64().ok_or("invalid")?;
            let ceiling = args["seconds_ceiling"].as_f64().ok_or("invalid")?;
            let connect = timing["connect"].as_f64().ok_or("invalid")?;
            seconds > 0.0 && seconds <= ceiling && connect >= 1.0 && connect <= seconds
        }
        _ => return Err("invalid".into()),
    })
}

fn profile_admission(args: &Value) -> Result<Value> {
    let config_valid = args["config_valid"].as_bool().ok_or("invalid")?;
    if config_valid && !args["verified_tls"].as_bool().ok_or("invalid")? {
        return Err(Error::Admission(
            "Configured extracts require verified TLS with sslmode=verify-full",
        ));
    }
    let projection = array(args, "projection", MAX_ITEMS)?;
    let invalid = || Error::Admission("Invalid configured PostgreSQL profile");
    if !profile_identifier(&args["schema_name"])
        || !profile_identifier(&args["table_name"])
        || !config_valid
        || !args["principals_valid"].as_bool().ok_or("invalid")?
        || !["tenant_id", "project_id", "profile_id", "label"]
            .iter()
            .all(|key| profile_label(&args[*key]))
        || !(1..=128).contains(&projection.len())
        || projection
            .iter()
            .any(|field| !profile_identifier(&field["name"]))
    {
        return Err(invalid());
    }
    let names = projection
        .iter()
        .map(|field| Ok(casefold(text(field, "name")?)))
        .collect::<Result<BTreeSet<_>>>()?;
    if names.len() != projection.len() {
        return Err(invalid());
    }
    if !in_budget(&args["max_rows"], &args["rows_ceiling"])?
        || !in_budget(&args["max_bytes"], &args["bytes_ceiling"])?
        || !timing_in_budget(args)?
    {
        return Err(Error::Admission("Invalid configured PostgreSQL budgets"));
    }
    for field in projection {
        let kind = text(field, "physical_type")?;
        if kind == "float64" || (kind == "timestamp" && field["time_unit"] != "us") {
            return Err(Error::Admission(
                "Configured extracts require exact types and microsecond timestamps",
            ));
        }
    }
    Ok(Value::Null)
}
