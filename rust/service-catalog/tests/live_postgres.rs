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
    remove("project", "east").await;
    assert_eq!(members().await, ["west:ana", "west:bo"]);
    remove("organization", &tenant).await;
    assert_eq!(members().await, ["west:bo"]);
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
