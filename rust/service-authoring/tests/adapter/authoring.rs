use super::*;

fn custom(points: usize) -> Value {
    json!({"kind":"add","target":"visual","name":"viz-custom-1","page_id":"page-1","payload":{
        "visual_id":"viz-custom-1","intent":"custom_visual","title":"Custom mixto",
        "geometry":{"x":24,"y":24,"width":400,"height":300},
        "bindings":[{"binding_id":"bx","field_name":"Region","role":"x_axis"},{"binding_id":"by","field_name":"Sales","role":"y_axis"}],
        "properties":{"custom_visual_spec":{
            "schema_version":"1.0.0", "max_data_points":points,
            "layers":[
                {"mark":"bar","x_role":"x_axis","y_role":"y_axis"},
                {"mark":"line","x_role":"x_axis","y_role":"y_axis","show_points":true}
            ]
        }}
    }})
}

#[tokio::test]
async fn typed_validation_preview_and_pending_proposal_match_python() {
    let store = fixture();
    let s = store.session();
    let checked = s
        .call(PROJECT, "validate_operations", parameter())
        .await
        .unwrap();
    assert_eq!(checked["ok"], true);
    assert_eq!(
        checked["operation_counts"],
        json!({"semantic":1,"presentation":0,"interaction":0})
    );
    assert_eq!(checked["candidate_checksum"], REGION);
    let preview = s
        .call(PROJECT, "preview_operations", parameter())
        .await
        .unwrap();
    assert_eq!(preview["candidate_checksum"], REGION);
    assert_eq!(
        preview["semantic_diff"],
        json!({"is_empty":false,"added":[{"target":"parameter","name":"Region"}],"removed":[],"changed":[]})
    );
    let mut request = parameter();
    request["message"] = json!("Add Region parameter");
    request["expected_base_checksum"] = json!(BASE);
    let result = s.call(PROJECT, PROPOSE, request.clone()).await.unwrap();
    assert_eq!(result["persisted"], true);
    assert_eq!(result["status"], "pending");
    assert_eq!(result["author"], "agent-a");
    assert_eq!(result["tenant_id"], "tenant-a");
    assert_eq!(result["project_id"], PROJECT);
    assert_eq!(result["diff"]["added"], json!([["parameter", "Region"]]));
    assert_eq!(result["cost_report"]["requires_user_confirmation"], false);
    assert_eq!(
        store.saved.lock().await[0].candidate.semantic.to_value()["parameters"][0]["name"],
        "Region"
    );
    assert_eq!(*store.head.lock().await, head());
    let mut fixed = store.saved.lock().await[0].clone();
    fixed.proposal_id = "fixed".into();
    assert_eq!(
        fixed.summary().unwrap()["proposal_sha256"],
        "83fcbd8082463f5ac4413c126dc9403570565825c87ff659137acc441d324ce9"
    );
    fixed.origin = ProposalOrigin::NativeAgent;
    assert_eq!(
        fixed.summary().unwrap()["proposal_sha256"],
        "98a150ee24c14c391072e16a587649c22d047c4b550e2124ea2393c1844daf96"
    );
    request["expected_base_checksum"] = json!("0".repeat(64));
    failure(&s, PROPOSE, request, "MCP_STATE_CONFLICT").await;
    assert_eq!(store.saved.lock().await.len(), 1);
    assert!(store.applied.lock().await.is_empty());
}

