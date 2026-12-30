use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::Jwk};

const LIST: &str = "/api/workspaces";

#[derive(Default)]
struct Membership(Mutex<Vec<Value>>);

#[async_trait]
impl WorkspaceService for Membership {
    async fn list_workspaces(&self, _: &Principal) -> ServiceResult<Vec<Value>> {
        Ok(self.0.lock().unwrap().clone())
    }
    async fn accept_invitation(&self, p: &Principal, _: &str) -> ServiceResult<Value> {
        self.0
            .lock()
            .unwrap()
            .push(json!({"id":p.tenant_id,"role":"viewer"}));
        Ok(json!({"accepted":true}))
    }
    async fn list_projects(
        &self,
        _: &Principal,
        _: &str,
        _: usize,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn create_project(
        &self,
        _: &Principal,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn list_members(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn set_member_role(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn remove_member(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn list_invitations(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: usize,
    ) -> ServiceResult<Vec<Value>> {
        unreachable!()
    }
    async fn create_invitation(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: Value,
    ) -> ServiceResult<Value> {
        unreachable!()
    }
    async fn revoke_invitation(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> ServiceResult<()> {
        unreachable!()
    }
}

fn oidc() -> (Router, Arc<Fake>, Arc<Membership>, EncodingKey) {
    let (mut state, fake) = setup();
    let membership = Arc::new(Membership::default());
    state.workspaces = Some(membership.clone());
    let mut der =
        hex::decode("304e020100301006072a8648ce3d020106052b81040022043730350201010430").unwrap();
    der.push(1);
    for _ in 0..3 {
        der.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    der.pop();
    let signing = EncodingKey::from_ec_der(&der);
    let mut jwk = Jwk::from_encoding_key(&signing, Algorithm::ES384).unwrap();
    jwk.common.key_id = Some("logto".into());
    state.verifier = Arc::new(
        JwtVerifier::new(
            json!({"issuer":{"keys":[jwk],"tenant_ids":["tenant-alpha"]}}),
            vec!["api".into()],
        )
        .unwrap(),
    );
    (build_router(state), fake, membership, signing)
}

fn signed(key: &EncodingKey, tenant: Value, roles: Value, scope: &str) -> String {
    let claims = json!({"iss":"issuer","aud":"api","sub":"alice","tenant_id":tenant,"scope":scope,"roles":roles,"exp":Utc::now().timestamp()+300});
    let mut header = Header::new(Algorithm::ES384);
    header.kid = Some("logto".into());
    encode(&header, &claims, key).unwrap()
}

#[tokio::test]
async fn first_sign_in_can_accept_an_invitation_without_a_role() {
    let (app, _, membership, signing) = oidc();
    let token = signed(&signing, json!("tenant-alpha"), json!([]), "dataviz:read");
    let first = get(&app, LIST, &token).await;
    first.error(403, "OIDC_ROLE_REQUIRED");
    assert!(first.json()["detail"].is_string());
    let accepted = post(
        &app,
        "/api/workspace-invitations/accept",
        &token,
        json!({"token":"a".repeat(43)}),
    )
    .await;
    assert_eq!(accepted.status, 200);
    assert_eq!(get(&app, LIST, &token).await.status, 200);
    membership.0.lock().unwrap().clear();
    get(&app, LIST, &token)
        .await
        .error(403, "OIDC_ROLE_REQUIRED");
}

#[tokio::test]
async fn existing_access_is_preserved_without_a_token_role_or_a_workspace() {
    let (app, _, membership, signing) = oidc();
    for (roles, scope) in [
        (json!([]), "admin:all"),
        (json!(["viewer"]), "dataviz:read"),
    ] {
        let token = signed(&signing, json!("tenant-alpha"), roles, scope);
        let reply = get(&app, LIST, &token).await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json(), json!({"items":[]}));
    }
    let token = signed(&signing, json!("tenant-alpha"), json!([]), "dataviz:read");
    for role in [json!("owner"), Value::Null] {
        *membership.0.lock().unwrap() = vec![json!({"id":"tenant-alpha","role":role})];
        assert_eq!(get(&app, LIST, &token).await.status, 200);
    }
}

#[tokio::test]
async fn tenant_refusals_are_indistinguishable_and_other_failures_are_unchanged() {
    let (app, fake, _, signing) = oidc();
    let token = |tenant| signed(&signing, tenant, json!(["owner"]), "dataviz:read");
    let invalid = get(&app, LIST, "invalid").await;
    invalid.error(401, "OIDC_TOKEN_INVALID");
    assert!(invalid.json()["detail"].is_string());
    get(&app, LIST, &token(Value::Null))
        .await
        .error(403, "OIDC_TENANT_REQUIRED");
    let denied = get(&app, LIST, &token(json!("other"))).await;
    denied.error(403, "OIDC_ACCESS_DENIED");
    assert!(denied.json()["detail"].is_string());
    let accepted = token(json!("tenant-alpha"));
    for error in [
        ServiceError::not_found("Project", "tenant-alpha"),
        ServiceError::not_found("Tenant", "unrelated"),
    ] {
        *fake.tenant_failure.lock().unwrap() = Some(error);
        get(&app, LIST, &accepted).await.error(403, "ACCESS_DENIED");
    }
    for error in [
        ServiceError::not_found("Tenant", "tenant-alpha"),
        ServiceError::new("Access denied. Tenant is suspended.", 403, "ACCESS_DENIED"),
    ] {
        *fake.tenant_failure.lock().unwrap() = Some(error);
        let response = get(&app, LIST, &accepted).await;
        assert_eq!(response.status, 403);
        assert_eq!(response.text, denied.text);
    }
    for error in [
        ServiceError::access_denied(),
        ServiceError::database_busy(),
        ServiceError::new("quota", 429, "QUOTA_EXCEEDED"),
    ] {
        *fake.tenant_failure.lock().unwrap() = Some(error.clone());
        get(&app, LIST, &accepted)
            .await
            .error(error.status, &error.code);
    }
}

#[tokio::test]
async fn missing_and_suspended_tenants_do_not_reveal_status() {
    let (app, fake, _, signing) = oidc();
    let token = signed(&signing, json!("tenant-alpha"), json!([]), "dataviz:read");
    *fake.tenant_failure.lock().unwrap() = Some(ServiceError::not_found("Tenant", "tenant-alpha"));
    let missing = get(&app, LIST, &token).await;
    *fake.tenant_failure.lock().unwrap() = Some(ServiceError::new(
        "Access denied. Tenant is suspended.",
        403,
        "ACCESS_DENIED",
    ));
    let inactive = get(&app, LIST, &token).await;
    missing.error(403, "OIDC_ACCESS_DENIED");
    assert_eq!(inactive.text, missing.text);
    *fake.tenant_failure.lock().unwrap() =
        Some(ServiceError::new("database error", 500, "INTERNAL_ERROR"));
    get(&app, LIST, &token).await.error(503, "DATABASE_BUSY");
}

#[tokio::test]
async fn non_oidc_tenant_refusal_keeps_its_existing_code() {
    let (mut state, fake) = setup();
    state.workspaces = Some(Arc::new(Membership::default()));
    let app = build_router(state);
    assert_eq!(get(&app, LIST, "no-role").await.status, 200);
    *fake.tenant_failure.lock().unwrap() = Some(ServiceError::not_found("Tenant", "tenant-alpha"));
    get(&app, LIST, "reader").await.error(403, "ACCESS_DENIED");
}
