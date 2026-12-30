mod knowledge;
mod runtime;

use std::collections::BTreeMap;

use serde::de::{self, DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Number, Value, json};

pub const PROTOCOL: &str = "dataviz.service_runtime_bridges.v1";
pub const MAX_REQUEST: usize = 64 * 1024 * 1024;
pub const MAX_DEPTH: usize = 64;
pub const MAX_NODES: u32 = 1_000_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Rejected(&'static str),
    Domain(&'static str, String),
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<'a> {
    protocol: String,
    op: String,
    #[serde(borrow)]
    args: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizeArgs {
    tenant: String,
    resource_tenant: String,
    scopes: Vec<String>,
    required: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HasScopeArgs {
    scopes: Vec<String>,
    required: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhysicalRlsIdentityArgs {
    entity: String,
    fields: Vec<(String, Option<String>, bool)>,
    references: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisualSelectionsArgs {
    references: Vec<String>,
    columns: Vec<String>,
    parameters: Vec<String>,
    visual_kind: String,
    row_count: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedSourceArgs {
    schema_version: String,
    connector_id: String,
    auth: Vec<String>,
    query_kind: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRegistryArgs {
    schema_version: String,
    sources: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentTermsArgs {
    folded: String,
    length: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentPageArgs {
    principal: String,
    terms: Vec<String>,
    rows: Vec<knowledge::Document>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadTimestampArgs {
    aware: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadTenantArgs {
    tenant: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderPositionsArgs {
    keys: Vec<String>,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryDelayArgs {
    attempt: i64,
    seconds: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpOutcomeArgs {
    status: i64,
    attempt: i64,
    max_retries: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CursorRepeatedArgs {
    cursor: String,
    seen: Vec<String>,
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

fn decode_number(input: &str) -> std::result::Result<Value, serde_json::Error> {
    if let Ok(value) = input.parse::<u64>() {
        return Ok(value.into());
    }
    if input != "-0"
        && let Ok(value) = input.parse::<i64>()
    {
        return Ok(value.into());
    }
    input
        .parse()
        .ok()
        .and_then(Number::from_f64)
        .map(Value::Number)
        .ok_or_else(|| de::Error::custom("number out of range"))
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
        Some(b'-' | b'0'..=b'9') => decode_number(input),
        _ => serde_json::from_str(input),
    }
}

fn parse_args<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Error::Rejected("invalid_argument"))
}

fn has_scope(scopes: &[String], required: &[String]) -> bool {
    required.is_empty()
        || scopes
            .iter()
            .any(|scope| scope == "admin:all" || required.contains(scope))
}

fn dispatch(op: &str, args: Value) -> Result<Value> {
    Ok(match op {
        "authorize" => {
            let a: AuthorizeArgs = parse_args(args)?;
            json!(if a.tenant != a.resource_tenant {
                "tenant"
            } else if has_scope(&a.scopes, &a.required) {
                "allowed"
            } else {
                "scope"
            })
        }
        "has_scope" => {
            let a: HasScopeArgs = parse_args(args)?;
            json!(has_scope(&a.scopes, &a.required))
        }
        "physical_rls_identity" => {
            let a: PhysicalRlsIdentityArgs = parse_args(args)?;
            json!(runtime::identity(&a.entity, a.fields, &a.references))
        }
        "visual_selections" => {
            let a: VisualSelectionsArgs = parse_args(args)?;
            json!(runtime::visual_selections(
                &a.references,
                a.columns,
                a.parameters,
                &a.visual_kind,
                a.row_count,
            ))
        }
        "planned_source" => {
            let a: PlannedSourceArgs = parse_args(args)?;
            json!({
                "schema_version": a.schema_version,
                "connector_id": a.connector_id,
                "auth": {"kinds": a.auth},
                "query": {"kind": a.query_kind, "support": "unsupported"},
                "description": a.description,
                "implementation": "unsupported",
                "schema_discovery": "none",
                "supported_types": [],
                "execution_modes": [],
                "requires_network": false,
            })
        }
        "source_registry" => {
            let a: SourceRegistryArgs = parse_args(args)?;
            let sources: BTreeMap<_, _> = a.sources.into_iter().collect();
            json!({"schema_version": a.schema_version, "sources": sources})
        }
        "document_terms" => {
            let a: DocumentTermsArgs = parse_args(args)?;
            json!(knowledge::terms(&a.folded, a.length))
        }
        "document_page" => {
            let a: DocumentPageArgs = parse_args(args)?;
            json!(knowledge::page(&a.principal, &a.terms, &a.rows))
        }
        "read_timestamp" => {
            let a: ReadTimestampArgs = parse_args(args)?;
            json!(a.aware)
        }
        "read_tenant" => {
            let a: ReadTenantArgs = parse_args(args)?;
            json!(a.tenant.trim_matches(knowledge::python_space))
        }
        "header_positions" => {
            let a: HeaderPositionsArgs = parse_args(args)?;
            json!(
                a.keys
                    .iter()
                    .enumerate()
                    .filter_map(|(index, key)| (key.to_lowercase() == a.name).then_some(index))
                    .collect::<Vec<_>>()
            )
        }
        "retry_delay" => {
            let a: RetryDelayArgs = parse_args(args)?;
            let delay = runtime::retry_delay(a.attempt, a.seconds).map_err(|code| {
                if code == "overflow" {
                    Error::Domain(
                        "OverflowError",
                        "int too large to convert to float".to_owned(),
                    )
                } else {
                    Error::Rejected("invalid_argument")
                }
            })?;
            json!(delay)
        }
        "http_outcome" => {
            let a: HttpOutcomeArgs = parse_args(args)?;
            json!(runtime::http_outcome(a.status, a.attempt, a.max_retries))
        }
        "cursor_repeated" => {
            let a: CursorRepeatedArgs = parse_args(args)?;
            json!(a.seen.contains(&a.cursor))
        }
        _ => return Err(Error::Rejected("unknown_operation")),
    })
}

fn check_structure(input: &[u8]) -> Result<()> {
    let (mut depth, mut nodes) = (0usize, 1u32);
    let (mut quoted, mut escaped) = (false, false);
    for &byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth += 1;
                nodes += 1;
            }
            b'}' | b']' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(Error::Rejected("invalid_request"))?;
            }
            b',' | b':' => nodes += 1,
            _ => {}
        }
        if depth > MAX_DEPTH || nodes > MAX_NODES {
            return Err(Error::Rejected("request_limit"));
        }
    }
    if depth != 0 || quoted {
        return Err(Error::Rejected("invalid_request"));
    }
    Ok(())
}

pub fn execute(input: &[u8]) -> Result<Value> {
    if input.len() > MAX_REQUEST {
        return Err(Error::Rejected("request_limit"));
    }
    check_structure(input)?;
    let request: Request =
        serde_json::from_slice(input).map_err(|_| Error::Rejected("invalid_request"))?;
    if request.protocol != PROTOCOL {
        return Err(Error::Rejected("protocol"));
    }
    let args =
        decode_value(request.args, MAX_DEPTH).map_err(|_| Error::Rejected("invalid_request"))?;
    if !args.is_object() {
        return Err(Error::Rejected("invalid_request"));
    }
    dispatch(&request.op, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(op: &str, args: &str) -> Result<Value> {
        execute(format!(r#"{{"protocol":"{PROTOCOL}","op":"{op}","args":{args}}}"#).as_bytes())
    }

    #[test]
    fn numbers_decode_the_same_with_any_serde_json_features() {
        for number in ["1e999", "-1e999"] {
            assert_eq!(
                call("read_timestamp", &format!(r#"{{"aware":{number}}}"#)),
                Err(Error::Rejected("invalid_request"))
            );
        }
        assert_eq!(
            call("read_timestamp", r#"{"aware":1}"#),
            Err(Error::Rejected("invalid_argument"))
        );
        let registry = call(
            "source_registry",
            r#"{"schema_version":"1","sources":{"a":[18446744073709551616,18446744073709551615,-9223372036854775808,-0,1.50]}}"#,
        )
        .unwrap();
        assert_eq!(
            registry["sources"]["a"].to_string(),
            "[1.8446744073709552e+19,18446744073709551615,-9223372036854775808,-0.0,1.5]"
        );
        let delay = call(
            "retry_delay",
            r#"{"attempt":0,"seconds":1.9962283038836859}"#,
        )
        .unwrap();
        assert_eq!(delay.as_f64(), Some(1.9962283038836859));
    }
}
