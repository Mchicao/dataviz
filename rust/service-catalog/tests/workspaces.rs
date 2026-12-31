use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};

use dataviz_service_catalog::{
    CreateInvitationRequest, DeliveryOutcome, InMemoryWorkspaceAuthorizer,
    InMemoryWorkspaceRepository, InvitationDelivery, InvitationView, MembershipScope, Role,
    WorkspaceRepository, WorkspaceService, blank_project_triple, check_owner_transition,
    workspace_lock_key,
};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap()
}

fn principal(id: &str, tenant_id: &str, scopes: &[Scope]) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant_id.to_owned(),
        issuer: "https://idp.test".to_owned(),
        audiences: BTreeSet::from(["dataviz".to_owned()]),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: fixed_now() + Duration::days(1),
    }
}

struct FailingDelivery;

#[async_trait]
impl InvitationDelivery for FailingDelivery {
    async fn deliver(
        &self,
        _invitation: &InvitationView,
        _accept_url: Option<&str>,
    ) -> ServiceResult<DeliveryOutcome> {
        Err(ServiceError::internal("smtp unavailable"))
    }
}

fn setup() -> (Arc<InMemoryWorkspaceRepository>, WorkspaceService) {
    let repo = Arc::new(InMemoryWorkspaceRepository::new());
    repo.add_tenant("tenant_a", "Acme Analytics");
    repo.add_tenant("tenant_b", "Other Co");
    repo.add_project("tenant_a", "p1", "Revenue", fixed_now());
    repo.add_version("tenant_a", "p1", "ver_p1_1", 1, fixed_now());
    repo.grant_role("tenant_a", "owner", "organization", "tenant_a", Role::Owner);
    repo.grant_role("tenant_a", "vera", "organization", "tenant_a", Role::Viewer);
    repo.grant_role(
        "tenant_b",
        "owner_b",
        "organization",
        "tenant_b",
        Role::Owner,
    );
    let auth = Arc::new(InMemoryWorkspaceAuthorizer::new(Arc::clone(&repo)));
    let service = WorkspaceService::new(Arc::clone(&repo) as _, auth)
        .with_clock(Arc::new(fixed_now))
        .with_accept_url_base(Some("https://app.example/".to_owned()))
        .unwrap();
    (repo, service)
}

#[test]
fn advisory_lock_key_matches_python_vector() {
    assert_eq!(workspace_lock_key("tenant_a"), -3129752006427803853);
}

#[test]
fn blank_project_triple_matches_python_checksum() {
    let (semantic, presentation, interaction, checksum) =
        blank_project_triple("prj_test", "Demo Project").unwrap();
    assert_eq!(semantic["schema_version"], "2.0.0");
    assert_eq!(semantic["name"], "Demo Project");
    assert_eq!(presentation["schema_version"], "1.0.0");
    assert_eq!(presentation["doc_id"], "prj_test");
    assert_eq!(interaction["schema_version"], "1.1.0");
    assert_eq!(interaction["doc_id"], "prj_test");
    assert_eq!(
        checksum,
        "2d491c2e53026fd12ad6afe26bf037f060b9130b65bffe749b811a30c8892ef5"
    );
}

#[test]
fn owner_transition_protects_last_owner() {
    let err = check_owner_transition(1, Some("owner"), Some("editor")).unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (409, "LAST_OWNER"));
    let err = check_owner_transition(1, Some("owner"), None).unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (409, "LAST_OWNER"));
    assert!(check_owner_transition(2, Some("owner"), Some("editor")).is_ok());
    assert!(check_owner_transition(1, Some("owner"), Some("owner")).is_ok());
    assert!(check_owner_transition(1, Some("editor"), None).is_ok());
}

#[test]
fn accept_url_base_rejects_fragments_and_insecure_origins() {
    let repo = Arc::new(InMemoryWorkspaceRepository::new());
    let auth = Arc::new(InMemoryWorkspaceAuthorizer::new(Arc::clone(&repo)));
    assert!(
        WorkspaceService::new(Arc::clone(&repo) as _, Arc::clone(&auth) as _)
            .with_accept_url_base(Some("http://remote.example/".to_owned()))
            .is_err()
    );
    assert!(
        WorkspaceService::new(Arc::clone(&repo) as _, Arc::clone(&auth) as _)
            .with_accept_url_base(Some("https://app.example/#frag".to_owned()))
            .is_err()
    );
    assert!(
        WorkspaceService::new(Arc::clone(&repo) as _, Arc::clone(&auth) as _)
            .with_accept_url_base(Some("http://localhost:5173/".to_owned()))
            .is_ok()
    );
}

