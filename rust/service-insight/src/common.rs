use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_pycompat::float_repr;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn stable_uuid(parts: &[&str]) -> String {
    let joined = parts.join("\x1f");
    Uuid::new_v5(&Uuid::NAMESPACE_URL, joined.as_bytes()).to_string()
}

pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn is_uuid_lower(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

pub fn canonical_json(value: &Value) -> ServiceResult<String> {
    let mut out = String::new();
    write_canonical_json(value, &mut out)?;
    Ok(out)
}

pub fn canonical_sha256(value: &Value) -> ServiceResult<String> {
    Ok(sha256_hex(canonical_json(value)?.as_bytes()))
}

fn write_canonical_json(value: &Value, out: &mut String) -> ServiceResult<()> {
    match value {
        Value::Null => {
            out.push_str("null");
            Ok(())
        }
        Value::Bool(flag) => {
            out.push_str(if *flag { "true" } else { "false" });
            Ok(())
        }
        Value::Number(num) => {
            let raw = num.to_string();
            if raw.contains('.') || raw.contains('e') || raw.contains('E') {
                let parsed = num
                    .as_f64()
                    .ok_or_else(|| ServiceError::bad_request("Non-finite JSON number."))?;
                if !parsed.is_finite() {
                    return Err(ServiceError::bad_request("Non-finite JSON number."));
                }
                out.push_str(&float_repr(parsed));
            } else {
                out.push_str(&raw);
            }
            Ok(())
        }
        Value::String(text) => {
            write_json_string(text, out);
            Ok(())
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(']');
            Ok(())
        }
        Value::Object(map) => {
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_json_string(key, out);
                out.push(':');
                write_canonical_json(val, out)?;
            }
            out.push('}');
            Ok(())
        }
    }
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => {
            let a_raw = a.to_string();
            let b_raw = b.to_string();
            let a_is_float = a_raw.contains('.') || a_raw.contains('e') || a_raw.contains('E');
            let b_is_float = b_raw.contains('.') || b_raw.contains('e') || b_raw.contains('E');
            if !a_is_float && !b_is_float {
                if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
                    return ai == bi;
                }
                if let (Some(au), Some(bu)) = (a.as_u64(), b.as_u64()) {
                    return au == bu;
                }
                return a_raw == b_raw;
            }
            match (a.as_f64(), b.as_f64()) {
                (Some(af), Some(bf)) => af == bf,
                _ => false,
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_values_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|rv| json_values_equal(v, rv)))
        }
        _ => false,
    }
}

pub fn validate_public_https_reference(value: &str) -> ServiceResult<String> {
    let parsed = Url::parse(value).map_err(|_| {
        ServiceError::bad_request("Referencia de origen requiere HTTPS sin credenciales")
    })?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(ServiceError::bad_request(
            "Referencia de origen requiere HTTPS sin credenciales",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ServiceError::bad_request(
            "Referencia de origen no admite tokens ni parámetros",
        ));
    }
    Ok(value.to_owned())
}

pub fn validate_ssrf_url(
    raw_url: &str,
    allowed_schemes: &[&str],
    allowed_domains: Option<&[&str]>,
    resolved_ips: Option<&[String]>,
) -> Result<String, String> {
    let trimmed = raw_url.trim();
    let parsed = Url::parse(trimmed).ok();
    let parsed_scheme = parsed.as_ref().map(|u| u.scheme().to_owned());
    let parsed_hostname = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .map(|h| h.trim_matches(['[', ']']).to_owned());
    let request = json!({
        "protocol": dataviz_service_ssrf::PROTOCOL,
        "op": "validate_url",
        "url": raw_url,
        "parsed_scheme": parsed_scheme,
        "parsed_hostname": parsed_hostname,
        "resolved_ips": resolved_ips,
        "allowed_schemes": allowed_schemes,
        "allowed_domains": allowed_domains,
    });
    let payload = serde_json::to_vec(&request).map_err(|_| "URL validation failed.".to_owned())?;
    let response_bytes = dataviz_service_ssrf::run(&payload);
    let response: Value = serde_json::from_slice(&response_bytes)
        .map_err(|_| "URL validation response malformed.".to_owned())?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let reason = response
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("rejected");
        return Err(format!("URL validation rejected: {reason}."));
    }
    if response.get("allowed").and_then(Value::as_bool) != Some(true) {
        let message = response
            .get("error_message")
            .and_then(Value::as_str)
            .unwrap_or("Forbidden destination host.");
        return Err(message.to_owned());
    }
    response
        .get("cleaned_url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "URL validation returned no cleaned_url.".to_owned())
}

