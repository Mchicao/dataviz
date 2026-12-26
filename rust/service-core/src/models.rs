use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tenant {
    pub id: String,
    pub name: String,
    pub status: String,
    #[serde(serialize_with = "crate::time::zulu")]
    pub created_at: DateTime<Utc>,
    pub quotas: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(serialize_with = "crate::time::zulu")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub project_id: String,
    pub version_number: i64,
    pub checksum: String,
    pub is_active: bool,
    #[serde(serialize_with = "crate::time::zulu")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Running => "RUNNING",
            Self::Completed => "COMPLETED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Running,
            Self::Completed,
            Self::Failed,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub version_id: String,
    pub job_type: String,
    pub status: JobStatus,
    pub idempotency_key: String,
    #[serde(serialize_with = "crate::time::zulu")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "crate::time::zulu_option")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "crate::time::zulu_option")]
    pub completed_at: Option<DateTime<Utc>>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadLinkState {
    Open,
    Uploading,
    Completed,
    Expired,
}

impl UploadLinkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Uploading => "uploading",
            Self::Completed => "completed",
            Self::Expired => "expired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Open, Self::Uploading, Self::Completed, Self::Expired]
            .into_iter()
            .find(|state| state.as_str() == value)
    }
}

#[derive(Debug, Clone)]
pub struct UploadLink {
    pub id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub principal_id: String,
    pub issuer: String,
    pub source_name: String,
    pub expires_at: DateTime<Utc>,
    pub state: UploadLinkState,
    pub source_key: Option<String>,
    pub size_bytes: Option<i64>,
}
