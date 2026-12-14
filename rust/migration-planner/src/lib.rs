mod planner;

use planner::{
    AuditInput, CalcPlanInput, CalculatedFieldInput, ConnectionDatasourceInput, EffortCalcInput,
    MarkdownPlanInput, MigrationEffort, MigrationPlan, PlanGenerateInput, SqlIssueInput,
    calculate_effort, generate_migration_plan, migration_plan_to_dict, migration_plan_to_markdown,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.migration_planner.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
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

fn req_usize(obj: &Map<String, Value>, key: &str) -> Result<usize, &'static str> {
    let val = req_i64(obj, key)?;
    usize::try_from(val).map_err(|_| "int_range")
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

fn req_object_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<Value>, &'static str> {
    let items = req_array(obj, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !item.is_object() {
            return Err("bad_object_field");
        }
        out.push(item.clone());
    }
    Ok(out)
}

fn parse_effort_audit(value: &Value) -> Result<(usize, i64), &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_audit_payload");
    };
    require_keys(obj, &["datasources_count", "total_columns"])?;
    let ds_count = req_usize(obj, "datasources_count")?;
    if ds_count > MAX_ITEMS {
        return Err("item_budget");
    }
    let total_columns = req_i64(obj, "total_columns")?;
    Ok((ds_count, total_columns))
}

fn parse_effort_conn(value: &Value) -> Result<Option<Vec<String>>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_conn_payload");
    };
    require_keys(obj, &["connection_types"])?;
    Ok(Some(req_str_list(obj, "connection_types")?))
}

fn parse_effort_calc(value: &Value) -> Result<Option<EffortCalcInput>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_calc_payload");
    };
    require_keys(obj, &["lod_count", "table_calc_count"])?;
    Ok(Some(EffortCalcInput {
        lod_count: req_i64(obj, "lod_count")?,
        table_calc_count: req_i64(obj, "table_calc_count")?,
    }))
}

fn parse_opt(value: &Value) -> Result<Option<i64>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_opt_payload");
    };
    require_keys(obj, &["high_priority_count"])?;
    Ok(Some(req_i64(obj, "high_priority_count")?))
}

fn parse_plan_audit(value: &Value) -> Result<AuditInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_audit_payload");
    };
    require_keys(
        obj,
        &[
            "workbook_name",
            "datasources_count",
            "worksheets_count",
            "dashboards_count",
            "total_columns",
        ],
    )?;
    let datasources_count = req_usize(obj, "datasources_count")?;
    if datasources_count > MAX_ITEMS {
        return Err("item_budget");
    }
    Ok(AuditInput {
        workbook_name: req_str(obj, "workbook_name", MAX_STRING)?.to_owned(),
        datasources_count,
        worksheets_count: req_i64(obj, "worksheets_count")?,
        dashboards_count: req_i64(obj, "dashboards_count")?,
        total_columns: req_i64(obj, "total_columns")?,
    })
}

fn parse_sql_issue(value: &Value) -> Result<SqlIssueInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_issue_payload");
    };
    require_keys(
        obj,
        &["issue_type", "severity", "description", "suggestion"],
    )?;
    Ok(SqlIssueInput {
        issue_type: req_str(obj, "issue_type", MAX_STRING)?.to_owned(),
        severity: req_str(obj, "severity", MAX_STRING)?.to_owned(),
        description: req_str(obj, "description", MAX_STRING)?.to_owned(),
        suggestion: req_str(obj, "suggestion", MAX_STRING)?.to_owned(),
    })
}

fn parse_conn_datasource(value: &Value) -> Result<ConnectionDatasourceInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_conn_ds_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "caption",
            "type",
            "table",
            "schema",
            "server",
            "database",
            "custom_sql",
            "issues",
        ],
    )?;
    let raw_issues = req_array(obj, "issues")?;
    let mut issues = Vec::with_capacity(raw_issues.len());
    for item in raw_issues {
        issues.push(parse_sql_issue(item)?);
    }
    Ok(ConnectionDatasourceInput {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        caption: req_str(obj, "caption", MAX_STRING)?.to_owned(),
        connection_type: req_str(obj, "type", 64)?.to_owned(),
        table: req_opt_str(obj, "table", MAX_STRING)?,
        schema: req_opt_str(obj, "schema", MAX_STRING)?,
        server: req_opt_str(obj, "server", MAX_STRING)?,
        database: req_opt_str(obj, "database", MAX_STRING)?,
        custom_sql: req_opt_str(obj, "custom_sql", MAX_STRING)?,
        issues,
    })
}

