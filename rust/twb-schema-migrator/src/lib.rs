mod migrator;

use migrator::{
    Alert, Comparison, Fact, Level, Probe, Report, TableRef, TableStatus, ValidationInput,
    build_validation_report, extract_tables, render_report_text, rewrite_schema,
};
use serde_json::{Map, Number, Value, json};

pub const PROTOCOL: &str = "dataviz.twb_schema_migrator.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 40 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 40 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 16;
pub const MAX_JSON_NODES: usize = 2_000_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_XML_BYTES;
pub const MAX_FIELD: usize = 64 * 1024;

type Obj = Map<String, Value>;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn object<'a>(
    value: &'a Value,
    keys: &[&str],
    reason: &'static str,
) -> Result<&'a Obj, &'static str> {
    let obj = value.as_object().ok_or(reason)?;
    if obj.len() != keys.len() || !keys.iter().all(|k| obj.contains_key(*k)) {
        return Err(reason);
    }
    Ok(obj)
}

fn text(obj: &Obj, key: &str, max_len: usize) -> Result<String, &'static str> {
    let value = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or("bad_string_field")?;
    if value.len() > max_len {
        return Err("string_budget");
    }
    Ok(value.to_string())
}

fn opt_text(obj: &Obj, key: &str, max_len: usize) -> Result<Option<String>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => text(obj, key, max_len).map(Some),
        _ => Err("bad_optional_string"),
    }
}

fn flag(obj: &Obj, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn int(obj: &Obj, key: &str) -> Result<i64, &'static str> {
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
}

fn opt_count(obj: &Obj, key: &str) -> Result<Option<i128>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num
            .as_i64()
            .map(i128::from)
            .or_else(|| num.as_u64().map(i128::from))
            .map(Some)
            .ok_or("bad_count_field"),
        _ => Err("bad_count_field"),
    }
}

fn opt_number(obj: &Obj, key: &str) -> Result<Option<Number>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) if num.as_f64().is_some_and(f64::is_finite) => {
            Ok(Some(num.clone()))
        }
        _ => Err("bad_number_field"),
    }
}

fn text_list(obj: &Obj, key: &str) -> Result<Vec<String>, &'static str> {
    let items = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or("bad_list_field")?;
    if items.len() > MAX_ITEMS {
        return Err("list_budget");
    }
    items
        .iter()
        .map(|item| match item.as_str() {
            Some(s) if s.len() <= MAX_FIELD => Ok(s.to_string()),
            Some(_) => Err("string_budget"),
            None => Err("bad_list_item"),
        })
        .collect()
}

fn array<'a>(obj: &'a Obj, key: &str) -> Result<&'a Vec<Value>, &'static str> {
    let items = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or("bad_list_field")?;
    if items.len() > MAX_ITEMS {
        return Err("list_budget");
    }
    Ok(items)
}

const TABLE_KEYS: [&str; 6] = [
    "datasource",
    "datasource_caption",
    "schema",
    "table",
    "server",
    "database",
];

fn table_ref_to_json(table: &TableRef) -> Value {
    json!({
        "datasource": table.datasource,
        "datasource_caption": table.datasource_caption,
        "schema": table.schema,
        "table": table.table,
        "server": table.server,
        "database": table.database,
    })
}

fn parse_table_ref(value: &Value) -> Result<TableRef, &'static str> {
    let obj = object(value, &TABLE_KEYS, "bad_table_payload")?;
    Ok(TableRef {
        datasource: text(obj, "datasource", MAX_FIELD)?,
        datasource_caption: text(obj, "datasource_caption", MAX_FIELD)?,
        schema: text(obj, "schema", MAX_FIELD)?,
        table: text(obj, "table", MAX_FIELD)?,
        server: text(obj, "server", MAX_FIELD)?,
        database: text(obj, "database", MAX_FIELD)?,
    })
}

fn parse_comparison(value: &Value) -> Result<Comparison, &'static str> {
    let obj = object(
        value,
        &[
            "source_columns",
            "target_columns",
            "missing_in_target",
            "extra_in_target",
            "columns_match",
            "source_row_count",
            "target_row_count",
            "row_count_diff_percent",
        ],
        "bad_comparison_payload",
    )?;
    Ok(Comparison {
        source_columns: text_list(obj, "source_columns")?,
        target_columns: text_list(obj, "target_columns")?,
        missing_in_target: text_list(obj, "missing_in_target")?,
        extra_in_target: text_list(obj, "extra_in_target")?,
        columns_match: flag(obj, "columns_match")?,
        source_row_count: opt_count(obj, "source_row_count")?,
        target_row_count: opt_count(obj, "target_row_count")?,
        row_count_diff_percent: opt_number(obj, "row_count_diff_percent")?,
    })
}

