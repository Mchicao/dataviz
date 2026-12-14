use crate::{BUDGET, INVALID, Result, array, flag, string};
use chrono::{Datelike, NaiveDate};
use dataviz_pycompat::strip as trim;
use dataviz_relative_date::RelativeDate;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SUPPORT: &[&str] = &["native", "extended", "approximate", "unsupported"];
const REASONS: &[&str] = &[
    "none",
    "no_native_equivalent",
    "requires_composition",
    "known_fidelity_gap",
    "semantic_mismatch",
    "partial_support",
    "target_limitation",
    "needs_manual_verification",
];
const ORIGINS: &[&str] = &["tableau", "power_bi", "unknown"];
const MAX_RELATIVE_DATE_SPECS: usize = 4096;

pub fn checksum(mut payload: Value) -> Result<Value> {
    if let Some(text) = payload.get("canonical") {
        return Ok(json!(hex::encode(Sha256::digest(string(text)?.as_bytes()))));
    }
    let value = payload.get_mut("value").ok_or(INVALID)?;
    value.sort_all_objects();
    let text = serde_json::to_vec(value).map_err(|_| INVALID)?;
    Ok(json!(hex::encode(Sha256::digest(text))))
}

pub fn support_rank(payload: &Value) -> Result<Value> {
    let level = string(&payload["level"])?;
    Ok(json!(
        SUPPORT
            .iter()
            .position(|candidate| *candidate == level)
            .ok_or(INVALID)?
    ))
}

pub fn normalize_capability(payload: &Value) -> Result<Value> {
    let field = string(&payload["field"])?;
    let value = string(&payload["value"])?;
    let allowed = match field {
        "support_level" => SUPPORT,
        "reason_code" => REASONS,
        _ => return Err(INVALID),
    };
    Ok(json!(allowed.iter().find(|candidate| **candidate == value)))
}

pub fn node_id(payload: &Value) -> Result<Value> {
    let origin = string(&payload["origin"])?;
    let path = array(&payload["path"])?;
    if path.is_empty() {
        return Ok(json!({"invalid": "empty"}));
    }
    let mut hash = Sha256::new();
    hash.update(origin.as_bytes());
    for (index, segment) in path.iter().enumerate() {
        let Some(segment) = segment.as_str().filter(|segment| !segment.is_empty()) else {
            return Ok(json!({"invalid": index}));
        };
        hash.update(b"\x1f");
        hash.update(segment.as_bytes());
    }
    Ok(json!(format!("sn_{}", hex::encode(&hash.finalize()[..8]))))
}

pub fn validate_query(payload: &Value) -> Result<Value> {
    let kind = string(&payload["kind"])?;
    let error = match kind {
        "select" | "sort" | "predicate" if !flag(&payload["expression"])? => Some("expression"),
        "select" => None,
        "sort" => {
            (!matches!(payload["direction"].as_str(), Some("asc" | "desc"))).then_some("direction")
        }
        "predicate" => predicate_error(&payload["op"], &payload["count"]).or_else(|| {
            (payload["op"] == "relative_date" && relative_spec(&payload["values"]).is_none())
                .then_some("values")
        }),
        "query" if !flag(&payload["datasource"])? => Some("datasource"),
        "query" if payload["limit"].is_null() => None,
        "query" | "limit" => payload["limit"]
            .as_number()
            .is_none_or(|number| {
                let token = number.as_str();
                token.starts_with('-') || token.contains(['.', 'e', 'E'])
            })
            .then_some("limit"),
        _ => return Err(INVALID),
    };
    Ok(json!(error))
}

fn predicate_error(op: &Value, count: &Value) -> Option<&'static str> {
    let valid_count = match op.as_str() {
        Some("is_null" | "is_not_null") => (0, 0),
        Some("in" | "not_in") => (1, u64::MAX),
        Some("between") => (2, 2),
        Some("relative_date") => (4, 4),
        Some(
            "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "contains" | "not_contains" | "starts_with"
            | "not_starts_with" | "ends_with" | "not_ends_with",
        ) => (1, 1),
        _ => return Some("op"),
    };
    match count.as_u64() {
        Some(count) if (valid_count.0..=valid_count.1).contains(&count) => None,
        _ => Some("count"),
    }
}

