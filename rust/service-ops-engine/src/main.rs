mod connectors;
mod metrics;
mod rows;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::ExitCode;
use uuid::Uuid;

const PROTOCOL: &str = "dataviz.service_ops_engine.v1";
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

#[derive(Debug)]
enum Error {
    Rejected(&'static str),
    Domain(&'static str, String),
}

type Result<T> = std::result::Result<T, Error>;
const INVALID: Error = Error::Rejected("invalid_argument");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<'a> {
    protocol: String,
    op: String,
    #[serde(borrow)]
    args: &'a RawValue,
}

struct ObjectVisitor(usize);

impl<'de> Visitor<'de> for ObjectVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an object with unique keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> std::result::Result<Value, A::Error> {
        let mut values = Map::new();
        while let Some((key, value)) = fields.next_entry::<String, &'de RawValue>()? {
            if values.contains_key(&key) {
                return Err(de::Error::custom("duplicate key"));
            }
            values.insert(key, decode_value(value, self.0).map_err(de::Error::custom)?);
        }
        Ok(Value::Object(values))
    }
}

fn decode_value(raw: &RawValue, depth: usize) -> std::result::Result<Value, serde_json::Error> {
    if depth == 0 {
        return Err(de::Error::custom("nesting budget"));
    }
    let input = raw.get();
    match input.as_bytes().first() {
        Some(b'{') => {
            serde_json::Deserializer::from_str(input).deserialize_map(ObjectVisitor(depth - 1))
        }
        Some(b'[') => serde_json::from_str::<Vec<&RawValue>>(input)?
            .into_iter()
            .map(|item| decode_value(item, depth - 1))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map(Value::Array),
        _ => serde_json::from_str(input),
    }
}

fn value_error(message: impl Into<String>) -> Error {
    Error::Domain("ValueError", message.into())
}

fn string(value: &Value) -> Result<&str> {
    value.as_str().ok_or(INVALID)
}

fn integer(value: &Value) -> Result<i64> {
    value.as_i64().ok_or(INVALID)
}

fn optional_integer(value: &Value) -> Result<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    integer(value).map(Some)
}

fn boolean(value: &Value) -> Result<bool> {
    value.as_bool().ok_or(INVALID)
}

fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().map(Vec::as_slice).ok_or(INVALID)
}

fn python_space(character: char) -> bool {
    character.is_whitespace() || matches!(character, '\u{1c}'..='\u{1f}')
}

fn safe_component(value: &Value, label: &str, artifact: bool) -> Result<String> {
    let raw = value.as_str().unwrap_or_default();
    let segment = if artifact {
        raw.trim_matches(python_space)
    } else {
        raw
    };
    if !segment.is_empty()
        && (!artifact || (segment.len() <= 255 && !matches!(segment, "." | "..")))
        && segment.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-') || (artifact && c == b'.')
        })
    {
        return Ok(segment.to_owned());
    }
    Err(if artifact {
        value_error(format!(
            "Invalid artifact key segment '{label}': must be 1-255 characters of [A-Za-z0-9._-]."
        ))
    } else {
        value_error(format!("Invalid {label}"))
    })
}

fn next_schedule(args: &Value) -> Result<Value> {
    let frequency = string(&args["frequency"])?;
    if frequency == "manual" {
        return Ok(Value::Null);
    }
    if frequency == "hourly" {
        return Ok(json!([integer(&args["current_hour"])?, 0, 1, true]));
    }
    let hour = integer(&args["hour"])?;
    if !(0..24).contains(&hour) {
        return Err(value_error("hour must be in 0..23"));
    }
    let mut ahead = i64::from(hour <= integer(&args["current_hour"])?);
    if frequency != "daily" {
        let weekday = integer(&args["weekday"])?;
        let target = integer(&args["day"])?;
        ahead += ((target % 7) - weekday - ahead).rem_euclid(7);
    }
    Ok(json!([hour, ahead, 0, frequency != "daily" || ahead != 0]))
}

fn matched_rules(args: &Value) -> Result<Value> {
    let trigger = string(&args["trigger"])?;
    let target = string(&args["target"])?;
    let mut matches = Vec::new();
    for (index, rule) in array(&args["rules"])?.iter().enumerate() {
        let [enabled, candidate_trigger, candidate_target] = array(rule)? else {
            return Err(INVALID);
        };
        if boolean(enabled)?
            && string(candidate_trigger)? == trigger
            && string(candidate_target)? == target
        {
            matches.push(index);
        }
    }
    Ok(json!(matches))
}