#[tokio::test]
async fn create_project_idempotency_conflict_and_draft_visibility() {
    let (_repo, service) = setup();
    let owner = principal("owner", "tenant_a", &[Scope::Read, Scope::Write]);
    let vera = principal("vera", "tenant_a", &[Scope::Read]);
    let foreign = principal("owner_b", "tenant_b", &[Scope::Read, Scope::Write]);

    let created = service
        .create_project(&owner, "tenant_a", "Pipeline", Some("Ops"), "k1")
        .await
        .unwrap();
    assert!(!created.replayed);
    assert_eq!(created.project.id, "prj_625a07a4669b8e28baebb05e7fb20d02");
    assert!(created.project.capabilities.manage);
    assert_eq!(created.project.draft.as_ref().unwrap().version_number, 1);

    let replayed = service
        .create_project(&owner, "tenant_a", "Pipeline", Some("Ops"), "k1")
        .await
        .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.project.id, created.project.id);

    let conflict = service
        .create_project(&owner, "tenant_a", "Different", Some("Ops"), "k1")
        .await
        .unwrap_err();
    assert_eq!(
        (conflict.status, conflict.code.as_str()),
        (409, "PROJECT_IDEMPOTENCY_CONFLICT")
    );

    let vera_projects = service
        .list_projects(&vera, "tenant_a", 50, None)
        .await
        .unwrap();
    assert!(vera_projects.items.is_empty());

    let err = service
        .list_projects(&foreign, "tenant_a", 50, None)
        .await
        .unwrap_err();
    assert_eq!(
        (err.status, err.code.as_str()),
        (404, "WORKSPACE_NOT_FOUND")
    );
}

#[tokio::test]
async fn members_show_the_verified_email_until_they_lose_every_grant() {
    let (repo, service) = setup();
    let owner = principal("owner", "tenant_a", &[Scope::Read, Scope::Write]);
    let mut vera = principal("vera", "tenant_a", &[Scope::Read]);
    let shown = async || {
        let page = service
            .list_members(&owner, "tenant_a", None, 10, None)
            .await
            .unwrap();
        page.items
            .into_iter()
            .find(|member| member.principal_id == "vera")
            .unwrap()
            .email
    };
    service.list_workspaces(&vera).await.unwrap();
    assert_eq!(shown().await, None);
    for email in ["vera@old.example", "vera@new.example"] {
        vera.email = Some(email.to_owned());
        service.list_workspaces(&vera).await.unwrap();
        assert_eq!(shown().await.as_deref(), Some(email));
    }
    for unusable in [String::new(), "a\nb".to_owned(), "x".repeat(255)] {
        vera.email = Some(unusable);
        assert_eq!(service.list_workspaces(&vera).await.unwrap().len(), 1);
        assert_eq!(shown().await.as_deref(), Some("vera@new.example"));
    }
    let mut stranger = principal("stranger", "tenant_a", &[Scope::Read]);
    stranger.email = Some("stranger@x.example".to_owned());
    assert!(service.list_workspaces(&stranger).await.unwrap().is_empty());
    for (id, email) in [("stranger", None), ("vera", Some("vera@new.example"))] {
        let overview = repo.workspace_overview("tenant_a", id).await.unwrap();
        assert_eq!(overview.unwrap().email.as_deref(), email);
    }
    service
        .remove_member(&owner, "tenant_a", None, "vera", Some("viewer"))
        .await
        .unwrap();
    let left = repo.workspace_overview("tenant_a", "vera").await.unwrap();
    assert_eq!(left.unwrap().email, None);
}

#[tokio::test]
async fn member_management_cursor_cas_and_last_owner() {
    let (repo, service) = setup();
    let owner = principal("owner", "tenant_a", &[Scope::Read, Scope::Write]);
    let vera = principal("vera", "tenant_a", &[Scope::Read]);
    repo.grant_role(
        "tenant_a",
        "reader",
        "organization",
        "tenant_a",
        Role::Owner,
    );

    let page1 = service
        .list_members(&owner, "tenant_a", None, 2, None)
        .await
        .unwrap();
    let ids1: Vec<&str> = page1
        .items
        .iter()
        .map(|m| m.principal_id.as_str())
        .collect();
    assert_eq!(ids1, vec!["owner", "reader"]);
    assert!(page1.next_cursor.is_some());

    let page2 = service
        .list_members(&owner, "tenant_a", None, 2, page1.next_cursor.as_deref())
        .await
        .unwrap();
    let ids2: Vec<&str> = page2
        .items
        .iter()
        .map(|m| m.principal_id.as_str())
        .collect();
    assert_eq!(ids2, vec!["vera"]);
    assert!(page2.next_cursor.is_none());

    let stale = service
        .set_member_role(&owner, "tenant_a", None, "vera", "editor", Some("owner"))
        .await
        .unwrap_err();
    assert_eq!(
        (stale.status, stale.code.as_str()),
        (409, "MEMBERSHIP_CONFLICT")
    );

    let changed = service
        .set_member_role(&owner, "tenant_a", None, "vera", "editor", Some("viewer"))
        .await
        .unwrap();
    assert_eq!(changed.previous_role.as_deref(), Some("viewer"));
    assert_eq!(changed.role.as_deref(), Some("editor"));

    let removed = service
        .remove_member(&owner, "tenant_a", None, "vera", Some("editor"))
        .await
        .unwrap();
    assert!(!removed.retains_workspace_access);
    assert!(service.list_workspaces(&vera).await.unwrap().is_empty());

    service
        .remove_member(&owner, "tenant_a", None, "reader", Some("owner"))
        .await
        .unwrap();
    let last = service
        .remove_member(&owner, "tenant_a", None, "owner", Some("owner"))
        .await
        .unwrap_err();
    assert_eq!((last.status, last.code.as_str()), (409, "LAST_OWNER"));
}

