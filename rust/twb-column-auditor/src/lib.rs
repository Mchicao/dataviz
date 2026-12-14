mod auditor;

use auditor::{ColumnInfo, DatasourceAudit, WorkbookAudit, audit_twb_xml, generate_audit_report};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.twb_column_auditor.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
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
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
}

fn req_opt_i64(obj: &Map<String, Value>, key: &str) -> Result<Option<i64>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num.as_i64().map(Some).ok_or("bad_optional_int"),
        _ => Err("bad_optional_int"),
    }
}

fn column_to_json(col: &ColumnInfo) -> Value {
    json!({
        "name": col.name,
        "local_name": col.local_name,
        "data_type": col.data_type,
        "width": col.width,
        "aggregation": col.aggregation,
        "is_used": col.is_used,
        "is_hidden": col.is_hidden,
        "is_calculated": col.is_calculated,
        "used_in_worksheets": col.used_in_worksheets,
    })
}

fn datasource_to_json(ds: &DatasourceAudit) -> Value {
    json!({
        "name": ds.name,
        "caption": ds.caption,
        "table": ds.table,
        "schema": ds.schema,
        "server": ds.server,
        "database": ds.database,
        "total_columns": ds.total_columns,
        "used_columns": ds.used_columns,
        "unused_columns": ds.unused_columns,
        "hidden_columns": ds.hidden_columns,
        "connection_class": ds.connection_class,
        "custom_sql": ds.custom_sql,
        "columns": ds.columns.iter().map(column_to_json).collect::<Vec<_>>(),
    })
}

fn audit_to_json(audit: &WorkbookAudit) -> Value {
    json!({
        "file_path": audit.file_path,
        "workbook_name": audit.workbook_name,
        "datasources": audit.datasources.iter().map(datasource_to_json).collect::<Vec<_>>(),
        "worksheets_count": audit.worksheets_count,
        "dashboards_count": audit.dashboards_count,
        "total_columns": audit.total_columns,
        "total_used": audit.total_used,
        "total_unused": audit.total_unused,
    })
}

fn parse_column(value: &Value) -> Result<ColumnInfo, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_column_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "local_name",
            "data_type",
            "width",
            "aggregation",
            "is_used",
            "is_hidden",
            "is_calculated",
            "used_in_worksheets",
        ],
    )?;
    let Some(raw_ws) = obj.get("used_in_worksheets").and_then(Value::as_array) else {
        return Err("bad_worksheets_list");
    };
    if raw_ws.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut used_in_worksheets = Vec::with_capacity(raw_ws.len());
    for item in raw_ws {
        let Some(ws) = item.as_str() else {
            return Err("bad_worksheet_name");
        };
        if ws.len() > MAX_STRING {
            return Err("string_budget");
        }
        used_in_worksheets.push(ws.to_owned());
    }
    Ok(ColumnInfo {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        local_name: req_str(obj, "local_name", MAX_STRING)?.to_owned(),
        data_type: req_str(obj, "data_type", MAX_STRING)?.to_owned(),
        width: req_opt_i64(obj, "width")?,
        aggregation: req_opt_str(obj, "aggregation", MAX_STRING)?,
        is_used: req_bool(obj, "is_used")?,
        is_hidden: req_bool(obj, "is_hidden")?,
        is_calculated: req_bool(obj, "is_calculated")?,
        used_in_worksheets,
    })
}

fn parse_datasource(value: &Value) -> Result<DatasourceAudit, &'static str> {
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
            "server",
            "database",
            "total_columns",
            "used_columns",
            "unused_columns",
            "hidden_columns",
            "connection_class",
            "custom_sql",
            "columns",
        ],
    )?;
    let Some(raw_cols) = obj.get("columns").and_then(Value::as_array) else {
        return Err("bad_columns_list");
    };
    if raw_cols.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut columns = Vec::with_capacity(raw_cols.len());
    for item in raw_cols {
        columns.push(parse_column(item)?);
    }
    Ok(DatasourceAudit {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        caption: req_str(obj, "caption", MAX_STRING)?.to_owned(),
        table: req_opt_str(obj, "table", MAX_STRING)?,
        schema: req_opt_str(obj, "schema", MAX_STRING)?,
        server: req_opt_str(obj, "server", MAX_STRING)?,
        database: req_opt_str(obj, "database", MAX_STRING)?,
        total_columns: req_i64(obj, "total_columns")?,
        used_columns: req_i64(obj, "used_columns")?,
        unused_columns: req_i64(obj, "unused_columns")?,
        hidden_columns: req_i64(obj, "hidden_columns")?,
        connection_class: req_opt_str(obj, "connection_class", MAX_STRING)?,
        custom_sql: req_opt_str(obj, "custom_sql", MAX_STRING)?,
        columns,
    })
}

fn parse_audit(value: &Value) -> Result<WorkbookAudit, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_audit_payload");
    };
    require_keys(
        obj,
        &[
            "file_path",
            "workbook_name",
            "datasources",
            "worksheets_count",
            "dashboards_count",
            "total_columns",
            "total_used",
            "total_unused",
        ],
    )?;
    let Some(raw_ds) = obj.get("datasources").and_then(Value::as_array) else {
        return Err("bad_datasources_list");
    };
    if raw_ds.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut datasources = Vec::with_capacity(raw_ds.len());
    for item in raw_ds {
        datasources.push(parse_datasource(item)?);
    }
    Ok(WorkbookAudit {
        file_path: req_str(obj, "file_path", MAX_STRING)?.to_owned(),
        workbook_name: req_str(obj, "workbook_name", MAX_STRING)?.to_owned(),
        datasources,
        worksheets_count: req_i64(obj, "worksheets_count")?,
        dashboards_count: req_i64(obj, "dashboards_count")?,
        total_columns: req_i64(obj, "total_columns")?,
        total_used: req_i64(obj, "total_used")?,
        total_unused: req_i64(obj, "total_unused")?,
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
        "audit_twb" | "audit_twbx" => {
            require_keys(obj, &["protocol", "op", "file_path", "xml"])?;
            let file_path = req_str(obj, "file_path", MAX_STRING)?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let audit = audit_twb_xml(file_path, xml)?;
            Ok(envelope("ok", json!({"audit": audit_to_json(&audit)})))
        }
        "generate_audit_report" => {
            require_keys(obj, &["protocol", "op", "audit"])?;
            let Some(raw_audit) = obj.get("audit") else {
                return Err("bad_audit_payload");
            };
            let audit = parse_audit(raw_audit)?;
            let report = generate_audit_report(&audit);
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
