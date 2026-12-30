use super::*;
use dataviz_service_catalog::workspaces::{PostgresWorkspaceRepository, WorkspaceRepository};
use dataviz_service_http::{JwtVerifier, TokenVerifier};
use serde_json::json;

const ISSUER: &str = "https://example.invalid/oidc";

fn request() -> Request {
    parse(&[
        "--tenant-id",
        "org",
        "--name",
        "Name",
        "--owner-subject",
        "first-owner",
    ])
    .unwrap()
}

#[test]
fn operator_accepts_only_bounded_public_inputs() {
    let args = [
        "provision-tenant",
        "--tenant-id",
        "org_1-A",
        "--name",
        "Tést",
        "--owner-subject",
        "user_42",
        "--dry-run",
    ];
    assert!(matches!(
        crate::parse(&args),
        Ok(crate::Command::Provision(Request { dry_run: true, .. }))
    ));
    for id in [
        "",
        " ",
        "*",
        "a,b",
        "../id",
        "a\n",
        "x.y",
        "--dry-run",
        "name@example.org",
        "issuer#subject",
        "é",
        &"a".repeat(129),
    ] {
        assert!(
            parse(&[
                "--tenant-id",
                id,
                "--name",
                "A",
                "--owner-subject",
                "subject"
            ])
            .is_err()
        );
        assert!(parse(&["--tenant-id", "org", "--name", "A", "--owner-subject", id]).is_err());
    }
    for name in ["", " A", "a\nb", "a\0b", &"á".repeat(101)] {
        assert!(
            parse(&[
                "--tenant-id",
                "a",
                "--name",
                name,
                "--owner-subject",
                "owner"
            ])
            .is_err()
        );
    }
    assert!(parse(&["--tenant-id", "org", "--name", "A", "--owner", "other"]).is_err());
}

#[test]
fn existing_tenants_cannot_be_changed_or_reassigned() {
    let request = request();
    assert_eq!(
        existing(&request, "Name", "active", true),
        Ok("already exists")
    );
    assert!(existing(&request, "Name", "suspended", true).is_err());
    assert!(existing(&request, "Name", "active", false).is_err());
    assert!(existing(&request, "Different", "active", true).is_err());
}

#[tokio::test]
async fn owner_id_matches_verification_of_a_signed_es384_token() {
    let header = "eyJhbGciOiJFUzM4NCIsImtpZCI6InN5bnRoZXRpYyJ9";
    let claims = "eyJpc3MiOiJodHRwczovL2V4YW1wbGUuaW52YWxpZC9vaWRjIiwic3ViIjoiZmlyc3Qtb3duZXIiLCJhdWQiOiJ0ZXN0LW9ubHkiLCJ0ZW5hbnRfaWQiOiJvcmciLCJleHAiOjQxMDI0NDQ4MDB9";
    let signature = "DL2YNQTm2yvHXQcrfdXFqbBnipuxoFaGFDJRZCriVmTMIz3tIbyiNJZGWPCYKH02K75kcG_Vr3OGlPoy_ZLazUwJAuiLPRcSIJ1DEDh1cF0BIHv7e8ZKJZDPm2Aa1TkX";
    let token = format!("{header}.{claims}.{signature}");
    let mut keys = json!({(ISSUER): {"keys": [{"kid":"synthetic","alg":"ES384","crv":"P-384","kty":"EC","x":"cm1IdtWUwB8pOxXRiYFZfcP5iBes4FA79K2PU70AishQRXWM-gp0ogyZ9keMibCH","y":"j1zrci5kmuAEat4oB3cgCHvRrVgefIFv5uJwm2WkMtLqTCf8FKMGtnlHLeMuquYA"}]}});
    let mut request = request();
    let subject = JwtVerifier::new(keys.clone(), vec!["test-only".to_owned()])
        .unwrap()
        .verify(&token)
        .await
        .unwrap()
        .id;
    assert_eq!(subject, "first-owner");
    assert_eq!(principal_id(&request, &keys).unwrap(), subject);
    request.issuer = Some("unknown".into());
    assert!(principal_id(&request, &keys).is_err());
    request.issuer = Some(ISSUER.into());
    assert_eq!(principal_id(&request, &keys).unwrap(), subject);
    keys[ISSUER]["tenant_ids"] = json!(["org"]);
    keys["other"] = json!({"keys":[{"kty":"EC","x":"VZiez-WF4AuldgsdANyVaF0RpxZ2fUHRqn3Ja20y7agTlJklAuag-fqBiZr-lpRE","y":"4BTtqYtRTdv5FsEqDqnlj8Qk3N2QXu3yP_bfpnZp4ZTA748WET0H1s9NfykNPp4b","crv":"P-384"}],"tenant_ids":["other-org"]});
    let verified = JwtVerifier::new(keys.clone(), vec!["test-only".to_owned()])
        .unwrap()
        .verify(&token)
        .await
        .unwrap();
    assert_eq!(principal_id(&request, &keys).unwrap(), verified.id);
    assert_ne!(verified.id, subject);
    request.issuer = None;
    assert!(principal_id(&request, &keys).is_err());
    request.issuer = Some("other".into());
    assert!(principal_id(&request, &keys).is_err());
    request.issuer = Some(ISSUER.into());
    keys["other"]["tenant_ids"] = json!(["org"]);
    assert!(principal_id(&request, &keys).is_err());
}

#[tokio::test]
#[ignore = "requires a migrated disposable PostgreSQL database with enforced RLS"]
async fn first_owner_sees_tenant_as_workspace_and_replay_does_not_grant() {
    let url = read_secret("DATAVIZ_TEST_ADMIN_DATABASE_URL").unwrap();
    let store = PostgresStore::new(&url, Default::default()).await.unwrap();
    let id = format!("org_{}", uuid::Uuid::new_v4().simple());
    let mut request = parse(&[
        "--tenant-id",
        &id,
        "--name",
        "Example",
        "--owner-subject",
        "first-owner",
        "--dry-run",
    ])
    .unwrap();
    let mut owner = request.subject.clone();
    let catalog = PostgresWorkspaceRepository::new(store.database().clone());
    assert_eq!(
        apply(&store, &request, &owner).await,
        Ok("would create tenant and first owner")
    );
    assert!(
        catalog
            .workspace_overview(&id, &owner)
            .await
            .unwrap()
            .is_none()
    );
    request.dry_run = false;
    assert_eq!(
        apply(&store, &request, &owner).await,
        Ok("created tenant and first owner")
    );
    assert_eq!(apply(&store, &request, &owner).await, Ok("already exists"));
    let workspace = catalog
        .workspace_overview(&id, &owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(workspace.name, "Example");
    assert_eq!(workspace.roles, ["owner"]);
    assert!(workspace.permissions.is_empty());
    owner = "other-owner".into();
    assert!(apply(&store, &request, &owner).await.is_err());
    assert!(
        !catalog
            .workspace_overview(&id, &owner)
            .await
            .unwrap()
            .unwrap()
            .has_grant
    );
    store.close().await;
}