#[tokio::test]
async fn rejects_untyped_forbidden_or_excess_operations_and_identity_overrides() {
    let store = fixture();
    let s = store.session();
    for tool in [
        "approve_proposal",
        "apply_proposal",
        "publish",
        "rollback",
        "execute_sql",
        "execute_python",
        "get_credentials",
        "get_secret",
        "grant_permission",
        "revoke_permission",
    ] {
        assert_eq!(
            failure(&s, tool, json!({}), "MCP_TOOL_NOT_ALLOWED")
                .await
                .status,
            404
        );
    }
    for field in safety::CALLER_IDENTITY_FIELDS {
        failure(
            &s,
            PROPOSE,
            json!({(*field):true}),
            "MCP_IDENTITY_SPOOF_REJECTED",
        )
        .await;
    }
    for key in safety::SERVER_DERIVED_FIELDS {
        failure(
            &s,
            PROPOSE,
            json!({(key.to_uppercase()):true}),
            "MCP_SERVER_DERIVED_REJECTED",
        )
        .await;
    }
    for message in [
        "password=synthetic",
        "token=synthetic",
        "Secret: Q4 revenue",
        "scheme://fake:fake@example.invalid",
        "-----BEGIN SYNTHETIC PRIVATE KEY-----",
    ] {
        let mut args = parameter();
        args["message"] = json!(message);
        failure(&s, PROPOSE, args, "MCP_INVALID_ARGUMENT").await;
    }
    assert_eq!(store.quota.load(SeqCst), 0);
    let mut nested = parameter();
    nested["semantic_ops"][0]["payload"]["cost_report"] = json!({});
    failure(&s, PROPOSE, nested, "MCP_SERVER_DERIVED_REJECTED").await;
    for (args, code) in [
        (json!({}), "MCP_OPERATION_REJECTED"),
        (json!({"semantic_ops":"SELECT 1"}), "MCP_INVALID_ARGUMENT"),
        (
            json!({"semantic_ops":[{"kind":"execute"}]}),
            "MCP_OPERATION_REJECTED",
        ),
        (
            json!({"semantic_ops":[{"payload":{"query":"x"}}]}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"semantic_ops":vec![parameter()["semantic_ops"][0].clone();200],"interaction_ops":[{}]}),
            "MCP_OPERATION_REJECTED",
        ),
    ] {
        failure(&s, PROPOSE, args, code).await;
    }
    let rls = json!({"semantic_ops":[{"kind":"remove","target":"rls_intent","name":"policy","payload":null}]});
    let error = failure(&s, "validate_operations", rls, "MCP_ACCESS_DENIED").await;
    assert_eq!(error.status, 403);
    assert!(store.saved.lock().await.is_empty());
}

#[test]
fn strict_http_models() {
    for key in [
        "approver",
        "confirm_high_cost",
        "acknowledge_high_cost",
        "analysis_snapshot",
        "expected_base_version",
        "render_unit_budget",
    ] {
        let mut args = parameter();
        args[key] = json!("x");
        assert_eq!(
            authoring_request(PROPOSE, args).unwrap_err().code,
            "INVALID_AUTHORING_REQUEST"
        );
    }
    for args in [
        json!([]),
        json!({"message":null}),
        json!({"semantic_ops":[false]}),
        json!({"expected_base_checksum":42}),
    ] {
        assert!(authoring_request(PROPOSE, args).is_err());
    }
    assert_eq!(
        authoring_request(PROPOSE, json!({})).unwrap(),
        json!({"semantic_ops":null,"presentation_ops":null,"interaction_ops":null,"message":"","expected_base_checksum":null})
    );
    assert!(authoring_request("preview_operations", json!({"message":""})).is_err());
    assert!(
        authoring_request(
            "analysis_propose_dashboard",
            json!({"query":[],"title":"x"})
        )
        .is_err()
    );
    assert_eq!(
        authoring_request(
            "analysis_propose_dashboard",
            json!({"query":{},"title":"x"})
        )
        .unwrap(),
        json!({"query":{},"title":"x","version_id":null})
    );
}

#[tokio::test]
async fn rate_limits_and_server_failures_keep_their_status() {
    let store = fixture();
    let s = store.session();
    for (code, status, wanted_status, wanted) in [
        ("QUOTA_EXCEEDED", 429, 429, "MCP_RATE_LIMITED"),
        ("MCP_RATE_LIMITED", 429, 429, "MCP_RATE_LIMITED"),
        (
            "RUNTIME_MATERIALIZATION_ERROR",
            500,
            500,
            "MCP_INTERNAL_ERROR",
        ),
        ("ANALYSIS_FAILED", 502, 502, "MCP_INTERNAL_ERROR"),
        ("DATABASE_BUSY", 503, 503, "MCP_INTERNAL_ERROR"),
        ("INTERNAL_ERROR", 500, 500, "MCP_INTERNAL_ERROR"),
        (
            "RUNTIME_MATERIALIZATION_CHANGED",
            412,
            400,
            "MCP_REQUEST_REJECTED",
        ),
        ("OTHER", 418, 400, "MCP_REQUEST_REJECTED"),
    ] {
        *store.refusal.lock().await = Some(ServiceError::new("private diagnostic", status, code));
        let error = failure(&s, "validate_operations", parameter(), wanted).await;
        assert_eq!(error.status, wanted_status);
    }
}

