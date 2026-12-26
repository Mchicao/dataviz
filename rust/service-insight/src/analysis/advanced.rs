use std::collections::BTreeSet;
use std::sync::Arc;

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::analysis::contracts::QuerySpec;
use crate::common::{BatchQueryExecutor, DatasetResult};

pub const PROTOCOL: &str = dataviz_advanced_analytics::PROTOCOL;
pub const MAX_CONTINGENCY_ROWS: usize = 50_000;
pub const CONTINGENCY_WINDOW: usize = 10_000;
pub const MAX_BRANCH_MEMBERS: usize = 10_000;
pub const MAX_ANSWER_ROWS: usize = 1_000;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const OPERATIONS: &[&str] = &["key_influencers", "decomposition", "ask"];

pub fn analysis_error(code: &str, status: u16) -> ServiceError {
    ServiceError::new(code, status, code)
}

pub fn compute(request: &Value) -> ServiceResult<Value> {
    let encoded_len = serde_json::to_vec(request)
        .map_err(|_| analysis_error("ANALYSIS_INVALID_REQUEST", 400))?
        .len();
    if encoded_len > dataviz_advanced_analytics::MAX_INPUT_BYTES {
        return Err(analysis_error("ANALYSIS_INPUT_BUDGET", 413));
    }
    let result = dataviz_advanced_analytics::execute(request).map_err(map_analytics_reason)?;
    let out_len = serde_json::to_vec(&result)
        .map_err(|_| analysis_error("ANALYSIS_OUTPUT_BUDGET", 413))?
        .len();
    if out_len > MAX_OUTPUT_BYTES {
        return Err(analysis_error("ANALYSIS_OUTPUT_BUDGET", 413));
    }
    Ok(result)
}

fn map_analytics_reason(reason: &str) -> ServiceError {
    match reason {
        "invalid_analysis_request" | "invalid_analysis_query" => {
            analysis_error(&reason.to_ascii_uppercase(), 400)
        }
        "model_unavailable" | "no_measures" => {
            analysis_error(&format!("ANALYSIS_{}", reason.to_ascii_uppercase()), 409)
        }
        "too_many_levels" | "too_many_rows" | "input_budget" | "output_budget" => {
            analysis_error(&format!("ANALYSIS_{}", reason.to_ascii_uppercase()), 413)
        }
        other => analysis_error(&format!("ANALYSIS_{}", other.to_ascii_uppercase()), 400),
    }
}

fn check_scalar(value: &Value) -> ServiceResult<Value> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(value.clone()),
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err(analysis_error("ANALYSIS_NON_SCALAR_RESULT", 400));
            }
            Ok(value.clone())
        }
        Value::Array(_) | Value::Object(_) => {
            Err(analysis_error("ANALYSIS_NON_SCALAR_RESULT", 400))
        }
    }
}

fn outcome_scalar(value: &Value) -> ServiceResult<Value> {
    let scalar = check_scalar(value)?;
    if let Some(num) = scalar.as_number() {
        let raw = num.to_string();
        if (raw.contains('.') || raw.contains('e') || raw.contains('E'))
            && let Some(f) = num.as_f64()
            && f.is_finite()
            && f.fract() == 0.0
            && f.abs() < 9_007_199_254_740_992.0
        {
            return Ok(json!(f as i64));
        }
    }
    Ok(scalar)
}

fn parse_query(raw: &Value, planned: bool) -> ServiceResult<QuerySpec> {
    QuerySpec::from_value(raw).map_err(|_| {
        if planned {
            analysis_error("ANALYSIS_QUERY_FAILED", 502)
        } else {
            analysis_error("INVALID_ANALYSIS_QUERY", 400)
        }
    })
}

fn strip_filter_values(query: &QuerySpec) -> Value {
    let mut shape = query.to_value();
    if let Some(obj) = shape.as_object_mut() {
        obj.insert("parameters".to_owned(), json!({}));
        obj.insert("sort_by".to_owned(), json!([]));
        for key in ["filters", "selections"] {
            if let Some(items) = obj.get_mut(key).and_then(Value::as_array_mut) {
                for predicate in items {
                    if let Some(pred_obj) = predicate.as_object_mut() {
                        pred_obj.remove("values");
                    }
                }
            }
        }
    }
    shape
}

