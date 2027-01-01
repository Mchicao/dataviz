use crate::{AnalysisQueries, Endpoint, http::*, router::Context};
use async_trait::async_trait;
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use dataviz_service_core::{Scope, ServiceError, ServiceResult};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Clone)]
pub(crate) struct ImmutableImage;

pub const QUERY_BATCH_LIMIT: usize = 32;
pub const QUERY_BATCH_MAX_BYTES: usize = 16 * 1024 * 1024;
const AUTHOR_METADATA: [&str; 5] = [
    "calculated_fields",
    "capabilities",
    "diagnostics",
    "semantic_ir",
    "source_counts",
];
const CLAUSES: [&str; 5] = ["select", "group_by", "sort_by", "filters", "selections"];

type Checked = Result<(), String>;

fn only(v: &Value, at: &str, keys: &[&str]) -> Checked {
    let map = v
        .as_object()
        .ok_or_else(|| format!("{at} must be an object"))?;
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(key) => Err(format!(
            "{at} has an unknown key '{key}'; allowed: {}",
            keys.join(", ")
        )),
        None => Ok(()),
    }
}

fn expression(v: &Value, at: &str) -> Checked {
    dataviz_semantic_authoring::model::parse_expression(v)
        .map(|_| ())
        .map_err(|e| format!("{at}: {e}"))
}

fn predicate(v: &Value, at: &str) -> Checked {
    only(v, at, &["op", "expression", "values", "context"])?;
    expression(&v["expression"], &format!("{at}.expression"))?;
    if v.get("values").is_some_and(|s| !s.is_array()) {
        return Err(format!("{at}.values must be a list"));
    }
    if v.get("context").is_some_and(|flag| !flag.is_boolean()) {
        return Err(format!("{at}.context must be true or false"));
    }
    let values = v["values"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let expected = match v["op"].as_str() {
        Some(
            "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "contains" | "not_contains" | "starts_with"
            | "not_starts_with" | "ends_with" | "not_ends_with",
        ) => (values.len() == 1).then_some(()).ok_or("exactly one value"),
        Some("is_null" | "is_not_null") => values.is_empty().then_some(()).ok_or("no values"),
        Some("in" | "not_in") => (!values.is_empty())
            .then_some(())
            .ok_or("at least one value"),
        Some("between") => (values.len() == 2)
            .then_some(())
            .ok_or("exactly two values"),
        Some("relative_date") => relative(values)
            .then_some(())
            .ok_or("[direction, count, unit, include_today] or [periods, first, unit, last]"),
        _ => {
            return Err(format!(
                "{at}.op must be one of eq, ne, gt, gte, lt, lte, in, not_in, between, contains, not_contains, starts_with, not_starts_with, ends_with, not_ends_with, is_null, is_not_null, relative_date"
            ));
        }
    };
    expected.map_err(|needs| {
        format!(
            "{at}.values: {} needs {needs}",
            v["op"].as_str().unwrap_or_default()
        )
    })
}

fn relative(values: &[Value]) -> bool {
    let [direction, count, unit, today] = values else {
        return false;
    };
    let (Some(direction), Some(count), Some(unit)) =
        (direction.as_str(), count.as_i64(), unit.as_str())
    else {
        return false;
    };
    let end = match today {
        Value::Bool(today) => dataviz_relative_date::End::IncludeToday(*today),
        value => match value.as_i64() {
            Some(last) => dataviz_relative_date::End::LastPeriod(last),
            None => return false,
        },
    };
    dataviz_relative_date::parse_range(direction, count, unit, end).is_ok()
}

fn header(raw: &Value) -> Checked {
    only(
        raw,
        "query",
        &[
            "from_datasource",
            "select",
            "filters",
            "group_by",
            "sort_by",
            "limit",
            "parameters",
            "selections",
            "offset",
            "facts",
            "omit_blank_rows",
            "blanks_as_zero",
        ],
    )?;
    if !raw["from_datasource"].is_string() {
        return Err("query.from_datasource must be a data source name".into());
    }
    if raw.get("parameters").is_some_and(|v| !v.is_object()) {
        return Err("query.parameters must be an object".into());
    }
    if raw.get("facts").is_some_and(|v| {
        v.as_array().is_none_or(|names| {
            !(2..=8).contains(&names.len())
                || names[0] != raw["from_datasource"]
                || names.iter().any(|name| !name.is_string())
        })
    }) {
        return Err(
            "query.facts must list 2 to 8 data source names, starting with from_datasource".into(),
        );
    }
    for key in ["omit_blank_rows", "blanks_as_zero"] {
        if raw.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(format!("query.{key} must be true or false"));
        }
    }
    match CLAUSES
        .iter()
        .find(|k| raw.get(**k).is_some_and(|v| !v.is_array()))
    {
        Some(key) => Err(format!("query.{key} must be a list")),
        None => Ok(()),
    }
}