#[tokio::test]
async fn rechecks_before_delivery_and_persistence_and_on_apply() {
    for name in MCP_AUTHORING_PREVIEW_TOOLS {
        let store = fixture();
        store.deny_at.store(2, SeqCst);
        let s = store.session();
        s.call(PROJECT, name, parameter()).await.unwrap();
        assert_eq!(
            s.authorize_authoring_delivery(PROJECT)
                .await
                .unwrap_err()
                .status,
            403
        );
        assert_eq!(store.quota.load(SeqCst), 1);
    }
    let store = fixture();
    store.deny_at.store(2, SeqCst);
    failure(&store.session(), PROPOSE, parameter(), "MCP_ACCESS_DENIED").await;
    assert!(store.saved.lock().await.is_empty());
    let store = fixture();
    store.expire_after_read.store(true, SeqCst);
    failure(&store.session(), PROPOSE, parameter(), "MCP_AUTH_EXPIRED").await;
    assert!(store.saved.lock().await.is_empty());
    let store = fixture();
    store.grant.store(true, SeqCst);
    store.revoke_after_save.store(true, SeqCst);
    failure(&store.session(), PROPOSE, parameter(), "MCP_ACCESS_DENIED").await;
    assert_eq!(store.saved.lock().await.len(), 1);
    assert!(store.applied.lock().await.is_empty());
}

#[tokio::test]
async fn grant_creates_draft_and_cache_observes_apply_and_rollback() {
    let store = fixture();
    store.grant.store(true, SeqCst);
    let s = store.session();
    let first = s.call(PROJECT, "inspect_project", json!({})).await.unwrap();
    let result = s.call(PROJECT, PROPOSE, parameter()).await.unwrap();
    assert_eq!(result["status"], "applied");
    assert_eq!(result["applied_version_number"], 2);
    assert_eq!(result["applied_checksum"], REGION);
    assert_eq!(store.apply_auth.load(SeqCst), 2);
    let applied = store.applied.lock().await;
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].principal_id, "agent-a");
    assert!(!applied[0].can_manage_rls);
    assert_eq!(applied[0].base_checksum, BASE);
    assert_eq!(
        applied[0].idempotency_key,
        format!(
            "apply_authoring-proposal-{}",
            result["proposal_id"].as_str().unwrap()
        )
    );
    drop(applied);
    let second = s.call(PROJECT, "inspect_project", json!({})).await.unwrap();
    assert_eq!(second["head"]["checksum"], REGION);
    assert_eq!(second["semantic"]["counts"]["parameters"], 1);
    let reads_before = store.reads.load(SeqCst);
    let history = s.call(PROJECT, "list_versions", json!({})).await.unwrap();
    assert_eq!(store.reads.load(SeqCst), reads_before);
    assert_eq!(*store.history_principals.lock().await, vec!["agent-a"]);
    assert_eq!(history["versions"][0]["id"], result["applied_version_id"]);
    assert!(history["versions"][0].get("semantic").is_none());
    *store.head.lock().await = head();
    assert_eq!(
        s.call(PROJECT, "inspect_project", json!({})).await.unwrap(),
        first
    );
}