fn parse_plan_conn(value: &Value) -> Result<Option<Vec<ConnectionDatasourceInput>>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_conn_payload");
    };
    require_keys(obj, &["datasources"])?;
    let raw_ds = req_array(obj, "datasources")?;
    let mut datasources = Vec::with_capacity(raw_ds.len());
    for item in raw_ds {
        datasources.push(parse_conn_datasource(item)?);
    }
    Ok(Some(datasources))
}

fn parse_calculated_field(value: &Value) -> Result<CalculatedFieldInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_calc_field_payload");
    };
    require_keys(
        obj,
        &[
            "name",
            "type",
            "complexity",
            "referenced_columns",
            "used_by_worksheets",
        ],
    )?;
    Ok(CalculatedFieldInput {
        name: req_str(obj, "name", MAX_STRING)?.to_owned(),
        calc_type: req_str(obj, "type", 64)?.to_owned(),
        complexity_score: req_i64(obj, "complexity")?,
        referenced_columns: req_str_list(obj, "referenced_columns")?,
        used_by_worksheets: req_str_list(obj, "used_by_worksheets")?,
    })
}

fn parse_plan_calc(value: &Value) -> Result<Option<CalcPlanInput>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err("bad_calc_payload");
    };
    require_keys(
        obj,
        &[
            "total_calculations",
            "lod_count",
            "table_calc_count",
            "calculated_fields",
        ],
    )?;
    let raw_fields = req_array(obj, "calculated_fields")?;
    let mut calculated_fields = Vec::with_capacity(raw_fields.len());
    for item in raw_fields {
        calculated_fields.push(parse_calculated_field(item)?);
    }
    Ok(Some(CalcPlanInput {
        total_calculations: req_i64(obj, "total_calculations")?,
        lod_count: req_i64(obj, "lod_count")?,
        table_calc_count: req_i64(obj, "table_calc_count")?,
        calculated_fields,
    }))
}

fn parse_effort_obj(value: &Value) -> Result<MigrationEffort, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_effort_payload");
    };
    require_keys(obj, &["complexity_level", "estimated_hours", "rationale"])?;
    Ok(MigrationEffort {
        complexity_level: req_str(obj, "complexity_level", 64)?.to_owned(),
        estimated_hours: req_i64(obj, "estimated_hours")?,
        rationale: req_str_list(obj, "rationale")?,
    })
}

fn parse_markdown_plan(value: &Value) -> Result<MarkdownPlanInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_plan_payload");
    };
    require_keys(
        obj,
        &[
            "workbook_name",
            "generated_at",
            "summary",
            "expected_result",
            "effort",
            "risks",
            "manual_work",
            "strategy_steps",
        ],
    )?;
    Ok(MarkdownPlanInput {
        workbook_name: req_str(obj, "workbook_name", MAX_STRING)?.to_owned(),
        generated_at: req_str(obj, "generated_at", MAX_STRING)?.to_owned(),
        summary: req_str(obj, "summary", MAX_STRING)?.to_owned(),
        expected_result: req_str(obj, "expected_result", MAX_STRING)?.to_owned(),
        effort: parse_effort_obj(obj.get("effort").ok_or("bad_effort_payload")?)?,
        risks: req_str_list(obj, "risks")?,
        manual_work: req_str_list(obj, "manual_work")?,
        strategy_steps: req_str_list(obj, "strategy_steps")?,
    })
}

fn validate_plan_for_dict(obj: &Map<String, Value>) -> Result<(), &'static str> {
    require_keys(
        obj,
        &[
            "workbook_name",
            "generated_at",
            "summary",
            "effort",
            "risks",
            "strategy_steps",
            "coverage",
            "sources",
            "visuals",
            "calculations",
            "filters",
            "interactions",
            "dependencies",
            "manual_work",
            "recommendations",
            "expected_result",
            "evidence",
            "universal_migration_claim",
        ],
    )?;
    let Some(effort_obj) = obj.get("effort").and_then(Value::as_object) else {
        return Err("bad_effort_payload");
    };
    require_keys(
        effort_obj,
        &["complexity_level", "estimated_hours", "rationale"],
    )?;
    if !effort_obj.get("rationale").is_some_and(Value::is_array) {
        return Err("bad_effort_payload");
    }
    if !obj.get("coverage").is_some_and(Value::is_object) {
        return Err("bad_coverage_payload");
    }
    for array_key in [
        "risks",
        "strategy_steps",
        "sources",
        "visuals",
        "calculations",
        "filters",
        "interactions",
        "dependencies",
        "manual_work",
        "recommendations",
        "evidence",
    ] {
        req_array(obj, array_key)?;
    }
    Ok(())
}