fn clauses(raw: &Value) -> Checked {
    if raw["from_datasource"] == "" {
        return Err("query.from_datasource must not be empty".into());
    }
    for key in ["limit", "offset"] {
        if !raw[key].is_null() && raw[key].as_u64().is_none() {
            return Err(format!("query.{key} must be a whole number of rows"));
        }
    }
    for key in CLAUSES {
        for (i, v) in raw[key].as_array().into_iter().flatten().enumerate() {
            let at = format!("query.{key}[{i}]");
            match key {
                "select" => {
                    only(v, &at, &["expression", "alias"])?;
                    expression(&v["expression"], &format!("{at}.expression"))?;
                }
                "sort_by" => {
                    only(v, &at, &["expression", "direction"])?;
                    expression(&v["expression"], &format!("{at}.expression"))?;
                    if v.get("direction")
                        .is_some_and(|d| d != "asc" && d != "desc")
                    {
                        return Err(format!("{at}.direction must be asc or desc"));
                    }
                }
                "group_by" => expression(v, &at)?,
                _ => predicate(v, &at)?,
            }
        }
    }
    Ok(())
}

fn validate(raw: &Value) -> ServiceResult<()> {
    let bad = |message| explained(400, "INVALID_QUERY", message);
    header(raw).map_err(bad)?;
    let sizes = CLAUSES.map(|key| raw[key].as_array().map_or(0, Vec::len));
    if sizes[0].max(sizes[1]) > 1024 || sizes.iter().sum::<usize>() > 4096 {
        return Err(invalid("POLICY_VIOLATION"));
    }
    clauses(raw).map_err(bad)
}

fn query_failure(e: ServiceError) -> ServiceError {
    match e.code.as_str() {
        "RESOURCE_NOT_FOUND" => denied(),
        "RUNTIME_NOT_MATERIALIZED" | "OPAQUE_DAX_EXECUTION_UNAVAILABLE" => error(409, &e.code),
        "SEMANTIC_RLS_UNAVAILABLE" | "DATA_ROLE_REQUIRED" => error(403, &e.code),
        "QUERY_INPUT_TOO_LARGE" | "QUERY_RESULT_TOO_LARGE" => error(413, &e.code),
        "QUERY_DEADLINE_EXCEEDED" => error(504, &e.code),
        "RUNTIME_MATERIALIZATION_CHANGED" => error(412, &e.code),
        "RUNTIME_MATERIALIZATION_ERROR" => error(500, &e.code),
        "BAD_REQUEST" | "UNSUPPORTED_QUERY" | "QUERY_EXECUTION_ERROR" => {
            explained(400, "QUERY_EXECUTION_ERROR", e.message)
        }
        _ => e,
    }
}

fn runtime_failure(e: ServiceError) -> ServiceError {
    match e.code.as_str() {
        "RESOURCE_NOT_FOUND" => e,
        _ => query_failure(e),
    }
}

fn batch_failure(e: ServiceError) -> ServiceResult<Value> {
    let e = query_failure(e);
    match e.code.as_str() {
        "RUNTIME_NOT_MATERIALIZED"
        | "OPAQUE_DAX_EXECUTION_UNAVAILABLE"
        | "SEMANTIC_RLS_UNAVAILABLE"
        | "DATA_ROLE_REQUIRED"
        | "QUERY_INPUT_TOO_LARGE"
        | "QUERY_RESULT_TOO_LARGE"
        | "QUERY_DEADLINE_EXCEEDED"
        | "RUNTIME_MATERIALIZATION_ERROR"
        | "DATASET_MAINTENANCE_ACTIVE"
        | "QUERY_EXECUTION_ERROR" => {
            let mut item = json!({"status":e.status,"error":e.code});
            if e.code == "QUERY_EXECUTION_ERROR" && !e.message.is_empty() {
                item["detail"] = json!(e.message);
            }
            Ok(item)
        }
        _ => Err(e),
    }
}

