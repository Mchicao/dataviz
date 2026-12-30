use dataviz_service_identity::identity::{
    BoundaryOutcome, ConfigOutcome, OidcTokenErrorPayload, SelectJwkOutcome, select_jwk,
    validate_boundary_claims, validate_boundary_config, validate_verifier_config,
};
use serde_json::{Value, json};

const PROTOCOL: &str = "dataviz.service_identity.v1";
const MAX_BYTES: usize = 16 * 1024 * 1024;

fn config(request: Value) -> Value {
    assert_eq!(request["protocol"], PROTOCOL);
    assert_eq!(request.as_object().unwrap().len(), 5);
    let strings = |key: &str| {
        let items = request[key].as_array().unwrap();
        assert!(items.len() <= 100_000);
        items
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect::<Vec<_>>()
    };
    let audiences = strings("trusted_audiences");
    let outcome = match request["op"].as_str().unwrap() {
        "validate_verifier_config" => validate_verifier_config(
            request["has_jwks"].as_bool().unwrap(),
            &audiences,
            &strings("algorithms"),
        ),
        "validate_boundary_config" => validate_boundary_config(
            &strings("trusted_issuers"),
            &audiences,
            request["clock_skew_seconds"].as_i64().unwrap(),
        ),
        op => panic!("unknown configuration operation: {op}"),
    };
    match outcome {
        ConfigOutcome::Valid => {
            json!({"protocol": PROTOCOL, "status": "ok", "result": {"valid": true}})
        }
        ConfigOutcome::ValueError(message) => json!({
            "protocol": PROTOCOL, "status": "value_error", "error_class": "ValueError", "message": message
        }),
    }
}