fn plan_query(
    body: &Map<String, Value>,
    operation: &str,
    model: Option<&Value>,
) -> ServiceResult<(QuerySpec, Value)> {
    if body.get("operation").and_then(Value::as_str) != Some(operation) {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    }
    let raw_query = body
        .get("query")
        .ok_or_else(|| analysis_error("INVALID_ANALYSIS_REQUEST", 400))?;
    let query = parse_query(raw_query, false)?;
    let mut shaped_body = body.clone();
    shaped_body.insert("query".to_owned(), strip_filter_values(&query));
    let mut packet = json!({
        "operation": "plan",
        "body": Value::Object(shaped_body),
    });
    let mut plan = compute(&packet)?;
    if let Some(required_arr) = plan.get("required_fields").and_then(Value::as_array) {
        let required: BTreeSet<&str> = required_arr.iter().filter_map(Value::as_str).collect();
        let fields_value = match model {
            None => Value::Null,
            Some(semantic) => {
                let mut fields = Vec::new();
                if let Some(entities) = semantic.get("entities").and_then(Value::as_array) {
                    for entity in entities {
                        let entity_name = entity.get("name").and_then(Value::as_str).unwrap_or("");
                        if entity_name != query.from_datasource {
                            continue;
                        }
                        if let Some(entity_fields) = entity.get("fields").and_then(Value::as_array)
                        {
                            for field in entity_fields {
                                let field_name =
                                    field.get("name").and_then(Value::as_str).unwrap_or("");
                                if !required.contains(field_name) {
                                    continue;
                                }
                                let data_type =
                                    field.get("data_type").and_then(Value::as_str).unwrap_or("");
                                let calculated =
                                    field.get("expression").is_some_and(|v| !v.is_null());
                                fields.push(json!({
                                    "entity": entity_name,
                                    "name": field_name,
                                    "data_type": data_type,
                                    "calculated": calculated,
                                }));
                            }
                        }
                    }
                }
                Value::Array(fields)
            }
        };
        if let Some(obj) = packet.as_object_mut() {
            obj.insert("model".to_owned(), fields_value);
        }
        plan = compute(&packet)?;
    }
    Ok((query, plan))
}

async fn run_batch(
    executor: &Arc<dyn BatchQueryExecutor>,
    queries: &[Value],
) -> ServiceResult<Vec<DatasetResult>> {
    let results = executor.execute_query_batch(queries).await?;
    if results.len() != queries.len() {
        return Err(analysis_error("ANALYSIS_QUERY_FAILED", 502));
    }
    Ok(results)
}

async fn contingency_rows(
    executor: &Arc<dyn BatchQueryExecutor>,
    query: &QuerySpec,
    window: usize,
    max_rows: usize,
) -> ServiceResult<Vec<Map<String, Value>>> {
    let mut ordered = query.clone();
    ordered.limit = Some(window as u64);
    ordered.offset = Some(0);
    let first_vec = run_batch(executor, &[ordered.to_value()]).await?;
    let first = first_vec
        .into_iter()
        .next()
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    if first.rows.len() > window {
        return Err(analysis_error("ANALYSIS_INPUT_TRUNCATED", 413));
    }
    if !first.has_more && first.rows.len() < window {
        return Ok(first.rows);
    }
    let mut windows = Vec::new();
    let mut start = 0usize;
    while start < max_rows {
        let mut page_query = ordered.clone();
        page_query.offset = Some(start as u64);
        windows.push(page_query.to_value());
        start += window;
    }
    let pages = run_batch(executor, &windows).await?;
    let mut rows = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        if page.rows.len() > window || (!page.rows.is_empty() && rows.len() != index * window) {
            return Err(analysis_error("ANALYSIS_INPUT_TRUNCATED", 413));
        }
        if page.has_more
            && (page.rows.len() != window
                || index + 1 == pages.len()
                || pages[index + 1].rows.is_empty())
        {
            return Err(analysis_error("ANALYSIS_INPUT_TRUNCATED", 413));
        }
        rows.extend(page.rows.iter().cloned());
    }
    if rows.len() == max_rows && pages.last().is_none_or(|p| p.has_more) {
        return Err(analysis_error("ANALYSIS_INPUT_TRUNCATED", 413));
    }
    Ok(rows)
}

fn visible_metadata(model: &Value) -> Value {
    let mut metrics = Vec::new();
    if let Some(items) = model.get("metrics").and_then(Value::as_array) {
        for metric in items {
            if metric
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            metrics.push(json!({
                "name": metric.get("name").cloned().unwrap_or(Value::Null),
                "entity": metric.get("entity").cloned().unwrap_or(Value::Null),
                "synonyms": metric.get("synonyms").cloned().unwrap_or_else(|| json!([])),
            }));
        }
    }
    let mut entities = Vec::new();
    if let Some(items) = model.get("entities").and_then(Value::as_array) {
        for entity in items {
            if entity
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let mut fields = Vec::new();
            if let Some(entity_fields) = entity.get("fields").and_then(Value::as_array) {
                for field in entity_fields {
                    if field
                        .get("hidden")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    fields.push(json!({
                        "name": field.get("name").cloned().unwrap_or(Value::Null),
                        "data_type": field.get("data_type").cloned().unwrap_or(Value::Null),
                        "synonyms": field.get("synonyms").cloned().unwrap_or_else(|| json!([])),
                    }));
                }
            }
            entities.push(json!({
                "name": entity.get("name").cloned().unwrap_or(Value::Null),
                "fields": fields,
            }));
        }
    }
    json!({
        "metrics": metrics,
        "entities": entities,
    })
}