impl Context {
    async fn can_deliver(&self) -> ServiceResult<()> {
        if !self
            .app
            .store
            .can_read_version(&self.p.tenant_id, &self.p.id, self.version())
            .await
            .map_err(hide_missing)?
        {
            return Err(denied());
        }
        self.unexpired()
    }
    pub(crate) async fn plan(&self, raw: Value) -> ServiceResult<Value> {
        let raw = blocking(move || {
            validate(&raw)?;
            Ok(raw)
        })
        .await?;
        match &self.app.planner {
            Some(planner) => planner.plan(raw).await.map_err(|e| match e.code.as_str() {
                "POLICY_VIOLATION" => explained(400, "POLICY_VIOLATION", e.message),
                "BAD_REQUEST" | "UNSUPPORTED_QUERY" | "INVALID_QUERY" => {
                    explained(400, "INVALID_QUERY", e.message)
                }
                _ => e,
            }),
            None => Ok(raw),
        }
    }
    fn token(&self) -> Option<&str> {
        self.param("materialization_token")
    }
    pub(crate) async fn queries(&self, body: Body) -> ServiceResult<Response> {
        self.scope(&[Scope::Read])?;
        match self.endpoint {
            Endpoint::Batch => {
                self.query_keys(&["materialization_token"], "INVALID_QUERY_BATCH")?
            }
            Endpoint::Advanced => {
                self.query_keys(&["materialization_token"], "INVALID_ANALYSIS_REQUEST")?
            }
            _ => self.can_deliver().await?,
        }
        if self.endpoint == Endpoint::Runtime
            && (self.count("page") > 1
                || self.param("page") == Some("")
                || self.count("first_page") > 1
                || self.count("results_only") > 1
                || self.param("results_only").is_some_and(|s| {
                    s != "true" || self.param("page").is_none() || self.token().is_none()
                })
                || self
                    .param("first_page")
                    .is_some_and(|s| s != "true" || self.param("page").is_some()))
        {
            return Err(invalid("INVALID_RUNTIME_PAGE_SELECTION"));
        }
        if self.token().is_some_and(|s| {
            !checksum(s)
                || self.count("materialization_token") != 1
                || (self.endpoint == Endpoint::Runtime && self.param("page").is_none())
        }) {
            return Err(invalid("INVALID_RUNTIME_MATERIALIZATION_TOKEN"));
        }
        let res = match self.endpoint {
            Endpoint::Runtime => self.runtime().await?,
            Endpoint::Image => self.image().await?,
            Endpoint::Batch => self.batch(body).await?,
            Endpoint::Advanced => {
                let input = self.json(body, "INVALID_ANALYSIS_REQUEST").await?;
                self.consume(1).await?;
                self.can_deliver().await?;
                let service = self
                    .app
                    .advanced
                    .as_ref()
                    .ok_or_else(|| unavailable("ANALYSIS_ENGINE_UNAVAILABLE"))?;
                let result = service.execute(input, self).await.map_err(query_failure)?;
                ok(result).await?
            }
            _ => {
                let query = self.plan(self.json(body, "INVALID_QUERY").await?).await?;
                self.can_deliver().await?;
                let result = self
                    .app
                    .store
                    .execute_query(
                        &self.p.tenant_id,
                        self.version(),
                        query,
                        &self.p,
                        self.token(),
                    )
                    .await
                    .map_err(query_failure)?;
                ok(result).await?
            }
        };
        self.can_deliver().await?;
        Ok(res)
    }
    async fn image(&self) -> ServiceResult<Response> {
        let digest = self.id("digest");
        if !checksum(digest) {
            return Err(error(404, "RESOURCE_NOT_FOUND"));
        }
        let (mime, bytes) = self
            .app
            .store
            .get_version_image(&self.p.tenant_id, self.version(), &self.p, digest)
            .await?;
        let mut response = Response::new(Body::from(bytes));
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
        );
        response.extensions_mut().insert(ImmutableImage);
        Ok(response)
    }
    async fn runtime(&self) -> ServiceResult<Response> {
        let mut payload = self
            .app
            .store
            .get_runtime_payload(
                &self.p.tenant_id,
                self.version(),
                &self.p,
                self.param("page"),
                self.param("first_page").is_some(),
                self.token(),
            )
            .await
            .map_err(runtime_failure)?;
        if payload["plan"].is_null() || payload["results"].is_null() {
            return Err(error(409, "RUNTIME_NOT_MATERIALIZED"));
        }
        let results_only = self.param("results_only").is_some();
        let (bytes, etag) = blocking(move || {
            let mut data = json!({});
            if !results_only {
                if let Some(metadata) = payload["plan"]
                    .get_mut("metadata")
                    .and_then(Value::as_object_mut)
                {
                    for key in AUTHOR_METADATA {
                        metadata.remove(key);
                    }
                }
                data["plan"] = payload["plan"].take();
            }
            data["results"] = payload["results"].take();
            if payload.get("page_id").is_some() {
                if payload.get("materialization_token").is_none() {
                    return Err(error(500, "RUNTIME_MATERIALIZATION_ERROR"));
                }
                data["page_id"] = payload["page_id"].take();
                data["materialization_token"] = payload["materialization_token"].take();
            }
            let bytes = JsonModelEncoder::render(&data, None)?;
            let etag = format!("\"{}\"", hex::encode(Sha256::digest(&bytes)));
            Ok((bytes, etag))
        })
        .await?;
        let matched = self
            .headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|h| h.split(','))
            .map(str::trim)
            .any(|s| s == "*" || s.strip_prefix("W/").unwrap_or(s) == etag);
        let mut res = if matched {
            let mut res = Response::new(Body::empty());
            *res.status_mut() = StatusCode::NOT_MODIFIED;
            res
        } else {
            json_bytes(200, bytes)
        };
        res.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&etag).map_err(ServiceError::internal)?,
        );
        Ok(res)
    }
    async fn batch(&self, body: Body) -> ServiceResult<Response> {
        let mut input = self.json(body, "INVALID_QUERY_BATCH").await?;
        if !fields(&input, &["queries"]) {
            return Err(invalid("INVALID_QUERY_BATCH"));
        }
        let Value::Array(queries) = input["queries"].take() else {
            return Err(invalid("INVALID_QUERY_BATCH"));
        };
        if !(1..=QUERY_BATCH_LIMIT).contains(&queries.len()) {
            return Err(invalid("INVALID_QUERY_BATCH"));
        }
        self.consume(queries.len()).await?;
        self.can_deliver().await?;
        let mut items = vec![Bytes::new(); queries.len()];
        let mut planned = Vec::new();
        let mut indexes = HashMap::<Vec<u8>, usize>::new();
        let mut positions = Vec::<Vec<usize>>::new();
        for (i, q) in queries.into_iter().enumerate() {
            let (q, key) = blocking(move || {
                let mut sorted = q.clone();
                sorted.sort_all_objects();
                Ok((q, JsonModelEncoder::render(&sorted, None)?))
            })
            .await?;
            if let Some(index) = indexes.get(&key) {
                positions[*index].push(i);
                continue;
            }
            match self.plan(q).await {
                Ok(planned_query) => {
                    indexes.insert(key, positions.len());
                    positions.push(vec![i]);
                    planned.push(planned_query);
                }
                Err(e) if matches!(e.code.as_str(), "INVALID_QUERY" | "POLICY_VIOLATION") => {
                    let mut item = json!({"status":400,"error":e.code});
                    if !e.message.is_empty() {
                        item["detail"] = json!(e.message);
                    }
                    items[i] = JsonModelEncoder::render(&item, None)?.into();
                }
                Err(e) => return Err(e),
            }
        }
        self.can_deliver().await?;
        let mut remaining = QUERY_BATCH_MAX_BYTES
            - b"{\"results\":[]}".len()
            - (items.len() - 1)
            - items.iter().map(Bytes::len).sum::<usize>();
        if !planned.is_empty() {
            let mut outcomes = self
                .app
                .store
                .execute_query_batch(
                    &self.p.tenant_id,
                    self.version(),
                    planned,
                    &self.p,
                    self.token(),
                )
                .await
                .map_err(query_failure)?;
            let mismatch = || error(500, "RUNTIME_MATERIALIZATION_ERROR");
            for group in positions {
                let row = match outcomes.next().await.ok_or_else(mismatch)? {
                    Ok(dataset) if dataset.is_object() => {
                        let mut v = json!({"status":200});
                        v["dataset"] = dataset;
                        v
                    }
                    Ok(_) => return Err(mismatch()),
                    Err(e) => batch_failure(e)?,
                };
                let max = remaining / group.len();
                let bytes =
                    Bytes::from(blocking(move || JsonModelEncoder::render(&row, Some(max))).await?);
                remaining -= bytes.len() * group.len();
                for i in group {
                    items[i] = bytes.clone();
                }
            }
            if outcomes.next().await.is_some() {
                return Err(mismatch());
            }
        }
        let bytes = blocking(move || {
            let mut out = Vec::with_capacity(QUERY_BATCH_MAX_BYTES - remaining);
            out.extend_from_slice(b"{\"results\":[");
            for (i, item) in items.into_iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                out.extend_from_slice(&item);
            }
            out.extend_from_slice(b"]}");
            Ok(out)
        })
        .await?;
        Ok(json_bytes(200, bytes))
    }
}

