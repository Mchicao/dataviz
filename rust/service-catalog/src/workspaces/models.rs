use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use dataviz_service_core::ServiceError;

pub const MAX_PENDING_INVITATIONS: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MembershipScope {
    Organization,
    Project,
}

impl MembershipScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::Project => "project",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "organization" => Some(Self::Organization),
            "project" => Some(Self::Project),
            _ => None,
        }
    }
}

pub fn workspace_not_found_error() -> ServiceError {
    ServiceError::new("Workspace not found.", 404, "WORKSPACE_NOT_FOUND")
}

pub fn member_not_found_error() -> ServiceError {
    ServiceError::new("Member not found.", 404, "MEMBER_NOT_FOUND")
}

pub fn membership_conflict_error() -> ServiceError {
    ServiceError::new(
        "Membership changed since it was read; reload and retry.",
        409,
        "MEMBERSHIP_CONFLICT",
    )
}

pub fn last_owner_error() -> ServiceError {
    ServiceError::new(
        "The workspace must keep at least one owner.",
        409,
        "LAST_OWNER",
    )
}

pub fn invitation_invalid_error() -> ServiceError {
    ServiceError::new("Invitation is not valid.", 404, "INVITATION_INVALID")
}

pub fn invitation_expired_error() -> ServiceError {
    ServiceError::new("Invitation has expired.", 410, "INVITATION_EXPIRED")
}

pub fn invitation_used_error() -> ServiceError {
    ServiceError::new("Invitation is no longer valid.", 410, "INVITATION_USED")
}

pub fn invitation_limit_error() -> ServiceError {
    ServiceError::new(
        "Too many pending invitations; revoke unused ones first.",
        409,
        "INVITATION_LIMIT",
    )
}

pub fn project_conflict_error() -> ServiceError {
    ServiceError::new(
        "Idempotency key already used for a different project.",
        409,
        "PROJECT_IDEMPOTENCY_CONFLICT",
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub view: bool,
    pub edit: bool,
    pub request_publish: bool,
    pub publish: bool,
    pub manage: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceView {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    pub capabilities: Capabilities,
    pub can_create_project: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedState {
    pub version_number: i64,
    pub version_id: String,
    #[serde(serialize_with = "dataviz_service_core::time::iso_option")]
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftState {
    pub version_number: i64,
    pub version_id: String,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub updated_at: DateTime<Utc>,
    pub has_unpublished_changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub created_at: DateTime<Utc>,
    pub role: Option<String>,
    pub capabilities: Capabilities,
    pub published: Option<PublishedState>,
    pub draft: Option<DraftState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPage {
    pub workspace_id: String,
    pub items: Vec<ProjectEntry>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedProject {
    pub project: ProjectEntry,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub principal_id: String,
    pub email: Option<String>,
    pub role: Option<String>,
    pub permissions: Vec<String>,
    #[serde(serialize_with = "dataviz_service_core::time::iso_option")]
    pub granted_at: Option<DateTime<Utc>>,
    pub is_self: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberPage {
    pub workspace_id: String,
    pub project_id: Option<String>,
    pub items: Vec<Member>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberChange {
    pub principal_id: String,
    pub scope: MembershipScope,
    pub resource_id: String,
    pub previous_role: Option<String>,
    pub role: Option<String>,
    pub retains_workspace_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationView {
    pub id: String,
    pub scope: MembershipScope,
    pub resource_id: String,
    pub role: String,
    pub label: Option<String>,
    pub invitee_principal_id: Option<String>,
    pub created_by: String,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryOutcome {
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedInvitation {
    pub invitation: InvitationView,
    pub token: String,
    pub accept_url: Option<String>,
    pub delivery: DeliveryOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedInvitation {
    pub workspace_id: String,
    pub scope: MembershipScope,
    pub project_id: Option<String>,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceOverview {
    pub id: String,
    pub name: String,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    pub has_grant: bool,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub published_version: Option<i64>,
    pub published_version_id: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub project_roles: Vec<String>,
    pub project_permissions: Vec<String>,
    pub head_version_id: Option<String>,
    pub head_version_number: Option<i64>,
    pub head_created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateProjectParams {
    pub project_id: String,
    pub name: String,
    pub description: Option<String>,
    pub version_id: String,
    pub semantic: Value,
    pub presentation: Value,
    pub interaction: Value,
    pub checksum: String,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateProjectRow {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub principal_id: String,
    pub email: Option<String>,
    pub role: Option<String>,
    pub permissions: Vec<String>,
    pub granted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRoleResult {
    pub previous_role: Option<String>,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetMemberRoleParams {
    pub scope: String,
    pub resource_id: String,
    pub principal_id: String,
    pub role: String,
    pub expected_role: Option<String>,
    pub actor_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveMemberParams {
    pub scope: String,
    pub resource_id: String,
    pub principal_id: String,
    pub expected_role: Option<String>,
    pub actor_id: String,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInvitationRequest {
    pub role: String,
    pub ttl_hours: i64,
    pub invitee_principal_id: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRemoveResult {
    pub previous_role: Option<String>,
    pub retains_workspace_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInvitation {
    pub id: String,
    pub scope: String,
    pub resource_id: String,
    pub role: String,
    pub token_sha256: String,
    pub invitee_principal_id: Option<String>,
    pub label: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedInvitationRow {
    pub scope: String,
    pub resource_id: String,
    pub role: String,
}
