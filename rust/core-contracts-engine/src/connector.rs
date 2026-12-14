use crate::{INVALID, Result, array, flag, string};
use dataviz_pycompat::strip as trim;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

static SEMVER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\z").unwrap());
static CONNECTOR_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-z][a-z0-9_]{0,63}\z").unwrap());

const NEUTRAL_TYPES: &[&str] = &[
    "string", "boolean", "integer", "float", "decimal", "date", "datetime", "binary",
];
const COST_FIELDS: &[&str] = &[
    "estimated_rows",
    "estimated_bytes",
    "source_cost_units",
    "currency",
];

pub fn semver(payload: &Value) -> Result<Value> {
    let Some(value) = payload["value"]
        .as_str()
        .filter(|value| SEMVER.is_match(value))
    else {
        return Ok(Value::Null);
    };
    Ok(json!(value.split('.').collect::<Vec<_>>()))
}

fn strings(value: &Value) -> Result<Vec<&str>> {
    array(value)?.iter().map(string).collect()
}

fn duplicated(items: &[&str]) -> bool {
    let mut seen = HashSet::with_capacity(items.len());
    items.iter().any(|value| !seen.insert(value))
}

fn runtime_error(payload: &Value) -> Result<Option<&'static str>> {
    let modes = strings(&payload["modes"])?;
    let unavailable = string(&payload["implementation"])? == "unsupported";
    let extract = modes.contains(&"extract");
    if modes.is_empty() && !unavailable {
        return Ok(Some(
            "implemented connectors must declare at least one execution_modes value",
        ));
    }
    if extract && !flag(&payload["freshness"])? {
        return Ok(Some(
            "execution mode 'extract' requires a FreshnessPolicy (extract requires a freshness policy)",
        ));
    }
    if !extract && flag(&payload["freshness"])? {
        return Ok(Some(
            "FreshnessPolicy declared without the 'extract' execution mode",
        ));
    }
    if !unavailable {
        return Ok(None);
    }
    for (key, message) in [
        (
            "query",
            "an unavailable connector cannot claim query support",
        ),
        (
            "pagination",
            "an unavailable connector cannot claim pagination support",
        ),
        (
            "pushdown",
            "an unavailable connector cannot claim pushdown support",
        ),
        (
            "runtime",
            "an unavailable connector cannot claim runtime streaming/cancellation",
        ),
        (
            "limits",
            "an unavailable connector cannot claim enforceable query limits",
        ),
        (
            "native_rls",
            "an unavailable connector cannot claim runtime native RLS enforcement",
        ),
    ] {
        if flag(&payload[key])? {
            return Ok(Some(message));
        }
    }
    Ok((!modes.is_empty())
        .then_some("an unavailable connector cannot declare operational execution modes"))
}

pub fn validate(payload: &Value) -> Result<Value> {
    let error = match string(&payload["part"])? {
        "id" => payload["value"]
            .as_str()
            .is_none_or(|id| !CONNECTOR_ID.is_match(id.strip_suffix('\n').unwrap_or(id)))
            .then_some("id"),
        "auth" => {
            let kinds = strings(&payload["kinds"])?;
            if kinds.is_empty() {
                Some("empty")
            } else if kinds.len() > 1 && kinds.contains(&"none") {
                Some("mixed")
            } else {
                None
            }
        }
        "pushdown" => {
            let supported = flag(&payload["supported"])?;
            let dialect = string(&payload["dialect"])?;
            if !supported && !dialect.is_empty() {
                Some("unused")
            } else if supported && trim(dialect).is_empty() {
                Some("required")
            } else {
                None
            }
        }
        "query" => {
            let supported = string(&payload["support"])? != "unsupported";
            let kind = string(&payload["kind"])?;
            let dialect = string(&payload["dialect"])?;
            if supported && kind == "none" {
                Some("kind")
            } else if supported && kind == "sql" {
                trim(dialect).is_empty().then_some("required")
            } else {
                (!dialect.is_empty()).then_some("unused")
            }
        }
        "pagination" | "cost" | "errors" => {
            let part = string(&payload["part"])?;
            let items = strings(&payload["items"])?;
            let retryable = if part == "errors" {
                strings(&payload["retryable"])?
            } else {
                vec![]
            };
            let supported = string(&payload["support"])? != "unsupported";
            if part == "cost" && items.iter().any(|item| !COST_FIELDS.contains(item)) {
                Some("unknown")
            } else if duplicated(&items) {
                Some("duplicates")
            } else if duplicated(&retryable) {
                Some("duplicate_retryable")
            } else if !supported && (!items.is_empty() || !retryable.is_empty()) {
                Some("unsupported")
            } else if supported && items.is_empty() {
                Some("empty")
            } else if !retryable.is_empty() {
                let categories: HashSet<_> = items.into_iter().collect();
                retryable
                    .iter()
                    .any(|item| !categories.contains(item))
                    .then_some("subset")
            } else {
                None
            }
        }
        "types" => {
            let types = strings(&payload["types"])?;
            if types.is_empty() && string(&payload["implementation"])? != "unsupported" {
                Some("empty")
            } else if types.iter().any(|item| !NEUTRAL_TYPES.contains(item)) {
                Some("unknown")
            } else if duplicated(&types) {
                Some("duplicates")
            } else {
                None
            }
        }
        "freshness" => match payload["ttl_seconds"]
            .as_number()
            .map(|number| number.as_str())
        {
            Some(token) if token.contains(['.', 'e', 'E']) => Some("type"),
            Some(token) if token.starts_with('-') || token == "0" => Some("range"),
            Some(_) => None,
            None => Some("type"),
        },
        "runtime" => runtime_error(payload)?,
        _ => return Err(INVALID),
    };
    Ok(json!(error))
}