#[tokio::test]
async fn invitations_hash_expire_upgrade_revoke_and_handle_delivery_errors() {
    let (repo, service) = setup();
    let owner = principal("owner", "tenant_a", &[Scope::Read, Scope::Write]);
    let carol = principal("carol", "tenant_a", &[Scope::Read, Scope::Write]);

    let issued = service
        .create_invitation(
            &owner,
            "tenant_a",
            Some("p1"),
            CreateInvitationRequest {
                role: "editor".to_owned(),
                ttl_hours: 24,
                invitee_principal_id: None,
                label: Some(" Contractor ".to_owned()),
            },
        )
        .await
        .unwrap();
    assert_eq!(issued.delivery.status, "not_configured");
    assert_eq!(
        issued.accept_url.as_deref(),
        Some(format!("https://app.example/#invite={}", issued.token).as_str())
    );
    assert_eq!(issued.invitation.label.as_deref(), Some("Contractor"));
    assert_eq!(issued.invitation.scope, MembershipScope::Project);

    let accepted = service
        .accept_invitation(&carol, &issued.token)
        .await
        .unwrap();
    assert_eq!(accepted.workspace_id, "tenant_a");
    assert_eq!(accepted.project_id.as_deref(), Some("p1"));
    assert_eq!(accepted.role, "editor");

    let replay = service
        .accept_invitation(&carol, &issued.token)
        .await
        .unwrap_err();
    assert_eq!(
        (replay.status, replay.code.as_str()),
        (410, "INVITATION_USED")
    );

    let lower = service
        .create_invitation(
            &owner,
            "tenant_a",
            Some("p1"),
            CreateInvitationRequest {
                role: "viewer".to_owned(),
                ttl_hours: 24,
                invitee_principal_id: Some("carol".to_owned()),
                label: None,
            },
        )
        .await
        .unwrap();
    let wrong_user = service
        .accept_invitation(&principal("dave", "tenant_a", &[Scope::Read]), &lower.token)
        .await
        .unwrap_err();
    assert_eq!(
        (wrong_user.status, wrong_user.code.as_str()),
        (404, "INVITATION_INVALID")
    );
    let kept_role = service
        .accept_invitation(&carol, &lower.token)
        .await
        .unwrap();
    assert_eq!(kept_role.role, "editor");

    let expiring = service
        .create_invitation(
            &owner,
            "tenant_a",
            None,
            CreateInvitationRequest {
                role: "viewer".to_owned(),
                ttl_hours: 1,
                invitee_principal_id: None,
                label: None,
            },
        )
        .await
        .unwrap();
    repo.expire_invitation("tenant_a", &expiring.invitation.id, fixed_now());
    let expired = service
        .accept_invitation(&carol, &expiring.token)
        .await
        .unwrap_err();
    assert_eq!(
        (expired.status, expired.code.as_str()),
        (410, "INVITATION_EXPIRED")
    );

    let revocable = service
        .create_invitation(
            &owner,
            "tenant_a",
            None,
            CreateInvitationRequest {
                role: "viewer".to_owned(),
                ttl_hours: 24,
                invitee_principal_id: None,
                label: None,
            },
        )
        .await
        .unwrap();
    service
        .revoke_invitation(&owner, "tenant_a", None, &revocable.invitation.id)
        .await
        .unwrap();
    let used = service
        .accept_invitation(&carol, &revocable.token)
        .await
        .unwrap_err();
    assert_eq!((used.status, used.code.as_str()), (410, "INVITATION_USED"));

    let auth = Arc::new(InMemoryWorkspaceAuthorizer::new(Arc::clone(&repo)));
    let failing_service = WorkspaceService::new(Arc::clone(&repo) as _, auth)
        .with_clock(Arc::new(fixed_now))
        .with_delivery(Arc::new(FailingDelivery));
    repo.grant_permission(
        "tenant_a",
        "owner",
        "organization",
        "tenant_a",
        Permission::Manage,
    );
    let fallback = failing_service
        .create_invitation(
            &owner,
            "tenant_a",
            None,
            CreateInvitationRequest {
                role: "viewer".to_owned(),
                ttl_hours: 24,
                invitee_principal_id: None,
                label: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(fallback.delivery.status, "failed");
}
