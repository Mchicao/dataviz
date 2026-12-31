use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult};

use crate::bridges::{call_domain_core, domain_unit};
use crate::roles::{ResourceRef, Role, WorkspaceAuthorizer, roles_with_permission};
use crate::workspaces::models::{
    AcceptedInvitationRow, CreateProjectParams, CreateProjectRow, InvitationView,
    MemberRemoveResult, MemberRoleResult, MemberRow, MembershipScope, NewInvitation, ProjectRow,
    RemoveMemberParams, SetMemberRoleParams, WorkspaceOverview, invitation_expired_error,
    invitation_invalid_error, invitation_limit_error, invitation_used_error,
    member_not_found_error, membership_conflict_error,
};

const ORG: &str = "organization";
const PROJECT: &str = "project";
const VERSION: &str = "version";

#[async_trait]
pub trait WorkspaceRepository: Send + Sync {
    async fn workspace_overview(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<WorkspaceOverview>>;

    async fn workspace_record_email(
        &self,
        tenant_id: &str,
        principal_id: &str,
        email: &str,
    ) -> ServiceResult<()>;

    async fn workspace_list_projects(
        &self,
        tenant_id: &str,
        principal_id: &str,
        limit: i64,
        after: Option<(&str, &str)>,
        project_id: Option<&str>,
    ) -> ServiceResult<Vec<ProjectRow>>;

    async fn workspace_create_project(
        &self,
        tenant_id: &str,
        principal_id: &str,
        params: CreateProjectParams,
    ) -> ServiceResult<CreateProjectRow>;

    async fn workspace_list_members(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        limit: i64,
        after: Option<&str>,
    ) -> ServiceResult<Vec<MemberRow>>;

    async fn workspace_set_member_role(
        &self,
        tenant_id: &str,
        params: SetMemberRoleParams,
    ) -> ServiceResult<MemberRoleResult>;

    async fn workspace_remove_member(
        &self,
        tenant_id: &str,
        params: RemoveMemberParams,
    ) -> ServiceResult<MemberRemoveResult>;

    async fn workspace_create_invitation(
        &self,
        tenant_id: &str,
        invitation: NewInvitation,
        max_pending: i64,
        now: DateTime<Utc>,
    ) -> ServiceResult<()>;

    async fn workspace_list_invitations(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> ServiceResult<Vec<InvitationView>>;

    async fn workspace_revoke_invitation(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        invitation_id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<()>;

    async fn workspace_accept_invitation(
        &self,
        tenant_id: &str,
        token_sha256: &str,
        principal_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<AcceptedInvitationRow>;
}

pub fn check_owner_transition(
    owner_count: i64,
    current: Option<&str>,
    new_role: Option<&str>,
) -> ServiceResult<()> {
    let mut fields = Map::new();
    fields.insert("owner_count".to_owned(), json!(owner_count));
    fields.insert(
        "current".to_owned(),
        current.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    fields.insert(
        "new".to_owned(),
        new_role.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    domain_unit(call_domain_core(
        "workspace_check_owner_transition",
        fields,
    )?)
}

#[derive(Debug, Clone)]
struct StoredProject {
    id: String,
    name: String,
    description: Option<String>,
    created_at: DateTime<Utc>,
    published_version: Option<i64>,
    published_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct StoredVersion {
    id: String,
    project_id: String,
    version_number: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct StoredInvitation {
    id: String,
    tenant_id: String,
    scope: String,
    resource_id: String,
    role: String,
    token_sha256: String,
    invitee_principal_id: Option<String>,
    label: Option<String>,
    created_by: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    accepted_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl StoredInvitation {
    fn is_pending(&self, now: DateTime<Utc>) -> bool {
        self.accepted_at.is_none() && self.revoked_at.is_none() && self.expires_at > now
    }

    fn to_view(&self) -> ServiceResult<InvitationView> {
        let scope = MembershipScope::parse(&self.scope)
            .ok_or_else(|| ServiceError::internal("invalid stored invitation scope"))?;
        Ok(InvitationView {
            id: self.id.clone(),
            scope,
            resource_id: self.resource_id.clone(),
            role: self.role.clone(),
            label: self.label.clone(),
            invitee_principal_id: self.invitee_principal_id.clone(),
            created_by: self.created_by.clone(),
            created_at: self.created_at,
            expires_at: self.expires_at,
        })
    }
}

type RoleKey = (String, String, String, String);
type PermissionKey = (String, String, String, String, String);

#[derive(Default)]
struct InMemoryState {
    tenants: BTreeMap<String, String>,
    projects: BTreeMap<(String, String), StoredProject>,
    versions: BTreeMap<(String, String), StoredVersion>,
    invitations: BTreeMap<(String, String), StoredInvitation>,
    roles: BTreeMap<RoleKey, String>,
    permissions: BTreeSet<PermissionKey>,
    emails: BTreeMap<(String, String), String>,
}

impl InMemoryState {
    fn grants_at(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> (Vec<String>, Vec<String>) {
        let key = (
            tenant_id.to_owned(),
            principal_id.to_owned(),
            scope.to_owned(),
            resource_id.to_owned(),
        );
        let roles = self.roles.get(&key).cloned().into_iter().collect();
        let permissions = self
            .permissions
            .iter()
            .filter(|(t, pr, s, r, _)| {
                t == tenant_id && pr == principal_id && s == scope && r == resource_id
            })
            .map(|(_, _, _, _, p)| p.clone())
            .collect();
        (roles, permissions)
    }

    fn has_any_grant(&self, tenant_id: &str, principal_id: &str) -> bool {
        self.roles
            .keys()
            .any(|(t, p, _, _)| t == tenant_id && p == principal_id)
            || self
                .permissions
                .iter()
                .any(|(t, p, _, _, _)| t == tenant_id && p == principal_id)
    }

    fn project_versions(&self, tenant_id: &str, project_id: &str) -> Vec<&StoredVersion> {
        let mut versions: Vec<&StoredVersion> = self
            .versions
            .iter()
            .filter(|((t, _), v)| t == tenant_id && v.project_id == project_id)
            .map(|(_, v)| v)
            .collect();
        versions.sort_by_key(|v| v.version_number);
        versions
    }

    fn require_resource(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> ServiceResult<()> {
        if scope == ORG && resource_id != tenant_id {
            return Err(ServiceError::not_found("Workspace", resource_id));
        }
        if scope == PROJECT
            && !self
                .projects
                .contains_key(&(tenant_id.to_owned(), resource_id.to_owned()))
        {
            return Err(ServiceError::not_found("Project", resource_id));
        }
        Ok(())
    }

    fn has_permission(
        &self,
        tenant_id: &str,
        actor_id: &str,
        scope: &str,
        resource_id: &str,
        permission: Permission,
    ) -> bool {
        let mut covering = vec![(ORG, tenant_id)];
        if scope == PROJECT {
            covering.push((PROJECT, resource_id));
        }
        let roles = roles_with_permission(permission);
        covering.into_iter().any(|(s, r)| {
            let role_key = (
                tenant_id.to_owned(),
                actor_id.to_owned(),
                s.to_owned(),
                r.to_owned(),
            );
            let perm_key = (
                tenant_id.to_owned(),
                actor_id.to_owned(),
                s.to_owned(),
                r.to_owned(),
                permission.as_str().to_owned(),
            );
            self.roles
                .get(&role_key)
                .is_some_and(|assigned| roles.iter().any(|allowed| allowed == assigned))
                || self.permissions.contains(&perm_key)
        })
    }

    fn require_permission(
        &self,
        tenant_id: &str,
        actor_id: &str,
        scope: &str,
        resource_id: &str,
        permission: Permission,
    ) -> ServiceResult<()> {
        if self.has_permission(tenant_id, actor_id, scope, resource_id, permission) {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }

    fn org_owner_count(&self, tenant_id: &str) -> i64 {
        self.roles
            .iter()
            .filter(|((t, _, s, r), role)| {
                t == tenant_id
                    && s == ORG
                    && r == tenant_id
                    && role.as_str() == Role::Owner.as_str()
            })
            .count() as i64
    }
}

#[derive(Default)]
pub struct InMemoryWorkspaceRepository {
    state: Mutex<InMemoryState>,
}

impl InMemoryWorkspaceRepository {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_state(&self) -> ServiceResult<std::sync::MutexGuard<'_, InMemoryState>> {
        self.state
            .lock()
            .map_err(|_| ServiceError::internal("workspace memory lock poisoned"))
    }

    pub fn add_tenant(&self, tenant_id: impl Into<String>, name: impl Into<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.tenants.insert(tenant_id.into(), name.into());
        }
    }

    pub fn add_project(
        &self,
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        name: impl Into<String>,
        created_at: DateTime<Utc>,
    ) {
        let tenant = tenant_id.into();
        let project = project_id.into();
        if let Ok(mut guard) = self.state.lock() {
            guard.projects.insert(
                (tenant, project.clone()),
                StoredProject {
                    id: project,
                    name: name.into(),
                    description: None,
                    created_at,
                    published_version: None,
                    published_at: None,
                },
            );
        }
    }

    pub fn add_version(
        &self,
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        version_id: impl Into<String>,
        number: i64,
        created_at: DateTime<Utc>,
    ) {
        let tenant = tenant_id.into();
        let version = version_id.into();
        if let Ok(mut guard) = self.state.lock() {
            guard.versions.insert(
                (tenant, version.clone()),
                StoredVersion {
                    id: version,
                    project_id: project_id.into(),
                    version_number: number,
                    created_at,
                },
            );
        }
    }

    pub fn publish(&self, tenant_id: &str, project_id: &str, number: i64, at: DateTime<Utc>) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(project) = guard
                .projects
                .get_mut(&(tenant_id.to_owned(), project_id.to_owned()))
        {
            project.published_version = Some(number);
            project.published_at = Some(at);
        }
    }

    pub fn grant_role(
        &self,
        tenant_id: impl Into<String>,
        principal_id: impl Into<String>,
        scope: impl Into<String>,
        resource_id: impl Into<String>,
        role: Role,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.roles.insert(
                (
                    tenant_id.into(),
                    principal_id.into(),
                    scope.into(),
                    resource_id.into(),
                ),
                role.as_str().to_owned(),
            );
        }
    }

    pub fn grant_permission(
        &self,
        tenant_id: impl Into<String>,
        principal_id: impl Into<String>,
        scope: impl Into<String>,
        resource_id: impl Into<String>,
        permission: Permission,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.permissions.insert((
                tenant_id.into(),
                principal_id.into(),
                scope.into(),
                resource_id.into(),
                permission.as_str().to_owned(),
            ));
        }
    }

    pub fn get_role(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> Option<String> {
        self.state
            .lock()
            .ok()?
            .roles
            .get(&(
                tenant_id.to_owned(),
                principal_id.to_owned(),
                scope.to_owned(),
                resource_id.to_owned(),
            ))
            .cloned()
    }

    pub fn expire_invitation(&self, tenant_id: &str, invitation_id: &str, at: DateTime<Utc>) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(item) = guard
                .invitations
                .get_mut(&(tenant_id.to_owned(), invitation_id.to_owned()))
        {
            item.expires_at = at;
        }
    }
}

pub struct InMemoryWorkspaceAuthorizer {
    repository: Arc<InMemoryWorkspaceRepository>,
}

impl InMemoryWorkspaceAuthorizer {
    pub fn new(repository: Arc<InMemoryWorkspaceRepository>) -> Self {
        Self { repository }
    }
}

#[async_trait]
impl WorkspaceAuthorizer for InMemoryWorkspaceAuthorizer {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()> {
        if principal.tenant_id != resource.tenant_id {
            return Err(ServiceError::access_denied());
        }
        let guard = self.repository.lock_state()?;
        let mut covering = vec![(ORG, resource.organization_id.as_str())];
        if let Some(project_id) = resource.project_id.as_deref() {
            covering.push((PROJECT, project_id));
        }
        if let Some(version_id) = resource.version_id.as_deref() {
            covering.push((VERSION, version_id));
        }
        let roles = roles_with_permission(permission);
        let allowed = covering.into_iter().any(|(s, r)| {
            let role_key = (
                principal.tenant_id.clone(),
                principal.id.clone(),
                s.to_owned(),
                r.to_owned(),
            );
            let perm_key = (
                principal.tenant_id.clone(),
                principal.id.clone(),
                s.to_owned(),
                r.to_owned(),
                permission.as_str().to_owned(),
            );
            guard
                .roles
                .get(&role_key)
                .is_some_and(|assigned| roles.iter().any(|allowed| allowed == assigned))
                || guard.permissions.contains(&perm_key)
        });
        if allowed {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }
}

#[async_trait]
impl WorkspaceRepository for InMemoryWorkspaceRepository {
    async fn workspace_overview(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<WorkspaceOverview>> {
        let guard = self.lock_state()?;
        let Some(name) = guard.tenants.get(tenant_id) else {
            return Ok(None);
        };
        let (roles, permissions) = guard.grants_at(tenant_id, principal_id, ORG, tenant_id);
        let has_grant = guard.has_any_grant(tenant_id, principal_id);
        Ok(Some(WorkspaceOverview {
            id: tenant_id.to_owned(),
            name: name.clone(),
            roles,
            permissions,
            has_grant,
            email: guard
                .emails
                .get(&(tenant_id.to_owned(), principal_id.to_owned()))
                .cloned(),
        }))
    }

    async fn workspace_record_email(
        &self,
        tenant_id: &str,
        principal_id: &str,
        email: &str,
    ) -> ServiceResult<()> {
        self.lock_state()?.emails.insert(
            (tenant_id.to_owned(), principal_id.to_owned()),
            email.to_owned(),
        );
        Ok(())
    }

    async fn workspace_list_projects(
        &self,
        tenant_id: &str,
        principal_id: &str,
        limit: i64,
        after: Option<(&str, &str)>,
        project_id: Option<&str>,
    ) -> ServiceResult<Vec<ProjectRow>> {
        let guard = self.lock_state()?;
        let (org_roles, org_permissions) = guard.grants_at(tenant_id, principal_id, ORG, tenant_id);
        let org_read = !org_roles.is_empty() || org_permissions.iter().any(|p| p == "read");

        let mut candidates: Vec<&StoredProject> = guard
            .projects
            .iter()
            .filter(|((t, _), _)| t == tenant_id)
            .map(|(_, p)| p)
            .collect();
        candidates.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

        let mut rows = Vec::new();
        for project in candidates {
            if let Some(only) = project_id
                && project.id != only
            {
                continue;
            }
            if let Some((after_name, after_id)) = after
                && (project.name.as_str(), project.id.as_str()) <= (after_name, after_id)
            {
                continue;
            }
            let (roles, permissions) =
                guard.grants_at(tenant_id, principal_id, PROJECT, &project.id);
            if !(org_read || !roles.is_empty() || permissions.iter().any(|p| p == "read")) {
                continue;
            }
            let authors = org_roles
                .iter()
                .chain(roles.iter())
                .any(|r| r == "editor" || r == "owner")
                || org_permissions
                    .iter()
                    .chain(permissions.iter())
                    .any(|p| p == "author");
            if project.published_version.is_none() && !authors {
                continue;
            }
            let versions = guard.project_versions(tenant_id, &project.id);
            let head = versions.last().copied();
            let published = project
                .published_version
                .and_then(|num| versions.iter().copied().find(|v| v.version_number == num));
            rows.push(ProjectRow {
                id: project.id.clone(),
                name: project.name.clone(),
                description: project.description.clone(),
                created_at: project.created_at,
                published_version: project.published_version,
                published_version_id: published.map(|v| v.id.clone()),
                published_at: project.published_at,
                project_roles: roles,
                project_permissions: permissions,
                head_version_id: head.map(|v| v.id.clone()),
                head_version_number: head.map(|v| v.version_number),
                head_created_at: head.map(|v| v.created_at),
            });
            if rows.len() as i64 == limit {
                break;
            }
        }
        Ok(rows)
    }

    async fn workspace_create_project(
        &self,
        tenant_id: &str,
        principal_id: &str,
        params: CreateProjectParams,
    ) -> ServiceResult<CreateProjectRow> {
        let mut guard = self.lock_state()?;
        guard.require_permission(tenant_id, principal_id, ORG, tenant_id, Permission::Write)?;
        let key = (tenant_id.to_owned(), params.project_id.clone());
        if let Some(existing) = guard.projects.get(&key) {
            return Ok(CreateProjectRow {
                id: existing.id.clone(),
                name: existing.name.clone(),
                description: existing.description.clone(),
                created_at: existing.created_at,
                created: false,
            });
        }
        guard.projects.insert(
            key,
            StoredProject {
                id: params.project_id.clone(),
                name: params.name.clone(),
                description: params.description.clone(),
                created_at: params.now,
                published_version: None,
                published_at: None,
            },
        );
        guard.versions.insert(
            (tenant_id.to_owned(), params.version_id.clone()),
            StoredVersion {
                id: params.version_id,
                project_id: params.project_id.clone(),
                version_number: 1,
                created_at: params.now,
            },
        );
        guard.roles.insert(
            (
                tenant_id.to_owned(),
                principal_id.to_owned(),
                PROJECT.to_owned(),
                params.project_id.clone(),
            ),
            Role::Owner.as_str().to_owned(),
        );
        Ok(CreateProjectRow {
            id: params.project_id,
            name: params.name,
            description: params.description,
            created_at: params.now,
            created: true,
        })
    }

    async fn workspace_list_members(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        limit: i64,
        after: Option<&str>,
    ) -> ServiceResult<Vec<MemberRow>> {
        let guard = self.lock_state()?;
        guard.require_resource(tenant_id, scope, resource_id)?;
        let mut principals = BTreeSet::new();
        for (t, p, s, r) in guard.roles.keys() {
            if t == tenant_id && s == scope && r == resource_id {
                principals.insert(p.clone());
            }
        }
        for (t, p, s, r, _) in &guard.permissions {
            if t == tenant_id && s == scope && r == resource_id {
                principals.insert(p.clone());
            }
        }
        let mut rows = Vec::new();
        for principal_id in principals {
            if let Some(after_id) = after
                && principal_id.as_str() <= after_id
            {
                continue;
            }
            let (roles, permissions) =
                guard.grants_at(tenant_id, &principal_id, scope, resource_id);
            rows.push(MemberRow {
                email: guard
                    .emails
                    .get(&(tenant_id.to_owned(), principal_id.clone()))
                    .cloned(),
                principal_id,
                role: roles.into_iter().next(),
                permissions,
                granted_at: None,
            });
            if rows.len() as i64 == limit {
                break;
            }
        }
        Ok(rows)
    }

    async fn workspace_set_member_role(
        &self,
        tenant_id: &str,
        params: SetMemberRoleParams,
    ) -> ServiceResult<MemberRoleResult> {
        let mut guard = self.lock_state()?;
        guard.require_resource(tenant_id, &params.scope, &params.resource_id)?;
        guard.require_permission(
            tenant_id,
            &params.actor_id,
            &params.scope,
            &params.resource_id,
            Permission::Manage,
        )?;
        if !guard.has_any_grant(tenant_id, &params.principal_id) {
            return Err(member_not_found_error());
        }
        let key = (
            tenant_id.to_owned(),
            params.principal_id.clone(),
            params.scope.clone(),
            params.resource_id.clone(),
        );
        let current = guard.roles.get(&key).cloned();
        if current != params.expected_role {
            return Err(membership_conflict_error());
        }
        if params.scope == ORG {
            check_owner_transition(
                guard.org_owner_count(tenant_id),
                current.as_deref(),
                Some(&params.role),
            )?;
        }
        guard.roles.insert(key, params.role.clone());
        Ok(MemberRoleResult {
            previous_role: current,
            role: params.role,
        })
    }

    async fn workspace_remove_member(
        &self,
        tenant_id: &str,
        params: RemoveMemberParams,
    ) -> ServiceResult<MemberRemoveResult> {
        let mut guard = self.lock_state()?;
        guard.require_resource(tenant_id, &params.scope, &params.resource_id)?;
        guard.require_permission(
            tenant_id,
            &params.actor_id,
            &params.scope,
            &params.resource_id,
            Permission::Manage,
        )?;
        let (roles, permissions) = guard.grants_at(
            tenant_id,
            &params.principal_id,
            &params.scope,
            &params.resource_id,
        );
        let current = roles.into_iter().next();
        if current.is_none() && permissions.is_empty() {
            return Err(member_not_found_error());
        }
        if current != params.expected_role {
            return Err(membership_conflict_error());
        }
        let version_ids: BTreeSet<String> = if params.scope == ORG {
            check_owner_transition(guard.org_owner_count(tenant_id), current.as_deref(), None)?;
            BTreeSet::new()
        } else {
            guard
                .project_versions(tenant_id, &params.resource_id)
                .into_iter()
                .map(|v| v.id.clone())
                .collect()
        };
        let is_covered = |s: &str, r: &str| {
            params.scope == ORG
                || (s == PROJECT && r == params.resource_id)
                || (s == VERSION && version_ids.contains(r))
        };
        guard.roles.retain(|(t, p, s, r), _| {
            !(t == tenant_id && p == &params.principal_id && is_covered(s, r))
        });
        guard.permissions.retain(|(t, p, s, r, _)| {
            !(t == tenant_id && p == &params.principal_id && is_covered(s, r))
        });
        for invitation in guard.invitations.values_mut() {
            if invitation.tenant_id == tenant_id
                && invitation.created_by == params.principal_id
                && invitation.accepted_at.is_none()
                && invitation.revoked_at.is_none()
                && (params.scope == ORG
                    || (invitation.scope == PROJECT
                        && invitation.resource_id == params.resource_id))
            {
                invitation.revoked_at = Some(params.now);
            }
        }
        let (org_roles, org_permissions) =
            guard.grants_at(tenant_id, &params.principal_id, ORG, tenant_id);
        let retains = !org_roles.is_empty() || org_permissions.iter().any(|p| p == "read");
        if !guard.has_any_grant(tenant_id, &params.principal_id) {
            guard
                .emails
                .remove(&(tenant_id.to_owned(), params.principal_id.clone()));
        }
        Ok(MemberRemoveResult {
            previous_role: current,
            retains_workspace_access: retains,
        })
    }

    async fn workspace_create_invitation(
        &self,
        tenant_id: &str,
        invitation: NewInvitation,
        max_pending: i64,
        now: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let mut guard = self.lock_state()?;
        guard.require_resource(tenant_id, &invitation.scope, &invitation.resource_id)?;
        guard.require_permission(
            tenant_id,
            &invitation.created_by,
            &invitation.scope,
            &invitation.resource_id,
            Permission::Manage,
        )?;
        let pending = guard
            .invitations
            .iter()
            .filter(|((t, _), item)| t == tenant_id && item.is_pending(now))
            .count() as i64;
        if pending >= max_pending {
            return Err(invitation_limit_error());
        }
        guard.invitations.insert(
            (tenant_id.to_owned(), invitation.id.clone()),
            StoredInvitation {
                id: invitation.id,
                tenant_id: tenant_id.to_owned(),
                scope: invitation.scope,
                resource_id: invitation.resource_id,
                role: invitation.role,
                token_sha256: invitation.token_sha256,
                invitee_principal_id: invitation.invitee_principal_id,
                label: invitation.label,
                created_by: invitation.created_by,
                created_at: invitation.created_at,
                expires_at: invitation.expires_at,
                accepted_at: None,
                revoked_at: None,
            },
        );
        Ok(())
    }

    async fn workspace_list_invitations(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> ServiceResult<Vec<InvitationView>> {
        let guard = self.lock_state()?;
        guard.require_resource(tenant_id, scope, resource_id)?;
        let mut items: Vec<&StoredInvitation> = guard
            .invitations
            .iter()
            .filter(|((t, _), item)| {
                t == tenant_id
                    && item.scope == scope
                    && item.resource_id == resource_id
                    && item.is_pending(now)
            })
            .map(|(_, item)| item)
            .collect();
        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        items.truncate(limit.max(0) as usize);
        items.into_iter().map(StoredInvitation::to_view).collect()
    }

    async fn workspace_revoke_invitation(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        invitation_id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let mut guard = self.lock_state()?;
        guard.require_permission(tenant_id, actor_id, scope, resource_id, Permission::Manage)?;
        let Some(item) = guard
            .invitations
            .get_mut(&(tenant_id.to_owned(), invitation_id.to_owned()))
        else {
            return Err(invitation_invalid_error());
        };
        if item.scope != scope
            || item.resource_id != resource_id
            || item.accepted_at.is_some()
            || item.revoked_at.is_some()
        {
            return Err(invitation_invalid_error());
        }
        item.revoked_at = Some(now);
        Ok(())
    }

    async fn workspace_accept_invitation(
        &self,
        tenant_id: &str,
        token_sha256: &str,
        principal_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<AcceptedInvitationRow> {
        let mut guard = self.lock_state()?;
        let Some(key) = guard
            .invitations
            .iter()
            .find(|((t, _), item)| t == tenant_id && item.token_sha256 == token_sha256)
            .map(|(k, _)| k.clone())
        else {
            return Err(invitation_invalid_error());
        };
        let (scope, resource_id, inv_role, invitee, expires_at, accepted_at, revoked_at) = {
            let item = guard
                .invitations
                .get(&key)
                .ok_or_else(invitation_invalid_error)?;
            (
                item.scope.clone(),
                item.resource_id.clone(),
                item.role.clone(),
                item.invitee_principal_id.clone(),
                item.expires_at,
                item.accepted_at,
                item.revoked_at,
            )
        };
        if invitee.as_deref().is_some_and(|id| id != principal_id) {
            return Err(invitation_invalid_error());
        }
        if accepted_at.is_some() || revoked_at.is_some() {
            return Err(invitation_used_error());
        }
        if expires_at <= now {
            return Err(invitation_expired_error());
        }
        guard.require_resource(tenant_id, &scope, &resource_id)?;
        let role_key = (
            tenant_id.to_owned(),
            principal_id.to_owned(),
            scope.clone(),
            resource_id.clone(),
        );
        let current = guard.roles.get(&role_key).cloned();
        let mut role = inv_role;
        if let Some(existing) = current.as_deref() {
            let existing_rank = Role::parse(existing).map(Role::rank).unwrap_or(0);
            let invited_rank = Role::parse(&role).map(Role::rank).unwrap_or(0);
            if existing_rank >= invited_rank {
                role = existing.to_owned();
            }
        }
        guard.roles.insert(role_key, role.clone());
        if let Some(item) = guard.invitations.get_mut(&key) {
            item.accepted_at = Some(now);
        }
        Ok(AcceptedInvitationRow {
            scope,
            resource_id,
            role,
        })
    }
}
