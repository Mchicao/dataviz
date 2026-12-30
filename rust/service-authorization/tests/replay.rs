use dataviz_service_authorization::authz::{
    AuthoringAction, AuthzOutcome, EffectiveOutcome, Permission, ResourceTarget,
    authorize_apply_authoring, authorize_permission, clean_required_id,
    compute_effective_permissions,
};
use serde_json::{Value, json};

const PROTOCOL: &str = "dataviz.service_authorization.v1";
const MAX_BYTES: usize = 16 * 1024 * 1024;

fn success(result: Value) -> Value {
    json!({"protocol": PROTOCOL, "status": "ok", "result": result})
}

fn rejection(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

fn value_error(message: String) -> Value {
    json!({"protocol": PROTOCOL, "status": "value_error", "error_class": "ValueError", "message": message})
}

fn authorization(outcome: AuthzOutcome) -> Value {
    match outcome {
        AuthzOutcome::Allowed => success(json!({"authorized": true})),
        AuthzOutcome::Denied(error) => json!({
            "protocol": PROTOCOL, "status": "access_denied", "error_class": "AccessDeniedError",
            "error_code": "ACCESS_DENIED", "status_code": 403, "reason": error.reason, "message": error.message,
        }),
        AuthzOutcome::ValueError(message) => value_error(message),
        AuthzOutcome::Rejected(reason) => rejection(reason),
    }
}

fn effective(outcome: EffectiveOutcome) -> Value {
    match outcome {
        EffectiveOutcome::Computed { permissions, scope } => {
            let names: Vec<_> = permissions.into_iter().map(Permission::as_str).collect();
            success(json!({"permissions": names, "scope": scope.as_str()}))
        }
        EffectiveOutcome::ValueError(message) => value_error(message),
        EffectiveOutcome::Rejected(reason) => rejection(reason),
    }
}

fn items(value: &Value) -> &[Value] {
    let array = value.as_array().unwrap();
    assert!(array.len() <= 100_000);
    array
}

fn strings(value: &Value) -> Vec<&str> {
    items(value).iter().map(|s| s.as_str().unwrap()).collect()
}

fn optional(value: &Value) -> Option<&str> {
    (!value.is_null()).then(|| value.as_str().unwrap())
}

fn evaluate(request: &Value) -> Value {
    assert_eq!(request["protocol"], PROTOCOL);
    let op = request["op"].as_str().unwrap();
    let fields = request.as_object().unwrap().len();
    let fields = if let Some(issuer) = request.get("principal_issuer") {
        if let Some(issuer) = optional(issuer) {
            clean_required_id(issuer).unwrap();
        }
        fields - 1
    } else {
        fields
    };
    let principal = request["principal_id"].as_str().unwrap();
    let tenant = request["principal_tenant_id"].as_str().unwrap();
    let resource = ResourceTarget::new(
        request["resource_tenant_id"].as_str().unwrap(),
        request["organization_id"].as_str().unwrap(),
        optional(request.get("project_id").unwrap()),
        optional(request.get("version_id").unwrap()),
    )
    .unwrap();
    let permissions = strings(&request["permission_values"]);
    if op == "authorize_apply_authoring" {
        assert_eq!(fields, 9);
        return authorization(authorize_apply_authoring(
            principal,
            tenant,
            &resource,
            &permissions,
        ));
    }
    let roles = strings(&request["role_values"]);
    if op == "effective_permissions" {
        assert_eq!(fields, 10);
        return effective(compute_effective_permissions(
            principal,
            tenant,
            &resource,
            &roles,
            &permissions,
        ));
    }
    assert_eq!(fields, 11);
    let permission = match op {
        "authorize" => Permission::parse(request["permission"].as_str().unwrap()).unwrap(),
        "authorize_action" => AuthoringAction::parse(request["action"].as_str().unwrap())
            .unwrap()
            .permission(),
        _ => panic!("unknown authorization operation: {op}"),
    };
    authorization(authorize_permission(
        principal,
        tenant,
        &resource,
        permission,
        &roles,
        &permissions,
    ))
}

fn replay(input: &[u8], request_bytes: usize, response_bytes: usize) -> Vec<u8> {
    let limits = dataviz_json::Limits {
        max_depth: 64,
        max_nodes: 1_500_000,
        max_string: MAX_BYTES,
        max_number_len: 4400,
    };
    let result = if input.len() > request_bytes {
        rejection("input_budget")
    } else {
        match dataviz_json::parse(input, &limits) {
            Ok(request) => evaluate(&request),
            Err(reason) => rejection(reason),
        }
    };
    dataviz_response::finish_response(PROTOCOL, &result, response_bytes)
}

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        replay(input, MAX_BYTES, MAX_BYTES)
    });
}

