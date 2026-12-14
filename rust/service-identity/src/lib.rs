mod identity;

use identity::{
    BoundaryOutcome, ConfigOutcome, OidcTokenErrorPayload, SelectJwkOutcome, select_jwk,
    validate_boundary_claims, validate_boundary_config, validate_verifier_config,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_identity.v1";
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

fn value_error(message: &str) -> Value {
    envelope(
        "value_error",
        json!({
            "error_class": "ValueError",
            "message": message,
        }),
    )
}

fn oidc_token_error(err: OidcTokenErrorPayload) -> Value {
    envelope(
        "oidc_token_error",
        json!({
            "error_class": "OIDCTokenError",
            "error_code": "OIDC_TOKEN_INVALID",
            "status_code": 401,
            "message": err.message,
            "warning": err.warning,
        }),
    )
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_bool_field(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_i64_field(obj: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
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

fn req_object_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, &'static str> {
    obj.get(key)
        .and_then(Value::as_object)
        .ok_or("bad_object_field")
}

fn req_any_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Value, &'static str> {
    obj.get(key).ok_or("missing_field")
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
        "validate_verifier_config" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "has_jwks",
                    "trusted_audiences",
                    "algorithms",
                ],
            )?;
            let has_jwks = req_bool_field(obj, "has_jwks")?;
            let trusted_audiences = req_str_array(obj, "trusted_audiences")?;
            let algorithms = req_str_array(obj, "algorithms")?;
            match validate_verifier_config(has_jwks, &trusted_audiences, &algorithms) {
                ConfigOutcome::Valid => Ok(envelope("ok", json!({"result": {"valid": true}}))),
                ConfigOutcome::ValueError(message) => Ok(value_error(&message)),
            }
        }
        "validate_boundary_config" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "trusted_issuers",
                    "trusted_audiences",
                    "clock_skew_seconds",
                ],
            )?;
            let trusted_issuers = req_str_array(obj, "trusted_issuers")?;
            let trusted_audiences = req_str_array(obj, "trusted_audiences")?;
            let clock_skew_seconds = req_i64_field(obj, "clock_skew_seconds")?;
            match validate_boundary_config(&trusted_issuers, &trusted_audiences, clock_skew_seconds)
            {
                ConfigOutcome::Valid => Ok(envelope("ok", json!({"result": {"valid": true}}))),
                ConfigOutcome::ValueError(message) => Ok(value_error(&message)),
            }
        }
        "select_jwk" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "token_empty",
                    "alg",
                    "kid",
                    "unverified_iss",
                    "unverified_error_type",
                    "allowed_algorithms",
                    "key_ids_by_issuer",
                ],
            )?;
            let token_empty = req_bool_field(obj, "token_empty")?;
            let alg = req_any_field(obj, "alg")?;
            let kid = req_any_field(obj, "kid")?;
            let unverified_iss = req_any_field(obj, "unverified_iss")?;
            let unverified_error_type = opt_str_field(obj, "unverified_error_type")?;
            let allowed_algorithms = req_str_array(obj, "allowed_algorithms")?;
            let key_ids_by_issuer = req_object_field(obj, "key_ids_by_issuer")?;
            match select_jwk(
                token_empty,
                alg,
                kid,
                unverified_iss,
                unverified_error_type,
                &allowed_algorithms,
                key_ids_by_issuer,
            ) {
                SelectJwkOutcome::Selected { issuer, key_index } => Ok(envelope(
                    "ok",
                    json!({"result": {"issuer": issuer, "key_index": key_index}}),
                )),
                SelectJwkOutcome::TokenError(err) => Ok(oidc_token_error(err)),
                SelectJwkOutcome::Rejected(reason) => Err(reason),
            }
        }
        "validate_boundary_claims" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "trusted_issuers",
                    "trusted_audiences",
                    "clock_skew_seconds",
                    "now_micros",
                    "claims",
                ],
            )?;
            let trusted_issuers = req_str_array(obj, "trusted_issuers")?;
            let trusted_audiences = req_str_array(obj, "trusted_audiences")?;
            let clock_skew_seconds = req_i64_field(obj, "clock_skew_seconds")?;
            let now_micros = req_i64_field(obj, "now_micros")?;
            let claims = req_object_field(obj, "claims")?;
            match validate_boundary_claims(
                &trusted_issuers,
                &trusted_audiences,
                clock_skew_seconds,
                now_micros,
                claims,
            ) {
                BoundaryOutcome::Principal(principal) => Ok(envelope(
                    "ok",
                    json!({
                        "result": {
                            "id": principal.id,
                            "tenant_id": principal.tenant_id,
                            "issuer": principal.issuer,
                            "audiences": principal.audiences,
                            "scopes": principal.scopes,
                            "roles": principal.roles,
                            "email": principal.email,
                            "expires_at_micros": principal.expires_at_micros,
                        }
                    }),
                )),
                BoundaryOutcome::TokenError(err) => Ok(oidc_token_error(err)),
                BoundaryOutcome::ValueError(message) => Ok(value_error(&message)),
            }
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

    fn dt(micros: i64) -> Value {
        json!({"kind": "datetime", "micros": micros})
    }

    #[test]
    fn rejects_duplicate_keys_trailing_data_non_finite_and_nesting() {
        let dup = br#"{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":["RS256"],"op":"validate_verifier_config"}"#;
        let out_dup: Value = serde_json::from_slice(&run(dup)).unwrap();
        assert_eq!(out_dup["status"], "rejected");
        assert_eq!(out_dup["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":["RS256"]}{}"#;
        let out_trailing: Value = serde_json::from_slice(&run(trailing)).unwrap();
        assert_eq!(out_trailing["status"], "rejected");
        assert_eq!(out_trailing["reason"], "json_trailing_data");

        let nan_payload = br#"{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":NaN,"trusted_audiences":["a"],"algorithms":["RS256"]}"#;
        let out_nan: Value = serde_json::from_slice(&run(nan_payload)).unwrap();
        assert_eq!(out_nan["status"], "rejected");
        assert_eq!(out_nan["reason"], "json_unexpected_token");

        let inf_float = br#"{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":1e500,"trusted_audiences":["a"],"algorithms":["RS256"]}"#;
        let out_inf: Value = serde_json::from_slice(&run(inf_float)).unwrap();
        assert_eq!(out_inf["status"], "rejected");
        assert_eq!(out_inf["reason"], "json_bad_number");

        let mut nested = String::from(
            r#"{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":"#,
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
            "op": "validate_verifier_config",
            "has_jwks": true,
            "trusted_audiences": ["dataviz-api"],
            "algorithms": ["RS256"],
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
    fn validates_verifier_config_and_forbidden_algorithms() {
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_verifier_config",
            "has_jwks": true,
            "trusted_audiences": ["dataviz-api"],
            "algorithms": ["RS256", "ES256"],
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"]["valid"], true);

        let hs = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_verifier_config",
            "has_jwks": true,
            "trusted_audiences": ["dataviz-api"],
            "algorithms": ["RS256", "HS256"],
        }));
        assert_eq!(hs["status"], "value_error");
        assert_eq!(hs["message"], "Algorithm 'HS256' is explicitly forbidden.");

        let none_alg = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_verifier_config",
            "has_jwks": true,
            "trusted_audiences": ["dataviz-api"],
            "algorithms": ["none"],
        }));
        assert_eq!(none_alg["status"], "value_error");
        assert_eq!(
            none_alg["message"],
            "Algorithm 'none' is explicitly forbidden."
        );
    }

    #[test]
    fn validates_jwk_selection_policy() {
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "select_jwk",
            "token_empty": false,
            "alg": "RS256",
            "kid": "k2",
            "unverified_iss": "https://issuer.test",
            "unverified_error_type": null,
            "allowed_algorithms": ["RS256", "ES256"],
            "key_ids_by_issuer": {"https://issuer.test": ["k1", "k2"]},
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"]["issuer"], "https://issuer.test");
        assert_eq!(ok["result"]["key_index"], 1);

        let bad_alg = call(json!({
            "protocol": PROTOCOL,
            "op": "select_jwk",
            "token_empty": false,
            "alg": "none",
            "kid": "k1",
            "unverified_iss": "https://issuer.test",
            "unverified_error_type": null,
            "allowed_algorithms": ["RS256"],
            "key_ids_by_issuer": {"https://issuer.test": ["k1"]},
        }));
        assert_eq!(bad_alg["status"], "oidc_token_error");
        assert_eq!(bad_alg["status_code"], 401);
        assert_eq!(bad_alg["error_code"], "OIDC_TOKEN_INVALID");
        assert_eq!(bad_alg["warning"]["code"], "algorithm_not_permitted");

        let bad_kid_type = call(json!({
            "protocol": PROTOCOL,
            "op": "select_jwk",
            "token_empty": false,
            "alg": "RS256",
            "kid": 123,
            "unverified_iss": "https://issuer.test",
            "unverified_error_type": null,
            "allowed_algorithms": ["RS256"],
            "key_ids_by_issuer": {"https://issuer.test": ["k1"]},
        }));
        assert_eq!(bad_kid_type["status"], "oidc_token_error");
        assert_eq!(bad_kid_type["warning"]["code"], "invalid_kid_type");
        assert_eq!(bad_kid_type["warning"]["kid_type"], "int");

        let ambiguous = call(json!({
            "protocol": PROTOCOL,
            "op": "select_jwk",
            "token_empty": false,
            "alg": "RS256",
            "kid": "dup",
            "unverified_iss": "https://issuer.test",
            "unverified_error_type": null,
            "allowed_algorithms": ["RS256"],
            "key_ids_by_issuer": {"https://issuer.test": ["dup", "dup"]},
        }));
        assert_eq!(ambiguous["status"], "oidc_token_error");
        assert_eq!(ambiguous["warning"]["code"], "key_lookup_mismatch");
        assert_eq!(ambiguous["warning"]["candidate_count"], 2);
    }

    #[test]
    fn validates_boundary_claims_and_normalizations() {
        let now = 1_767_268_800_000_000i64;
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_boundary_claims",
            "trusted_issuers": ["https://auth.test"],
            "trusted_audiences": ["dataviz-api"],
            "clock_skew_seconds": 30,
            "now_micros": now,
            "claims": {
                "sub": "  user-1  ",
                "iss": "https://auth.test",
                "aud": ["dataviz-api", "other-api"],
                "exp": dt(now + 60_000_000),
                "nbf": dt(now + 10_000_000),
                "iat": dt(now + 20_000_000),
                "tenant_id": " tenant-a ",
                "scope": "jobs:run unknown:scope dataviz:read",
                "roles": [" analyst ", "", 99, "viewer"],
                "email": "user@test.example",
            },
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"]["id"], "user-1");
        assert_eq!(ok["result"]["tenant_id"], "tenant-a");
        assert_eq!(ok["result"]["scopes"], json!(["dataviz:read", "jobs:run"]));
        assert_eq!(ok["result"]["roles"], json!(["analyst", "viewer"]));
        assert_eq!(ok["result"]["email"], "user@test.example");

        let expired = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_boundary_claims",
            "trusted_issuers": ["https://auth.test"],
            "trusted_audiences": ["dataviz-api"],
            "clock_skew_seconds": 30,
            "now_micros": now,
            "claims": {
                "sub": "user-1",
                "iss": "https://auth.test",
                "aud": "dataviz-api",
                "exp": dt(now - 31_000_000),
                "tenant_id": "tenant-a",
            },
        }));
        assert_eq!(expired["status"], "oidc_token_error");
        assert_eq!(expired["warning"]["code"], "token_expired");
    }
    #[test]
    fn multi_issuer_boundary_scopes_principal_id_by_issuer() {
        let now = 1_767_268_800_000_000i64;
        let principal_id = |issuer: &str, trusted: Value| {
            let response = call(json!({
                "protocol": PROTOCOL,
                "op": "validate_boundary_claims",
                "trusted_issuers": trusted,
                "trusted_audiences": ["dataviz-api"],
                "clock_skew_seconds": 0,
                "now_micros": now,
                "claims": {
                    "sub": " alice ",
                    "iss": issuer,
                    "aud": "dataviz-api",
                    "exp": dt(now + 60_000_000),
                    "tenant_id": "tenant-a",
                },
            }));
            assert_eq!(response["status"], "ok");
            response["result"]["id"].as_str().map(str::to_owned)
        };
        let both = json!(["https://a.test/x#y", "https://b.test"]);
        assert_eq!(
            principal_id("https://a.test/x#y", both.clone()).as_deref(),
            Some("https://a.test/x%23y#alice")
        );
        assert_eq!(
            principal_id("https://b.test", both).as_deref(),
            Some("https://b.test#alice")
        );
        assert_eq!(
            principal_id("https://b.test", json!(["https://b.test"])).as_deref(),
            Some("alice")
        );
    }
}