fn reachable<'a>(root: &'a str, adjacency: &HashMap<&str, Vec<&'a str>>) -> Vec<&'a str> {
    let mut visited = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut ordered = Vec::new();
    while let Some(node) = queue.pop_front() {
        for &neighbor in adjacency.get(node).into_iter().flatten() {
            if visited.insert(neighbor) {
                ordered.push(neighbor);
                queue.push_back(neighbor);
            }
        }
    }
    ordered
}

fn lineage(args: &Value) -> Result<Value> {
    let root = string(&args["root"])?;
    let mut incoming: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut edges = Vec::new();
    for pair in array(&args["edges"])? {
        let [source, target] = array(pair)? else {
            return Err(INVALID);
        };
        let (source, target) = (string(source)?, string(target)?);
        outgoing.entry(source).or_default().push(target);
        incoming.entry(target).or_default().push(source);
        edges.push((source, target));
    }
    let upstream = reachable(root, &incoming);
    let downstream = reachable(root, &outgoing);
    let mut seen = HashSet::from([root]);
    let mut nodes = vec![root];
    for &node in upstream.iter().chain(&downstream) {
        if seen.insert(node) {
            nodes.push(node);
        }
    }
    let edge_indices: Vec<_> = edges
        .into_iter()
        .enumerate()
        .filter_map(|(index, (a, b))| (seen.contains(a) && seen.contains(b)).then_some(index))
        .collect();
    Ok(json!([nodes, edge_indices, upstream, downstream]))
}

fn predecessor_issue(args: &Value) -> Result<Value> {
    let mut current = string(&args["target"])?;
    let mut seen = HashSet::from([string(&args["source"])?]);
    let edges = args["edges"].as_object().ok_or(INVALID)?;
    loop {
        if !seen.insert(current) {
            return Ok(json!(["cycle", current]));
        }
        let Some(next) = edges.get(current) else {
            return Ok(Value::Null);
        };
        match array(next)? {
            [] => return Ok(Value::Null),
            [target] => current = string(target)?,
            _ => return Ok(json!(["ambiguous", current])),
        }
    }
}

