use chrono::{DateTime, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::common::{canonical_sha256, is_sha256_hex, is_uuid_lower};

pub const KNOWLEDGE_SCHEMA_VERSION: &str = "1.0.0";

pub const PLACEHOLDER_EVIDENCE_HASHES: &[&str] = &[
    "0000000000000000000000000000000000000000000000000000000000000000",
    "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
];

pub const IR_KINDS: &[&str] = &["semantic", "presentation", "interaction", "source"];

pub fn registration_conflict(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 409, "REGISTRATION_CONFLICT")
}

pub fn publication_version_checksum(
    semantic: &Value,
    presentation: &Value,
    interaction: &Value,
) -> ServiceResult<String> {
    canonical_sha256(&json!({
        "semantic": semantic,
        "presentation": presentation,
        "interaction": interaction,
    }))
}

pub fn node_checksum(payload: &Value) -> ServiceResult<String> {
    canonical_sha256(payload)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    SourceArtifact,
    Connection,
    Dataset,
    SemanticModel,
    Dashboard,
    ReportPage,
    Visual,
    Metric,
    Column,
    Table,
    Insight,
}

impl AssetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceArtifact => "source_artifact",
            Self::Connection => "connection",
            Self::Dataset => "dataset",
            Self::SemanticModel => "semantic_model",
            Self::Dashboard => "dashboard",
            Self::ReportPage => "report_page",
            Self::Visual => "visual",
            Self::Metric => "metric",
            Self::Column => "column",
            Self::Table => "table",
            Self::Insight => "insight",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "source_artifact" => Some(Self::SourceArtifact),
            "connection" => Some(Self::Connection),
            "dataset" => Some(Self::Dataset),
            "semantic_model" => Some(Self::SemanticModel),
            "dashboard" => Some(Self::Dashboard),
            "report_page" => Some(Self::ReportPage),
            "visual" => Some(Self::Visual),
            "metric" => Some(Self::Metric),
            "column" => Some(Self::Column),
            "table" => Some(Self::Table),
            "insight" => Some(Self::Insight),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetState {
    Active,
    Deprecated,
    Deleted,
}

impl AssetState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Deprecated => "deprecated",
            Self::Deleted => "deleted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "deprecated" => Some(Self::Deprecated),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricCertification {
    None,
    InReview,
    Certified,
    Deprecated,
}

impl MetricCertification {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::InReview => "in_review",
            Self::Certified => "certified",
            Self::Deprecated => "deprecated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsightCertification {
    Draft,
    Reviewed,
    Certified,
    Rejected,
}

