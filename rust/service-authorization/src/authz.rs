use dataviz_pycompat::strip;

use std::collections::BTreeSet;

pub const APPLY_AUTHORING_PERMISSION: &str = "apply_authoring";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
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
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "delete" => Some(Self::Delete),
            "manage" => Some(Self::Manage),
            "consume" => Some(Self::Consume),
            "author" => Some(Self::Author),
            "request_publish" => Some(Self::RequestPublish),
            "publish" => Some(Self::Publish),
            "revert" => Some(Self::Revert),
            "manage_connections" => Some(Self::ManageConnections),
            "manage_security" => Some(Self::ManageSecurity),
            "manage_rls" => Some(Self::ManageRls),
            _ => None,
        }
    }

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

    pub const fn all() -> [Self; 12] {
        [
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
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoringAction {
    Consume,
    Author,
    RequestPublish,
    Publish,
    Revert,
    ManageConnections,
    ManageSecurity,
    ManageRls,
}

impl AuthoringAction {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "consume" => Some(Self::Consume),
            "author" => Some(Self::Author),
            "request_publish" => Some(Self::RequestPublish),
            "publish" => Some(Self::Publish),
            "revert" => Some(Self::Revert),
            "manage_connections" => Some(Self::ManageConnections),
            "manage_security" => Some(Self::ManageSecurity),
            "manage_rls" => Some(Self::ManageRls),
            _ => None,
        }
    }

    pub fn permission(self) -> Permission {
        match self {
            Self::Consume => Permission::Consume,
            Self::Author => Permission::Author,
            Self::RequestPublish => Permission::RequestPublish,
            Self::Publish => Permission::Publish,
            Self::Revert => Permission::Revert,
            Self::ManageConnections => Permission::ManageConnections,
            Self::ManageSecurity => Permission::ManageSecurity,
            Self::ManageRls => Permission::ManageRls,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

impl Role {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "owner" => Some(Self::Owner),
            _ => None,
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
            Self::Owner => &ALL_PERMISSIONS,
        }
    }
}

const ALL_PERMISSIONS: [Permission; 12] = Permission::all();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceScope {
    Organization,
    Project,
    Version,
}

impl ResourceScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "organization" => Some(Self::Organization),
            "project" => Some(Self::Project),
            "version" => Some(Self::Version),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::Project => "project",
            Self::Version => "version",
        }
    }
}

pub fn clean_optional_id(value: Option<&str>) -> Option<&str> {
    value.and_then(|raw| {
        let trimmed = strip(raw);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

pub fn clean_required_id(value: &str) -> Result<&str, &'static str> {
    let trimmed = strip(value);
    if trimmed.is_empty() {
        return Err("empty_identifier");
    }
    Ok(trimmed)
}

pub fn issuer_scoped_principal_id(issuer: &str, subject: &str) -> String {
    format!(
        "{}#{subject}",
        issuer.replace('%', "%25").replace('#', "%23")
    )
}

pub fn effective_principal_id(principal_id: &str, issuer: Option<&str>) -> String {
    let Some(cleaned_issuer) = clean_optional_id(issuer) else {
        return principal_id.to_owned();
    };
    let prefix = issuer_scoped_principal_id(cleaned_issuer, "");
    if principal_id.starts_with(&prefix) {
        principal_id.to_owned()
    } else {
        issuer_scoped_principal_id(cleaned_issuer, principal_id)
    }
}

pub struct ResourceTarget<'a> {
    pub tenant_id: &'a str,
    pub project_id: Option<&'a str>,
    pub version_id: Option<&'a str>,
}

impl<'a> ResourceTarget<'a> {
    pub fn new(
        tenant_id: &'a str,
        organization_id: &'a str,
        project_id: Option<&'a str>,
        version_id: Option<&'a str>,
    ) -> Result<Self, &'static str> {
        let _org = clean_required_id(organization_id)?;
        Ok(Self {
            tenant_id: clean_required_id(tenant_id)?,
            project_id: clean_optional_id(project_id),
            version_id: clean_optional_id(version_id),
        })
    }

    pub fn scope(&self) -> ResourceScope {
        if self.version_id.is_some() {
            ResourceScope::Version
        } else if self.project_id.is_some() {
            ResourceScope::Project
        } else {
            ResourceScope::Organization
        }
    }
}

pub struct RoleGrant<'a> {
    pub tenant_id: &'a str,
    pub principal_id: &'a str,
    pub issuer: Option<&'a str>,
    pub scope: &'a str,
    pub resource_id: &'a str,
    pub role: &'a str,
}

pub struct PermissionGrant<'a> {
    pub tenant_id: &'a str,
    pub principal_id: &'a str,
    pub issuer: Option<&'a str>,
    pub scope: &'a str,
    pub resource_id: &'a str,
    pub permission: &'a str,
}

pub struct AccessDenied {
    pub reason: &'static str,
    pub message: &'static str,
}