pub fn require_principal_active_and_scope(
    principal: &Principal,
    required: &[Scope],
    now: DateTime<Utc>,
) -> ServiceResult<()> {
    if principal.is_expired(now) {
        return Err(ServiceError::access_denied());
    }
    if principal.scopes.contains(&Scope::Admin)
        || required.is_empty()
        || required.iter().any(|s| principal.scopes.contains(s))
    {
        Ok(())
    } else {
        Err(ServiceError::access_denied())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}

impl ResourceRef {
    pub fn project(tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        let tenant = tenant_id.into();
        Self {
            organization_id: tenant.clone(),
            tenant_id: tenant,
            project_id: Some(project_id.into()),
            version_id: None,
        }
    }

    pub fn version(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        version_id: impl Into<String>,
    ) -> Self {
        let tenant = tenant_id.into();
        Self {
            organization_id: tenant.clone(),
            tenant_id: tenant,
            project_id: Some(project_id.into()),
            version_id: Some(version_id.into()),
        }
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        let now = Utc::now();
        DateTime::from_timestamp(now.timestamp(), now.timestamp_subsec_micros() * 1_000)
            .unwrap_or(now)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRecord {
    pub id: String,
    pub project_id: String,
    pub version_number: i64,
    pub checksum: String,
    pub semantic_model: Option<Value>,
    pub presentation_ir: Option<Value>,
    pub interaction_ir: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetResult {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Map<String, Value>>,
    pub has_more: bool,
}

#[async_trait]
pub trait AuthorizationPort: Send + Sync {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()>;

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)>;
}

#[async_trait]
pub trait ProjectVersionAuthority: Send + Sync {
    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionRecord>;
}

#[async_trait]
pub trait ConnectorCredentialsPort: Send + Sync {
    async fn binding_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64>;

    async fn allowed_principals(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Option<Vec<String>>>;

    async fn disallowed_sources_for_reader(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<String>>;

    async fn validate_commit(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
        document_readers: &[Vec<String>],
    ) -> ServiceResult<()>;

    async fn invalidate_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnterpriseBindingInfo {
    pub tenant_id: String,
    pub source_id: String,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub ttl_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnterpriseReadContext {
    pub tenant_id: String,
    pub principal_id: String,
    pub max_records: usize,
    pub max_pages: usize,
}

impl EnterpriseReadContext {
    pub fn new(tenant_id: impl Into<String>, principal_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            principal_id: principal_id.into(),
            max_records: 500,
            max_pages: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnterpriseEvidenceRecord {
    pub tenant_id: String,
    pub source_id: String,
    pub connector_id: String,
    pub record_id: String,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub source_url: String,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub observed_at: DateTime<Utc>,
    pub source_updated_at: Option<String>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub expires_at: DateTime<Utc>,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnterpriseReadResult {
    pub records: Vec<EnterpriseEvidenceRecord>,
    pub complete: bool,
    pub stopped_reason: String,
    pub pages_read: usize,
    pub warnings: Vec<String>,
}

#[async_trait]
pub trait EnterpriseConnectorPort: Send + Sync {
    fn binding(&self) -> &EnterpriseBindingInfo;

    fn binding_generation(&self) -> Option<i64> {
        None
    }

    async fn read(
        &self,
        context: EnterpriseReadContext,
        checkpoint: Option<Arc<dyn RefreshCheckpointWriter>>,
    ) -> ServiceResult<EnterpriseReadResult>;
}

#[async_trait]
pub trait RefreshCheckpointWriter: Send + Sync {
    async fn write(&self, payload: &Value) -> ServiceResult<()>;
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[async_trait]
pub trait PrincipalResolver: Send + Sync {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal>;
}

#[async_trait]
pub trait ConnectorResolver: Send + Sync {
    async fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Arc<dyn EnterpriseConnectorPort>>;
}

pub struct JobRequest<'a> {
    pub job_id: &'a str,
    pub project_id: &'a str,
    pub version_id: &'a str,
    pub job_type: &'a str,
    pub input_payload: &'a Value,
    pub idempotency_key: &'a str,
}

#[async_trait]
pub trait JobEnqueuer: Send + Sync {
    async fn enqueue_job(
        &self,
        tenant_id: &str,
        request: JobRequest<'_>,
    ) -> ServiceResult<Option<String>>;
}

#[async_trait]
pub trait AuthoringStore: Send + Sync {
    async fn get_authoring_state(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Map<String, Value>>;

    async fn get_authoring_head(
        &self,
        principal: &Principal,
        project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let state = self
            .get_authoring_state(&principal.tenant_id, project_id)
            .await?;
        read_authoring_head(&state)
    }

    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionRecord>;

    async fn execute_query(
        &self,
        tenant_id: &str,
        version_id: &str,
        query: &Value,
        principal: &Principal,
    ) -> ServiceResult<DatasetResult>;

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)>;
}

#[async_trait]
pub trait BatchQueryExecutor: Send + Sync {
    async fn execute_query_batch(&self, queries: &[Value]) -> ServiceResult<Vec<DatasetResult>>;
}

pub fn safe_artifact_segment(value: &str, field: &str) -> ServiceResult<String> {
    let trimmed = value.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 255
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\n')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(ServiceError::bad_request(format!(
            "Invalid artifact key segment '{field}': must be 1-255 characters of [A-Za-z0-9._-]."
        )));
    }
    Ok(trimmed.to_owned())
}

pub fn artifact_key(resource: &ResourceRef, name: Option<&str>) -> ServiceResult<String> {
    let mut parts = vec![
        safe_artifact_segment(&resource.tenant_id, "tenant_id")?,
        safe_artifact_segment(&resource.organization_id, "organization_id")?,
    ];
    if let Some(project_id) = resource.project_id.as_deref()
        && !project_id.is_empty()
    {
        parts.push(safe_artifact_segment(project_id, "project_id")?);
    }
    if name.is_some()
        || resource
            .version_id
            .as_deref()
            .is_some_and(|v| !v.is_empty())
    {
        let version_id = resource.version_id.as_deref().unwrap_or("");
        parts.push(safe_artifact_segment(version_id, "version_id")?);
    }
    if let Some(blob_name) = name {
        parts.push(safe_artifact_segment(blob_name, "name")?);
        Ok(parts.join("/"))
    } else {
        Ok(format!("{}/", parts.join("/")))
    }
}

pub fn parse_rfc3339_aware(raw: &str, label: &str) -> ServiceResult<DateTime<Utc>> {
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| ServiceError::bad_request(format!("{label} must be timezone-aware (UTC)")))?;
    Ok(parsed.with_timezone(&Utc))
}

pub fn read_authoring_head(state: &Map<String, Value>) -> ServiceResult<Map<String, Value>> {
    state
        .get("head")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| ServiceError::bad_request("authoring head is missing"))
}
