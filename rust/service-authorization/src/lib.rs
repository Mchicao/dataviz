mod authz;

use authz::{
    AuthoringAction, AuthzOutcome, EffectiveOutcome, GrantQuery, Permission, PermissionGrant,
    ResourceTarget, RoleGrant, authorize_apply_authoring, authorize_permission, clean_required_id,
    compute_effective_permissions, evaluate_grants,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_authorization.v1";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = MAX_REQUEST_BYTES;
pub const MAX_ITEMS: usize = 100_000;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn access_denied(reason: &str, message: &str) -> Value {
    envelope(
        "access_denied",
        json!({
            "error_class": "AccessDeniedError",
            "error_code": "ACCESS_DENIED",
            "status_code": 403,
            "reason": reason,
            "message": message,
        }),
    )
}

fn value_error(message: &str) -> Value {
    envelope(
        "value_error",
        json!({
            "error_class": "ValueError",
            "message": message,
        }),
    )
}

fn require_keys_with_optional(
    obj: &Map<String, Value>,
    required: &[&str],
    optional: &[&str],
) -> Result<(), &'static str> {
    if !required.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    if !obj
        .keys()
        .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn maybe_opt_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    match val {
        Value::String(s) => {
            if s.len() > MAX_STRING {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        Value::Null => Ok(None),
        _ => Err("bad_string_field"),
    }
}

fn req_str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    let Some(s) = val.as_str() else {
        return Err("bad_string_field");
    };
    if s.len() > MAX_STRING {
        return Err("string_budget");
    }
    Ok(s)
}

fn opt_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    match val {
        Value::String(s) => {
            if s.len() > MAX_STRING {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        Value::Null => Ok(None),
        _ => Err("bad_string_field"),
    }
}

fn req_str_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<Vec<&'a str>, &'static str> {
    let Some(Value::Array(items)) = obj.get(key) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("array_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_array_item");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s);
    }
    Ok(out)
}

fn parse_role_grants<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Vec<RoleGrant<'a>>, &'static str> {
    let Some(Value::Array(items)) = obj.get(key) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("array_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(entry) = item.as_object() else {
            return Err("bad_assignment_item");
        };
        require_keys_with_optional(
            entry,
            &["tenant_id", "principal_id", "scope", "resource_id", "role"],
            &["issuer"],
        )?;
        out.push(RoleGrant {
            tenant_id: req_str_field(entry, "tenant_id")?,
            principal_id: req_str_field(entry, "principal_id")?,
            issuer: maybe_opt_str_field(entry, "issuer")?,
            scope: req_str_field(entry, "scope")?,
            resource_id: req_str_field(entry, "resource_id")?,
            role: req_str_field(entry, "role")?,
        });
    }
    Ok(out)
}

fn parse_permission_grants<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Vec<PermissionGrant<'a>>, &'static str> {
    let Some(Value::Array(items)) = obj.get(key) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("array_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(entry) = item.as_object() else {
            return Err("bad_assignment_item");
        };
        require_keys_with_optional(
            entry,
            &[
                "tenant_id",
                "principal_id",
                "scope",
                "resource_id",
                "permission",
            ],
            &["issuer"],
        )?;
        out.push(PermissionGrant {
            tenant_id: req_str_field(entry, "tenant_id")?,
            principal_id: req_str_field(entry, "principal_id")?,
            issuer: maybe_opt_str_field(entry, "issuer")?,
            scope: req_str_field(entry, "scope")?,
            resource_id: req_str_field(entry, "resource_id")?,
            permission: req_str_field(entry, "permission")?,
        });
    }
    Ok(out)
}

fn authz_outcome_to_response(outcome: AuthzOutcome) -> Result<Value, &'static str> {
    match outcome {
        AuthzOutcome::Allowed => Ok(envelope("ok", json!({"result": {"authorized": true}}))),
        AuthzOutcome::Denied(denied) => Ok(access_denied(denied.reason, denied.message)),
        AuthzOutcome::ValueError(message) => Ok(value_error(&message)),
        AuthzOutcome::Rejected(reason) => Err(reason),
    }
}