fn parse_fact(value: &Value) -> Result<Fact, &'static str> {
    let obj = object(
        value,
        &[
            "table",
            "exists_in_target",
            "has_data_in_target",
            "comparison",
            "compare_error",
        ],
        "bad_fact_payload",
    )?;
    let table = text(obj, "table", MAX_FIELD)?;
    let exists = flag(obj, "exists_in_target")?;
    let comparison = obj.get("comparison").filter(|v| !v.is_null());
    let compare_error = opt_text(obj, "compare_error", MAX_FIELD)?;
    let probe = if !exists {
        if !obj["has_data_in_target"].is_null() || comparison.is_some() || compare_error.is_some() {
            return Err("bad_fact_payload");
        }
        Probe::Missing
    } else {
        let has_data = flag(obj, "has_data_in_target")?;
        match (comparison, compare_error) {
            (Some(raw), None) => Probe::Compared(has_data, parse_comparison(raw)?),
            (None, Some(error)) => Probe::CompareFailed(has_data, error),
            _ => return Err("bad_fact_payload"),
        }
    };
    Ok(Fact { table, probe })
}

fn alert_to_json(alert: &Alert) -> Value {
    json!({
        "level": alert.level.value(),
        "table": alert.table,
        "message": alert.message,
        "details": alert.details,
    })
}

fn parse_alert(value: &Value) -> Result<Alert, &'static str> {
    let obj = object(
        value,
        &["level", "table", "message", "details"],
        "bad_alert_payload",
    )?;
    let level = Level::parse(&text(obj, "level", 16)?).ok_or("bad_alert_level")?;
    Ok(Alert {
        level,
        table: text(obj, "table", MAX_FIELD)?,
        message: text(obj, "message", MAX_STRING)?,
        details: opt_text(obj, "details", MAX_STRING)?,
    })
}

fn status_to_json(status: &TableStatus) -> Value {
    json!({
        "source_schema": status.source_schema,
        "target_schema": status.target_schema,
        "table": status.table,
        "exists_in_target": status.exists_in_target,
        "has_data_in_target": status.has_data_in_target,
        "structure_matches": status.structure_matches,
        "source_columns": status.source_columns,
        "target_columns": status.target_columns,
        "missing_columns": status.missing_columns,
        "extra_columns": status.extra_columns,
        "source_row_count": status.source_row_count.map(count_to_json),
        "target_row_count": status.target_row_count.map(count_to_json),
        "row_count_diff_percent": status.row_count_diff_percent,
        "alerts": status.alerts.iter().map(alert_to_json).collect::<Vec<_>>(),
    })
}

fn count_to_json(value: i128) -> Value {
    i64::try_from(value)
        .map(Value::from)
        .or_else(|_| u64::try_from(value).map(Value::from))
        .unwrap_or(Value::Null)
}

fn parse_status(value: &Value) -> Result<TableStatus, &'static str> {
    let obj = object(
        value,
        &[
            "source_schema",
            "target_schema",
            "table",
            "exists_in_target",
            "has_data_in_target",
            "structure_matches",
            "source_columns",
            "target_columns",
            "missing_columns",
            "extra_columns",
            "source_row_count",
            "target_row_count",
            "row_count_diff_percent",
            "alerts",
        ],
        "bad_table_status_payload",
    )?;
    Ok(TableStatus {
        source_schema: text(obj, "source_schema", MAX_FIELD)?,
        target_schema: text(obj, "target_schema", MAX_FIELD)?,
        table: text(obj, "table", MAX_FIELD)?,
        exists_in_target: flag(obj, "exists_in_target")?,
        has_data_in_target: flag(obj, "has_data_in_target")?,
        structure_matches: flag(obj, "structure_matches")?,
        source_columns: text_list(obj, "source_columns")?,
        target_columns: text_list(obj, "target_columns")?,
        missing_columns: text_list(obj, "missing_columns")?,
        extra_columns: text_list(obj, "extra_columns")?,
        source_row_count: opt_count(obj, "source_row_count")?,
        target_row_count: opt_count(obj, "target_row_count")?,
        row_count_diff_percent: opt_number(obj, "row_count_diff_percent")?,
        alerts: array(obj, "alerts")?
            .iter()
            .map(parse_alert)
            .collect::<Result<_, _>>()?,
    })
}