pub async fn key_influencers(
    body: &Map<String, Value>,
    executor: &Arc<dyn BatchQueryExecutor>,
    model: Option<&Value>,
) -> ServiceResult<Value> {
    key_influencers_with_bounds(
        body,
        executor,
        model,
        CONTINGENCY_WINDOW,
        MAX_CONTINGENCY_ROWS,
    )
    .await
}

pub async fn key_influencers_with_bounds(
    body: &Map<String, Value>,
    executor: &Arc<dyn BatchQueryExecutor>,
    model: Option<&Value>,
    window: usize,
    max_rows: usize,
) -> ServiceResult<Value> {
    let (query, plan) = plan_query(body, "key_influencers", model)?;
    let projection = parse_query(plan.get("query").unwrap_or(&Value::Null), true)?;
    let mut paged = query;
    paged.select = projection.select;
    paged.group_by = projection.group_by;
    paged.sort_by = projection.sort_by;
    let records = contingency_rows(executor, &paged, window, max_rows).await?;
    let mut request = plan
        .get("request")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    let target = request.get("target").cloned().unwrap_or(Value::Null);
    request.insert("target".to_owned(), outcome_scalar(&target)?);
    let factors: Vec<String> = request
        .get("factors")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let outcome_key = body.get("outcome").and_then(Value::as_str).unwrap_or("");
    let count_key = body.get("count").and_then(Value::as_str).unwrap_or("");
    let mut rows = Vec::with_capacity(records.len());
    for row in &records {
        let outcome = outcome_scalar(row.get(outcome_key).unwrap_or(&Value::Null))?;
        let mut members = Vec::with_capacity(factors.len());
        for factor in &factors {
            members.push(check_scalar(row.get(factor).unwrap_or(&Value::Null))?);
        }
        let raw_count = check_scalar(row.get(count_key).unwrap_or(&Value::Null))?;
        let count = if raw_count.is_null() {
            json!(0)
        } else {
            raw_count
        };
        rows.push(json!({
            "outcome": outcome,
            "members": members,
            "count": count,
        }));
    }
    request.insert("rows".to_owned(), Value::Array(rows));
    let computed = compute(&Value::Object(request))?;
    Ok(json!({
        "operation": "key_influencers",
        "result": computed,
        "input_rows": records.len(),
    }))
}

pub async fn decomposition(
    body: &Map<String, Value>,
    executor: &Arc<dyn BatchQueryExecutor>,
) -> ServiceResult<Value> {
    let (query, mut plan) = plan_query(body, "decomposition", None)?;
    let path_steps = body
        .get("path")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let filters = plan
        .get_mut("filters")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    if filters.len() != path_steps.len() {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    }
    for (predicate, step) in filters.iter_mut().zip(path_steps.iter()) {
        if predicate.get("op").and_then(Value::as_str) == Some("eq")
            && let Some(pred_obj) = predicate.as_object_mut()
        {
            let value = step.get("value").cloned().unwrap_or(Value::Null);
            pred_obj.insert("values".to_owned(), Value::Array(vec![value]));
        }
    }
    let path_query = parse_query(
        &json!({
            "from_datasource": query.from_datasource,
            "filters": plan.get("filters").cloned().unwrap_or_else(|| json!([])),
        }),
        true,
    )?;
    let branch_plans = plan
        .get("queries")
        .and_then(Value::as_array)
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    let mut queries = Vec::with_capacity(branch_plans.len());
    let mut query_values = Vec::with_capacity(branch_plans.len());
    for branch in branch_plans {
        let projection = parse_query(branch, true)?;
        let mut combined = query.clone();
        combined.filters.extend(path_query.filters.clone());
        combined.group_by = projection.group_by;
        combined.sort_by = projection.sort_by;
        let mut select = projection.select;
        select.extend(query.select.clone());
        combined.select = select;
        combined.limit = Some((MAX_BRANCH_MEMBERS + 1) as u64);
        query_values.push(combined.to_value());
        queries.push(combined);
    }
    let results = run_batch(executor, &query_values).await?;
    if results.iter().any(|r| r.rows.len() > MAX_BRANCH_MEMBERS) {
        return Err(analysis_error("ANALYSIS_INPUT_TRUNCATED", 413));
    }
    let value_key = body.get("value").and_then(Value::as_str).unwrap_or("");
    let mut candidates = Vec::with_capacity(queries.len());
    for (branch, result) in queries.iter().zip(results.iter()) {
        let alias = branch
            .select
            .first()
            .map(|s| s.alias.as_str())
            .unwrap_or("");
        let mut members = Vec::with_capacity(result.rows.len());
        for row in &result.rows {
            members.push(json!({
                "value": check_scalar(row.get(alias).unwrap_or(&Value::Null))?,
                "metric": check_scalar(row.get(value_key).unwrap_or(&Value::Null))?,
            }));
        }
        candidates.push(json!({
            "alias": alias,
            "members": members,
        }));
    }
    let request = json!({
        "operation": "decomposition",
        "mode": plan.get("mode").cloned().unwrap_or(Value::Null),
        "candidates": candidates,
    });
    let computed = compute(&request)?;
    Ok(json!({
        "operation": "decomposition",
        "result": computed,
    }))
}