pub enum AuthzOutcome {
    Allowed,
    Denied(AccessDenied),
    ValueError(String),
    Rejected(&'static str),
}

pub enum EffectiveOutcome {
    Computed {
        permissions: BTreeSet<Permission>,
        scope: ResourceScope,
    },
    ValueError(String),
    Rejected(&'static str),
}

pub fn is_covered(
    scope: &str,
    resource_id: &str,
    organization_id: &str,
    project_id: Option<&str>,
    version_id: Option<&str>,
) -> bool {
    match ResourceScope::parse(scope) {
        Some(ResourceScope::Organization) => resource_id == organization_id,
        Some(ResourceScope::Project) => project_id == Some(resource_id),
        Some(ResourceScope::Version) => version_id == Some(resource_id),
        None => false,
    }
}

pub struct GrantQuery<'a> {
    pub tenant_id: &'a str,
    pub principal_id: &'a str,
    pub principal_issuer: Option<&'a str>,
    pub organization_id: &'a str,
    pub project_id: Option<&'a str>,
    pub version_id: Option<&'a str>,
}

pub fn evaluate_grants(
    query: &GrantQuery<'_>,
    role_assignments: &[RoleGrant<'_>],
    permission_assignments: &[PermissionGrant<'_>],
) -> Result<(BTreeSet<String>, BTreeSet<String>, ResourceScope), &'static str> {
    let tenant = clean_required_id(query.tenant_id)?;
    let principal = clean_required_id(query.principal_id)?;
    let query_principal = effective_principal_id(principal, query.principal_issuer);
    let org = clean_required_id(query.organization_id)?;
    let project = clean_optional_id(query.project_id);
    let version = clean_optional_id(query.version_id);
    let target = ResourceTarget {
        tenant_id: tenant,
        project_id: project,
        version_id: version,
    };
    let mut roles = BTreeSet::new();
    for entry in role_assignments {
        if entry.tenant_id == tenant
            && effective_principal_id(entry.principal_id, entry.issuer) == query_principal
            && is_covered(entry.scope, entry.resource_id, org, project, version)
        {
            roles.insert(entry.role.to_owned());
        }
    }
    let mut permissions = BTreeSet::new();
    for entry in permission_assignments {
        if entry.tenant_id == tenant
            && effective_principal_id(entry.principal_id, entry.issuer) == query_principal
            && is_covered(entry.scope, entry.resource_id, org, project, version)
        {
            permissions.insert(entry.permission.to_owned());
        }
    }
    Ok((roles, permissions, target.scope()))
}

pub fn compute_effective_permissions(
    principal_id: &str,
    principal_tenant_id: &str,
    resource: &ResourceTarget<'_>,
    role_values: &[&str],
    permission_values: &[&str],
) -> EffectiveOutcome {
    if clean_required_id(principal_id).is_err() || clean_required_id(principal_tenant_id).is_err() {
        return EffectiveOutcome::Rejected("empty_identifier");
    }
    let principal_tenant = strip(principal_tenant_id);
    let scope = resource.scope();
    if principal_tenant != resource.tenant_id {
        return EffectiveOutcome::Computed {
            permissions: BTreeSet::new(),
            scope,
        };
    }
    let mut permissions = BTreeSet::new();
    for value in permission_values {
        if let Some(permission) = Permission::parse(value) {
            permissions.insert(permission);
        }
    }
    for role_value in role_values {
        let Some(role) = Role::parse(role_value) else {
            return EffectiveOutcome::ValueError(format!("'{role_value}' is not a valid Role"));
        };
        for permission in role.permissions() {
            permissions.insert(*permission);
        }
    }
    EffectiveOutcome::Computed { permissions, scope }
}

pub fn authorize_permission(
    principal_id: &str,
    principal_tenant_id: &str,
    resource: &ResourceTarget<'_>,
    permission: Permission,
    role_values: &[&str],
    permission_values: &[&str],
) -> AuthzOutcome {
    if clean_required_id(principal_id).is_err() || clean_required_id(principal_tenant_id).is_err() {
        return AuthzOutcome::Rejected("empty_identifier");
    }
    let principal_tenant = strip(principal_tenant_id);
    if principal_tenant != resource.tenant_id {
        return AuthzOutcome::Denied(AccessDenied {
            reason: "cross_tenant_denied",
            message: "Access denied: insufficient role for this resource.",
        });
    }
    match compute_effective_permissions(
        principal_id,
        principal_tenant,
        resource,
        role_values,
        permission_values,
    ) {
        EffectiveOutcome::Computed { permissions, .. } => {
            if permissions.contains(&permission) {
                AuthzOutcome::Allowed
            } else {
                AuthzOutcome::Denied(AccessDenied {
                    reason: "insufficient_role",
                    message: "Access denied: insufficient role for this resource.",
                })
            }
        }
        EffectiveOutcome::ValueError(message) => AuthzOutcome::ValueError(message),
        EffectiveOutcome::Rejected(reason) => AuthzOutcome::Rejected(reason),
    }
}

pub fn authorize_apply_authoring(
    principal_id: &str,
    principal_tenant_id: &str,
    resource: &ResourceTarget<'_>,
    permission_values: &[&str],
) -> AuthzOutcome {
    if clean_required_id(principal_id).is_err() || clean_required_id(principal_tenant_id).is_err() {
        return AuthzOutcome::Rejected("empty_identifier");
    }
    let principal_tenant = strip(principal_tenant_id);
    if principal_tenant != resource.tenant_id {
        return AuthzOutcome::Denied(AccessDenied {
            reason: "cross_tenant_denied",
            message: "Access denied: direct application requires the apply_authoring permission.",
        });
    }
    if permission_values.contains(&APPLY_AUTHORING_PERMISSION) {
        AuthzOutcome::Allowed
    } else {
        AuthzOutcome::Denied(AccessDenied {
            reason: "missing_apply_authoring",
            message: "Access denied: direct application requires the apply_authoring permission.",
        })
    }
}