fn report_to_json(report: &Report) -> Value {
    json!({
        "source_schema": report.source_schema,
        "target_schema": report.target_schema,
        "twb_path": report.twb_path,
        "timestamp": report.timestamp,
        "tables": report.tables.iter().map(status_to_json).collect::<Vec<_>>(),
        "total_tables": report.total_tables,
        "tables_ready": report.tables_ready,
        "tables_with_warnings": report.tables_with_warnings,
        "tables_blocked": report.tables_blocked,
        "alerts": report.alerts.iter().map(alert_to_json).collect::<Vec<_>>(),
        "migration_possible": report.migration_possible,
        "migration_file": report.migration_file,
    })
}

fn parse_report(value: &Value) -> Result<Report, &'static str> {
    let obj = object(
        value,
        &[
            "source_schema",
            "target_schema",
            "twb_path",
            "timestamp",
            "tables",
            "total_tables",
            "tables_ready",
            "tables_with_warnings",
            "tables_blocked",
            "alerts",
            "migration_possible",
            "migration_file",
        ],
        "bad_report_payload",
    )?;
    Ok(Report {
        source_schema: text(obj, "source_schema", MAX_FIELD)?,
        target_schema: text(obj, "target_schema", MAX_FIELD)?,
        twb_path: text(obj, "twb_path", MAX_FIELD)?,
        timestamp: text(obj, "timestamp", MAX_FIELD)?,
        tables: array(obj, "tables")?
            .iter()
            .map(parse_status)
            .collect::<Result<_, _>>()?,
        total_tables: int(obj, "total_tables")?,
        tables_ready: int(obj, "tables_ready")?,
        tables_with_warnings: int(obj, "tables_with_warnings")?,
        tables_blocked: int(obj, "tables_blocked")?,
        alerts: array(obj, "alerts")?
            .iter()
            .map(parse_alert)
            .collect::<Result<_, _>>()?,
        migration_possible: flag(obj, "migration_possible")?,
        migration_file: opt_text(obj, "migration_file", MAX_FIELD)?,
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
    let request = dataviz_json::parse(input, &limits)?;
    let obj = request.as_object().ok_or("bad_request")?;
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    match obj.get("op").and_then(Value::as_str) {
        Some("extract_tables") => {
            let obj = object(&request, &["protocol", "op", "xml"], "bad_request_keys")?;
            let tables = extract_tables(&text(obj, "xml", MAX_XML_BYTES)?)?;
            Ok(envelope(
                "ok",
                json!({"tables": tables.iter().map(table_ref_to_json).collect::<Vec<_>>()}),
            ))
        }
        Some("rewrite_schema") => {
            let obj = object(
                &request,
                &[
                    "protocol",
                    "op",
                    "content",
                    "source_schema",
                    "target_schema",
                ],
                "bad_request_keys",
            )?;
            let content = rewrite_schema(
                &text(obj, "content", MAX_XML_BYTES)?,
                &text(obj, "source_schema", MAX_FIELD)?,
                &text(obj, "target_schema", MAX_FIELD)?,
            );
            Ok(envelope("ok", json!({"content": content})))
        }
        Some("build_validation_report") => {
            let obj = object(
                &request,
                &[
                    "protocol",
                    "op",
                    "twb_path",
                    "source_schema",
                    "target_schema",
                    "timestamp",
                    "tables",
                    "facts",
                    "connection_error",
                ],
                "bad_request_keys",
            )?;
            let input = ValidationInput {
                twb_path: text(obj, "twb_path", MAX_FIELD)?,
                source_schema: text(obj, "source_schema", MAX_FIELD)?,
                target_schema: text(obj, "target_schema", MAX_FIELD)?,
                timestamp: text(obj, "timestamp", MAX_FIELD)?,
                tables: array(obj, "tables")?
                    .iter()
                    .map(parse_table_ref)
                    .collect::<Result<_, _>>()?,
                facts: array(obj, "facts")?
                    .iter()
                    .map(parse_fact)
                    .collect::<Result<_, _>>()?,
                connection_error: opt_text(obj, "connection_error", MAX_FIELD)?,
            };
            let report = build_validation_report(input)?;
            Ok(envelope("ok", json!({"report": report_to_json(&report)})))
        }
        Some("render_report_text") => {
            let obj = object(&request, &["protocol", "op", "report"], "bad_request_keys")?;
            let report = parse_report(&obj["report"])?;
            let text = render_report_text(&report).map_err(|_| "report_none_count")?;
            Ok(envelope("ok", json!({"text": text})))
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