fn replay(input: &[u8], request_bytes: usize, response_bytes: usize) -> Vec<u8> {
    let limits = dataviz_json::Limits {
        max_depth: 64,
        max_nodes: 1_500_000,
        max_string: MAX_BYTES,
        max_number_len: 4400,
    };
    let parsed = if input.len() > request_bytes {
        Err("input_budget")
    } else {
        dataviz_json::parse(input, &limits)
    };
    let response = match parsed {
        Ok(request) => config(request),
        Err(reason) => json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason}),
    };
    dataviz_response::finish_response(PROTOCOL, &response, response_bytes)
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
            r#"{"op":"validate_verifier_config","op":"validate_verifier_config"}"#,
            "json_duplicate_key",
        ),
        ("{}{}", "json_trailing_data"),
        (r#"{"has_jwks":NaN}"#, "json_unexpected_token"),
        (r#"{"has_jwks":1e500}"#, "json_bad_number"),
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
        "protocol": PROTOCOL, "op": "validate_verifier_config", "has_jwks": true,
        "trusted_audiences": ["dataviz-api"], "algorithms": ["RS256"]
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
fn validates_verifier_config_and_forbidden_algorithms() {
    let verify = |algorithms: &[&str]| validate_verifier_config(true, &["dataviz-api"], algorithms);
    assert!(matches!(verify(&["RS256", "ES256"]), ConfigOutcome::Valid));
    assert!(matches!(
        verify(&["RS256", "ES256", "ES384"]),
        ConfigOutcome::Valid
    ));
    assert!(matches!(verify(&["ES512"]), ConfigOutcome::ValueError(_)));
    for (algorithms, forbidden) in [(&["RS256", "HS256"][..], "HS256"), (&["none"][..], "none")] {
        let ConfigOutcome::ValueError(message) = verify(algorithms) else {
            panic!("expected a forbidden algorithm")
        };
        assert_eq!(
            message,
            format!("Algorithm '{forbidden}' is explicitly forbidden.")
        );
    }
}

fn token_error(error: OidcTokenErrorPayload) -> Value {
    json!({
        "protocol": PROTOCOL, "status": "oidc_token_error", "error_class": "OIDCTokenError",
        "error_code": "OIDC_TOKEN_INVALID", "status_code": 401,
        "message": error.message, "warning": error.warning,
    })
}

#[test]
fn validates_jwk_selection_policy() {
    let select = |alg: &str, kid: Value, allowed: &[&str], keys: Value| {
        select_jwk(
            false,
            &json!(alg),
            &kid,
            &json!("https://issuer.test"),
            None,
            allowed,
            json!({"https://issuer.test": keys}).as_object().unwrap(),
        )
    };
    let ok = select(
        "RS256",
        json!("k2"),
        &["RS256", "ES256"],
        json!(["k1", "k2"]),
    );
    let SelectJwkOutcome::Selected { issuer, key_index } = ok else {
        panic!("expected key selection")
    };
    assert_eq!(issuer, "https://issuer.test");
    assert_eq!(key_index, 1);
    for (alg, kid, keys, warning) in [
        (
            "none",
            json!("k1"),
            json!(["k1"]),
            json!({"code": "algorithm_not_permitted"}),
        ),
        (
            "RS256",
            json!(123),
            json!(["k1"]),
            json!({"code": "invalid_kid_type", "kid_type": "int"}),
        ),
        (
            "RS256",
            json!("dup"),
            json!(["dup", "dup"]),
            json!({
                "code": "key_lookup_mismatch", "issuer": "https://issuer.test", "candidate_count": 2
            }),
        ),
    ] {
        let SelectJwkOutcome::TokenError(error) = select(alg, kid, &["RS256"], keys) else {
            panic!("expected token rejection")
        };
        let result = token_error(error);
        assert_eq!(result["status"], "oidc_token_error");
        assert_eq!(result["status_code"], 401);
        assert_eq!(result["error_code"], "OIDC_TOKEN_INVALID");
        assert_eq!(result["message"], "OIDC token failed boundary validation.");
        assert_eq!(result["warning"], warning);
    }
}

const NOW: i64 = 1_767_268_800_000_000;

fn dt(micros: i64) -> Value {
    json!({"kind": "datetime", "micros": micros})
}

#[test]
fn validates_boundary_claims_and_normalizations() {
    let validate = |claims: Value| {
        validate_boundary_claims(
            &["https://auth.test"],
            &["dataviz-api"],
            30,
            NOW,
            claims.as_object().unwrap(),
        )
    };
    let result = validate(json!({
        "sub": "  user-1  ", "iss": "https://auth.test", "aud": ["dataviz-api", "other-api"],
        "exp": dt(NOW + 60_000_000), "nbf": dt(NOW + 10_000_000), "iat": dt(NOW + 20_000_000),
        "tenant_id": " tenant-a ", "scope": "jobs:run unknown:scope dataviz:read",
        "roles": [" analyst ", "", 99, "viewer"], "email": "user@test.example", "email_verified": true,
    }));
    let BoundaryOutcome::Principal(user) = result else {
        panic!("expected a principal")
    };
    assert_eq!(user.id, "user-1");
    assert_eq!(user.tenant_id, "tenant-a");
    assert_eq!(user.scopes, ["dataviz:read", "jobs:run"]);
    assert_eq!(user.roles, ["analyst", "viewer"]);
    assert_eq!(user.email.as_deref(), Some("user@test.example"));

    let claims = json!({
        "sub": "user-1", "iss": "https://auth.test", "aud": "dataviz-api",
        "exp": dt(NOW + 60_000_000), "tenant_id": "tenant-a",
    });
    for unverified in [json!(false), json!("true"), Value::Null] {
        let mut input = claims.clone();
        input["email"] = json!("user@test.example");
        input["email_verified"] = unverified;
        let BoundaryOutcome::Principal(user) = validate(input) else {
            panic!("expected a principal")
        };
        assert_eq!(user.email, None);
    }
    let mut expired = claims;
    expired["exp"] = dt(NOW - 31_000_000);
    let BoundaryOutcome::TokenError(error) = validate(expired) else {
        panic!("expected an expired token")
    };
    let result = token_error(error);
    assert_eq!(result["status"], "oidc_token_error");
    assert_eq!(result["warning"]["code"], "token_expired");
}

#[test]
fn multi_issuer_boundary_scopes_principal_id_by_issuer() {
    let principal_id = |issuer: &str, trusted: &[&str]| {
        let claims = json!({
            "sub": " alice ", "iss": issuer, "aud": "dataviz-api", "exp": dt(NOW + 60_000_000), "tenant_id": "tenant-a",
        });
        let BoundaryOutcome::Principal(user) = validate_boundary_claims(
            trusted,
            &["dataviz-api"],
            0,
            NOW,
            claims.as_object().unwrap(),
        ) else {
            panic!("expected a principal")
        };
        user.id
    };
    let both = ["https://a.test/x#y", "https://b.test"];
    assert_eq!(principal_id(both[0], &both), "https://a.test/x%23y#alice");
    assert_eq!(principal_id(both[1], &both), "https://b.test#alice");
    assert_eq!(principal_id(both[1], &both[1..]), "alice");
}
