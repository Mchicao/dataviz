use async_trait::async_trait;
use dataviz_service_authorization::authz::{
    self, AuthzOutcome, EffectiveOutcome, ResourceTarget, effective_principal_id,
};
pub use dataviz_service_authorization::authz::{
    APPLY_AUTHORING_PERMISSION, AuthoringAction, ResourceScope, Role,
};
use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult};
use std::collections::BTreeSet;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}

impl ResourceRef {
    pub fn project(p: &Principal, project: &str) -> Self {
        Self {
            tenant_id: p.tenant_id.clone(),
            organization_id: p.tenant_id.clone(),
            project_id: Some(project.into()),
            version_id: None,
        }
    }
    pub fn workspace(p: &Principal) -> Self {
        Self {
            tenant_id: p.tenant_id.clone(),
            organization_id: p.tenant_id.clone(),
            project_id: None,
            version_id: None,
        }
    }
    fn target(&self) -> ServiceResult<ResourceTarget<'_>> {
        if [self.project_id.as_deref(), self.version_id.as_deref()]
            .into_iter()
            .flatten()
            .any(|s| s.is_empty() || s.trim() != s || s.contains('\0'))
        {
            return Err(ServiceError::access_denied());
        }
        ResourceTarget::new(
            &self.tenant_id,
            &self.organization_id,
            self.project_id.as_deref(),
            self.version_id.as_deref(),
        )
        .map_err(|_| ServiceError::access_denied())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub principal_id: String,
    pub tenant_id: String,
    pub scope: ResourceScope,
    pub resource_id: String,
    pub issuer: Option<String>,
}

pub type Grants = (BTreeSet<String>, BTreeSet<String>);

#[async_trait]
pub trait AuthorizationRepository: Send + Sync {
    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<Grants>;
    fn has_issuer_scoped_grants(&self) -> bool {
        false
    }
    fn mark_issuer_scoped(&self) {}
    async fn upsert_role_assignment(
        &self,
        _assignment: &Assignment,
        _role: Role,
    ) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
    async fn delete_role_assignment(&self, _assignment: &Assignment) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
    async fn upsert_permission_assignment(
        &self,
        _assignment: &Assignment,
        _permission: &str,
    ) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
    async fn delete_permission_assignment(
        &self,
        _assignment: &Assignment,
        _permission: &str,
    ) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
}

#[derive(Default)]
pub struct InMemoryAuthorizationRepository {
    roles: RwLock<Vec<(Assignment, Role)>>,
    permissions: RwLock<Vec<(Assignment, String)>>,
    scoped: AtomicBool,
}

impl Assignment {
    fn normalized(&self) -> ServiceResult<Self> {
        if [&self.tenant_id, &self.principal_id, &self.resource_id]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(ServiceError::bad_request(
                "Assignment identifier must not be empty",
            ));
        }
        Ok(Self {
            tenant_id: self.tenant_id.trim().into(),
            principal_id: effective_principal_id(self.principal_id.trim(), self.issuer.as_deref()),
            scope: self.scope,
            resource_id: self.resource_id.trim().into(),
            issuer: None,
        })
    }
}

#[async_trait]
impl AuthorizationRepository for InMemoryAuthorizationRepository {
    fn mark_issuer_scoped(&self) {
        self.scoped.store(true, Ordering::Release);
    }
    fn has_issuer_scoped_grants(&self) -> bool {
        self.scoped.load(Ordering::Acquire)
    }
    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<Grants> {
        let covers = |a: &Assignment| {
            a.tenant_id == tenant_id
                && a.principal_id == principal_id
                && authz::is_covered(
                    a.scope.as_str(),
                    &a.resource_id,
                    organization_id,
                    project_id,
                    version_id,
                )
        };
        let roles = self
            .roles
            .read()
            .map_err(|_| ServiceError::access_denied())?
            .iter()
            .filter(|(a, _)| covers(a))
            .map(|(_, r)| {
                match r {
                    Role::Owner => "owner",
                    Role::Viewer => "viewer",
                    Role::Editor => "editor",
                }
                .to_owned()
            })
            .collect();
        let perms = self
            .permissions
            .read()
            .map_err(|_| ServiceError::access_denied())?
            .iter()
            .filter(|(a, _)| covers(a))
            .map(|(_, p)| p.clone())
            .collect();
        Ok((roles, perms))
    }
    async fn upsert_role_assignment(&self, a: &Assignment, role: Role) -> ServiceResult<()> {
        if a.issuer.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            self.mark_issuer_scoped();
        }
        let key = a.normalized()?;
        let mut roles = self
            .roles
            .write()
            .map_err(|_| ServiceError::access_denied())?;
        roles.retain(|(k, _)| *k != key);
        roles.push((key, role));
        Ok(())
    }
    async fn delete_role_assignment(&self, a: &Assignment) -> ServiceResult<()> {
        let key = a.normalized()?;
        self.roles
            .write()
            .map_err(|_| ServiceError::access_denied())?
            .retain(|(k, _)| *k != key);
        Ok(())
    }
    async fn upsert_permission_assignment(
        &self,
        a: &Assignment,
        permission: &str,
    ) -> ServiceResult<()> {
        if a.issuer.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            self.mark_issuer_scoped();
        }
        let key = (a.normalized()?, permission.to_owned());
        let mut permissions = self
            .permissions
            .write()
            .map_err(|_| ServiceError::access_denied())?;
        if !permissions.contains(&key) {
            permissions.push(key);
        }
        Ok(())
    }
    async fn delete_permission_assignment(
        &self,
        a: &Assignment,
        permission: &str,
    ) -> ServiceResult<()> {
        let key = (a.normalized()?, permission.to_owned());
        self.permissions
            .write()
            .map_err(|_| ServiceError::access_denied())?
            .retain(|entry| entry != &key);
        Ok(())
    }
}

