use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractError {
    pub message: String,
}

impl ContractError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ContractError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    InvalidRequest,
    Authentication,
    Authorization,
    NotFound,
    Unsupported,
    RateLimited,
    Timeout,
    Cancelled,
    Unavailable,
    SourceError,
}

impl ErrorCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Authentication => "authentication",
            Self::Authorization => "authorization",
            Self::NotFound => "not_found",
            Self::Unsupported => "unsupported",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
            Self::SourceError => "source_error",
        }
    }
}

impl fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ErrorCategory {
    type Err = ContractError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "invalid_request" => Ok(Self::InvalidRequest),
            "authentication" => Ok(Self::Authentication),
            "authorization" => Ok(Self::Authorization),
            "not_found" => Ok(Self::NotFound),
            "unsupported" => Ok(Self::Unsupported),
            "rate_limited" => Ok(Self::RateLimited),
            "timeout" => Ok(Self::Timeout),
            "cancelled" => Ok(Self::Cancelled),
            "unavailable" => Ok(Self::Unavailable),
            "source_error" => Ok(Self::SourceError),
            other => Err(ContractError::new(format!(
                "invalid error category: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Document,
    Event,
    Metric,
    Metadata,
}

impl EvidenceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Event => "event",
            Self::Metric => "metric",
            Self::Metadata => "metadata",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppedReason {
    Complete,
    RecordLimit,
    PageLimit,
    TimeLimit,
    Cancelled,
}

impl StoppedReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::RecordLimit => "record_limit",
            Self::PageLimit => "page_limit",
            Self::TimeLimit => "time_limit",
            Self::Cancelled => "cancelled",
        }
    }
}

fn is_valid_credential_ref(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CredentialRef {
    pub value: String,
}

impl CredentialRef {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ContractError::new("CredentialRef.value is required"));
        }
        if !is_valid_credential_ref(&value) {
            return Err(ContractError::new(format!(
                "CredentialRef.value must be an opaque identifier matching '^[A-Za-z0-9][A-Za-z0-9._/-]{{0,127}}$' (no whitespace, '=', ':' or '@'), got '{value}'"
            )));
        }
        Ok(Self { value })
    }

    pub fn to_value(&self) -> Value {
        json!({ "value": self.value })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterpriseBinding {
    pub tenant_id: String,
    pub source_id: String,
    pub credential_ref: CredentialRef,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub ttl_seconds: i64,
}

impl EnterpriseBinding {
    pub fn new(
        tenant_id: impl Into<String>,
        source_id: impl Into<String>,
        credential_ref: CredentialRef,
        allowed_principals: Vec<String>,
        scope: impl Into<String>,
        ttl_seconds: i64,
    ) -> Result<Self, ContractError> {
        let tenant_id = tenant_id.into();
        let source_id = source_id.into();
        let scope = scope.into();
        if tenant_id.is_empty() || source_id.is_empty() || scope.is_empty() {
            return Err(ContractError::new(
                "tenant, source and explicit scope are required",
            ));
        }
        if allowed_principals.is_empty()
            || allowed_principals.iter().any(|p| p.is_empty())
            || ttl_seconds < 1
        {
            return Err(ContractError::new(
                "explicit source authorization and freshness are required",
            ));
        }
        Ok(Self {
            tenant_id,
            source_id,
            credential_ref,
            allowed_principals,
            scope,
            ttl_seconds,
        })
    }

    pub fn default_ttl(
        tenant_id: impl Into<String>,
        source_id: impl Into<String>,
        credential_ref: CredentialRef,
        allowed_principals: Vec<String>,
        scope: impl Into<String>,
    ) -> Result<Self, ContractError> {
        Self::new(
            tenant_id,
            source_id,
            credential_ref,
            allowed_principals,
            scope,
            300,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnterpriseReadContext {
    pub tenant_id: String,
    pub principal_id: String,
    pub max_records: usize,
    pub max_pages: usize,
    pub timeout_seconds: f64,
    pub max_retries: usize,
}

impl EnterpriseReadContext {
    pub fn new(
        tenant_id: impl Into<String>,
        principal_id: impl Into<String>,
    ) -> Result<Self, ContractError> {
        Self::with_budgets(tenant_id, principal_id, 500, 10, 30.0, 2)
    }

    pub fn with_budgets(
        tenant_id: impl Into<String>,
        principal_id: impl Into<String>,
        max_records: usize,
        max_pages: usize,
        timeout_seconds: f64,
        max_retries: usize,
    ) -> Result<Self, ContractError> {
        let tenant_id = tenant_id.into();
        let principal_id = principal_id.into();
        if tenant_id.is_empty() || principal_id.is_empty() {
            return Err(ContractError::new("trusted identity is required"));
        }
        if !(1..=10_000).contains(&max_records) || !(1..=100).contains(&max_pages) {
            return Err(ContractError::new("read budgets outside supported bounds"));
        }
        if !timeout_seconds.is_finite()
            || timeout_seconds <= 0.0
            || timeout_seconds > 120.0
            || max_retries > 3
        {
            return Err(ContractError::new(
                "time/retry budgets outside supported bounds",
            ));
        }
        Ok(Self {
            tenant_id,
            principal_id,
            max_records,
            max_pages,
            timeout_seconds,
            max_retries,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterpriseEvidence {
    pub tenant_id: String,
    pub source_id: String,
    pub connector_id: String,
    pub record_id: String,
    pub kind: EvidenceKind,
    pub title: String,
    pub text: String,
    pub source_url: String,
    pub observed_at: DateTime<Utc>,
    pub source_updated_at: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterpriseReadResult {
    pub records: Vec<EnterpriseEvidence>,
    pub complete: bool,
    pub stopped_reason: StoppedReason,
    pub pages_read: usize,
    pub warnings: Vec<String>,
}
