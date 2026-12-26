use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use dataviz_server::adapters::{
    AuthorizationAdapter, DurablePrincipalResolver, PrincipalIdentityGrantsLookup,
};
use dataviz_service_catalog::{ResourceRef as CatalogResourceRef, WorkspaceAuthorizer};
use dataviz_service_core::{Permission, Principal, Scope, ServiceResult};
use dataviz_service_http::{
    Assignment, AuthorizationRepository, AuthorizationService, Grants,
    InMemoryAuthorizationRepository, ResourceScope, Role,
};
use dataviz_service_insight::{AuthorizationPort, ResourceRef as InsightResourceRef};
use dataviz_service_sources::{Authorizer as SourcesAuthorizer, ResourceRef as SourcesResourceRef};

fn principal(tenant: &str, id: &str) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://issuer.example".to_owned(),
        audiences: BTreeSet::new(),
        scopes: [Scope::Read, Scope::Write].into_iter().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc::now() + Duration::hours(1),
    }
}

struct StubGrantsLookup {
    roles: BTreeSet<String>,
    grants: BTreeSet<String>,
}

#[async_trait]
impl PrincipalIdentityGrantsLookup for StubGrantsLookup {
    async fn principal_identity_grants(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
    ) -> ServiceResult<Grants> {
        Ok((self.roles.clone(), self.grants.clone()))
    }
}

#[tokio::test]
async fn authorization_adapter_delegates_across_all_service_traits() {
    let repo = Arc::new(InMemoryAuthorizationRepository::default());
    let repo_trait: Arc<dyn AuthorizationRepository> = repo.clone();
    let service = Arc::new(AuthorizationService::new(repo_trait.clone(), false));
    service
        .grant(
            &Assignment {
                principal_id: "alice".to_owned(),
                tenant_id: "tenant-a".to_owned(),
                scope: ResourceScope::Project,
                resource_id: "proj-1".to_owned(),
                issuer: None,
            },
            Role::Editor,
        )
        .await
        .unwrap();

    let adapter = AuthorizationAdapter::new(service, repo_trait);
    let alice = principal("tenant-a", "alice");
    let bob = principal("tenant-a", "bob");

    let catalog_res = CatalogResourceRef::new("tenant-a", "tenant-a", Some("proj-1".to_owned()));
    assert!(
        WorkspaceAuthorizer::authorize(&adapter, &alice, Permission::Author, &catalog_res)
            .await
            .is_ok()
    );
    assert!(
        WorkspaceAuthorizer::authorize(&adapter, &bob, Permission::Author, &catalog_res)
            .await
            .is_err()
    );

    let insight_res = InsightResourceRef::project("tenant-a", "proj-1");
    assert!(
        AuthorizationPort::authorize(&adapter, &alice, Permission::Read, &insight_res)
            .await
            .is_ok()
    );
    assert!(
        AuthorizationPort::authorize(&adapter, &alice, Permission::Manage, &insight_res)
            .await
            .is_err()
    );
    let (roles, perms) = AuthorizationPort::authorization_grants(
        &adapter,
        "tenant-a",
        "alice",
        "tenant-a",
        Some("proj-1"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(roles, BTreeSet::from(["editor".to_owned()]));
    assert!(perms.is_empty());

    let sources_res = SourcesResourceRef::project("tenant-a", "proj-1");
    assert!(
        SourcesAuthorizer::authorize(&adapter, &alice, Permission::Write, &sources_res)
            .await
            .is_ok()
    );
    assert!(
        SourcesAuthorizer::authorize(&adapter, &bob, Permission::Read, &sources_res)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn durable_principal_resolver_matches_python_role_scopes_and_revocation() {
    let cases = [
        (vec!["viewer"], vec![], BTreeSet::from([Scope::Read])),
        (
            vec!["editor"],
            vec![],
            BTreeSet::from([Scope::Read, Scope::Write]),
        ),
        (
            vec!["owner"],
            vec![],
            BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]),
        ),
        (
            vec!["viewer"],
            vec!["manage_connections"],
            BTreeSet::from([Scope::Read, Scope::Write]),
        ),
        (vec![], vec!["author"], BTreeSet::from([Scope::Write])),
    ];

    for (roles, grants, expected_scopes) in cases {
        let lookup = Arc::new(StubGrantsLookup {
            roles: roles.into_iter().map(str::to_owned).collect(),
            grants: grants.into_iter().map(str::to_owned).collect(),
        });
        let resolver = DurablePrincipalResolver::new(lookup);
        let resolved = resolver
            .resolve_principal("tenant-a", "alice")
            .await
            .unwrap();
        assert_eq!(resolved.id, "alice");
        assert_eq!(resolved.tenant_id, "tenant-a");
        assert_eq!(resolved.issuer, "dataviz://worker/refresh");
        assert_eq!(
            resolved.audiences,
            BTreeSet::from(["dataviz-worker".to_owned()])
        );
        assert_eq!(resolved.scopes, expected_scopes);
        assert!(resolved.email.is_none());
        assert!(!resolved.is_expired(Utc::now()));
    }

    let empty = Arc::new(StubGrantsLookup {
        roles: BTreeSet::new(),
        grants: BTreeSet::new(),
    });
    let resolver = DurablePrincipalResolver::new(empty);
    let err = resolver
        .resolve_principal("tenant-a", "revoked")
        .await
        .unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "REFRESH_IDENTITY_REVOKED");
}
