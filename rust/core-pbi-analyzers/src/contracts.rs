use crate::{Failure, INVALID, Result, decode, python_whitespace, string};
pub(crate) use dataviz_custom_visual::python_repr;
use dataviz_custom_visual::{Error, V1, layer_render_units, parse_spec};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

static CREDENTIAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9_.%+-]+:[^/@]+@").expect("credential pattern"));

pub fn provenance(payload: &Value) -> Result<Value> {
    if let Some(data) = payload.get("data_hex") {
        let bytes = hex::decode(string(data)?).map_err(|_| INVALID)?;
        return Ok(json!(hex::encode(Sha256::digest(bytes))));
    }
    let Some(raw) = payload.get("path") else {
        return Err(INVALID);
    };
    let error = |message: &str| Err(value_error(message.to_owned()));
    if raw.is_null() {
        return error("La ruta no puede ser None");
    }
    let raw = string(raw)?;
    if raw.trim_matches(python_whitespace).is_empty() {
        return error("La ruta no puede estar vacía");
    }
    let normalized = raw.replace('\\', "/");
    let prefix_error = |message: &str| {
        let repr = payload
            .get("path_repr")
            .and_then(Value::as_str)
            .map_or_else(
                || python_repr(&Value::String(raw.to_owned())),
                str::to_owned,
            );
        Err(value_error(format!("{message}: {repr}")))
    };
    if matches!(normalized.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic()) {
        return prefix_error("Letra de unidad no permitida en la ruta");
    }
    if normalized.starts_with("//") {
        return prefix_error("Ruta UNC no permitida");
    }
    if normalized.starts_with('/') {
        return prefix_error("Ruta absoluta no permitida");
    }
    let mut parts = Vec::new();
    for segment in normalized.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return prefix_error("La ruta escapa de la raíz del proyecto");
                }
            }
            _ => parts.push(segment),
        }
    }
    if parts.is_empty() {
        return error("La ruta relativa no puede quedar vacía");
    }
    let path = parts.join("/");
    if CREDENTIAL.is_match(&path) {
        return error("La ruta contiene credenciales embebidas");
    }
    Ok(json!(path))
}

#[derive(Deserialize)]
struct SecurityNode {
    tag: String,
    policy: bool,
    children: Vec<usize>,
}

pub fn security_nodes(payload: Value) -> Result<Value> {
    let nodes: Vec<SecurityNode> = decode(payload["nodes"].clone())?;
    let mut matches = Vec::new();
    let mut stack = vec![0];
    let mut seen = vec![false; nodes.len()];
    while let Some(index) = stack.pop() {
        let node = nodes.get(index).ok_or(INVALID)?;
        if std::mem::replace(&mut seen[index], true) {
            return Err(INVALID);
        }
        if node.tag == "security_role" || node.policy {
            matches.push(index);
        }
        stack.extend(node.children.iter().rev().copied());
    }
    if seen.contains(&false) {
        return Err(INVALID);
    }
    Ok(json!(matches))
}

#[derive(Deserialize)]
struct Verdict {
    support_level: String,
    reason_code: String,
    manual_review: bool,
    confidence: f64,
}

pub fn fidelity(mut payload: Value) -> Result<Value> {
    let verdicts: Vec<Verdict> = decode(payload["verdicts"].take())?;
    let compensated = payload["compensated_sum"].as_bool().ok_or(INVALID)?;
    let (mut levels, mut reasons, mut manual) = ([0; 4], Map::new(), 0);
    let (mut min, mut high, mut low) = (f64::INFINITY, 0.0f64, 0.0f64);
    for verdict in &verdicts {
        levels[match verdict.support_level.as_str() {
            "native" => 0,
            "extended" => 1,
            "approximate" => 2,
            "unsupported" => 3,
            _ => return Err(INVALID),
        }] += 1;
        let reason = reasons.entry(&verdict.reason_code).or_insert(json!(0));
        *reason = json!(reason.as_u64().ok_or(INVALID)? + 1);
        manual += usize::from(verdict.manual_review);
        let x = verdict.confidence;
        if !(0.0..=1.0).contains(&x) {
            return Err(INVALID);
        }
        if x < min {
            min = x;
        }
        let next = high + x;
        if compensated {
            low += if high.abs() >= x.abs() {
                (high - next) + x
            } else {
                (x - next) + high
            };
        }
        high = next;
    }
    let total = verdicts.len();
    Ok(json!({
        "total": total, "native": levels[0], "extended": levels[1],
        "approximate": levels[2], "unsupported": levels[3], "manual_review": manual,
        "reason_code_counts": reasons,
        "min_confidence": if total == 0 { 0.0 } else { min },
        "mean_confidence": if total == 0 { 0.0 } else { (high + low) / total as f64 },
    }))
}

fn value_error(message: String) -> Failure {
    Failure::Domain("ValueError", message)
}

fn contract_error(error: Error) -> Failure {
    match error {
        Error::Type(message) => Failure::Domain("TypeError", message),
        Error::Value(message) => value_error(message),
    }
}

pub fn custom_visual(payload: &Value) -> Result<Value> {
    let spec = &payload["spec"];
    match string(&payload["action"])? {
        "layer_render_units" => {
            let version = payload
                .get("schema_version")
                .map(string)
                .transpose()?
                .unwrap_or(V1);
            Ok(json!(
                layer_render_units(&payload["layer"], version).map_err(contract_error)?
            ))
        }
        "referenced_roles" => Ok(json!(parse_spec(spec).map_err(contract_error)?.roles)),
        "spec_from_properties" if spec.is_null() => Ok(Value::Null),
        "spec_from_properties" => Ok(parse_spec(spec).map_err(contract_error)?.normalized),
        _ => Err(INVALID),
    }
}
