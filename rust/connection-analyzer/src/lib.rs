mod analyzer;

use analyzer::{
    ConnectionAnalysis, ConnectionType, CustomSqlIssue, WorkbookConnectionAnalysis,
    analyze_custom_sql, analyze_twb_xml, generate_connection_report,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.connection_analyzer.v1";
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

fn issue_to_json(issue: &CustomSqlIssue) -> Value {
    json!({
        "issue_type": issue.issue_type,
        "severity": issue.severity,
        "description": issue.description,
        "suggestion": issue.suggestion,
    })
}

fn datasource_to_json(ds: &ConnectionAnalysis) -> Value {
    json!({
        "datasource_name": ds.datasource_name,
        "datasource_caption": ds.datasource_caption,
        "connection_type": ds.connection_type.as_str(),
        "table_name": ds.table_name,
        "schema_name": ds.schema_name,
        "server": ds.server,
        "database": ds.database,
        "custom_sql": ds.custom_sql,
        "issues": ds.issues.iter().map(issue_to_json).collect::<Vec<_>>(),
    })
}

fn analysis_to_json(analysis: &WorkbookConnectionAnalysis) -> Value {
    json!({
        "file_path": analysis.file_path,
        "datasources": analysis.datasources.iter().map(datasource_to_json).collect::<Vec<_>>(),
    })
}

fn parse_issue(value: &Value) -> Result<CustomSqlIssue, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_issue_payload");
    };
    require_keys(
        obj,
        &["issue_type", "severity", "description", "suggestion"],
    )?;
    Ok(CustomSqlIssue {
        issue_type: req_str(obj, "issue_type", MAX_STRING)?.to_owned(),
        severity: req_str(obj, "severity", MAX_STRING)?.to_owned(),
        description: req_str(obj, "description", MAX_STRING)?.to_owned(),
        suggestion: req_str(obj, "suggestion", MAX_STRING)?.to_owned(),
    })
}

fn parse_datasource(value: &Value) -> Result<ConnectionAnalysis, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_datasource_payload");
    };
    require_keys(
        obj,
        &[
            "datasource_name",
            "datasource_caption",
            "connection_type",
            "table_name",
            "schema_name",
            "server",
            "database",
            "custom_sql",
            "issues",
        ],
    )?;
    let conn_type_raw = req_str(obj, "connection_type", 64)?;
    let Some(connection_type) = ConnectionType::parse(conn_type_raw) else {
        return Err("bad_connection_type");
    };
    let Some(raw_issues) = obj.get("issues").and_then(Value::as_array) else {
        return Err("bad_issues_list");
    };
    if raw_issues.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut issues = Vec::with_capacity(raw_issues.len());
    for item in raw_issues {
        issues.push(parse_issue(item)?);
    }
    Ok(ConnectionAnalysis {
        datasource_name: req_str(obj, "datasource_name", MAX_STRING)?.to_owned(),
        datasource_caption: req_str(obj, "datasource_caption", MAX_STRING)?.to_owned(),
        connection_type,
        table_name: req_opt_str(obj, "table_name", MAX_STRING)?,
        schema_name: req_opt_str(obj, "schema_name", MAX_STRING)?,
        server: req_opt_str(obj, "server", MAX_STRING)?,
        database: req_opt_str(obj, "database", MAX_STRING)?,
        custom_sql: req_opt_str(obj, "custom_sql", MAX_STRING)?,
        issues,
    })
}

fn parse_analysis(value: &Value) -> Result<WorkbookConnectionAnalysis, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_analysis_payload");
    };
    require_keys(obj, &["file_path", "datasources"])?;
    let file_path = req_str(obj, "file_path", MAX_STRING)?.to_owned();
    let Some(raw_datasources) = obj.get("datasources").and_then(Value::as_array) else {
        return Err("bad_datasources_list");
    };
    if raw_datasources.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut datasources = Vec::with_capacity(raw_datasources.len());
    for item in raw_datasources {
        datasources.push(parse_datasource(item)?);
    }
    Ok(WorkbookConnectionAnalysis {
        file_path,
        datasources,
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
        "evaluate_custom_sql" => {
            require_keys(obj, &["protocol", "op", "sql"])?;
            let sql = req_str(obj, "sql", MAX_STRING)?;
            let issues = analyze_custom_sql(sql);
            Ok(envelope(
                "ok",
                json!({"issues": issues.iter().map(issue_to_json).collect::<Vec<_>>()}),
            ))
        }
        "analyze_twb_xml" => {
            require_keys(obj, &["protocol", "op", "file_path", "xml"])?;
            let file_path = req_str(obj, "file_path", MAX_STRING)?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let analysis = analyze_twb_xml(file_path, xml)?;
            Ok(envelope(
                "ok",
                json!({"analysis": analysis_to_json(&analysis)}),
            ))
        }
        "generate_connection_report" => {
            require_keys(obj, &["protocol", "op", "analysis"])?;
            let Some(raw_analysis) = obj.get("analysis") else {
                return Err("bad_analysis_payload");
            };
            let analysis = parse_analysis(raw_analysis)?;
            let report = generate_connection_report(&analysis);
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