#[test]
fn rejects_duplicate_keys_trailing_data_non_finite_and_nesting() {
    let nested = format!("{}1{}", "[".repeat(70), "]".repeat(70));
    for (input, reason) in [
        (
            r#"{"op":"authorize_apply_authoring","op":"authorize_apply_authoring"}"#,
            "json_duplicate_key",
        ),
        ("{}{}", "json_trailing_data"),
        (r#"{"project_id":NaN}"#, "json_unexpected_token"),
        (r#"{"project_id":1e500}"#, "json_bad_number"),
        (nested.as_str(), "json_depth_budget"),
    ] {
        let result: Value =
            serde_json::from_slice(&replay(input.as_bytes(), MAX_BYTES, MAX_BYTES)).unwrap();
        assert_eq!(
            result,
            json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
        );
    }
}

#[test]
fn enforces_request_and_response_byte_budgets() {
    let input = serde_json::to_vec(&json!({
        "protocol": PROTOCOL, "op": "authorize_apply_authoring", "principal_id": "u1",
        "principal_tenant_id": "t1", "resource_tenant_id": "t1", "organization_id": "o1",
        "project_id": null, "version_id": null, "permission_values": ["apply_authoring"],
    }))
    .unwrap();
    for (request, response, reason) in [(16, 4096, "input_budget"), (4096, 32, "output_budget")] {
        let result: Value = serde_json::from_slice(&replay(&input, request, response)).unwrap();
        assert_eq!(
            result,
            json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
        );
    }
}

#[test]
fn validates_rbac_cross_tenant_and_apply_authoring() {
    let project = ResourceTarget::new("t1", "o1", Some("p1"), None).unwrap();
    let result = effective(compute_effective_permissions(
        "u1",
        "t1",
        &project,
        &["editor"],
        &["publish", "apply_authoring", "unknown_perm"],
    ));
    assert_eq!(result["status"], "ok");
    assert_eq!(result["result"]["scope"], "project");
    assert_eq!(
        result["result"]["permissions"],
        json!([
            "read",
            "write",
            "consume",
            "author",
            "request_publish",
            "publish"
        ])
    );

    let foreign = ResourceTarget::new("t2", "o1", None, None).unwrap();
    let cross = authorization(authorize_permission(
        "u1",
        "t1",
        &foreign,
        Permission::Read,
        &["owner"],
        &["read"],
    ));
    assert_eq!(
        cross,
        json!({
            "protocol": PROTOCOL, "status": "access_denied", "error_class": "AccessDeniedError",
            "error_code": "ACCESS_DENIED", "status_code": 403, "reason": "cross_tenant_denied",
            "message": "Access denied: insufficient role for this resource.",
        })
    );

    let version = ResourceTarget::new("t1", "o1", Some("p1"), Some("v1")).unwrap();
    let permission = AuthoringAction::parse("manage_rls").unwrap().permission();
    assert!(matches!(
        authorize_permission("u1", "t1", &version, permission, &["owner"], &[]),
        AuthzOutcome::Allowed
    ));

    let org = ResourceTarget::new("t1", "o1", None, None).unwrap();
    let AuthzOutcome::Denied(error) =
        authorize_apply_authoring("u1", "t1", &org, &["author", "publish"])
    else {
        panic!("expected denial")
    };
    assert_eq!(error.reason, "missing_apply_authoring");
    assert_eq!(
        error.message,
        "Access denied: direct application requires the apply_authoring permission."
    );

    let invalid = effective(compute_effective_permissions(
        "u1",
        "t1",
        &org,
        &["superadmin"],
        &[],
    ));
    assert_eq!(invalid["status"], "value_error");
    assert_eq!(invalid["error_class"], "ValueError");
    assert_eq!(invalid["message"], "'superadmin' is not a valid Role");
}