#[tokio::test]
async fn each_stale_selector_rejects_before_materialization() {
    let store = fixture();
    store.grant.store(true, SeqCst);
    let s = store.session();
    s.call(PROJECT, "inspect_project", json!({})).await.unwrap();
    for tool in ["preview_operations", PROPOSE] {
        for (key, stale) in [
            ("expected_base_version_id", json!("missing-version")),
            ("expected_base_version", json!(999)),
            ("expected_base_checksum", json!("0".repeat(64))),
        ] {
            let mut args = parameter();
            args[key] = stale;
            failure(&s, tool, args.clone(), "MCP_STATE_CONFLICT").await;
            args["semantic_ops"] = json!([{
                "kind":"remove", "target":"parameter", "name":"missing", "payload":null
            }]);
            failure(&s, tool, args, "MCP_STATE_CONFLICT").await;
        }
    }
    assert!(store.saved.lock().await.is_empty());
    assert!(store.applied.lock().await.is_empty());
    assert_eq!(*store.head.lock().await, head());
}

#[tokio::test]
async fn mixed_batch_applies_the_validated_three_ir_candidate() {
    let store = fixture();
    store.grant.store(true, SeqCst);
    let s = store.session();
    let mut groups = json!({
        "semantic_ops":[{
            "kind":"add", "target":"parameter", "name":"Segment",
            "payload":{"name":"Segment", "data_type":"string"}
        }],
        "presentation_ops":[{
            "kind":"add", "target":"visual", "name":"kpi", "page_id":"page-1",
            "payload":{"visual_id":"kpi", "intent":"kpi_card"}
        }],
        "interaction_ops":[{
            "kind":"update", "target":"page", "name":"page-1", "payload":{"page_id":"page-1"}
        }]
    });
    let validated = s
        .call(PROJECT, "validate_operations", groups.clone())
        .await
        .unwrap();
    assert_eq!(
        validated["operation_counts"],
        json!({"semantic":1,"presentation":1,"interaction":1})
    );
    assert_eq!(validated["cost_report"]["totals"]["custom_visual_count"], 0);
    assert_eq!(
        validated["candidate_checksum"],
        "1918ab9a3ca0a701fa2a214f3707f0fe4edafff4aaa684881df59d7f2f7e7db8"
    );
    groups["expected_base_checksum"] = validated["base_checksum"].clone();
    groups["message"] = json!("batch");
    let applied = s.call(PROJECT, PROPOSE, groups).await.unwrap();
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["applied_version_number"], 2);
    assert_eq!(applied["applied_checksum"], validated["candidate_checksum"]);
    let requests = store.applied.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].can_manage_rls);
    assert_eq!(requests[0].operations.interaction_ops.len(), 1);
    drop(requests);
    let version = store.head.lock().await;
    assert_eq!(version["semantic"]["parameters"][0]["name"], "Segment");
    assert_eq!(
        version["presentation"]["pages"][0]["visuals"][0]["visual_id"],
        "kpi"
    );
    assert_eq!(version["interaction"]["pages"][0]["page_id"], "page-1");
}

