use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use dataviz_pycompat::strip as py_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use dataviz_service_core::{ServiceError, ServiceResult};

pub const MAX_BOOKMARK_LIMIT: i64 = 100;
pub const MAX_BOOKMARKS_PER_USER_VERSION: i64 = 100;
pub const MAX_SHARED_RECIPIENTS: usize = 50;
pub const MAX_BOOKMARK_STATE_BYTES: usize = 24_576;
pub const MAX_BOOKMARK_STATE_ENTRIES: usize = 64;
pub const MAX_ANALYSIS_TREE_NODES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookmarkVisibility {
    Private,
    Shared,
    Version,
}

impl BookmarkVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Shared => "shared",
            Self::Version => "version",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "private" => Some(Self::Private),
            "shared" => Some(Self::Shared),
            "version" => Some(Self::Version),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Patch<T> {
    #[default]
    Unset,
    Value(T),
}

impl<T> Patch<T> {
    pub fn is_unset(&self) -> bool {
        matches!(self, Self::Unset)
    }
}

pub fn bookmark_validation_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 400, "INVALID_BOOKMARK_REQUEST")
}

pub fn bookmark_limit_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 409, "BOOKMARK_LIMIT_EXCEEDED")
}

pub fn default_bookmark_limit_error() -> ServiceError {
    bookmark_limit_error("Bookmark limit exceeded for this version.")
}

pub fn has_disallowed_control_chars(value: &str, allow_whitespace_controls: bool) -> bool {
    for ch in value.chars() {
        let code = ch as u32;
        if code == 0
            || code == 127
            || (0x80..=0x9f).contains(&code)
            || (0xd800..=0xdfff).contains(&code)
        {
            return true;
        }
        if code < 32 && (!allow_whitespace_controls || !matches!(ch, '\t' | '\n' | '\r')) {
            return true;
        }
    }
    false
}

pub fn clean_identifier(value: &str, field: &str, max_len: usize) -> ServiceResult<String> {
    if value.is_empty()
        || py_trim(value) != value
        || value.chars().count() > max_len
        || has_disallowed_control_chars(value, false)
    {
        return Err(bookmark_validation_error(format!("Invalid {field}.")));
    }
    Ok(value.to_owned())
}

pub fn validate_bookmark_limit(limit: i64) -> ServiceResult<i64> {
    if !(1..=MAX_BOOKMARK_LIMIT).contains(&limit) {
        return Err(bookmark_validation_error("Invalid limit."));
    }
    Ok(limit)
}

pub fn validate_visibility_and_recipients(
    visibility: BookmarkVisibility,
    shared_with: &[String],
    owner_principal_id: &str,
) -> ServiceResult<(BookmarkVisibility, Vec<String>)> {
    if shared_with.len() > MAX_SHARED_RECIPIENTS {
        return Err(bookmark_validation_error(
            "Shared bookmarks require between 1 and 50 recipients.",
        ));
    }
    if visibility != BookmarkVisibility::Shared && !shared_with.is_empty() {
        return Err(bookmark_validation_error(
            "Recipients are only allowed when visibility is 'shared'.",
        ));
    }
    let mut cleaned = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in shared_with {
        let recipient = clean_identifier(raw, "shared_with recipient", 200)?;
        if recipient == owner_principal_id || !seen.insert(recipient.clone()) {
            continue;
        }
        cleaned.push(recipient);
    }
    if visibility == BookmarkVisibility::Shared
        && !(1..=MAX_SHARED_RECIPIENTS).contains(&cleaned.len())
    {
        return Err(bookmark_validation_error(
            "Shared bookmarks require between 1 and 50 recipients.",
        ));
    }
    Ok((visibility, cleaned))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkRecord {
    pub id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub version_id: String,
    pub owner_principal_id: String,
    pub name: String,
    pub description: Option<String>,
    pub visibility: BookmarkVisibility,
    pub shared_with: Vec<String>,
    pub state: Map<String, Value>,
    #[serde(default)]
    pub version_has_row_security: Option<bool>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkView {
    pub id: String,
    pub version_id: String,
    pub project_id: String,
    pub owner_principal_id: String,
    pub is_owner: bool,
    pub name: String,
    pub description: Option<String>,
    pub visibility: BookmarkVisibility,
    pub shared_with: Vec<String>,
    pub state: Map<String, Value>,
    pub values_withheld: bool,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct BookmarkCreateParams {
    pub bookmark_id: String,
    pub version_id: String,
    pub owner_principal_id: String,
    pub name: String,
    pub description: Option<String>,
    pub visibility: BookmarkVisibility,
    pub shared_with: Vec<String>,
    pub state: Map<String, Value>,
    pub now: DateTime<Utc>,
    pub project_id: Option<String>,
    pub max_per_owner: i64,
}

#[derive(Debug, Clone)]
pub struct BookmarkUpdateParams {
    pub expected_updated_at: Option<DateTime<Utc>>,
    pub version_id: String,
    pub bookmark_id: String,
    pub owner_principal_id: String,
    pub name: Patch<String>,
    pub description: Patch<Option<String>>,
    pub visibility: Patch<BookmarkVisibility>,
    pub shared_with: Patch<Vec<String>>,
    pub state: Patch<Map<String, Value>>,
    pub now: DateTime<Utc>,
}

impl BookmarkUpdateParams {
    pub(super) fn next_timestamp(&self, existing: &BookmarkRecord) -> ServiceResult<DateTime<Utc>> {
        if self.expected_updated_at.is_some_and(|expected| {
            expected.timestamp_micros() != existing.updated_at.timestamp_micros()
        }) {
            return Err(ServiceError::new(
                "Bookmark changed.",
                409,
                "BOOKMARK_STALE",
            ));
        }
        let next = existing
            .updated_at
            .checked_add_signed(chrono::Duration::microseconds(1))
            .ok_or_else(|| ServiceError::internal("Bookmark timestamp exhausted."))?;
        Ok(self.now.max(existing.created_at).max(next))
    }
}