fn relative_spec(values: &Value) -> Option<RelativeDate> {
    let [
        Value::String(direction),
        count,
        Value::String(unit),
        Value::Bool(today),
    ] = values.as_array()?.as_slice()
    else {
        return None;
    };
    dataviz_relative_date::parse(direction, count.as_i64()?, unit, *today).ok()
}

fn iso_date(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let part = |range: std::ops::Range<usize>| {
        let digits = text.get(range)?;
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse::<u32>().ok())
            .flatten()
    };
    NaiveDate::from_ymd_opt(i32::try_from(part(0..4)?).ok()?, part(5..7)?, part(8..10)?)
        .filter(|date| date.year() >= 1)
}

fn iso_text(date: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

pub fn relative_date_resolve(payload: &Value) -> Result<Value> {
    let anchor = iso_date(string(&payload["anchor"])?).ok_or(INVALID)?;
    let specs = array(&payload["specs"])?;
    if specs.len() > MAX_RELATIVE_DATE_SPECS {
        return Err(BUDGET);
    }
    let mut windows = Vec::with_capacity(specs.len());
    for spec in specs {
        let spec = relative_spec(spec).ok_or(INVALID)?;
        windows.push(match dataviz_relative_date::resolve(&spec, anchor) {
            Ok((start, end)) => json!([iso_text(start), iso_text(end)]),
            Err(_) => Value::Null,
        });
    }
    Ok(Value::Array(windows))
}

pub fn permissions(payload: &Value) -> Result<Value> {
    let mut permissions = Map::new();
    for action in array(&payload["actions"])? {
        let action = string(action)?;
        if matches!(
            action,
            "consume"
                | "author"
                | "request_publish"
                | "publish"
                | "revert"
                | "manage_connections"
                | "manage_security"
                | "manage_rls"
        ) {
            permissions.insert(action.to_owned(), json!(action));
        }
    }
    Ok(Value::Object(permissions))
}

pub fn plan_checks(payload: &Value) -> Result<Value> {
    let error = match string(&payload["kind"])? {
        "imports" => {
            let mut levels = BTreeMap::<u64, Vec<&str>>::new();
            for node in array(&payload["nodes"])? {
                let depth = node["depth"].as_u64().ok_or(INVALID)?;
                let imports = levels.entry(depth).or_default();
                match string(&node["type"])? {
                    "import" => {
                        for alias in array(&node["names"])? {
                            imports.push(string(alias)?);
                        }
                    }
                    "from" => {
                        if let Some(module) =
                            node["module"].as_str().filter(|name| !name.is_empty())
                        {
                            imports.push(module);
                        }
                    }
                    _ => return Err(INVALID),
                }
            }
            return Ok(json!(levels.into_values().flatten().collect::<Vec<_>>()));
        }
        "origin" => {
            (!ORIGINS.contains(&payload["origin"].as_str().unwrap_or_default())).then_some("origin")
        }
        "header" if payload["schema_version"].as_str() != Some("1.0.0") => Some("schema_version"),
        "header"
            if payload["destination"]
                .as_str()
                .is_none_or(|s| trim(s).is_empty()) =>
        {
            Some("destination")
        }
        "header" if !ORIGINS.contains(&payload["origin"].as_str().unwrap_or_default()) => {
            Some("origin")
        }
        "header"
            if payload["source_model"]
                .as_str()
                .is_none_or(|s| trim(s).is_empty()) =>
        {
            Some("source_model")
        }
        "header"
            if payload["source_schema_version"]
                .as_str()
                .is_none_or(str::is_empty) =>
        {
            Some("source_schema_version")
        }
        "header" => (!flag(&payload["body_mapping"])?).then_some("body"),
        _ => return Err(INVALID),
    };
    Ok(json!(error))
}
