use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use serde_json::json;

use dataviz_service_catalog::{
    BookmarkCreateRequest, BookmarkService, BookmarkVisibility, ConnectorCredentialSecret,
    ConnectorCredentialService, CredentialCipher, DEFAULT_KEY_ID, PostgresBookmarkRepository,
    PostgresConnectorCredentialStore, PostgresWorkspaceRepository, WorkspaceRepository,
    workspaces::RemoveMemberParams,
};
use dataviz_service_core::Database;
use uuid::Uuid;

fn test_db() -> Database {
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").expect("DATAVIZ_TEST_DATABASE_URL");
    Database::new(&dsn, 4).expect("valid database config")
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn workspace_postgres_smoke() {
    let db = test_db();
    let repo = PostgresWorkspaceRepository::new(db.clone());
    let overview = dataviz_service_catalog::WorkspaceRepository::workspace_overview(
        &repo,
        "missing-tenant",
        "owner",
    )
    .await
    .unwrap();
    assert!(overview.is_none());
    db.close();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn removing_a_member_takes_their_data_roles_with_them() {
    let db = test_db();
    let repository = PostgresWorkspaceRepository::new(db.clone());
    let tenant = format!("members-{}", Uuid::new_v4().simple());
    let setup = db.transaction(&tenant).await.unwrap();
    setup
        .batch_execute(&format!(
            "INSERT INTO tenants(id, name) VALUES ('{tenant}', 'Members');
             INSERT INTO projects(tenant_id, id, name)
                 VALUES ('{tenant}', 'east', 'East'), ('{tenant}', 'west', 'West');
             INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                 VALUES ('{tenant}', 'owner', 'organization', '{tenant}', 'owner'),
                        ('{tenant}', 'ana', 'organization', '{tenant}', 'viewer'),
                        ('{tenant}', 'ana', 'project', 'east', 'viewer');
             INSERT INTO data_role_members(tenant_id, project_id, role_name, principal_id, created_by)
                 VALUES ('{tenant}', 'east', 'Sales', 'ana', 'owner'),
                        ('{tenant}', 'west', 'Sales', 'ana', 'owner'),
                        ('{tenant}', 'west', 'Sales', 'bo', 'owner');"
        ))
        .await
        .unwrap();
    setup.commit().await.unwrap();
    let members = async || {
        let reading = db.transaction(&tenant).await.unwrap();
        let rows = reading
            .query(
                "SELECT project_id || ':' || principal_id FROM data_role_members ORDER BY 1",
                &[],
            )
            .await
            .unwrap();
        let members: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
        reading.rollback().await.unwrap();
        members
    };
    let remove = async |scope: &str, resource_id: &str| {
        repository
            .workspace_remove_member(
                &tenant,
                RemoveMemberParams {
                    scope: scope.to_owned(),
                    resource_id: resource_id.to_owned(),
                    principal_id: "ana".to_owned(),
                    expected_role: Some("viewer".to_owned()),
                    actor_id: "owner".to_owned(),
                    now: Utc::now(),
                },
            )
            .await
            .unwrap()
    };
    let email = async || {
        let listed = repository
            .workspace_list_members(&tenant, "organization", &tenant, 10, None)
            .await
            .unwrap();
        let overview = repository.workspace_overview(&tenant, "ana").await.unwrap();
        (
            listed.into_iter().find_map(|row| row.email),
            overview.unwrap().email,
        )
    };
    assert_eq!(email().await, (None, None));
    for address in ["ana@old.example", "ana@new.example"] {
        repository
            .workspace_record_email(&tenant, "ana", address)
            .await
            .unwrap();
        let known = Some(address.to_owned());
        assert_eq!(email().await, (known.clone(), known));
    }
    remove("project", "east").await;
    assert_eq!(members().await, ["west:ana", "west:bo"]);
    assert_eq!(email().await.1.as_deref(), Some("ana@new.example"));
    remove("organization", &tenant).await;
    assert_eq!(members().await, ["west:bo"]);
    repository
        .workspace_record_email(&tenant, "ana", "late@example.com")
        .await
        .unwrap();
    assert_eq!(email().await, (None, None));
    let tx = db.transaction(&tenant).await.unwrap();
    tx.execute("INSERT INTO workspace_invitations(tenant_id,id,scope,resource_id,role,token_sha256,created_by,created_at,expires_at)
                VALUES ($1,'inv_00000000000000000000000000000000','organization',$1,'viewer',repeat('a',64),'owner',now()-interval '2 hours',now()-interval '1 hour')",
               &[&tenant]).await.unwrap();
    tx.commit().await.unwrap();
    let error = repository
        .workspace_accept_invitation(
            &tenant,
            &"a".repeat(64),
            "ana",
            Utc::now() - chrono::TimeDelta::minutes(90),
        )
        .await
        .unwrap_err();
    assert!(error.code.contains("EXPIRED"));
    db.close();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn bookmark_postgres_smoke() {
    let db = test_db();
    let repo = Arc::new(PostgresBookmarkRepository::new(db.clone()));
    let service = BookmarkService::new(repo);
    let err = service
        .create_bookmark(
            &dataviz_service_core::Principal {
                id: "alice".to_owned(),
                tenant_id: "missing-tenant".to_owned(),
                issuer: "https://idp.test".to_owned(),
                audiences: Default::default(),
                scopes: std::collections::BTreeSet::from([dataviz_service_core::Scope::Read]),
                roles: Default::default(),
                email: None,
                expires_at: Utc::now() + chrono::Duration::hours(1),
            },
            "missing-version",
            BookmarkCreateRequest {
                name: "Smoke".to_owned(),
                state: match json!({"target_page_id": "Overview"}) {
                    serde_json::Value::Object(map) => map,
                    _ => unreachable!(),
                },
                description: None,
                visibility: BookmarkVisibility::Private,
                shared_with: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.status, 403);
    db.close();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn bookmarks_are_shared_only_with_people_who_can_open_the_version() {
    let db = test_db();
    let service = BookmarkService::new(Arc::new(PostgresBookmarkRepository::new(db.clone())));
    let tenant = format!("sharing-{}", Uuid::new_v4().simple());
    let other = format!("{tenant}-other");
    let version = format!("{tenant}-v1");
    let checksum = "a".repeat(64);
    let setup = db.transaction(&tenant).await.unwrap();
    setup
        .batch_execute(&format!(
            "INSERT INTO tenants(id, name) VALUES ('{tenant}', 'Sharing');
             INSERT INTO projects(tenant_id, id, name) VALUES ('{tenant}', 'p', 'P');
             INSERT INTO versions(tenant_id, project_id, id, version_number, checksum)
                 VALUES ('{tenant}', 'p', '{version}', 1, '{checksum}');
             INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                 VALUES ('{tenant}', 'author', 'project', 'p', 'editor'),
                        ('{tenant}', 'editor', 'organization', '{tenant}', 'editor'),
                        ('{tenant}', 'viewer', 'project', 'p', 'viewer'),
                        ('{tenant}', 'invited', 'version', '{version}', 'viewer');"
        ))
        .await
        .unwrap();
    setup.commit().await.unwrap();
    let setup = db.transaction(&other).await.unwrap();
    setup
        .batch_execute(&format!(
            "INSERT INTO tenants(id, name) VALUES ('{other}', 'Other');
             INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                 VALUES ('{other}', 'outsider', 'organization', '{other}', 'owner');"
        ))
        .await
        .unwrap();
    setup.commit().await.unwrap();
    let author = dataviz_service_core::Principal {
        id: "author".to_owned(),
        tenant_id: tenant.clone(),
        issuer: "https://idp.test".to_owned(),
        audiences: Default::default(),
        scopes: std::collections::BTreeSet::from([dataviz_service_core::Scope::Read]),
        roles: Default::default(),
        email: None,
        expires_at: Utc::now() + chrono::Duration::hours(1),
    };
    let bookmark = service
        .create_bookmark(
            &author,
            &version,
            BookmarkCreateRequest {
                name: "Draft view".to_owned(),
                state: json!({"target_page_id": "Overview"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                description: None,
                visibility: BookmarkVisibility::Shared,
                shared_with: vec!["editor".to_owned(), "invited".to_owned()],
            },
        )
        .await
        .unwrap();
    let share = async |recipients: &[&str]| {
        service
            .share_bookmark(
                &author,
                &version,
                &bookmark.id,
                BookmarkVisibility::Shared,
                recipients.iter().map(|id| (*id).to_owned()).collect(),
            )
            .await
            .map(|_| ())
            .map_err(|error| error.status)
    };
    assert_eq!(share(&["viewer"]).await, Err(400));
    assert_eq!(share(&["editor", "viewer"]).await, Err(400));
    assert_eq!(share(&["outsider"]).await, Err(400));
    let publish = db.transaction(&tenant).await.unwrap();
    publish
        .batch_execute(&format!(
            "INSERT INTO publication_candidates(id, tenant_id, organization_id, project_id,
                     target_version, kind, target_checksum, diff_sha256, requested_by)
                 VALUES ('c', '{tenant}', '{tenant}', 'p', 1, 'publish', '{checksum}', '{checksum}', 'author');
             INSERT INTO publication_approvals(id, candidate_id, tenant_id, organization_id, project_id,
                     target_version, kind, target_checksum, diff_sha256, approved_by)
                 VALUES ('a', 'c', '{tenant}', '{tenant}', 'p', 1, 'publish', '{checksum}', '{checksum}', 'editor');
             INSERT INTO publication_records(id, candidate_id, approval_id, tenant_id, organization_id, project_id,
                     target_version, kind, target_checksum, diff_sha256, approved_by, approved_at, published_by)
                 VALUES ('r', 'c', 'a', '{tenant}', '{tenant}', 'p', 1, 'publish', '{checksum}', '{checksum}',
                         'editor', now(), 'editor');"
        ))
        .await
        .unwrap();
    publish.commit().await.unwrap();
    assert_eq!(share(&["viewer", "editor", "invited"]).await, Ok(()));
    assert_eq!(share(&["outsider"]).await, Err(400));
    db.close();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn bookmarks_withhold_data_values_from_non_owners_when_version_has_row_security() {
    let db = test_db();
    let service = BookmarkService::new(Arc::new(PostgresBookmarkRepository::new(db.clone())));
    let tenant = format!("rls-bm-{}", Uuid::new_v4().simple());
    let v_rls = format!("{tenant}-v-rls");
    let v_open = format!("{tenant}-v-open");
    let v_null = format!("{tenant}-v-null");
    let checksum = "b".repeat(64);
    let rls_model = json!({
        "schema_version": "2.0.0",
        "name": "Secured",
        "entities": [],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": [{"entity": "Orders", "roles": ["west"], "expression": {"kind": "literal", "value": true}}]
    })
    .to_string();
    let open_model = json!({
        "schema_version": "2.0.0",
        "name": "Open",
        "entities": [],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": []
    })
    .to_string();
    let presentation_ir = json!({"pages": [{"page_id": "Overview", "visuals": []}]}).to_string();
    let interaction_ir = json!({"pages": []}).to_string();
    let setup = db.transaction(&tenant).await.unwrap();
    setup
        .batch_execute(&format!(
            "INSERT INTO tenants(id, name) VALUES ('{tenant}', 'RLS Bookmarks');
             INSERT INTO projects(tenant_id, id, name) VALUES ('{tenant}', 'p', 'P');
             INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, semantic_model, presentation_ir, interaction_ir)
                 VALUES ('{tenant}', 'p', '{v_rls}', 1, '{checksum}', '{rls_model}'::jsonb, '{presentation_ir}'::jsonb, '{interaction_ir}'::jsonb),
                        ('{tenant}', 'p', '{v_open}', 2, '{checksum}', '{open_model}'::jsonb, '{presentation_ir}'::jsonb, '{interaction_ir}'::jsonb),
                        ('{tenant}', 'p', '{v_null}', 3, '{checksum}', NULL, NULL, NULL);
             INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role)
                 VALUES ('{tenant}', 'owner', 'project', 'p', 'editor'),
                        ('{tenant}', 'reader', 'project', 'p', 'editor');"
        ))
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let make_principal = |id: &str| dataviz_service_core::Principal {
        id: id.to_owned(),
        tenant_id: tenant.clone(),
        issuer: "https://idp.test".to_owned(),
        audiences: Default::default(),
        scopes: std::collections::BTreeSet::from([dataviz_service_core::Scope::Read]),
        roles: Default::default(),
        email: None,
        expires_at: Utc::now() + chrono::Duration::hours(1),
    };
    let owner = make_principal("owner");
    let reader = make_principal("reader");
    let state = json!({
        "schema_version": "1.1.0",
        "target_page_id": "Overview",
        "active_filters": {
            "region": {"filter_id": "region", "target_field": "Region", "operator": "equals", "values": ["SecretWest"]}
        },
        "active_selections": {
            "marks": {"selection_id": "sel_1", "source_visual_id": "marks", "target_field": "State", "selected_values": ["SecretCalifornia"]}
        },
        "parameter_states": {"top_n": "SecretParam"},
        "slicer_values": {"region": "SecretSlicer"},
        "navigator_selections": {"org": "SecretOrg"},
        "navigator_mark_selections": {"tbl": {"fieldRef": "field:Emp", "value": "SecretEmp"}},
        "analysis": {"qa": {"question": "SecretQuestion"}}
    })
    .as_object()
    .cloned()
    .unwrap();

    let created_rls = service
        .create_bookmark(
            &owner,
            &v_rls,
            BookmarkCreateRequest {
                name: "RLS view".to_owned(),
                state: state.clone(),
                description: None,
                visibility: BookmarkVisibility::Version,
                shared_with: vec![],
            },
        )
        .await
        .unwrap();
    let patch_unknown = db.transaction(&tenant).await.unwrap();
    patch_unknown
        .execute(
            "UPDATE version_bookmarks SET state = state || '{\"future_key\":{\"nested\":\"SecretFuture\"}}'::jsonb WHERE tenant_id = $1::text AND id = $2::text",
            &[&tenant, &created_rls.id],
        )
        .await
        .unwrap();
    patch_unknown.commit().await.unwrap();

    let created_open = service
        .create_bookmark(
            &owner,
            &v_open,
            BookmarkCreateRequest {
                name: "Open view".to_owned(),
                state: state.clone(),
                description: None,
                visibility: BookmarkVisibility::Version,
                shared_with: vec![],
            },
        )
        .await
        .unwrap();
    let created_null = service
        .create_bookmark(
            &owner,
            &v_null,
            BookmarkCreateRequest {
                name: "Unknown RLS view".to_owned(),
                state,
                description: None,
                visibility: BookmarkVisibility::Version,
                shared_with: vec![],
            },
        )
        .await
        .unwrap();

    let secrets = [
        "SecretWest",
        "SecretCalifornia",
        "SecretParam",
        "SecretSlicer",
        "SecretOrg",
        "SecretEmp",
        "SecretQuestion",
        "SecretFuture",
        "future_key",
    ];
    let reader_rls_get = service
        .get_bookmark(&reader, &v_rls, &created_rls.id)
        .await
        .unwrap();
    let reader_rls_list = service
        .list_bookmarks(&reader, &v_rls, true, 100)
        .await
        .unwrap();
    assert_eq!(reader_rls_list.len(), 1);
    for view in [&reader_rls_get, &reader_rls_list[0]] {
        assert!(view.values_withheld);
        assert_eq!(view.state.len(), 2);
        assert_eq!(view.state["schema_version"], "1.1.0");
        assert_eq!(view.state["target_page_id"], "Overview");
        let serialized = serde_json::to_string(view).unwrap();
        for secret in secrets {
            assert!(!serialized.contains(secret), "leaked {secret}");
        }
    }

    let owner_rls_get = service
        .get_bookmark(&owner, &v_rls, &created_rls.id)
        .await
        .unwrap();
    assert!(!owner_rls_get.values_withheld);
    assert_eq!(
        owner_rls_get.state["slicer_values"]["region"],
        "SecretSlicer"
    );
    assert_eq!(owner_rls_get.state["future_key"]["nested"], "SecretFuture");

    let reader_open_get = service
        .get_bookmark(&reader, &v_open, &created_open.id)
        .await
        .unwrap();
    assert!(!reader_open_get.values_withheld);
    assert_eq!(
        reader_open_get.state["slicer_values"]["region"],
        "SecretSlicer"
    );

    let reader_null_get = service
        .get_bookmark(&reader, &v_null, &created_null.id)
        .await
        .unwrap();
    assert!(reader_null_get.values_withheld);
    assert!(
        !serde_json::to_string(&reader_null_get)
            .unwrap()
            .contains("SecretWest")
    );
    let owner_null_get = service
        .get_bookmark(&owner, &v_null, &created_null.id)
        .await
        .unwrap();
    assert!(!owner_null_get.values_withheld);
    assert_eq!(
        owner_null_get.state["slicer_values"]["region"],
        "SecretSlicer"
    );
    db.close();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn credential_postgres_smoke() {
    let db = test_db();
    let store = Arc::new(PostgresConnectorCredentialStore::new(db.clone()));
    let mut keys = BTreeMap::new();
    keys.insert(DEFAULT_KEY_ID.to_owned(), vec![1u8; 32]);
    let cipher = CredentialCipher::new(keys, DEFAULT_KEY_ID).unwrap();
    let service = ConnectorCredentialService::new(store, Some(cipher));
    let secret = ConnectorCredentialSecret::validate(&json!({
        "base_url": "https://source.example",
        "allowed_principals": ["alice"],
        "scope": "OPS",
        "ttl_seconds": 300,
        "auth_kind": "token_ref",
        "token": "synthetic-token",
    }))
    .unwrap();
    let err = service
        .save(
            "missing-tenant",
            "alice",
            "missing-project",
            "jira-a",
            &secret,
        )
        .await
        .unwrap_err();
    assert_eq!(err.status, 404);
    db.close();
}
