mod knowledge;
mod runtime;

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use serde::de::{self, DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_runtime_bridges.v1";
pub const MAX_REQUEST: usize = 64 * 1024 * 1024;
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;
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
struct EmptyArgs {}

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
struct JobTransitionArgs {
    action: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseDeadlineArgs {
    start_us: i64,
    duration_us: i64,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialTtlArgs {
    requested_us: u64,
    maximum_us: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialExpiryArgs {
    source_to_now_us: i64,
    deadline_to_now_us: i64,
    source_to_deadline_us: i64,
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
        "internal_error" => {
            let _: EmptyArgs = parse_args(args)?;
            json!({
                "message": "An unexpected error occurred while processing your request. Please contact support.",
                "status_code": 500,
                "error_code": "INTERNAL_SERVER_ERROR",
            })
        }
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
        "job_transition" => {
            let a: JobTransitionArgs = parse_args(args)?;
            json!(runtime::job_transition(&a.action).ok_or(Error::Domain("KeyError", a.action))?)
        }
        "lease_deadline" => {
            let a: LeaseDeadlineArgs = parse_args(args)?;
            json!(
                a.start_us
                    .checked_add(a.duration_us)
                    .ok_or_else(|| Error::Domain(
                        "OverflowError",
                        "date value out of range".to_owned(),
                    ))?
            )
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
        "credential_repr" => {
            let _: EmptyArgs = parse_args(args)?;
            json!(
                "EphemeralCredentials(access_key_id={access_key_id}, expires_at={expires_at}, **redacted**)"
            )
        }
        "credential_ttl" => {
            let a: CredentialTtlArgs = parse_args(args)?;
            json!(a.requested_us.min(a.maximum_us))
        }
        "credential_expiry" => {
            let a: CredentialExpiryArgs = parse_args(args)?;
            json!(if a.source_to_deadline_us <= 0 {
                if a.source_to_now_us > 0 {
                    "source"
                } else {
                    "expired"
                }
            } else if a.deadline_to_now_us > 0 {
                "deadline"
            } else {
                "expired"
            })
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

fn rejected(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

pub fn run(mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    let mut payload = Vec::new();
    (&mut input)
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut payload)?;
    let result = match execute(&payload) {
        Ok(value) => json!({"protocol": PROTOCOL, "status": "ok", "result": value}),
        Err(Error::Domain(class, message)) => {
            json!({"protocol": PROTOCOL, "status": "error", "class": class, "message": message})
        }
        Err(Error::Rejected(reason)) => rejected(reason),
    };
    let mut encoded = serde_json::to_vec(&result)?;
    if encoded.len() > MAX_RESPONSE {
        encoded = serde_json::to_vec(&rejected("output_limit"))?;
    }
    output.write_all(&encoded)
}
