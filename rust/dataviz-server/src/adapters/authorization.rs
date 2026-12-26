use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use dataviz_service_catalog::{
    ResourceRef as CatalogResourceRef, Role as CatalogRole, WorkspaceAuthorizer,
};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use dataviz_service_http::{
    AuthorizationRepository, AuthorizationService, Grants, ResourceRef as HttpResourceRef,
};
use dataviz_service_insight::{
    AuthorizationPort, PrincipalResolver as InsightPrincipalResolver,
    ResourceRef as InsightResourceRef,
};
use dataviz_service_sources::{
    Authorizer as SourcesAuthorizer, PrincipalResolver as SourcesPrincipalResolver,
    ResourceRef as SourcesResourceRef,
};

const REFRESH_ISSUER: &str = "dataviz://worker/refresh";
const REFRESH_AUDIENCE: &str = "dataviz-worker";
const PRINCIPAL_TTL_SECONDS: i64 = 3600;

pub struct AuthorizationAdapter {
    service: Arc<AuthorizationService>,
    repository: Arc<dyn AuthorizationRepository>,
}

impl AuthorizationAdapter {
    pub fn new(
        service: Arc<AuthorizationService>,
        repository: Arc<dyn AuthorizationRepository>,
    ) -> Self {
        Self {
            service,
            repository,
        }
    }

    async fn authorize_http(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: HttpResourceRef,
    ) -> ServiceResult<()> {
        self.service
            .authorize(principal, permission, &resource)
            .await
    }
}

fn from_catalog_resource(resource: &CatalogResourceRef) -> HttpResourceRef {
    HttpResourceRef {
        tenant_id: resource.tenant_id.clone(),
        organization_id: resource.organization_id.clone(),
        project_id: resource.project_id.clone(),
        version_id: resource.version_id.clone(),
    }
}

fn from_insight_resource(resource: &InsightResourceRef) -> HttpResourceRef {
    HttpResourceRef {
        tenant_id: resource.tenant_id.clone(),
        organization_id: resource.organization_id.clone(),
        project_id: resource.project_id.clone(),
        version_id: resource.version_id.clone(),
    }
}

fn from_sources_resource(resource: &SourcesResourceRef) -> HttpResourceRef {
    HttpResourceRef {
        tenant_id: resource.tenant_id.clone(),
        organization_id: resource.organization_id.clone(),
        project_id: resource.project_id.clone(),
        version_id: resource.version_id.clone(),
    }
}

#[async_trait]
impl WorkspaceAuthorizer for AuthorizationAdapter {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &CatalogResourceRef,
    ) -> ServiceResult<()> {
        self.authorize_http(principal, permission, from_catalog_resource(resource))
            .await
    }
}

#[async_trait]
impl AuthorizationPort for AuthorizationAdapter {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &InsightResourceRef,
    ) -> ServiceResult<()> {
        self.authorize_http(principal, permission, from_insight_resource(resource))
            .await
    }

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<Grants> {
        self.repository
            .authorization_grants(
                tenant_id,
                principal_id,
                organization_id,
                project_id,
                version_id,
            )
            .await
    }
}

#[async_trait]
impl SourcesAuthorizer for AuthorizationAdapter {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &SourcesResourceRef,
    ) -> ServiceResult<()> {
        self.authorize_http(principal, permission, from_sources_resource(resource))
            .await
    }
}

#[async_trait]
pub trait PrincipalIdentityGrantsLookup: Send + Sync {
    async fn principal_identity_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Grants>;
}

pub struct DurablePrincipalResolver {
    lookup: Arc<dyn PrincipalIdentityGrantsLookup>,
}

impl DurablePrincipalResolver {
    pub fn new(lookup: Arc<dyn PrincipalIdentityGrantsLookup>) -> Self {
        Self { lookup }
    }

    pub async fn resolve_principal(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Principal> {
        let (roles, grants) = self
            .lookup
            .principal_identity_grants(tenant_id, principal_id)
            .await?;
        if roles.is_empty() && grants.is_empty() {
            return Err(ServiceError::new(
                "The refresh identity no longer exists.",
                403,
                "REFRESH_IDENTITY_REVOKED",
            ));
        }
        let mut scopes = BTreeSet::new();
        for role in &roles {
            match CatalogRole::parse(role.as_str()) {
                Some(CatalogRole::Viewer) => {
                    scopes.insert(Scope::Read);
                }
                Some(CatalogRole::Editor) => {
                    scopes.insert(Scope::Read);
                    scopes.insert(Scope::Write);
                }
                Some(CatalogRole::Owner) => {
                    scopes.insert(Scope::Read);
                    scopes.insert(Scope::Write);
                    scopes.insert(Scope::Admin);
                }
                None => {}
            }
        }
        if grants.contains(Permission::ManageConnections.as_str())
            || grants.contains(Permission::Author.as_str())
        {
            scopes.insert(Scope::Write);
        }
        let mut audiences = BTreeSet::new();
        audiences.insert(REFRESH_AUDIENCE.to_owned());
        Ok(Principal {
            id: principal_id.to_owned(),
            tenant_id: tenant_id.to_owned(),
            issuer: REFRESH_ISSUER.to_owned(),
            audiences,
            scopes,
            roles: BTreeSet::new(),
            email: None,
            expires_at: Utc::now() + Duration::seconds(PRINCIPAL_TTL_SECONDS),
        })
    }
}

#[async_trait]
impl InsightPrincipalResolver for DurablePrincipalResolver {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal> {
        self.resolve_principal(tenant_id, principal_id).await
    }
}

#[async_trait]
impl SourcesPrincipalResolver for DurablePrincipalResolver {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal> {
        self.resolve_principal(tenant_id, principal_id).await
    }
}
