use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{ServiceError, ServiceResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    #[serde(rename = "dataviz:read")]
    Read,
    #[serde(rename = "dataviz:write")]
    Write,
    #[serde(rename = "jobs:run")]
    Run,
    #[serde(rename = "admin:all")]
    Admin,
}

impl Scope {
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "dataviz:read" => Some(Self::Read),
            "dataviz:write" => Some(Self::Write),
            "jobs:run" => Some(Self::Run),
            "admin:all" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "dataviz:read",
            Self::Write => "dataviz:write",
            Self::Run => "jobs:run",
            Self::Admin => "admin:all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Write,
    Delete,
    Manage,
    Consume,
    Author,
    RequestPublish,
    Publish,
    Revert,
    ManageConnections,
    ManageSecurity,
    ManageRls,
}

impl Permission {
    pub const ALL: [Self; 12] = [
        Self::Read,
        Self::Write,
        Self::Delete,
        Self::Manage,
        Self::Consume,
        Self::Author,
        Self::RequestPublish,
        Self::Publish,
        Self::Revert,
        Self::ManageConnections,
        Self::ManageSecurity,
        Self::ManageRls,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Manage => "manage",
            Self::Consume => "consume",
            Self::Author => "author",
            Self::RequestPublish => "request_publish",
            Self::Publish => "publish",
            Self::Revert => "revert",
            Self::ManageConnections => "manage_connections",
            Self::ManageSecurity => "manage_security",
            Self::ManageRls => "manage_rls",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|permission| permission.as_str() == value)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Principal {
    pub id: String,
    pub tenant_id: String,
    pub issuer: String,
    pub audiences: BTreeSet<String>,
    pub scopes: BTreeSet<Scope>,
    pub roles: BTreeSet<String>,
    pub email: Option<String>,
    #[serde(serialize_with = "crate::time::zulu")]
    pub expires_at: DateTime<Utc>,
}

impl Principal {
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at <= now
    }

    pub fn authorize(&self, required: &[Scope], resource_tenant_id: &str) -> ServiceResult<()> {
        let allowed = self.tenant_id == resource_tenant_id
            && (self.scopes.contains(&Scope::Admin)
                || required.is_empty()
                || required.iter().any(|scope| self.scopes.contains(scope)));
        if allowed {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(scopes: &[Scope]) -> Principal {
        Principal {
            id: "user".into(),
            tenant_id: "tenant-a".into(),
            issuer: "issuer".into(),
            audiences: BTreeSet::new(),
            scopes: scopes.iter().copied().collect(),
            roles: BTreeSet::new(),
            email: None,
            expires_at: Utc::now(),
        }
    }

    #[test]
    fn admin_scope_never_crosses_the_tenant_boundary() {
        let admin = principal(&[Scope::Admin]);
        assert!(admin.authorize(&[Scope::Write], "tenant-a").is_ok());
        let denied = admin.authorize(&[], "tenant-b").unwrap_err();
        assert_eq!(
            (denied.status, denied.code.as_str()),
            (403, "ACCESS_DENIED")
        );
    }

    #[test]
    fn any_required_scope_is_enough_and_missing_scopes_are_denied() {
        let reader = principal(&[Scope::Read]);
        assert!(
            reader
                .authorize(&[Scope::Read, Scope::Write], "tenant-a")
                .is_ok()
        );
        assert!(reader.authorize(&[Scope::Write], "tenant-a").is_err());
    }
}
