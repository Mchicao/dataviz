mod recommender;

use recommender::{
    AuditColumnInput, BlendedSheetInput, CalculatedFieldInput, ConnectionDatasourceInput,
    CustomSqlIssueInput, DatasourceAuditInput, Effort, OptimizationReport, Priority,
    Recommendation, RecommendationType, WorkbookAuditInput, WorkbookCalculationsInput,
    WorkbookConnectionAnalysisInput, generate_recommendations, generate_report_markdown,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.optimization_recommender.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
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

fn req_opt_i64(obj: &Map<String, Value>, key: &str) -> Result<Option<i64>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(_) => req_i64(obj, key).map(Some),
        None => Err("bad_int_field"),
    }
}

fn req_opt_f64(obj: &Map<String, Value>, key: &str) -> Result<Option<f64>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => {
            let Some(f) = num.as_f64() else {
                return Err("bad_float_field");
            };
            if !f.is_finite() {
                return Err("non_finite_float");
            }
            Ok(Some(f))
        }
        _ => Err("bad_float_field"),
    }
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

fn parse_audit_column(value: &Value) -> Result<AuditColumnInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_column_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "is_used",
            "is_hidden",
            "is_calculated",
            "estimated_bytes",
        ],
    )?;
    Ok(AuditColumnInput {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        is_used: req_bool(obj, "is_used")?,
        is_hidden: req_bool(obj, "is_hidden")?,
        is_calculated: req_bool(obj, "is_calculated")?,
        estimated_bytes: req_i64(obj, "estimated_bytes")?,
    })
}

fn parse_datasource_audit(value: &Value) -> Result<DatasourceAuditInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_datasource_audit_payload");
    };
    require_keys(
        obj,
        &[
            "caption",
            "table",
            "schema",
            "total_columns",
            "used_columns",
            "hidden_columns",
            "usage_percent",
            "estimated_savings_bytes_per_row",
            "columns",
        ],
    )?;
    let raw_columns = req_array(obj, "columns")?;
    let mut columns = Vec::with_capacity(raw_columns.len());
    for item in raw_columns {
        columns.push(parse_audit_column(item)?);
    }
    Ok(DatasourceAuditInput {
        caption: req_str(obj, "caption", MAX_STRING)?.to_owned(),
        table: req_opt_str(obj, "table", MAX_STRING)?,
        schema: req_opt_str(obj, "schema", MAX_STRING)?,
        total_columns: req_i64(obj, "total_columns")?,
        used_columns: req_i64(obj, "used_columns")?,
        hidden_columns: req_i64(obj, "hidden_columns")?,
        usage_percent: req_opt_f64(obj, "usage_percent")?,
        estimated_savings_bytes_per_row: req_opt_i64(obj, "estimated_savings_bytes_per_row")?,
        columns,
    })
}

fn parse_workbook_audit(value: &Value) -> Result<WorkbookAuditInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_audit_payload");
    };
    require_keys(obj, &["workbook_name", "datasources"])?;
    let raw_datasources = req_array(obj, "datasources")?;
    let mut datasources = Vec::with_capacity(raw_datasources.len());
    for item in raw_datasources {
        datasources.push(parse_datasource_audit(item)?);
    }
    Ok(WorkbookAuditInput {
        workbook_name: req_str(obj, "workbook_name", MAX_STRING)?.to_owned(),
        datasources,
    })
}

fn parse_sql_issue(value: &Value) -> Result<CustomSqlIssueInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_issue_payload");
    };
    require_keys(obj, &["issue_type"])?;
    Ok(CustomSqlIssueInput {
        issue_type: req_str(obj, "issue_type", MAX_STRING)?.to_owned(),
    })
}

fn parse_connection_ds(value: &Value) -> Result<ConnectionDatasourceInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_conn_ds_payload");
    };
    require_keys(obj, &["datasource_caption", "connection_type", "issues"])?;
    let raw_issues = req_array(obj, "issues")?;
    let mut issues = Vec::with_capacity(raw_issues.len());
    for item in raw_issues {
        issues.push(parse_sql_issue(item)?);
    }
    Ok(ConnectionDatasourceInput {
        datasource_caption: req_str(obj, "datasource_caption", MAX_STRING)?.to_owned(),
        connection_type: req_str(obj, "connection_type", 64)?.to_owned(),
        issues,
    })
}

fn parse_conn_analysis(
    value: &Value,
) -> Result<Option<WorkbookConnectionAnalysisInput>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_conn_analysis_payload");
    };
    require_keys(obj, &["datasources"])?;
    let raw_datasources = req_array(obj, "datasources")?;
    let mut datasources = Vec::with_capacity(raw_datasources.len());
    for item in raw_datasources {
        datasources.push(parse_connection_ds(item)?);
    }
    Ok(Some(WorkbookConnectionAnalysisInput { datasources }))
}

fn parse_calculated_field(value: &Value) -> Result<CalculatedFieldInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_calc_field_payload");
    };
    require_keys(
        obj,
        &["caption", "formula", "calc_type", "complexity_score"],
    )?;
    Ok(CalculatedFieldInput {
        caption: req_str(obj, "caption", MAX_STRING)?.to_owned(),
        formula: req_str(obj, "formula", MAX_STRING)?.to_owned(),
        calc_type: req_str(obj, "calc_type", 64)?.to_owned(),
        complexity_score: req_i64(obj, "complexity_score")?,
    })
}

