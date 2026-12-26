use std::collections::BTreeSet;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use dataviz_service_core::{Permission, Principal, ServiceResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Viewer, Self::Editor, Self::Owner];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Owner => "owner",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::Viewer => 1,
            Self::Editor => 2,
            Self::Owner => 3,
        }
    }

    pub fn permissions(self) -> &'static [Permission] {
        match self {
            Self::Viewer => &[Permission::Read, Permission::Consume],
            Self::Editor => &[
                Permission::Read,
                Permission::Write,
                Permission::Consume,
                Permission::Author,
                Permission::RequestPublish,
            ],
            Self::Owner => &Permission::ALL,
        }
    }
}

pub fn roles_with_permission(permission: Permission) -> Vec<String> {
    Role::ALL
        .into_iter()
        .filter(|role| role.permissions().contains(&permission))
        .map(|role| role.as_str().to_owned())
        .collect()
}

pub fn roles_with_read() -> Vec<String> {
    roles_with_permission(Permission::Read)
}

pub const DRAFT_PERMISSIONS: [Permission; 5] = [
    Permission::Write,
    Permission::Author,
    Permission::RequestPublish,
    Permission::Publish,
    Permission::Revert,
];

pub fn effective_permissions<I, S, J, T>(roles: I, permissions: J) -> BTreeSet<Permission>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    J: IntoIterator<Item = T>,
    T: AsRef<str>,
{
    let mut granted = BTreeSet::new();
    for permission in permissions {
        if let Some(parsed) = Permission::parse(permission.as_ref()) {
            granted.insert(parsed);
        }
    }
    for role in roles {
        if let Some(parsed) = Role::parse(role.as_ref()) {
            granted.extend(parsed.permissions().iter().copied());
        }
    }
    granted
}

pub fn top_role<I, S>(roles: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    roles
        .into_iter()
        .filter_map(|role| {
            let parsed = Role::parse(role.as_ref())?;
            Some((parsed.rank(), parsed))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, role)| role.as_str().to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}

impl ResourceRef {
    pub fn new(
        tenant_id: impl Into<String>,
        organization_id: impl Into<String>,
        project_id: Option<String>,
    ) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            organization_id: organization_id.into(),
            project_id,
            version_id: None,
        }
    }
}

#[async_trait]
pub trait WorkspaceAuthorizer: Send + Sync {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()>;
}