#[tokio::test]
async fn concurrent_proposals_preserve_cas_and_sanitize_conflicts() {
    let mut store = Fixture::new(head());
    store.race = Some(Barrier::new(2));
    store.grant.store(true, SeqCst);
    let store = Arc::new(store);
    let s = store.session();
    let (a, b) = tokio::join!(
        s.call(PROJECT, PROPOSE, parameter()),
        s.call(PROJECT, PROPOSE, parameter())
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let failure = a.err().or_else(|| b.err()).unwrap();
    assert_eq!(failure.code, "MCP_STATE_CONFLICT");
    assert!(!failure.message.contains("private diagnostic"));
    assert_eq!(store.saved.lock().await.len(), 2);
    assert_eq!(store.applied.lock().await.len(), 1);
}

#[tokio::test]
async fn failures_preserve_only_persisted_proposals() {
    let store = fixture();
    store.grant.store(true, SeqCst);
    store.fail_save.store(true, SeqCst);
    failure(&store.session(), PROPOSE, parameter(), "MCP_STATE_CONFLICT").await;
    assert!(store.saved.lock().await.is_empty());
    store.fail_save.store(false, SeqCst);
    store.fail_apply.store(true, SeqCst);
    failure(&store.session(), PROPOSE, parameter(), "MCP_STATE_CONFLICT").await;
    assert_eq!(store.saved.lock().await.len(), 1);
    assert!(store.applied.lock().await.is_empty());
}

#[tokio::test]
async fn custom_visual_validation_cost_and_binding_rejections() {
    let store = Arc::new(Fixture::new(custom_head()));
    let s = store.session();
    for name in MCP_AUTHORING_PREVIEW_TOOLS {
        let result = s
            .call(PROJECT, name, json!({"presentation_ops":[custom(1000)]}))
            .await
            .unwrap();
        assert_eq!(
            result["candidate_checksum"],
            "c62d4711420bfa1cfe0d0052b6fff083d3ee2c4de9f99858f44ccf2126e0e43e"
        );
        let report = &result["cost_report"];
        assert_eq!(
            report["budgets"],
            json!({"render_units":5000,"query_cells":20000})
        );
        assert_eq!(report["visuals"][0]["estimated_render_units"], 3000);
        assert_eq!(report["visuals"][0]["estimated_query_cells"], 2000);
    }
    let mut missing = custom(1000);
    missing["payload"]["properties"] = json!({});
    let mut role = custom(1000);
    role["payload"]["properties"]["custom_visual_spec"]["layers"][0]["y_role"] = json!("tooltip");
    let mut smuggled = custom(1000);
    smuggled["payload"]["intent"] = json!("bar");
    for op in [missing, role, smuggled, custom(50001)] {
        failure(
            &s,
            PROPOSE,
            json!({"presentation_ops":[op]}),
            "MCP_OPERATION_REJECTED",
        )
        .await;
    }
    assert!(store.saved.lock().await.is_empty());
}

#[tokio::test]
async fn high_cost_overrides_grant_for_page_visual_and_arc() {
    let store = Arc::new(Fixture::new(custom_head()));
    store.grant.store(true, SeqCst);
    let s = store.session();
    let mut arc = custom(2501);
    let spec = &mut arc["payload"]["properties"]["custom_visual_spec"];
    spec["schema_version"] = json!("2.0.0");
    spec["layers"] =
        json!([{"mark":"arc","theta_role":"y_axis","color_role":"x_axis","label_role":"x_axis"}]);
    let mut threshold = custom(5000);
    let spec = &mut threshold["payload"]["properties"]["custom_visual_spec"];
    spec["schema_version"] = json!("2.0.0");
    spec["layers"][1] = json!({"mark":"rect","y_min":0,"y_max":10});
    let page = json!({"kind":"add","target":"page","name":"thresholds","payload":{"page_id":"thresholds","name":"Thresholds","visuals":[threshold["payload"]]}});
    for (op, units) in [(custom(1667), 5001), (arc, 5002), (page, 5001)] {
        let result = s
            .call(PROJECT, PROPOSE, json!({"presentation_ops":[op]}))
            .await
            .unwrap();
        assert_eq!(result["status"], "pending");
        assert_eq!(
            result["cost_report"]["totals"]["estimated_render_units"],
            units
        );
    }
    assert_eq!(store.saved.lock().await.len(), 3);
    assert_eq!(store.apply_auth.load(SeqCst), 0);
    assert!(store.applied.lock().await.is_empty());
}

#[tokio::test]
async fn query_cell_boundary_is_independent_of_render_budget() {
    for (points, status) in [(4000, "applied"), (4001, "pending")] {
        let store = Arc::new(Fixture::new(custom_head()));
        store.grant.store(true, SeqCst);
        let mut op = custom(points);
        let spec = &mut op["payload"]["properties"]["custom_visual_spec"];
        spec["schema_version"] = json!("2.0.0");
        spec["layers"].as_array_mut().unwrap().truncate(1);
        for role in ["series", "tooltip", "color"] {
            op["payload"]["properties"]["custom_visual_spec"]["layers"][0]
                [format!("{role}_role")] = json!(role);
            op["payload"]["bindings"]
                .as_array_mut()
                .unwrap()
                .push(json!({"binding_id":role,"field_name":"Region","role":role}));
        }
        let result = store
            .session()
            .call(PROJECT, PROPOSE, json!({"presentation_ops":[op]}))
            .await
            .unwrap();
        assert_eq!(result["status"], status);
        assert_eq!(
            result["cost_report"]["totals"]["estimated_query_cells"],
            points * 5
        );
    }
}
