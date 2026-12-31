use super::*;
use dataviz_service_core::Permission;

#[async_trait]
impl QueryPlanner for Fake {
    async fn plan(&self, raw: Value) -> ServiceResult<Value> {
        if raw["from_datasource"] == "denied" {
            return Err(ServiceError::new(
                "an explicit select list is required",
                403,
                "POLICY_VIOLATION",
            ));
        }
        Ok(raw)
    }
}

#[tokio::test]
async fn planner_and_shape_rejections_are_isolated_and_never_execute() {
    let (mut state, fake) = setup();
    state.planner = Some(fake.clone());
    let app = build_router(state);
    let denied = json!({"from_datasource":"denied"});
    post(&app, SINGLE, "reader", denied.clone())
        .await
        .error(400, "POLICY_VIOLATION");
    let wide = json!({"from_datasource":"orders","select":vec![json!({"expression":{"kind":"literal","value":1}});1025]});
    let response = post(
        &app,
        BATCH,
        "reader",
        json!({"queries":[wide,denied,query()]}),
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(
        body["results"][0],
        json!({"status":400,"error":"POLICY_VIOLATION"})
    );
    assert_eq!(
        body["results"][1],
        json!({"status":400,"error":"POLICY_VIOLATION","detail":"an explicit select list is required"})
    );
    assert_eq!(body["results"][2]["dataset"], dataset(0));
    assert_eq!(fake.single.load(SeqCst), 0);
    assert_eq!(*fake.batches.lock().unwrap(), vec![vec![query()]]);
}

#[tokio::test]
async fn publication_passes_approval_to_service_and_respects_optional_routes() {
    let (state, _) = setup();
    let app = build_router(state);
    let path = "/api/projects/p1/publication-requests";
    let input = json!({"target_version":2});
    post(&app, path, "reader", input.clone())
        .await
        .error(403, "ACCESS_DENIED");
    assert_eq!(post(&app, path, "writer", input).await.status, 201);
    let open = get(&app, path, "reader").await;
    assert_eq!(open.status, 200);
    assert_eq!(
        open.json(),
        json!({"items":[{"candidate_id":"c1","project_id":"p1"}]})
    );
    let activate = "/api/publication-candidates/c1/activate";
    post(&app, activate, "writer", json!({}))
        .await
        .error(400, "INVALID_PUBLICATION_ACTIVATION");
    post(&app, activate, "writer", json!({"approval_id":"unknown"}))
        .await
        .error(403, "ACCESS_DENIED");
    let res = post(&app, activate, "writer", json!({"approval_id":"a1"})).await;
    assert_eq!(res.json(), json!({"candidate_id":"c1","active":true}));
    for path in [
        "/api/projects/p1/knowledge/assets",
        "/api/versions/v1/bookmarks",
        "/api/workspaces",
        "/api/projects/p1/motion/job",
    ] {
        assert_eq!(get(&app, path, "reader").await.status, 404);
    }
    get(&app, "/api/projects/p1/refresh-schedules", "reader")
        .await
        .error(503, "REFRESH_UNAVAILABLE");
    post(&app, "/api/projects/p1/analysis", "reader", json!({}))
        .await
        .error(503, "ANALYSIS_UNAVAILABLE");
}

#[tokio::test]
async fn issuer_scoping_survives_service_reconstruction_and_never_implies_direct_apply() {
    let p = Fake::default().verify("admin").await.unwrap();
    let repo = Arc::new(InMemoryAuthorizationRepository::default());
    let auth = AuthorizationService::new(repo.clone(), false);
    let assignment = Assignment {
        tenant_id: p.tenant_id.clone(),
        principal_id: p.id.clone(),
        issuer: Some(p.issuer.clone()),
        scope: ResourceScope::Project,
        resource_id: "p1".into(),
    };
    let resource = ResourceRef::project(&p, "p1");
    assert!(
        auth.authorize(&p, Permission::Read, &resource)
            .await
            .is_err()
    );
    auth.grant(&assignment, Role::Owner).await.unwrap();
    let fresh = AuthorizationService::new(repo.clone(), false);
    fresh
        .authorize(&p, Permission::ManageSecurity, &resource)
        .await
        .unwrap();
    let mut other = p.clone();
    other.issuer = "https://other.test".into();
    assert!(
        fresh
            .authorize(&other, Permission::Read, &resource)
            .await
            .is_err()
    );
    other = p.clone();
    other.tenant_id = "elsewhere".into();
    assert!(
        fresh
            .authorize(&other, Permission::Read, &resource)
            .await
            .is_err()
    );
    assert!(
        fresh
            .authorize_apply_authoring(&p, &resource)
            .await
            .is_err()
    );
    repo.upsert_permission_assignment(&assignment, APPLY_AUTHORING_PERMISSION)
        .await
        .unwrap();
    fresh
        .authorize_apply_authoring(&p, &resource)
        .await
        .unwrap();
    auth.revoke(&assignment).await.unwrap();
    assert!(
        fresh
            .authorize(&p, Permission::Read, &resource)
            .await
            .is_err()
    );
}

#[async_trait]
impl KnowledgeReadService for Fake {
    async fn list_assets(
        &self,
        p: &Principal,
        r: &ResourceRef,
        kind: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> ServiceResult<Value> {
        assert_eq!(p.tenant_id, r.tenant_id);
        Ok(json!({"kind":kind,"limit":limit,"offset":offset}))
    }
    async fn get_asset(&self, _: &Principal, _: &ResourceRef, id: &str) -> ServiceResult<Value> {
        Err(ServiceError::not_found("Asset", id))
    }
    async fn get_metric(&self, _: &Principal, _: &ResourceRef, id: &str) -> ServiceResult<Value> {
        Ok(json!({"metric_id":id}))
    }
}

#[async_trait]
impl EnterpriseKnowledgeService for Fake {
    async fn search_passages(
        &self,
        _: &Principal,
        _: &ResourceRef,
        _: Search<'_>,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn index_private(
        &self,
        _: &Principal,
        _: &ResourceRef,
        _: Value,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn revoke_source_if_generation(
        &self,
        p: &Principal,
        r: &ResourceRef,
        source_id: &str,
        expected: Option<i64>,
    ) -> ServiceResult<()> {
        assert_eq!(expected, Some(0));
        self.revoke_source(p, r, source_id).await
    }
    async fn revoke_source(
        &self,
        p: &Principal,
        r: &ResourceRef,
        source_id: &str,
    ) -> ServiceResult<()> {
        assert_eq!(p.tenant_id, r.tenant_id);
        assert_eq!(r.project_id.as_deref(), Some("p3"));
        match source_id {
            "reserved" => Err(ServiceError::bad_request("hidden reason")),
            "jira cloud" => {
                self.writes.fetch_add(1, SeqCst);
                Ok(())
            }
            other => panic!("unexpected source {other}"),
        }
    }
    async fn get_document_window(
        &self,
        _: &Principal,
        _: &ResourceRef,
        _: DocumentWindow<'_>,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
}

#[tokio::test]
async fn revoking_a_knowledge_source_needs_connection_rights_in_its_project() {
    let (state, _) = setup();
    let path = "/api/projects/p3/knowledge/sources/jira%20cloud/revoke";
    send(&build_router(state), "POST", path, "writer", "", &[])
        .await
        .error(503, "ENTERPRISE_KNOWLEDGE_UNAVAILABLE");

    let (mut state, fake) = setup();
    state.enterprise_knowledge = Some(fake.clone());
    let app = build_router(state);
    raw_send(
        &app,
        "POST",
        path,
        "writer",
        "",
        &[("idempotency-key", "revoke")],
    )
    .await
    .error(428, "IF_MATCH_REQUIRED");
    raw_send(&app, "POST", path, "writer", "", &[("if-match", "\"0\"")])
        .await
        .error(428, "IDEMPOTENCY_KEY_REQUIRED");
    send(&app, "POST", path, "", "", &[])
        .await
        .error(401, "OIDC_TOKEN_INVALID");
    for token in ["reader", "foreign", "expired"] {
        send(&app, "POST", path, token, "", &[])
            .await
            .error(403, "ACCESS_DENIED");
    }
    for project in ["p1", "p2", "elsewhere"] {
        let other = format!("/api/projects/{project}/knowledge/sources/jira%20cloud/revoke");
        send(&app, "POST", &other, "writer", "", &[])
            .await
            .error(403, "ACCESS_DENIED");
    }
    let sources = "/api/projects/p3/knowledge/sources";
    for wrong in [
        format!("{sources}/%20/revoke"),
        format!("{sources}/a%00b/revoke"),
        format!("{sources}/{}/revoke", "a".repeat(201)),
        format!("{path}?force=true"),
        format!("{sources}/reserved/revoke"),
    ] {
        let refused = send(&app, "POST", &wrong, "writer", "", &[]).await;
        assert_eq!(refused.status, 400, "{wrong}");
        assert_eq!(refused.json(), json!({"error":"INVALID_KNOWLEDGE_SOURCE"}));
    }
    post(&app, path, "writer", json!({"tenant_id":"other"}))
        .await
        .error(400, "INVALID_KNOWLEDGE_SOURCE");
    assert_eq!(get(&app, path, "writer").await.status, 405);
    assert_eq!(fake.writes.load(SeqCst), 0);

    let revoked = send(&app, "POST", path, "writer", "", &[]).await;
    assert_eq!(revoked.status, 200);
    assert_eq!(revoked.json(), json!({"revoked":true}));
    assert_eq!(fake.writes.load(SeqCst), 1);
}

#[async_trait]
impl RefreshScheduleDirectory for Fake {
    async fn save(&self, _: &Principal, project: &str, mut data: Value) -> ServiceResult<Value> {
        data["project_id"] = json!(project);
        Ok(data)
    }
    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        Ok(vec![
            json!({"tenant_id":tenant,"project_id":project,"id":"s1"}),
        ])
    }
    async fn get(&self, tenant: &str, id: &str) -> ServiceResult<Option<Value>> {
        Ok(Some(json!({"tenant_id":tenant,"project_id":"p2","id":id})))
    }
}

#[async_trait]
impl ConnectorCredentialService for Fake {
    async fn save_if_generation(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
        source: &str,
        payload: Value,
        expected: Option<i64>,
    ) -> ServiceResult<Value> {
        assert_eq!(expected, Some(0));
        ConnectorCredentialService::save(self, tenant, principal, project, source, payload).await
    }
    async fn save(
        &self,
        tenant: &str,
        _: &str,
        project: &str,
        source: &str,
        _: Value,
    ) -> ServiceResult<Value> {
        match source {
            "trello" => Err(ServiceError::new(
                "one secret is not enough",
                400,
                "CONNECTOR_MULTI_SECRET_UNSUPPORTED",
            )),
            "blank" => Err(ServiceError::bad_request("hidden reason")),
            _ => Ok(json!({"tenant_id":tenant,"project_id":project,"source_id":source})),
        }
    }
    async fn list(&self, _: &str, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn get(&self, _: &str, _: &str, _: &str) -> ServiceResult<Option<Value>> {
        Ok(None)
    }
    async fn delete(&self, _: &str, _: &str, _: &str) -> ServiceResult<bool> {
        Ok(false)
    }
}

#[tokio::test]
async fn refused_multi_secret_credentials_explain_the_reason() {
    let (mut state, fake) = setup();
    state.credentials = Some(fake);
    let app = build_router(state);
    let path = "/api/projects/p3/connector-credentials";
    let secret = json!({
        "base_url":"https://source.example","allowed_principals":["alice"],"scope":"OPS",
        "ttl_seconds":300,"auth_kind":"token_ref","token":"synthetic-token"
    });
    let refused = post(&app, &format!("{path}/trello"), "writer", secret.clone()).await;
    assert_eq!(refused.status, 400);
    assert_eq!(
        refused.json(),
        json!({"error":"CONNECTOR_MULTI_SECRET_UNSUPPORTED","detail":"one secret is not enough"})
    );
    let hidden = post(&app, &format!("{path}/blank"), "writer", secret.clone()).await;
    assert_eq!(hidden.status, 400);
    assert_eq!(
        hidden.json(),
        json!({"error":"INVALID_CONNECTOR_CREDENTIAL"})
    );
    let saved = post(&app, &format!("{path}/jira"), "writer", secret).await;
    assert_eq!(saved.status, 201);
}

#[tokio::test]
async fn wired_knowledge_and_refresh_services_receive_scoped_validated_inputs() {
    let (mut state, fake) = setup();
    state.knowledge = Some(fake.clone());
    state.refresh = Some(fake);
    let app = build_router(state);
    let assets = "/api/projects/p1/knowledge/assets";
    get(&app, &format!("{assets}?asset_kind=unknown"), "reader")
        .await
        .error(400, "INVALID_ASSET_KIND");
    get(&app, &format!("{assets}/missing"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
    let page = get(
        &app,
        &format!("{assets}?asset_kind=metric&limit=5&offset=3"),
        "reader",
    )
    .await;
    assert_eq!(page.json(), json!({"kind":"metric","limit":5,"offset":3}));
    let schedules = "/api/projects/p1/refresh-schedules";
    let list = get(&app, schedules, "reader").await;
    assert_eq!(list.json()["schedules"][0]["id"], "s1");
    get(&app, &format!("{schedules}/s1"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
    let mut input = json!({"version_id":"v1","source_id":"s1","interval_seconds":59});
    post(&app, schedules, "writer", input.clone())
        .await
        .error(400, "INVALID_REFRESH_SCHEDULE");
    input["interval_seconds"] = json!(60);
    let created = post(&app, schedules, "writer", input).await;
    assert_eq!(created.status, 201);
    assert_eq!(created.json()["enabled"], true);
}

#[async_trait]
impl McpStore for Fake {
    async fn call(
        &self,
        _: &Principal,
        project: &str,
        name: &str,
        _: Value,
    ) -> ServiceResult<Value> {
        assert_eq!(project, "p1");
        self.tools.lock().unwrap().push(name.into());
        self.tool_failure
            .lock()
            .unwrap()
            .take()
            .map_or(Ok(json!({"tool":name})), Err)
    }
    async fn authorize_authoring_delivery(&self, _: &Principal, _: &str) -> ServiceResult<()> {
        Ok(())
    }
}

const VALIDATE: &str = "/api/projects/p1/authoring/operations/validate";

#[tokio::test]
async fn authoring_tools_are_charged_once_and_never_run_over_quota() {
    let (mut state, fake) = setup();
    state.mcp = Some(fake.clone());
    let app = build_router(state);
    let operations = json!({"semantic_ops":[]});
    let calls = [
        (VALIDATE, operations.clone(), 200, "validate_operations"),
        (
            "/api/projects/p1/authoring/operations/preview",
            operations.clone(),
            200,
            "preview_operations",
        ),
        (
            "/api/projects/p1/agent/proposals",
            operations,
            201,
            "request_authoring_proposal",
        ),
        (
            "/api/projects/p1/agent/dashboard-proposals",
            json!({"query":{},"title":"T"}),
            201,
            "analysis_propose_dashboard",
        ),
    ];
    for (path, body, status, tool) in &calls {
        fake.quota.lock().unwrap().clear();
        let reply = post(&app, path, "writer", body.clone()).await;
        assert_eq!(reply.status, *status);
        assert_eq!(reply.json()["tool"], *tool);
        assert_eq!(*fake.quota.lock().unwrap(), [1]);
    }
    fake.tools.lock().unwrap().clear();
    fake.exhausted.store(true, SeqCst);
    for (path, body, _, _) in calls {
        post(&app, path, "writer", body)
            .await
            .error(429, "QUOTA_EXCEEDED");
    }
    assert!(fake.tools.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tool_failures_become_http_errors_without_their_message() {
    let (mut state, fake) = setup();
    state.mcp = Some(fake.clone());
    let app = build_router(state);
    for (code, status, wanted_status, wanted) in [
        ("MCP_AUTH_EXPIRED", 401, 401, "OIDC_TOKEN_INVALID"),
        ("MCP_ACCESS_DENIED", 403, 403, "ACCESS_DENIED"),
        ("ACCESS_DENIED", 403, 403, "ACCESS_DENIED"),
        (
            "MCP_INVALID_ARGUMENT",
            400,
            400,
            "INVALID_AUTHORING_REQUEST",
        ),
        (
            "MCP_REQUEST_REJECTED",
            418,
            400,
            "INVALID_AUTHORING_REQUEST",
        ),
        ("MCP_RESOURCE_UNAVAILABLE", 404, 404, "RESOURCE_NOT_FOUND"),
        ("MCP_STATE_CONFLICT", 409, 409, "AUTHORING_CONFLICT"),
        ("MCP_RATE_LIMITED", 429, 429, "QUOTA_EXCEEDED"),
        ("MCP_ANALYSIS_UNAVAILABLE", 503, 503, "ANALYSIS_UNAVAILABLE"),
        ("MCP_OUTPUT_BLOCKED", 500, 500, "AUTHORING_TOOL_FAILED"),
        ("MCP_INTERNAL_ERROR", 500, 500, "AUTHORING_TOOL_FAILED"),
        ("MCP_INTERNAL_ERROR", 502, 502, "AUTHORING_TOOL_FAILED"),
        ("MCP_INTERNAL_ERROR", 503, 503, "AUTHORING_TOOL_FAILED"),
    ] {
        *fake.tool_failure.lock().unwrap() =
            Some(ServiceError::new("private diagnostic", status, code));
        let reply = post(&app, VALIDATE, "writer", json!({})).await;
        assert_eq!(reply.status, wanted_status, "{code}");
        assert_eq!(reply.json(), json!({"error":wanted}));
    }
    *fake.tool_failure.lock().unwrap() = Some(ServiceError::new(
        "the reason",
        400,
        "MCP_OPERATION_REJECTED",
    ));
    let reply = post(&app, VALIDATE, "writer", json!({})).await;
    reply.error(400, "INVALID_AUTHORING_REQUEST");
    assert_eq!(reply.json()["detail"], "the reason");
}
