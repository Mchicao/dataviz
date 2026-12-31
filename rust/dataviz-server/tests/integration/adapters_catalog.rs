use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_server::adapters::{
    BookmarkServiceAdapter, ConnectorCredentialServiceAdapter, WorkspaceServiceAdapter,
};
use dataviz_service_catalog::{
    BookmarkService as CatalogBookmarkService,
    ConnectorCredentialService as CatalogConnectorCredentialService, CredentialCipher,
    InMemoryBookmarkRepository, InMemoryDurableBindingRecords, InMemoryWorkspaceAuthorizer,
    InMemoryWorkspaceRepository, Role, WorkspaceService as CatalogWorkspaceService,
};
use dataviz_service_core::{Principal, Scope};
use dataviz_service_http::{
    BookmarkService as HttpBookmarkService,
    ConnectorCredentialService as HttpConnectorCredentialService,
    WorkspaceService as HttpWorkspaceService,
};
use serde_json::{Value, json};

fn fixed_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap()
}

fn principal(tenant: &str, id: &str, scopes: &[Scope]) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://issuer.example".to_owned(),
        audiences: BTreeSet::new(),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: fixed_time() + Duration::hours(2),
    }
}

fn key_order(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[tokio::test]
async fn bookmark_adapter_preserves_patch_unset_vs_null_and_exact_json_shape() {
    let repo = Arc::new(InMemoryBookmarkRepository::new());
    repo.register_version("tenant-a", "proj-1", "ver-1");
    repo.grant_version_read("tenant-a", "alice", "ver-1");
    repo.grant_version_read("tenant-a", "bob", "ver-1");
    let svc = Arc::new(
        CatalogBookmarkService::new(Arc::clone(&repo) as _).with_clock(Arc::new(fixed_time)),
    );
    let adapter = BookmarkServiceAdapter::new(svc);
    let alice = principal("tenant-a", "alice", &[Scope::Read, Scope::Write]);
    let bob = principal("tenant-a", "bob", &[Scope::Read]);

    let created = adapter
        .create_bookmark(
            &alice,
            "ver-1",
            json!({
                "name": "Q1 View",
                "description": "Initial summary",
                "visibility": "private",
                "shared_with": [],
                "state": {
                    "target_page_id": "page-1",
                    "slicer_values": {"region": "West"}
                }
            }),
        )
        .await
        .unwrap();

    assert_eq!(
        key_order(&created),
        vec![
            "id",
            "version_id",
            "project_id",
            "owner_principal_id",
            "is_owner",
            "name",
            "description",
            "visibility",
            "shared_with",
            "state",
            "values_withheld",
            "created_at",
            "updated_at"
        ]
    );
    assert_eq!(created["description"], "Initial summary");
    assert_eq!(created["visibility"], "private");
    assert_eq!(created["is_owner"], true);
    assert_eq!(created["values_withheld"], false);
    assert_eq!(created["created_at"], "2026-05-01T12:00:00+00:00");
    let id = created["id"].as_str().unwrap().to_owned();

    let renamed = adapter
        .update_bookmark(&alice, "ver-1", &id, json!({"name": "Q1 Renamed"}))
        .await
        .unwrap();
    assert_eq!(renamed["name"], "Q1 Renamed");
    assert_eq!(renamed["description"], "Initial summary");
    assert_ne!(created["updated_at"], renamed["updated_at"]);
    let stale = adapter
        .share_bookmark(
            &alice,
            "ver-1",
            &id,
            json!({"visibility":"version","expected_updated_at":created["updated_at"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.code, "BOOKMARK_STALE");
    let invalid = adapter
        .update_bookmark(
            &alice,
            "ver-1",
            &id,
            json!({"name":"obsolete","expected_updated_at":null}),
        )
        .await
        .unwrap_err();
    assert_eq!(invalid.status, 400);

    let cleared = adapter
        .update_bookmark(&alice, "ver-1", &id, json!({"description": null}))
        .await
        .unwrap();
    assert_eq!(cleared["name"], "Q1 Renamed");
    assert!(cleared["description"].is_null());

    let null_name = adapter
        .update_bookmark(&alice, "ver-1", &id, json!({"name": null}))
        .await
        .unwrap_err();
    assert_eq!(null_name.status, 400);
    assert_eq!(null_name.code, "INVALID_BOOKMARK_REQUEST");

    let shared = adapter
        .share_bookmark(
            &alice,
            "ver-1",
            &id,
            json!({"visibility": "shared", "shared_with": ["bob"], "expected_updated_at": cleared["updated_at"]}),
        )
        .await
        .unwrap();
    assert_eq!(shared["visibility"], "shared");
    assert_eq!(shared["shared_with"], json!(["bob"]));

    let listed = adapter
        .list_bookmarks(&alice, "ver-1", true, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], id);

    let fetched = adapter.get_bookmark(&alice, "ver-1", &id).await.unwrap();
    assert_eq!(fetched["id"], id);

    repo.set_version_row_security("tenant-a", "ver-1", Some(true));
    let bob_fetched = adapter.get_bookmark(&bob, "ver-1", &id).await.unwrap();
    assert_eq!(bob_fetched["values_withheld"], true);
    assert_eq!(bob_fetched["state"]["target_page_id"], "page-1");
    assert!(!bob_fetched.to_string().contains("West"));
    let bob_listed = adapter
        .list_bookmarks(&bob, "ver-1", true, 50)
        .await
        .unwrap();
    assert_eq!(bob_listed.len(), 1);
    assert_eq!(bob_listed[0]["values_withheld"], true);
    assert!(!bob_listed[0].to_string().contains("West"));

    let alice_fetched = adapter.get_bookmark(&alice, "ver-1", &id).await.unwrap();
    assert_eq!(alice_fetched["values_withheld"], false);
    assert_eq!(alice_fetched["state"]["slicer_values"]["region"], "West");

    adapter.delete_bookmark(&alice, "ver-1", &id).await.unwrap();
    assert!(adapter.get_bookmark(&alice, "ver-1", &id).await.is_err());
}

#[tokio::test]
async fn workspace_adapter_matches_python_json_field_orders() {
    let repo = Arc::new(InMemoryWorkspaceRepository::new());
    repo.add_tenant("tenant-a", "Acme Analytics");
    repo.grant_role("tenant-a", "owner", "organization", "tenant-a", Role::Owner);
    let repo_for_seed = repo.clone();
    let authorizer = Arc::new(InMemoryWorkspaceAuthorizer::new(repo.clone()));
    let service =
        Arc::new(CatalogWorkspaceService::new(repo, authorizer).with_clock(Arc::new(fixed_time)));
    let adapter = WorkspaceServiceAdapter::new(service);
    let owner = principal("tenant-a", "owner", &[Scope::Read, Scope::Write]);

    let workspaces = adapter.list_workspaces(&owner).await.unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(
        key_order(&workspaces[0]),
        vec!["id", "name", "role", "capabilities", "can_create_project"]
    );
    assert_eq!(workspaces[0]["can_create_project"], true);

    let created = adapter
        .create_project(&owner, "tenant-a", "Sales", Some("Revenue"), "idem-1")
        .await
        .unwrap();
    assert_eq!(key_order(&created), vec!["project", "replayed"]);
    assert_eq!(created["replayed"], false);
    assert_eq!(
        key_order(&created["project"]),
        vec![
            "id",
            "name",
            "description",
            "created_at",
            "role",
            "capabilities",
            "published",
            "draft"
        ]
    );

    let page = adapter
        .list_projects(&owner, "tenant-a", 10, None)
        .await
        .unwrap();
    assert_eq!(
        key_order(&page),
        vec!["workspace_id", "items", "next_cursor"]
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 1);

    let members = adapter
        .list_members(&owner, "tenant-a", None, 10, None)
        .await
        .unwrap();
    assert_eq!(
        key_order(&members["items"][0]),
        vec![
            "principal_id",
            "email",
            "role",
            "permissions",
            "granted_at",
            "is_self"
        ]
    );

    repo_for_seed.grant_role(
        "tenant-a",
        "editor-1",
        "organization",
        "tenant-a",
        Role::Viewer,
    );
    let role_change = adapter
        .set_member_role(
            &owner,
            "tenant-a",
            None,
            "editor-1",
            "editor",
            Some("viewer"),
        )
        .await
        .unwrap();
    assert_eq!(role_change["role"], "editor");

    let issued = adapter
        .create_invitation(
            &owner,
            "tenant-a",
            None,
            json!({"role": "viewer", "ttl_hours": 24, "label": "Guest"}),
        )
        .await
        .unwrap();
    assert_eq!(
        key_order(&issued),
        vec!["invitation", "token", "accept_url", "delivery"]
    );
    assert_eq!(
        key_order(&issued["invitation"]),
        vec![
            "id",
            "scope",
            "resource_id",
            "role",
            "label",
            "invitee_principal_id",
            "created_by",
            "created_at",
            "expires_at"
        ]
    );
    let invite_token = issued["token"].as_str().unwrap().to_owned();
    let invite_id = issued["invitation"]["id"].as_str().unwrap().to_owned();

    let invitations = adapter
        .list_invitations(&owner, "tenant-a", None, 10)
        .await
        .unwrap();
    assert_eq!(invitations.len(), 1);

    let guest = principal("tenant-a", "guest-1", &[Scope::Read]);
    let accepted = adapter
        .accept_invitation(&guest, &invite_token)
        .await
        .unwrap();
    assert_eq!(
        key_order(&accepted),
        vec!["workspace_id", "scope", "project_id", "role"]
    );
    assert_eq!(accepted["role"], "viewer");

    let issued_to_revoke = adapter
        .create_invitation(&owner, "tenant-a", None, json!({"role": "viewer"}))
        .await
        .unwrap();
    let revoke_id = issued_to_revoke["invitation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(revoke_id, invite_id);
    adapter
        .revoke_invitation(&owner, "tenant-a", None, &revoke_id)
        .await
        .unwrap();
}

#[tokio::test]
async fn connector_credential_adapter_hides_secret_and_matches_fields() {
    let mut keys = BTreeMap::new();
    keys.insert("primary".to_owned(), vec![7u8; 32]);
    let cipher = CredentialCipher::new(keys, "primary").unwrap();
    let records = Arc::new(InMemoryDurableBindingRecords::new());
    let service = Arc::new(CatalogConnectorCredentialService::new(
        records,
        Some(cipher),
    ));
    let adapter = ConnectorCredentialServiceAdapter::new(service);

    let saved = adapter
        .save(
            "tenant-a",
            "alice",
            "proj-1",
            "jira",
            json!({
                "base_url": "https://jira.example.com",
                "allowed_principals": ["alice"],
                "scope": "issues:read",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "super-secret-token"
            }),
        )
        .await
        .unwrap();

    assert_eq!(
        key_order(&saved),
        vec![
            "tenant_id",
            "project_id",
            "source_id",
            "key_id",
            "created_by",
            "created_at",
            "updated_at",
            "binding_generation"
        ]
    );
    let rendered = saved.to_string();
    assert!(!rendered.contains("super-secret-token"));
    assert!(!rendered.contains("ciphertext"));

    let list = adapter.list("tenant-a", "proj-1").await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["source_id"], "jira");

    let fetched = adapter.get("tenant-a", "proj-1", "jira").await.unwrap();
    assert!(fetched.is_some());
    assert!(adapter.delete("tenant-a", "proj-1", "jira").await.unwrap());
    assert!(
        adapter
            .get("tenant-a", "proj-1", "jira")
            .await
            .unwrap()
            .is_none()
    );
}