#[async_trait]
impl AnalysisQueries for Context {
    async fn run(&self, queries: Vec<Value>) -> ServiceResult<Vec<Value>> {
        if !(1..=QUERY_BATCH_LIMIT).contains(&queries.len()) {
            return Err(invalid("ANALYSIS_TOO_MANY_QUERIES"));
        }
        let mut planned = Vec::new();
        for q in queries {
            planned.push(self.plan(q).await.map_err(|e| {
                if e.status == 400 {
                    explained(400, "INVALID_ANALYSIS_QUERY", e.message)
                } else {
                    e
                }
            })?);
        }
        let count = planned.len();
        self.consume(count).await?;
        self.can_deliver().await?;
        let mut stream = self
            .app
            .store
            .execute_query_batch(
                &self.p.tenant_id,
                self.version(),
                planned,
                &self.p,
                self.token(),
            )
            .await?;
        let mut rows = Vec::new();
        while let Some(row) = stream.next().await {
            if rows.len() >= count {
                return Err(error(500, "RUNTIME_MATERIALIZATION_ERROR"));
            }
            rows.push(row);
        }
        self.can_deliver().await?;
        if rows.len() != count {
            return Err(error(500, "RUNTIME_MATERIALIZATION_ERROR"));
        }
        rows.into_iter().collect()
    }
    async fn model(&self) -> ServiceResult<Value> {
        self.app
            .store
            .get_query_semantic_model(&self.p.tenant_id, self.version(), &self.p)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(raw: Value) -> String {
        let failure = validate(&raw).unwrap_err();
        assert_eq!(
            (failure.status, failure.code.as_str()),
            (400, "INVALID_QUERY")
        );
        failure.message
    }

    #[test]
    fn relative_dates_require_matching_endpoint_types() {
        let accepted = |values: Value| relative(values.as_array().unwrap());
        assert!(accepted(json!(["periods", -2, "calendar_quarter", 0])));
        assert!(accepted(json!(["last", 1, "calendar_week_monday", false])));
        for values in [
            json!(["periods", 0, "day", true]),
            json!(["last", 1, "day", 0]),
            json!(["periods", 0, "day", 1.5]),
            json!(["periods", 1, "day", 0]),
        ] {
            assert!(!accepted(values));
        }
    }

    #[test]
    fn invalid_queries_say_what_to_change() {
        let sales = json!({"kind":"field_ref","name":"Sales"});
        let ask = |clause: &str, item: Value| {
            let mut raw = json!({"from_datasource":"Orders"});
            raw[clause] = json!([item]);
            raw
        };
        assert!(validate(&ask("group_by", sales.clone())).is_ok());
        let filtered = |context: Value| {
            ask(
                "filters",
                json!({"op":"eq","expression":sales,"values":[1],"context":context}),
            )
        };
        assert!(validate(&filtered(json!(true))).is_ok());
        for (raw, expected) in [
            (json!({"measures":[]}), "unknown key 'measures'"),
            (json!({}), "from_datasource must be"),
            (
                ask("select", json!({"name":"x","expression":sales})),
                "query.select[0] has an unknown key 'name'; allowed: expression, alias",
            ),
            (
                ask(
                    "select",
                    json!({"expression":{"kind":"agg","op":"sum","children":[sales]}}),
                ),
                "query.select[0].expression: aggregation function not allowed",
            ),
            (
                ask(
                    "filters",
                    json!({"op":"like","expression":sales,"values":["a"]}),
                ),
                "query.filters[0].op must be one of eq",
            ),
            (
                ask(
                    "filters",
                    json!({"op":"between","expression":sales,"values":[1]}),
                ),
                "between needs exactly two values",
            ),
            (
                filtered(json!("yes")),
                "query.filters[0].context must be true or false",
            ),
            (
                ask("sort_by", json!({"expression":sales,"direction":"down"})),
                "direction must be asc or desc",
            ),
            (
                json!({"from_datasource":"Orders","facts":["Returns","Orders"]}),
                "query.facts must list 2 to 8 data source names",
            ),
            (
                json!({"from_datasource":"Orders","omit_blank_rows":1}),
                "query.omit_blank_rows must be true or false",
            ),
            (
                json!({"from_datasource":"Orders","blanks_as_zero":null}),
                "query.blanks_as_zero must be true or false",
            ),
            (
                json!({"from_datasource":"Orders","limit":"5"}),
                "query.limit must be a whole number",
            ),
        ] {
            let message = reason(raw);
            assert!(message.contains(expected), "{message}");
        }
    }
}