fn parse_resource(obj: &Map<String, Value>) -> Result<ResourceTarget<'_>, &'static str> {
    ResourceTarget::new(
        req_str_field(obj, "resource_tenant_id")?,
        req_str_field(obj, "organization_id")?,
        opt_str_field(obj, "project_id")?,
        opt_str_field(obj, "version_id")?,
    )
}

fn execute_with_limits(input: &[u8], max_request_bytes: usize) -> Result<Value, &'static str> {
    if input.len() > max_request_bytes {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "effective_permissions" => {
            require_keys_with_optional(
                obj,
                &[
                    "protocol",
                    "op",
                    "principal_id",
                    "principal_tenant_id",
                    "resource_tenant_id",
                    "organization_id",
                    "project_id",
                    "version_id",
                    "role_values",
                    "permission_values",
                ],
                &["principal_issuer"],
            )?;
            let principal_id = req_str_field(obj, "principal_id")?;
            if let Some(issuer) = maybe_opt_str_field(obj, "principal_issuer")? {
                clean_required_id(issuer)?;
            }
            let principal_tenant_id = req_str_field(obj, "principal_tenant_id")?;
            let resource = parse_resource(obj)?;
            let role_values = req_str_array(obj, "role_values")?;
            let permission_values = req_str_array(obj, "permission_values")?;
            match compute_effective_permissions(
                principal_id,
                principal_tenant_id,
                &resource,
                &role_values,
                &permission_values,
            ) {
                EffectiveOutcome::Computed { permissions, scope } => {
                    let list: Vec<&'static str> =
                        permissions.into_iter().map(Permission::as_str).collect();
                    Ok(envelope(
                        "ok",
                        json!({"result": {"permissions": list, "scope": scope.as_str()}}),
                    ))
                }
                EffectiveOutcome::ValueError(message) => Ok(value_error(&message)),
                EffectiveOutcome::Rejected(reason) => Err(reason),
            }
        }
        "authorize" => {
            require_keys_with_optional(
                obj,
                &[
                    "protocol",
                    "op",
                    "principal_id",
                    "principal_tenant_id",
                    "resource_tenant_id",
                    "organization_id",
                    "project_id",
                    "version_id",
                    "permission",
                    "role_values",
                    "permission_values",
                ],
                &["principal_issuer"],
            )?;
            let principal_id = req_str_field(obj, "principal_id")?;
            if let Some(issuer) = maybe_opt_str_field(obj, "principal_issuer")? {
                clean_required_id(issuer)?;
            }
            let principal_tenant_id = req_str_field(obj, "principal_tenant_id")?;
            let resource = parse_resource(obj)?;
            let permission_raw = req_str_field(obj, "permission")?;
            let permission = Permission::parse(permission_raw).ok_or("unknown_permission")?;
            let role_values = req_str_array(obj, "role_values")?;
            let permission_values = req_str_array(obj, "permission_values")?;
            authz_outcome_to_response(authorize_permission(
                principal_id,
                principal_tenant_id,
                &resource,
                permission,
                &role_values,
                &permission_values,
            ))
        }
        "authorize_action" => {
            require_keys_with_optional(
                obj,
                &[
                    "protocol",
                    "op",
                    "principal_id",
                    "principal_tenant_id",
                    "resource_tenant_id",
                    "organization_id",
                    "project_id",
                    "version_id",
                    "action",
                    "role_values",
                    "permission_values",
                ],
                &["principal_issuer"],
            )?;
            let principal_id = req_str_field(obj, "principal_id")?;
            if let Some(issuer) = maybe_opt_str_field(obj, "principal_issuer")? {
                clean_required_id(issuer)?;
            }
            let principal_tenant_id = req_str_field(obj, "principal_tenant_id")?;
            let resource = parse_resource(obj)?;
            let action_raw = req_str_field(obj, "action")?;
            let action = AuthoringAction::parse(action_raw).ok_or("unknown_action")?;
            let role_values = req_str_array(obj, "role_values")?;
            let permission_values = req_str_array(obj, "permission_values")?;
            authz_outcome_to_response(authorize_permission(
                principal_id,
                principal_tenant_id,
                &resource,
                action.permission(),
                &role_values,
                &permission_values,
            ))
        }
        "authorize_apply_authoring" => {
            require_keys_with_optional(
                obj,
                &[
                    "protocol",
                    "op",
                    "principal_id",
                    "principal_tenant_id",
                    "resource_tenant_id",
                    "organization_id",
                    "project_id",
                    "version_id",
                    "permission_values",
                ],
                &["principal_issuer"],
            )?;
            let principal_id = req_str_field(obj, "principal_id")?;
            if let Some(issuer) = maybe_opt_str_field(obj, "principal_issuer")? {
                clean_required_id(issuer)?;
            }
            let principal_tenant_id = req_str_field(obj, "principal_tenant_id")?;
            let resource = parse_resource(obj)?;
            let permission_values = req_str_array(obj, "permission_values")?;
            authz_outcome_to_response(authorize_apply_authoring(
                principal_id,
                principal_tenant_id,
                &resource,
                &permission_values,
            ))
        }
        "evaluate_grants" => {
            require_keys_with_optional(
                obj,
                &[
                    "protocol",
                    "op",
                    "tenant_id",
                    "principal_id",
                    "organization_id",
                    "project_id",
                    "version_id",
                    "role_assignments",
                    "permission_assignments",
                ],
                &["issuer"],
            )?;
            let tenant_id = req_str_field(obj, "tenant_id")?;
            let principal_id = req_str_field(obj, "principal_id")?;
            let principal_issuer = maybe_opt_str_field(obj, "issuer")?;
            let organization_id = req_str_field(obj, "organization_id")?;
            let project_id = opt_str_field(obj, "project_id")?;
            let version_id = opt_str_field(obj, "version_id")?;
            let role_assignments = parse_role_grants(obj, "role_assignments")?;
            let permission_assignments = parse_permission_grants(obj, "permission_assignments")?;
            let query = GrantQuery {
                tenant_id,
                principal_id,
                principal_issuer,
                organization_id,
                project_id,
                version_id,
            };
            let (roles, permissions, scope) =
                evaluate_grants(&query, &role_assignments, &permission_assignments)?;
            let role_list: Vec<String> = roles.into_iter().collect();
            let perm_list: Vec<String> = permissions.into_iter().collect();
            Ok(envelope(
                "ok",
                json!({"result": {"roles": role_list, "permissions": perm_list, "scope": scope.as_str()}}),
            ))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run_with_budgets(
    input: &[u8],
    max_request_bytes: usize,
    max_response_bytes: usize,
) -> Vec<u8> {
    let response = match execute_with_limits(input, max_request_bytes) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, max_response_bytes)
}

pub fn run(input: &[u8]) -> Vec<u8> {
    run_with_budgets(input, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(req: Value) -> Value {
        let raw = serde_json::to_vec(&req).unwrap();
        serde_json::from_slice(&run(&raw)).unwrap()
    }

    #[test]
    fn rejects_duplicate_keys_trailing_data_non_finite_and_nesting() {
        let dup = br#"{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":[],"op":"authorize_apply_authoring"}"#;
        let out_dup: Value = serde_json::from_slice(&run(dup)).unwrap();
        assert_eq!(out_dup["status"], "rejected");
        assert_eq!(out_dup["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":[]}{}"#;
        let out_trailing: Value = serde_json::from_slice(&run(trailing)).unwrap();
        assert_eq!(out_trailing["status"], "rejected");
        assert_eq!(out_trailing["reason"], "json_trailing_data");

        let nan_payload = br#"{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":NaN,"version_id":null,"permission_values":[]}"#;
        let out_nan: Value = serde_json::from_slice(&run(nan_payload)).unwrap();
        assert_eq!(out_nan["status"], "rejected");
        assert_eq!(out_nan["reason"], "json_unexpected_token");

        let inf_float = br#"{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":1e500,"version_id":null,"permission_values":[]}"#;
        let out_inf: Value = serde_json::from_slice(&run(inf_float)).unwrap();
        assert_eq!(out_inf["status"], "rejected");
        assert_eq!(out_inf["reason"], "json_bad_number");

        let mut nested = String::from(
            r#"{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":"#,
        );
        for _ in 0..70 {
            nested.push('[');
        }
        nested.push('1');
        for _ in 0..70 {
            nested.push(']');
        }
        nested.push('}');
        let out_nested: Value = serde_json::from_slice(&run(nested.as_bytes())).unwrap();
        assert_eq!(out_nested["status"], "rejected");
        assert_eq!(out_nested["reason"], "json_depth_budget");
    }

    #[test]
    fn enforces_request_and_response_byte_budgets() {
        let req = serde_json::to_vec(&json!({
            "protocol": PROTOCOL,
            "op": "authorize_apply_authoring",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t1",
            "organization_id": "o1",
            "project_id": null,
            "version_id": null,
            "permission_values": ["apply_authoring"],
        }))
        .unwrap();
        let over_req: Value = serde_json::from_slice(&run_with_budgets(&req, 16, 4096)).unwrap();
        assert_eq!(over_req["status"], "rejected");
        assert_eq!(over_req["reason"], "input_budget");

        let over_resp: Value = serde_json::from_slice(&run_with_budgets(&req, 4096, 32)).unwrap();
        assert_eq!(over_resp["status"], "rejected");
        assert_eq!(over_resp["reason"], "output_budget");
    }

    #[test]
    fn validates_rbac_cross_tenant_and_apply_authoring() {
        let eff = call(json!({
            "protocol": PROTOCOL,
            "op": "effective_permissions",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t1",
            "organization_id": "o1",
            "project_id": "p1",
            "version_id": null,
            "role_values": ["editor"],
            "permission_values": ["publish", "apply_authoring", "unknown_perm"],
        }));
        assert_eq!(eff["status"], "ok");
        assert_eq!(eff["result"]["scope"], "project");
        let perms = eff["result"]["permissions"].as_array().unwrap();
        assert!(perms.contains(&json!("read")));
        assert!(perms.contains(&json!("write")));
        assert!(perms.contains(&json!("author")));
        assert!(perms.contains(&json!("request_publish")));
        assert!(perms.contains(&json!("consume")));
        assert!(perms.contains(&json!("publish")));
        assert!(!perms.contains(&json!("apply_authoring")));
        assert!(!perms.contains(&json!("delete")));

        let cross = call(json!({
            "protocol": PROTOCOL,
            "op": "authorize",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t2",
            "organization_id": "o1",
            "project_id": null,
            "version_id": null,
            "permission": "read",
            "role_values": ["owner"],
            "permission_values": ["read"],
        }));
        assert_eq!(cross["status"], "access_denied");
        assert_eq!(cross["error_class"], "AccessDeniedError");
        assert_eq!(cross["error_code"], "ACCESS_DENIED");
        assert_eq!(cross["status_code"], 403);
        assert_eq!(cross["reason"], "cross_tenant_denied");
        assert_eq!(
            cross["message"],
            "Access denied: insufficient role for this resource."
        );

        let action_ok = call(json!({
            "protocol": PROTOCOL,
            "op": "authorize_action",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t1",
            "organization_id": "o1",
            "project_id": "p1",
            "version_id": "v1",
            "action": "manage_rls",
            "role_values": ["owner"],
            "permission_values": [],
        }));
        assert_eq!(action_ok["status"], "ok");

        let apply_denied = call(json!({
            "protocol": PROTOCOL,
            "op": "authorize_apply_authoring",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t1",
            "organization_id": "o1",
            "project_id": null,
            "version_id": null,
            "permission_values": ["author", "publish"],
        }));
        assert_eq!(apply_denied["status"], "access_denied");
        assert_eq!(apply_denied["reason"], "missing_apply_authoring");
        assert_eq!(
            apply_denied["message"],
            "Access denied: direct application requires the apply_authoring permission."
        );

        let bad_role = call(json!({
            "protocol": PROTOCOL,
            "op": "effective_permissions",
            "principal_id": "u1",
            "principal_tenant_id": "t1",
            "resource_tenant_id": "t1",
            "organization_id": "o1",
            "project_id": null,
            "version_id": null,
            "role_values": ["superadmin"],
            "permission_values": [],
        }));
        assert_eq!(bad_role["status"], "value_error");
        assert_eq!(bad_role["error_class"], "ValueError");
        assert_eq!(bad_role["message"], "'superadmin' is not a valid Role");
    }

    #[test]
    fn evaluates_hierarchical_grants_and_artifact_isolation() {
        let out = call(json!({
            "protocol": PROTOCOL,
            "op": "evaluate_grants",
            "tenant_id": "t1",
            "principal_id": "u1",
            "organization_id": "org-1",
            "project_id": "proj-1",
            "version_id": "ver-1",
            "role_assignments": [
                {"tenant_id": "t1", "principal_id": "u1", "scope": "organization", "resource_id": "org-1", "role": "viewer"},
                {"tenant_id": "t1", "principal_id": "u1", "scope": "project", "resource_id": "proj-2", "role": "owner"},
                {"tenant_id": "t1", "principal_id": "u1", "scope": "version", "resource_id": "ver-1", "role": "editor"},
                {"tenant_id": "t2", "principal_id": "u1", "scope": "organization", "resource_id": "org-1", "role": "owner"},
            ],
            "permission_assignments": [
                {"tenant_id": "t1", "principal_id": "u1", "scope": "project", "resource_id": "proj-1", "permission": "apply_authoring"},
                {"tenant_id": "t1", "principal_id": "u1", "scope": "version", "resource_id": "ver-2", "permission": "publish"},
            ],
        }));
        assert_eq!(out["status"], "ok");
        assert_eq!(out["result"]["scope"], "version");
        assert_eq!(out["result"]["roles"], json!(["editor", "viewer"]));
        assert_eq!(out["result"]["permissions"], json!(["apply_authoring"]));
    }

    #[test]
    fn isolates_grants_across_issuers_with_identical_subjects() {
        let issuer_a = "https:\x2f\x2fidp-a.example";
        let issuer_b = "https:\x2f\x2fidp-b.example";
        let grants = json!([
            {"tenant_id": "t1", "principal_id": "alice", "issuer": issuer_a, "scope": "project", "resource_id": "p1", "role": "owner"},
        ]);
        let perms = json!([
            {"tenant_id": "t1", "principal_id": "alice", "issuer": issuer_a, "scope": "project", "resource_id": "p1", "permission": "publish"},
        ]);
        let allowed = call(json!({
            "protocol": PROTOCOL,
            "op": "evaluate_grants",
            "tenant_id": "t1",
            "principal_id": "alice",
            "issuer": issuer_a,
            "organization_id": "org-1",
            "project_id": "p1",
            "version_id": null,
            "role_assignments": grants,
            "permission_assignments": perms,
        }));
        assert_eq!(allowed["status"], "ok");
        assert_eq!(allowed["result"]["roles"], json!(["owner"]));
        assert_eq!(allowed["result"]["permissions"], json!(["publish"]));

        let foreign_issuer = call(json!({
            "protocol": PROTOCOL,
            "op": "evaluate_grants",
            "tenant_id": "t1",
            "principal_id": "alice",
            "issuer": issuer_b,
            "organization_id": "org-1",
            "project_id": "p1",
            "version_id": null,
            "role_assignments": grants,
            "permission_assignments": perms,
        }));
        assert_eq!(foreign_issuer["status"], "ok");
        assert_eq!(foreign_issuer["result"]["roles"], json!([]));
        assert_eq!(foreign_issuer["result"]["permissions"], json!([]));
    }
}