impl InsightCertification {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Reviewed => "reviewed",
            Self::Certified => "certified",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticEntityType {
    Table,
    Column,
    Relationship,
}

impl SemanticEntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Column => "column",
            Self::Relationship => "relationship",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarGrain {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    MigrationOracleReport,
    RuntimeCapture,
    DaxTrace,
}

pub fn is_agent_principal(principal: &str) -> bool {
    principal.starts_with("agent:")
}

fn is_valid_tenant(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_valid_connector_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && value.len() <= 64
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn is_valid_node_path(value: &str) -> bool {
    (1..=512).contains(&value.chars().count()) && !value.chars().any(char::is_control)
}

fn contains_embedded_credentials(value: &str) -> bool {
    value.split_once('@').is_some_and(|(left, right)| {
        !right.is_empty()
            && left
                .rsplit_once(':')
                .is_some_and(|(_, pass)| !pass.is_empty() && !pass.contains('/'))
    })
}

fn contains_userinfo(value: &str) -> bool {
    value.split_whitespace().any(|token| {
        token
            .split_once(':')
            .and_then(|(_, rest)| rest.split_once('@'))
            .is_some_and(|(_, host)| !host.is_empty())
    })
}

fn contains_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("api key")
        || lower.contains("private_key")
        || lower.contains("private-key")
        || lower.contains("privatekey")
        || lower.contains("private key")
}

fn contains_secret_assignment(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    for needle in [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "api-key",
        "apikey",
        "api key",
        "private_key",
        "private-key",
        "privatekey",
        "private key",
        "pwd",
        "auth_token",
        "auth-token",
        "authorization",
    ] {
        let is_assigned = lower.match_indices(needle).any(|(idx, _)| {
            lower[idx + needle.len()..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                .strip_prefix([':', '='])
                .is_some_and(|assigned| !assigned.trim_start().is_empty())
        });
        if is_assigned {
            return true;
        }
    }
    if lower.contains("begin ") && lower.contains("private key") {
        return true;
    }
    for scheme in ["bearer ", "basic "] {
        if let Some(idx) = lower.find(scheme) {
            let token = value[idx + scheme.len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if !token.is_empty()
                && (token.len() >= 40
                    || token.bytes().any(|b| {
                        b.is_ascii_digit()
                            || matches!(b, b'.' | b':' | b'/' | b'+' | b'=' | b'_' | b'-')
                    }))
            {
                return true;
            }
        }
    }
    false
}

fn is_sql_statement(segment: &str) -> bool {
    const OBJECTS: &[&str] = &[
        "database",
        "extension",
        "function",
        "index",
        "materialized",
        "or",
        "procedure",
        "schema",
        "sequence",
        "table",
        "temp",
        "temporary",
        "trigger",
        "unique",
        "view",
    ];
    let lower = segment.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    let second = words.get(1).copied().unwrap_or("");
    match words.first().copied().unwrap_or("") {
        "select" => words.contains(&"from") || lower.contains('*'),
        "with" => words.contains(&"as") && words.contains(&"select"),
        "insert" | "merge" => second == "into",
        "update" => words.iter().skip(2).any(|word| *word == "set"),
        "delete" => second == "from",
        "create" | "alter" | "drop" => words.len() > 2 && OBJECTS.contains(&second),
        "truncate" => second == "table",
        "attach" | "detach" => second == "database",
        "vacuum" => matches!(second, "analyze" | "freeze" | "full" | "into"),
        "pragma" => !second.is_empty(),
        _ => false,
    }
}

fn starts_with_raw_sql(value: &str) -> bool {
    value.split(';').map(str::trim_start).any(|segment| {
        segment.starts_with("--") || segment.starts_with("/*") || is_sql_statement(segment)
    })
}

pub fn check_scalar_metadata(value: &str, label: &str) -> ServiceResult<()> {
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ServiceError::bad_request(format!(
            "{label} must not contain control characters"
        )));
    }
    if contains_userinfo(value) || contains_secret_assignment(value) {
        return Err(ServiceError::bad_request(format!(
            "{label} must not contain credentials or secret material"
        )));
    }
    if starts_with_raw_sql(value) {
        return Err(ServiceError::bad_request(format!(
            "{label} must not carry raw executable SQL"
        )));
    }
    Ok(())
}

pub(crate) fn check_display_name(value: &str) -> ServiceResult<()> {
    if value.trim().is_empty() || value.chars().count() > 512 {
        return Err(ServiceError::bad_request(
            "display_name must be a non-empty string (<= 512 chars)",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(ServiceError::bad_request(
            "display_name must not contain control characters",
        ));
    }
    check_scalar_metadata(value, "display_name")
}

pub fn check_secret_free_node(node: &Value, label: &str) -> ServiceResult<()> {
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                if contains_secret_key(k) || contains_embedded_credentials(k) {
                    return Err(ServiceError::bad_request(format!(
                        "{label} key {k:?} looks like a secret; rejected"
                    )));
                }
                check_secret_free_node(v, label)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                check_secret_free_node(item, label)?;
            }
            Ok(())
        }
        Value::String(text) => check_scalar_metadata(text, label),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

pub fn check_principal(value: &str) -> ServiceResult<()> {
    if value.trim().is_empty() || value.chars().count() > 200 {
        return Err(ServiceError::bad_request(
            "principal must be a non-empty string (<= 200 chars)",
        ));
    }
    if contains_embedded_credentials(value) {
        return Err(ServiceError::bad_request(
            "principal must not contain embedded credentials",
        ));
    }
    Ok(())
}

pub fn check_tenant(value: &str) -> ServiceResult<()> {
    if !is_valid_tenant(value) {
        return Err(ServiceError::bad_request(
            "tenant_id is mandatory and must match '^[A-Za-z0-9_-]{1,128}$'",
        ));
    }
    Ok(())
}

pub fn validate_natural_key(kind: AssetKind, natural_key: &str) -> ServiceResult<()> {
    if natural_key.trim().is_empty() {
        return Err(ServiceError::bad_request("natural_key is mandatory"));
    }
    let Some((prefix, rest)) = natural_key.split_once(':') else {
        return Err(ServiceError::bad_request(format!(
            "natural_key for {:?} must be '{{spec}}:{{value}}'",
            kind.as_str()
        )));
    };
    if rest.is_empty() {
        return Err(ServiceError::bad_request(format!(
            "natural_key for {:?} must be '{{spec}}:{{value}}'",
            kind.as_str()
        )));
    }
    match kind {
        AssetKind::SourceArtifact => {
            let valid_origin = matches!(
                prefix,
                "tableau" | "power_bi" | "looker" | "qlik" | "native" | "unknown"
            );
            if !valid_origin || !is_sha256_hex(rest) {
                return Err(ServiceError::bad_request(
                    "source_artifact natural key must be '{origin_kind}:{sha256}'",
                ));
            }
        }
        AssetKind::Connection => {
            if !is_valid_connector_id(prefix)
                || natural_key.chars().any(char::is_whitespace)
                || contains_embedded_credentials(natural_key)
                || natural_key.contains('@')
                || natural_key.contains('?')
                || contains_secret_assignment(natural_key)
            {
                return Err(ServiceError::bad_request(
                    "connection natural key must be sanitized",
                ));
            }
        }
        AssetKind::Dataset => {
            if !is_valid_connector_id(prefix)
                || natural_key.chars().any(char::is_whitespace)
                || contains_embedded_credentials(natural_key)
                || natural_key.contains('@')
                || natural_key.contains('?')
                || contains_secret_assignment(natural_key)
            {
                return Err(ServiceError::bad_request(
                    "dataset natural key must be sanitized",
                ));
            }
        }
        AssetKind::SemanticModel | AssetKind::Dashboard => {
            if !IR_KINDS.contains(&prefix) || !is_sha256_hex(rest) {
                return Err(ServiceError::bad_request(
                    "semantic_model/dashboard natural key must be '{ir_kind}:{ir checksum}'",
                ));
            }
        }
        AssetKind::ReportPage
        | AssetKind::Visual
        | AssetKind::Metric
        | AssetKind::Column
        | AssetKind::Table => {
            let lower_prefix = prefix.to_ascii_lowercase();
            if !is_uuid_lower(&lower_prefix) || !is_valid_node_path(rest) {
                return Err(ServiceError::bad_request(
                    "natural key must be '{parent asset uuid}:{node_path}'",
                ));
            }
        }
        AssetKind::Insight => {
            if prefix != "insight" || !is_sha256_hex(rest) {
                return Err(ServiceError::bad_request(
                    "insight natural key must be 'insight:{sha256}'",
                ));
            }
        }
    }
    Ok(())
}

pub fn check_asset_identity_coherence(
    asset_kind: AssetKind,
    natural_key: &str,
    origin_kind: &str,
    content_fingerprint: &str,
    first_seen_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
) -> ServiceResult<()> {
    if last_seen_at < first_seen_at {
        return Err(ServiceError::bad_request(
            "last_seen_at must not precede first_seen_at",
        ));
    }
    let (prefix, rest) = natural_key.split_once(':').unwrap_or((natural_key, ""));
    match asset_kind {
        AssetKind::SourceArtifact => {
            if prefix != origin_kind {
                return Err(ServiceError::bad_request(
                    "source_artifact natural key prefix must equal origin_kind",
                ));
            }
            if rest != content_fingerprint {
                return Err(ServiceError::bad_request(
                    "source_artifact natural key hash must equal content_fingerprint",
                ));
            }
        }
        AssetKind::SemanticModel | AssetKind::Dashboard | AssetKind::Insight
            if rest != content_fingerprint =>
        {
            return Err(ServiceError::bad_request(
                "natural key hash must equal content_fingerprint",
            ));
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeAsset {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub asset_id: String,
    pub tenant_id: String,
    pub asset_kind: AssetKind,
    pub natural_key: String,
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub content_fingerprint: String,
    pub origin_kind: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub first_seen_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub last_seen_at: DateTime<Utc>,
    #[serde(default = "default_active_state")]
    pub state: AssetState,
    pub created_by: String,
}

fn default_schema_version() -> String {
    KNOWLEDGE_SCHEMA_VERSION.to_owned()
}

fn default_active_state() -> AssetState {
    AssetState::Active
}

impl KnowledgeAsset {
    pub(crate) fn check_text(&self) -> ServiceResult<()> {
        check_display_name(&self.display_name)?;
        if let Some(desc) = &self.description {
            if desc.chars().count() > 4000 {
                return Err(ServiceError::bad_request(
                    "description must be a string (<= 4000 chars)",
                ));
            }
            check_scalar_metadata(desc, "description")?;
        }
        Ok(())
    }

    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(ServiceError::bad_request("unsupported schema_version"));
        }
        check_tenant(&self.tenant_id)?;
        if !is_uuid_lower(&self.asset_id) {
            return Err(ServiceError::bad_request(
                "asset_id must be a lowercase UUID string",
            ));
        }
        self.check_text()?;
        if !is_sha256_hex(&self.content_fingerprint) {
            return Err(ServiceError::bad_request(
                "content_fingerprint must be a 64-char lowercase SHA-256 hex",
            ));
        }
        check_principal(&self.created_by)?;
        validate_natural_key(self.asset_kind, &self.natural_key)?;
        check_asset_identity_coherence(
            self.asset_kind,
            &self.natural_key,
            &self.origin_kind,
            &self.content_fingerprint,
            self.first_seen_at,
            self.last_seen_at,
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticEntity {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub entity_id: String,
    pub tenant_id: String,
    pub ir_version: String,
    pub node_path: String,
    pub entity_type: SemanticEntityType,
    #[serde(default)]
    pub grain: Option<String>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    pub created_by: String,
}

impl SemanticEntity {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(ServiceError::bad_request("unsupported schema_version"));
        }
        check_tenant(&self.tenant_id)?;
        if !is_uuid_lower(&self.entity_id) {
            return Err(ServiceError::bad_request(
                "entity_id must be a lowercase UUID string",
            ));
        }
        if !is_sha256_hex(&self.ir_version) {
            return Err(ServiceError::bad_request(
                "ir_version must be a 64-char lowercase SHA-256 hex",
            ));
        }
        if !is_valid_node_path(&self.node_path) {
            return Err(ServiceError::bad_request("node_path is invalid"));
        }
        check_principal(&self.created_by)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricRegistryEntry {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub metric_id: String,
    pub tenant_id: String,
    pub asset_id: String,
    pub ir_version: String,
    pub node_path: String,
    pub metric_checksum: String,
    pub owner: String,
    #[serde(default = "default_metric_cert")]
    pub certification: MetricCertification,
    #[serde(default)]
    pub certified_by: Option<String>,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub certified_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub grain: Option<String>,
    #[serde(default)]
    pub default_filter_context: Option<Map<String, Value>>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    pub created_by: String,
}

fn default_metric_cert() -> MetricCertification {
    MetricCertification::None
}

impl MetricRegistryEntry {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(ServiceError::bad_request("unsupported schema_version"));
        }
        check_tenant(&self.tenant_id)?;
        if !is_uuid_lower(&self.metric_id) || !is_uuid_lower(&self.asset_id) {
            return Err(ServiceError::bad_request(
                "metric_id/asset_id must be lowercase UUID strings",
            ));
        }
        if !is_sha256_hex(&self.ir_version) || !is_sha256_hex(&self.metric_checksum) {
            return Err(ServiceError::bad_request(
                "ir_version/metric_checksum must be 64-char lowercase SHA-256 hex",
            ));
        }
        if !is_valid_node_path(&self.node_path) {
            return Err(ServiceError::bad_request("node_path is invalid"));
        }
        check_principal(&self.owner)?;
        check_principal(&self.created_by)?;
        if let Some(ref cert_by) = self.certified_by {
            check_principal(cert_by)?;
        }
        if let Some(ref ctx) = self.default_filter_context {
            check_secret_free_node(&Value::Object(ctx.clone()), "default_filter_context")?;
        }
        if self.certification == MetricCertification::Certified {
            let (Some(cert_by), Some(_)) = (&self.certified_by, self.certified_at) else {
                return Err(ServiceError::bad_request(
                    "certified metrics require certified_by and certified_at",
                ));
            };
            if cert_by == &self.created_by {
                return Err(ServiceError::bad_request(
                    "certification cannot self-certify: certified_by must differ from created_by",
                ));
            }
            if is_agent_principal(cert_by) {
                return Err(ServiceError::bad_request(
                    "agent principals cannot certify metrics",
                ));
            }
        } else if self.certified_by.is_some() || self.certified_at.is_some() {
            return Err(ServiceError::bad_request(
                "certified_by/certified_at are only valid when certification is 'certified'",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessRule {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub rule_id: String,
    pub tenant_id: String,
    pub ir_version: String,
    pub node_path: String,
    pub statement: String,
    #[serde(default)]
    pub references_rls: bool,
    pub owner: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    pub created_by: String,
}

impl BusinessRule {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(ServiceError::bad_request("unsupported schema_version"));
        }
        check_tenant(&self.tenant_id)?;
        if !is_uuid_lower(&self.rule_id) {
            return Err(ServiceError::bad_request(
                "rule_id must be a lowercase UUID string",
            ));
        }
        if !is_sha256_hex(&self.ir_version) {
            return Err(ServiceError::bad_request(
                "ir_version must be a 64-char lowercase SHA-256 hex",
            ));
        }
        if !is_valid_node_path(&self.node_path) {
            return Err(ServiceError::bad_request("node_path is invalid"));
        }
        if self.statement.trim().is_empty() || self.statement.chars().count() > 2000 {
            return Err(ServiceError::bad_request(
                "statement must be a non-empty string (<= 2000 chars)",
            ));
        }
        check_scalar_metadata(&self.statement, "statement")?;
        check_principal(&self.owner)?;
        check_principal(&self.created_by)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeRange {
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub start: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub end: DateTime<Utc>,
    pub calendar_grain: CalendarGrain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueRef {
    pub value_checksum: String,
    pub locator: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceArtifact {
    pub artifact_hash: String,
    pub kind: EvidenceKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InsightRecord {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub insight_id: String,
    pub tenant_id: String,
    pub statement: String,
    pub metric_ref: String,
    pub grain: String,
    pub filter_context: Map<String, Value>,
    pub time_range: TimeRange,
    #[serde(default)]
    pub value_refs: Vec<ValueRef>,
    pub ir_version: String,
    pub query_plan_version: String,
    pub evidence: Vec<EvidenceArtifact>,
    #[serde(default = "default_insight_cert")]
    pub certification: InsightCertification,
    #[serde(default)]
    pub certified_by: Option<String>,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub certified_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub as_of: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    pub created_by: String,
}

fn default_insight_cert() -> InsightCertification {
    InsightCertification::Draft
}

impl InsightRecord {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(ServiceError::bad_request("unsupported schema_version"));
        }
        check_tenant(&self.tenant_id)?;
        if !is_uuid_lower(&self.insight_id) || !is_uuid_lower(&self.metric_ref) {
            return Err(ServiceError::bad_request(
                "insight_id/metric_ref must be lowercase UUID strings",
            ));
        }
        if !is_sha256_hex(&self.ir_version) {
            return Err(ServiceError::bad_request(
                "ir_version must be a 64-char lowercase SHA-256 hex",
            ));
        }
        if self.statement.trim().is_empty() || self.statement.chars().count() > 2000 {
            return Err(ServiceError::bad_request(
                "statement must be a non-empty string (<= 2000 chars)",
            ));
        }
        check_scalar_metadata(&self.statement, "statement")?;
        if self.grain.trim().is_empty() || self.grain.chars().count() > 200 {
            return Err(ServiceError::bad_request(
                "grain must be a non-empty string (<= 200 chars)",
            ));
        }
        check_scalar_metadata(&self.grain, "grain")?;
        if self.query_plan_version.trim().is_empty()
            || self.query_plan_version.chars().count() > 128
        {
            return Err(ServiceError::bad_request(
                "query_plan_version must be a non-empty string (<= 128 chars)",
            ));
        }
        check_scalar_metadata(&self.query_plan_version, "query_plan_version")?;
        check_secret_free_node(
            &Value::Object(self.filter_context.clone()),
            "filter_context",
        )?;
        if self.time_range.end < self.time_range.start {
            return Err(ServiceError::bad_request(
                "time_range.end must not precede time_range.start",
            ));
        }
        if self.value_refs.is_empty() {
            return Err(ServiceError::bad_request(
                "insights require at least one value_ref",
            ));
        }
        for vref in &self.value_refs {
            if !is_sha256_hex(&vref.value_checksum) {
                return Err(ServiceError::bad_request(
                    "value_checksum must be a 64-char lowercase SHA-256 hex",
                ));
            }
            if vref.locator.trim().is_empty() || vref.locator.chars().count() > 512 {
                return Err(ServiceError::bad_request(
                    "locator must be a non-empty string (<= 512 chars)",
                ));
            }
            check_scalar_metadata(&vref.locator, "locator")?;
        }
        if self.evidence.is_empty() {
            return Err(ServiceError::bad_request(
                "insights require at least one evidence artifact",
            ));
        }
        for ev in &self.evidence {
            if !is_sha256_hex(&ev.artifact_hash)
                || PLACEHOLDER_EVIDENCE_HASHES.contains(&ev.artifact_hash.as_str())
            {
                return Err(ServiceError::bad_request(
                    "artifact_hash must be a non-placeholder 64-char lowercase SHA-256 hex",
                ));
            }
        }
        check_principal(&self.created_by)?;
        if let Some(ref cert_by) = self.certified_by {
            check_principal(cert_by)?;
        }
        if self.certification == InsightCertification::Certified {
            let (Some(cert_by), Some(_)) = (&self.certified_by, self.certified_at) else {
                return Err(ServiceError::bad_request(
                    "certified insights require certified_by and certified_at",
                ));
            };
            if cert_by == &self.created_by {
                return Err(ServiceError::bad_request(
                    "insight certification cannot self-certify: reviewer must differ from author",
                ));
            }
            if is_agent_principal(cert_by) {
                return Err(ServiceError::bad_request(
                    "agent principals cannot certify insights",
                ));
            }
        } else if self.certified_by.is_some() || self.certified_at.is_some() {
            return Err(ServiceError::bad_request(
                "certified_by/certified_at are only valid when certification is 'certified'",
            ));
        }
        Ok(())
    }
}