pub struct AuthorizationService {
    repository: Arc<dyn AuthorizationRepository>,
    issuer_scoped: AtomicBool,
}

impl AuthorizationService {
    pub fn new(repository: Arc<dyn AuthorizationRepository>, issuer_scoped: bool) -> Self {
        Self {
            repository,
            issuer_scoped: AtomicBool::new(issuer_scoped),
        }
    }
    fn grant_key(&self, assignment: &Assignment) -> ServiceResult<Assignment> {
        let key = assignment.normalized()?;
        if assignment
            .issuer
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty())
        {
            self.issuer_scoped.store(true, Ordering::Release);
            self.repository.mark_issuer_scoped();
        }
        Ok(key)
    }
    pub async fn grant(&self, assignment: &Assignment, role: Role) -> ServiceResult<()> {
        self.repository
            .upsert_role_assignment(&self.grant_key(assignment)?, role)
            .await
    }
    pub async fn revoke(&self, assignment: &Assignment) -> ServiceResult<()> {
        self.repository
            .delete_role_assignment(&assignment.normalized()?)
            .await
    }
    async fn grants(&self, p: &Principal, r: &ResourceRef) -> ServiceResult<Grants> {
        if p.tenant_id != r.tenant_id {
            return Ok(Grants::default());
        }
        r.target()?;
        let scoped = self.issuer_scoped.load(Ordering::Acquire)
            || self.repository.has_issuer_scoped_grants();
        let id = effective_principal_id(&p.id, scoped.then_some(p.issuer.as_str()));
        self.repository
            .authorization_grants(
                &p.tenant_id,
                &id,
                &r.organization_id,
                r.project_id.as_deref(),
                r.version_id.as_deref(),
            )
            .await
    }
    pub async fn effective_permissions(
        &self,
        p: &Principal,
        r: &ResourceRef,
    ) -> ServiceResult<BTreeSet<Permission>> {
        let (roles, grants) = self.grants(p, r).await?;
        let roles = roles.iter().map(String::as_str).collect::<Vec<_>>();
        let grants = grants.iter().map(String::as_str).collect::<Vec<_>>();
        match authz::compute_effective_permissions(
            &p.id,
            &p.tenant_id,
            &r.target()?,
            &roles,
            &grants,
        ) {
            EffectiveOutcome::Computed { permissions, .. } => Ok(permissions
                .into_iter()
                .filter_map(|v| Permission::parse(v.as_str()))
                .collect()),
            _ => Err(ServiceError::access_denied()),
        }
    }
    pub async fn is_authorized(
        &self,
        p: &Principal,
        permission: Permission,
        r: &ResourceRef,
    ) -> ServiceResult<bool> {
        Ok(self
            .effective_permissions(p, r)
            .await?
            .contains(&permission))
    }
    pub async fn authorize(
        &self,
        p: &Principal,
        permission: Permission,
        r: &ResourceRef,
    ) -> ServiceResult<()> {
        if self.is_authorized(p, permission, r).await? {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }
    pub async fn authorize_action(
        &self,
        p: &Principal,
        action: AuthoringAction,
        r: &ResourceRef,
    ) -> ServiceResult<()> {
        self.authorize(
            p,
            Permission::parse(action.permission().as_str())
                .ok_or_else(ServiceError::access_denied)?,
            r,
        )
        .await
    }
    pub async fn is_apply_authoring_authorized(
        &self,
        p: &Principal,
        r: &ResourceRef,
    ) -> ServiceResult<bool> {
        let (_, grants) = self.grants(p, r).await?;
        let grants = grants.iter().map(String::as_str).collect::<Vec<_>>();
        Ok(matches!(
            authz::authorize_apply_authoring(&p.id, &p.tenant_id, &r.target()?, &grants),
            AuthzOutcome::Allowed
        ))
    }
    pub async fn authorize_apply_authoring(
        &self,
        p: &Principal,
        r: &ResourceRef,
    ) -> ServiceResult<()> {
        if self.is_apply_authoring_authorized(p, r).await? {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }
}