pub async fn ask(
    body: &Map<String, Value>,
    executor: &Arc<dyn BatchQueryExecutor>,
    model: Option<&Value>,
) -> ServiceResult<Value> {
    if body.get("operation").and_then(Value::as_str) != Some("ask") {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    }
    let model_meta = model.map(visible_metadata).unwrap_or(Value::Null);
    let plan = compute(&json!({
        "operation": "plan",
        "body": Value::Object(body.clone()),
        "model": model_meta,
    }))?;
    let mut request = plan
        .get("request")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    let lookups = plan
        .get("lookups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !lookups.is_empty() {
        let mut lookup_queries = Vec::with_capacity(lookups.len());
        for lookup in &lookups {
            let query_val = lookup.get("query").unwrap_or(&Value::Null);
            let parsed = parse_query(query_val, true)?;
            lookup_queries.push(parsed.to_value());
        }
        let results = run_batch(executor, &lookup_queries).await?;
        for (lookup, result) in lookups.iter().zip(results.iter()) {
            let limit = lookup
                .get("query")
                .and_then(|q| q.get("limit"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            if result.rows.len() < limit
                && let Some(index) = lookup.get("index").and_then(Value::as_u64)
                && let Some(fields) = request.get_mut("fields").and_then(Value::as_array_mut)
                && let Some(field_obj) = fields
                    .get_mut(index as usize)
                    .and_then(Value::as_object_mut)
            {
                let mut members = Vec::with_capacity(result.rows.len());
                for row in &result.rows {
                    members.push(check_scalar(row.get("member").unwrap_or(&Value::Null))?);
                }
                field_obj.insert("members".to_owned(), Value::Array(members));
            }
        }
    }
    let result = compute(&Value::Object(request))?;
    if result.get("status").and_then(Value::as_str) != Some("answered") {
        return Ok(json!({
            "operation": "ask",
            "result": result,
        }));
    }
    let mut planned = parse_query(result.get("query").unwrap_or(&Value::Null), true)?;
    let cap = planned.limit.unwrap_or(MAX_ANSWER_ROWS as u64) as usize;
    planned.limit = Some((cap + 1) as u64);
    let datasets = run_batch(executor, &[planned.to_value()]).await?;
    let dataset = datasets
        .into_iter()
        .next()
        .ok_or_else(|| analysis_error("ANALYSIS_QUERY_FAILED", 502))?;
    let truncated = dataset.rows.len() > cap;
    let rows = &dataset.rows[..dataset.rows.len().min(cap)];
    let mut columns = Map::new();
    if let Some(aliases) = result.get("aliases").and_then(Value::as_array) {
        for alias_val in aliases {
            if let Some(alias) = alias_val.as_str() {
                let mut col = Vec::with_capacity(rows.len());
                for row in rows {
                    col.push(check_scalar(row.get(alias).unwrap_or(&Value::Null))?);
                }
                columns.insert(alias.to_owned(), Value::Array(col));
            }
        }
    }
    Ok(json!({
        "operation": "ask",
        "result": result,
        "data": Value::Object(columns),
        "row_count": rows.len(),
        "truncated": truncated,
    }))
}

pub async fn execute(
    body: &Value,
    executor: &Arc<dyn BatchQueryExecutor>,
    model: Option<&Value>,
) -> ServiceResult<Value> {
    let Some(obj) = body.as_object() else {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    };
    let Some(operation) = obj.get("operation").and_then(Value::as_str) else {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    };
    if !OPERATIONS.contains(&operation) {
        return Err(analysis_error("INVALID_ANALYSIS_REQUEST", 400));
    }
    match operation {
        "key_influencers" => key_influencers(obj, executor, model).await,
        "decomposition" => decomposition(obj, executor).await,
        _ => ask(obj, executor, model).await,
    }
}
