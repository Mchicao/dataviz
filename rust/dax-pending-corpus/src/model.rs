pub use dataviz_dax_query_generator::{Fail, Res, Work, reject};
use dataviz_dax_query_generator::{
    MAX_ITEMS, Visual, expect_str, parse_case_surrogates, parse_visual,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const PROTOCOL: &str = "dataviz.dax_pending_corpus.v1";
pub const SCHEMA_VERSION: &str = "1.0.0";
pub const PENDING_OPERATOR_STATUS: &str = "blocked_pending_operator";
pub const PENDING_OPERATOR_CAUSE: &str = "requiere Power BI Desktop (operador Luna)";
pub const PENDING_OPERATOR_NOTE: &str = "Consultas generadas pero NO ejecutadas; la ejecuci\u{00f3}n DAX contra Power BI Desktop normal corresponde al operador UI (Luna).";
pub const MISSING_FILES_ERROR: &str = "falta payload.json o query_context.json";
pub const ERROR_PREFIX: &str = "error generando: ";

pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 200;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const WORK_BUDGET: u64 = 12_000_000;

pub enum CaseState {
    Missing,
    Error(String),
    Ready {
        visuals: Vec<Visual>,
        known_measures: HashSet<String>,
    },
}

pub struct CaseInput {
    pub case_id: String,
    pub payload_sha256: Option<String>,
    pub state: CaseState,
    pub case_surrogates: HashMap<(String, String), String>,
    pub tmdl_files: Vec<String>,
}

pub enum Request {
    PendingForCase(Box<CaseInput>),
    BuildPendingDaxReport {
        generated_at: String,
        cases: Vec<CaseInput>,
    },
}

fn parse_tmdl_files(val: &Value, work: &mut Work) -> Res<Vec<String>> {
    let Some(items) = val.as_array() else {
        return reject("invalid_tmdl_files");
    };
    if items.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        work.tick()?;
        let Some(content) = item.as_str() else {
            return reject("invalid_tmdl_files");
        };
        out.push(content.to_owned());
    }
    Ok(out)
}

fn parse_sha256(val: &Value) -> Res<Option<String>> {
    if val.is_null() {
        return Ok(None);
    }
    let Some(hex) = val.as_str() else {
        return reject("invalid_payload_sha256");
    };
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return reject("invalid_payload_sha256");
    }
    Ok(Some(hex.to_owned()))
}

fn parse_case_input(
    val: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<CaseInput> {
    work.tick()?;
    let Some(map) = val.as_object() else {
        return reject("invalid_case");
    };
    if map.len() != 8 {
        return reject("invalid_case");
    }
    let case_id = expect_str(map, "case_id")?;
    let state_tag = expect_str(map, "state")?;
    let raw_sha = map
        .get("payload_sha256")
        .ok_or(Fail::Reject("invalid_case"))?;
    let payload_sha256 = parse_sha256(raw_sha)?;
    let raw_error = map.get("error").ok_or(Fail::Reject("invalid_case"))?;
    let raw_visuals = map
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_case"))?;
    if raw_visuals.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let raw_metrics = map
        .get("metrics")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_case"))?;
    if raw_metrics.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let raw_surrogates = map
        .get("case_surrogates")
        .ok_or(Fail::Reject("invalid_case"))?;
    let case_surrogates = parse_case_surrogates(raw_surrogates, work)?;
    let raw_tmdl = map.get("tmdl_files").ok_or(Fail::Reject("invalid_case"))?;
    let tmdl_files = parse_tmdl_files(raw_tmdl, work)?;

    let state = match state_tag.as_str() {
        "missing" => {
            if !raw_error.is_null() || !raw_visuals.is_empty() || !raw_metrics.is_empty() {
                return reject("invalid_missing_case");
            }
            CaseState::Missing
        }
        "error" => {
            let Some(err_str) = raw_error.as_str() else {
                return reject("invalid_error_case");
            };
            if !err_str.starts_with(ERROR_PREFIX)
                || err_str.len() <= ERROR_PREFIX.len()
                || !raw_visuals.is_empty()
                || !raw_metrics.is_empty()
            {
                return reject("invalid_error_case");
            }
            CaseState::Error(err_str.to_owned())
        }
        "ready" => {
            if !raw_error.is_null() {
                return reject("invalid_ready_case");
            }
            let mut known_measures = HashSet::with_capacity(raw_metrics.len());
            for item in raw_metrics {
                work.tick()?;
                let Some(name) = item.as_str() else {
                    return reject("invalid_metrics");
                };
                known_measures.insert(name.to_owned());
            }
            let mut visuals = Vec::with_capacity(raw_visuals.len());
            for item in raw_visuals {
                visuals.push(parse_visual(item, expr_nodes, scalar_nodes, work)?);
            }
            CaseState::Ready {
                visuals,
                known_measures,
            }
        }
        _ => return reject("invalid_case_state"),
    };

    Ok(CaseInput {
        case_id,
        payload_sha256,
        state,
        case_surrogates,
        tmdl_files,
    })
}

fn validate_generated_at(raw: &str) -> Res<String> {
    let Some((date_part, time_part)) = raw.split_once('T') else {
        return reject("invalid_generated_at");
    };
    if date_part.len() != 10 || time_part.is_empty() {
        return reject("invalid_generated_at");
    }
    if !(time_part.contains('+') || time_part.contains('-') || time_part.ends_with('Z')) {
        return reject("invalid_generated_at");
    }
    Ok(raw.to_owned())
}

pub fn parse_request(root: Value, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    let Value::Object(obj) = root else {
        return reject("request_must_be_object");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(expected_protocol) {
        return reject("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return reject("invalid_op");
    };
    let mut expr_nodes = 0usize;
    let mut scalar_nodes = 0usize;
    match op {
        "pending_for_case" => {
            if obj.len() != 3 {
                return reject("invalid_request_shape");
            }
            let raw_case = obj
                .get("case")
                .ok_or(Fail::Reject("invalid_request_shape"))?;
            let case = parse_case_input(raw_case, &mut expr_nodes, &mut scalar_nodes, work)?;
            Ok(Request::PendingForCase(Box::new(case)))
        }
        "build_pending_dax_report" => {
            if obj.len() != 4 {
                return reject("invalid_request_shape");
            }
            let raw_generated = expect_str(&obj, "generated_at")?;
            let generated_at = validate_generated_at(&raw_generated)?;
            let raw_cases = obj
                .get("cases")
                .and_then(Value::as_array)
                .ok_or(Fail::Reject("invalid_cases"))?;
            if raw_cases.len() > MAX_ITEMS {
                return reject("collection_budget");
            }
            let mut cases = Vec::with_capacity(raw_cases.len());
            let mut seen_ids = HashSet::with_capacity(raw_cases.len());
            for item in raw_cases {
                let parsed = parse_case_input(item, &mut expr_nodes, &mut scalar_nodes, work)?;
                if !seen_ids.insert(parsed.case_id.clone()) {
                    return reject("duplicate_case_id");
                }
                cases.push(parsed);
            }
            Ok(Request::BuildPendingDaxReport {
                generated_at,
                cases,
            })
        }
        _ => reject("unsupported_op"),
    }
}