fn operation(op: &str, a: &Value) -> Result<Value> {
    match op {
        "next_schedule" => next_schedule(a),
        "matching_rules" => matched_rules(a),
        "schedule_due" => Ok(json!(
            boolean(&a["enabled"])? && optional_integer(&a["delta"])?.is_some_and(|d| d <= 0)
        )),
        "schedule_completion" => Ok(json!(if boolean(&a["failed"])? {
            "FAILED"
        } else {
            "COMPLETED"
        })),
        "backoff_delay" => {
            let attempt = integer(&a["attempt"])?;
            if attempt < 1 {
                return Err(value_error("attempt must be >= 1"));
            }
            Ok(json!((30_i64 << (attempt - 1).min(5)).min(900)))
        }
        "refresh_run_id" => {
            let name = format!(
                "tabular-refresh:{}:{}:{}",
                string(&a["tenant"])?,
                string(&a["schedule"])?,
                string(&a["scheduled_for"])?
            );
            Ok(json!(
                Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes()).to_string()
            ))
        }
        "import_idempotency_key" => {
            let key = format!("tabular-refresh:{}", string(&a["id"])?);
            if key.chars().count() > 255 {
                return Err(value_error(
                    "idempotency key must stay within 255 characters",
                ));
            }
            Ok(json!(key))
        }
        "refresh_lease" => Ok(json!(
            string(&a["status"])? == "running"
                && !boolean(&a["cancelled"])?
                && optional_integer(&a["remaining"])?.is_some_and(|delta| delta > 0)
        )),
        "refresh_failure_transition" => {
            let status = string(&a["status"])?;
            let next = if status != "running" {
                "unchanged"
            } else if boolean(&a["retryable"])? && integer(&a["attempt"])? < integer(&a["maximum"])?
            {
                "pending"
            } else {
                "failed"
            };
            Ok(json!(next))
        }
        "status_class" => Ok(json!(format!("{}xx", integer(&a["code"])?.div_euclid(100)))),
        "method" => Ok(json!(metrics::method(string(&a["method"])?))),
        "escape_label" => Ok(json!(metrics::escape(string(&a["value"])?))),
        "format_labels" => Ok(json!(metrics::labels(&a["labels"])?)),
        "format_value" => Ok(json!(metrics::number(&a["value"])?)),
        "render_metrics" => Ok(json!(metrics::render(&a["metrics"])?)),
        "lineage" => lineage(a),
        "certification" => Ok(json!(string(&a["status"])? == "certified")),
        "artifact_segment" | "job_component" => Ok(json!(safe_component(
            &a["value"],
            string(&a["label"])?,
            op == "artifact_segment"
        )?)),
        "artifact_key" => {
            let mut parts = Vec::new();
            for part in array(&a["parts"])? {
                let [name, value] = array(part)? else {
                    return Err(INVALID);
                };
                parts.push(safe_component(value, string(name)?, true)?);
            }
            let suffix = if boolean(&a["prefix"])? { "/" } else { "" };
            Ok(json!(parts.join("/") + suffix))
        }
        "semantic_checksum" => Ok(json!(hex::encode(Sha256::digest(string(&a["canonical"])?)))),
        "deterministic_uuid" => {
            let parts = array(&a["parts"])?
                .iter()
                .map(string)
                .collect::<Result<Vec<_>>>()?;
            Ok(json!(
                Uuid::new_v5(&Uuid::NAMESPACE_URL, parts.join("\x1f").as_bytes()).to_string()
            ))
        }
        "predecessor_issue" => predecessor_issue(a),
        "freshness_coherence" => {
            if integer(&a["valid_after_checked"])? <= 0 {
                return Err(value_error(
                    "La vigencia debe seguir a la comprobación del origen.",
                ));
            }
            if optional_integer(&a["updated_after_checked"])?.is_some_and(|d| d > 0) {
                return Err(value_error(
                    "El origen no puede declarar una actualización futura.",
                ));
            }
            Ok(Value::Null)
        }
        "freshness_status" => Ok(json!(match optional_integer(&a["remaining"])? {
            None => "unknown",
            Some(1..) => "fresh",
            Some(_) => "stale",
        })),
        "observation_renewal" => Ok(json!(integer(&a["latest_after_legacy"])? > 0)),
        "reservation_expired" => Ok(json!(
            matches!(string(&a["status"])?, "PENDING" | "RUNNING") && integer(&a["remaining"])? < 0
        )),
        "job_state" => {
            let status = string(&a["status"])?;
            let accepted = match string(&a["action"])? {
                "claim" => status == "PENDING",
                "heartbeat" | "sweep" => status == "RUNNING",
                "cancel" => !matches!(status, "COMPLETED" | "FAILED" | "CANCELLED"),
                _ => return Err(INVALID),
            };
            Ok(json!(accepted))
        }
        "job_lease_expired" => Ok(json!(integer(&a["remaining"])? <= 0)),
        "job_retry" => Ok(json!(integer(&a["attempt"])? < integer(&a["maximum"])?)),
        "job_error" => Ok(json!(format!(
            "An unexpected error occurred while processing the job. (Correlation ID: {})",
            string(&a["correlation_id"])?
        ))),
        "canonical_json" => Ok(json!(rows::canonical(&a["value"])?)),
        "row" => rows::validate(a),
        "resource_id" => Ok(json!(connectors::resource_id(string(&a["value"])?)?)),
        "rich_text" => Ok(json!(connectors::rich_text(
            &a["value"],
            integer(&a["depth"])?
        ))),
        "normalize_record" => connectors::normalize(a),
        _ => Err(Error::Rejected("unknown_operation")),
    }
}

fn rejected(reason: &str) -> Vec<u8> {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
        .to_string()
        .into_bytes()
}

fn handle_bytes(input: &[u8]) -> Vec<u8> {
    if input.len() > MAX_INPUT_BYTES {
        return rejected("request_budget");
    }
    let result = match serde_json::from_slice::<Request>(input) {
        Ok(request) if request.protocol == PROTOCOL => decode_value(request.args, 64)
            .map_err(|_| Error::Rejected("invalid_request"))
            .and_then(|args| {
                if !args.is_object() {
                    return Err(Error::Rejected("invalid_request"));
                }
                operation(&request.op, &args)
            }),
        Ok(_) => Err(Error::Rejected("protocol_mismatch")),
        Err(_) => Err(Error::Rejected("invalid_request")),
    };
    let response = match result {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(Error::Domain(class, message)) => {
            json!({"protocol": PROTOCOL, "status": "error", "class": class, "message": message})
        }
        Err(Error::Rejected(reason)) => return rejected(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(output) if output.len() <= MAX_RESPONSE => output,
        Ok(_) => rejected("response_budget"),
        Err(_) => rejected("encode_error"),
    }
}

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, handle_bytes)
}