fn parse_calc_analysis(value: &Value) -> Result<Option<WorkbookCalculationsInput>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_calc_analysis_payload");
    };
    require_keys(obj, &["calculated_fields"])?;
    let raw_fields = req_array(obj, "calculated_fields")?;
    let mut calculated_fields = Vec::with_capacity(raw_fields.len());
    for item in raw_fields {
        calculated_fields.push(parse_calculated_field(item)?);
    }
    Ok(Some(WorkbookCalculationsInput { calculated_fields }))
}

fn parse_blended_sheet(value: &Value) -> Result<BlendedSheetInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_blended_sheet_payload");
    };
    require_keys(
        obj,
        &[
            "worksheet_name",
            "primary_datasource",
            "secondary_datasources",
        ],
    )?;
    let raw_secondary = req_array(obj, "secondary_datasources")?;
    let mut secondary_datasources = Vec::with_capacity(raw_secondary.len());
    for item in raw_secondary {
        let Some(s) = item.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        secondary_datasources.push(s.to_owned());
    }
    Ok(BlendedSheetInput {
        worksheet_name: req_str(obj, "worksheet_name", MAX_STRING)?.to_owned(),
        primary_datasource: req_str(obj, "primary_datasource", MAX_STRING)?.to_owned(),
        secondary_datasources,
    })
}

fn parse_blended_sheets(value: &Value) -> Result<Option<Vec<BlendedSheetInput>>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(raw_sheets) = value.as_array() else {
        return Err("bad_blended_sheets_payload");
    };
    if raw_sheets.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut sheets = Vec::with_capacity(raw_sheets.len());
    for item in raw_sheets {
        sheets.push(parse_blended_sheet(item)?);
    }
    Ok(Some(sheets))
}

fn parse_recommendation(value: &Value) -> Result<Recommendation, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_recommendation_payload");
    };
    require_keys(
        obj,
        &[
            "rec_type",
            "priority",
            "effort",
            "title",
            "description",
            "datasource",
            "estimated_savings",
            "sql_suggestion",
        ],
    )?;
    let rec_type = RecommendationType::parse(req_str(obj, "rec_type", 64)?)
        .ok_or("bad_recommendation_type")?;
    let priority = Priority::parse(req_str(obj, "priority", 64)?).ok_or("bad_priority")?;
    let effort = Effort::parse(req_str(obj, "effort", 64)?).ok_or("bad_effort")?;
    Ok(Recommendation {
        rec_type,
        priority,
        effort,
        title: req_str(obj, "title", MAX_STRING)?.to_owned(),
        description: req_str(obj, "description", MAX_STRING)?.to_owned(),
        datasource: req_opt_str(obj, "datasource", MAX_STRING)?,
        estimated_savings: req_opt_str(obj, "estimated_savings", MAX_STRING)?,
        sql_suggestion: req_opt_str(obj, "sql_suggestion", MAX_STRING)?,
    })
}

fn parse_report(value: &Value) -> Result<OptimizationReport, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_report_payload");
    };
    require_keys(obj, &["workbook_name", "recommendations"])?;
    let raw_recs = req_array(obj, "recommendations")?;
    let mut recommendations = Vec::with_capacity(raw_recs.len());
    for item in raw_recs {
        recommendations.push(parse_recommendation(item)?);
    }
    Ok(OptimizationReport {
        workbook_name: req_str(obj, "workbook_name", MAX_STRING)?.to_owned(),
        recommendations,
    })
}

fn recommendation_to_json(rec: &Recommendation) -> Value {
    json!({
        "rec_type": rec.rec_type.as_str(),
        "priority": rec.priority.as_str(),
        "effort": rec.effort.as_str(),
        "title": rec.title,
        "description": rec.description,
        "datasource": rec.datasource,
        "estimated_savings": rec.estimated_savings,
        "sql_suggestion": rec.sql_suggestion,
    })
}

fn report_to_json(report: &OptimizationReport) -> Value {
    json!({
        "workbook_name": report.workbook_name,
        "recommendations": report.recommendations.iter().map(recommendation_to_json).collect::<Vec<_>>(),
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
        "generate_recommendations" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "audit",
                    "conn_analysis",
                    "calc_analysis",
                    "blended_sheets",
                ],
            )?;
            let audit = parse_workbook_audit(obj.get("audit").ok_or("bad_audit_payload")?)?;
            let conn_analysis = parse_conn_analysis(
                obj.get("conn_analysis")
                    .ok_or("bad_conn_analysis_payload")?,
            )?;
            let calc_analysis = parse_calc_analysis(
                obj.get("calc_analysis")
                    .ok_or("bad_calc_analysis_payload")?,
            )?;
            let blended_sheets = parse_blended_sheets(
                obj.get("blended_sheets")
                    .ok_or("bad_blended_sheets_payload")?,
            )?;
            let report = generate_recommendations(
                &audit,
                conn_analysis.as_ref(),
                calc_analysis.as_ref(),
                blended_sheets.as_deref(),
            );
            Ok(envelope("ok", json!({"report": report_to_json(&report)})))
        }
        "generate_report_markdown" => {
            require_keys(obj, &["protocol", "op", "report"])?;
            let report = parse_report(obj.get("report").ok_or("bad_report_payload")?)?;
            let markdown = generate_report_markdown(&report);
            Ok(envelope("ok", json!({"markdown": markdown})))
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