fn effort_to_json(effort: &MigrationEffort) -> Value {
    json!({
        "complexity_level": effort.complexity_level,
        "estimated_hours": effort.estimated_hours,
        "rationale": effort.rationale,
    })
}

fn plan_to_json(plan: &MigrationPlan) -> Value {
    json!({
        "workbook_name": plan.workbook_name,
        "generated_at": plan.generated_at,
        "summary": plan.summary,
        "effort": effort_to_json(&plan.effort),
        "risks": plan.risks,
        "strategy_steps": plan.strategy_steps,
        "coverage": plan.coverage,
        "sources": plan.sources,
        "visuals": plan.visuals,
        "calculations": plan.calculations,
        "filters": plan.filters,
        "interactions": plan.interactions,
        "dependencies": plan.dependencies,
        "manual_work": plan.manual_work,
        "recommendations": plan.recommendations,
        "expected_result": plan.expected_result,
        "evidence": plan.evidence,
        "universal_migration_claim": plan.universal_migration_claim,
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
        "calculate_effort" => {
            require_keys(obj, &["protocol", "op", "audit", "conn", "calc", "opt"])?;
            let (datasources_count, total_columns) =
                parse_effort_audit(obj.get("audit").ok_or("bad_audit_payload")?)?;
            let conn_types = parse_effort_conn(obj.get("conn").ok_or("bad_conn_payload")?)?;
            let calc = parse_effort_calc(obj.get("calc").ok_or("bad_calc_payload")?)?;
            let opt = parse_opt(obj.get("opt").ok_or("bad_opt_payload")?)?;
            let effort = calculate_effort(
                datasources_count,
                total_columns,
                conn_types.as_deref(),
                calc.as_ref(),
                opt,
            )?;
            Ok(envelope("ok", json!({"effort": effort_to_json(&effort)})))
        }
        "generate_migration_plan" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "generated_at",
                    "audit",
                    "conn",
                    "calc",
                    "opt",
                    "filters",
                    "interactions",
                    "dependencies",
                    "evidence",
                ],
            )?;
            let generated_at = req_str(obj, "generated_at", 128)?.to_owned();
            let audit = parse_plan_audit(obj.get("audit").ok_or("bad_audit_payload")?)?;
            let conn = parse_plan_conn(obj.get("conn").ok_or("bad_conn_payload")?)?;
            let calc = parse_plan_calc(obj.get("calc").ok_or("bad_calc_payload")?)?;
            let opt_high_priority = parse_opt(obj.get("opt").ok_or("bad_opt_payload")?)?;
            let filters = req_object_list(obj, "filters")?;
            let interactions = req_object_list(obj, "interactions")?;
            let dependencies = req_object_list(obj, "dependencies")?;
            let evidence = req_array(obj, "evidence")?.clone();
            let plan = generate_migration_plan(PlanGenerateInput {
                generated_at,
                audit,
                conn,
                calc,
                opt_high_priority,
                filters,
                interactions,
                dependencies,
                evidence,
            })?;
            Ok(envelope("ok", json!({"plan": plan_to_json(&plan)})))
        }
        "migration_plan_to_dict" => {
            require_keys(obj, &["protocol", "op", "plan", "local_only"])?;
            let local_only = req_bool(obj, "local_only")?;
            let Some(plan_obj) = obj.get("plan").and_then(Value::as_object) else {
                return Err("bad_plan_payload");
            };
            validate_plan_for_dict(plan_obj)?;
            let result = migration_plan_to_dict(plan_obj, local_only)?;
            Ok(envelope("ok", json!({"result": result})))
        }
        "migration_plan_to_markdown" => {
            require_keys(obj, &["protocol", "op", "plan"])?;
            let plan = parse_markdown_plan(obj.get("plan").ok_or("bad_plan_payload")?)?;
            let markdown = migration_plan_to_markdown(&plan);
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
