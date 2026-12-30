use dataviz_pycompat::{split_whitespace, strip};
use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

pub const DEFAULT_TOKEN_ERROR_MESSAGE: &str = "OIDC token failed boundary validation.";
pub const SIGNING_ALGORITHMS: &[&str] = &["RS256", "ES256", "ES384"];

pub enum ConfigOutcome {
    Valid,
    ValueError(String),
}

pub struct OidcTokenErrorPayload {
    pub message: String,
    pub warning: Option<Value>,
}

pub enum SelectJwkOutcome {
    Selected { issuer: String, key_index: usize },
    TokenError(OidcTokenErrorPayload),
    Rejected(&'static str),
}

pub struct PrincipalData {
    pub id: String,
    pub tenant_id: String,
    pub issuer: String,
    pub audiences: Vec<String>,
    pub scopes: Vec<&'static str>,
    pub roles: Vec<String>,
    pub email: Option<String>,
    pub expires_at_micros: i64,
}

pub enum BoundaryOutcome {
    Principal(PrincipalData),
    TokenError(OidcTokenErrorPayload),
    ValueError(String),
}

pub fn issuer_scoped_principal_id(issuer: &str, subject: &str) -> String {
    format!(
        "{}#{subject}",
        issuer.replace('%', "%25").replace('#', "%23")
    )
}

fn is_forbidden_algorithm(alg: &str) -> bool {
    matches!(alg, "none" | "NONE" | "None") || alg.to_ascii_uppercase().starts_with("HS")
}

pub fn validate_verifier_config(
    has_jwks: bool,
    trusted_audiences: &[&str],
    algorithms: &[&str],
) -> ConfigOutcome {
    if !has_jwks {
        return ConfigOutcome::ValueError("jwks_by_issuer must not be empty".to_string());
    }
    if trusted_audiences.is_empty() {
        return ConfigOutcome::ValueError("trusted_audiences must not be empty".to_string());
    }
    for alg in algorithms {
        if is_forbidden_algorithm(alg) {
            return ConfigOutcome::ValueError(format!(
                "Algorithm '{alg}' is explicitly forbidden."
            ));
        }
        if !SIGNING_ALGORITHMS.contains(alg) {
            return ConfigOutcome::ValueError("Unsupported OIDC signing algorithm.".to_string());
        }
    }
    ConfigOutcome::Valid
}

pub fn validate_boundary_config(
    trusted_issuers: &[&str],
    trusted_audiences: &[&str],
    clock_skew_seconds: i64,
) -> ConfigOutcome {
    if trusted_issuers.is_empty() {
        return ConfigOutcome::ValueError("trusted_issuers must not be empty".to_string());
    }
    if trusted_audiences.is_empty() {
        return ConfigOutcome::ValueError("trusted_audiences must not be empty".to_string());
    }
    if clock_skew_seconds < 0 {
        return ConfigOutcome::ValueError("clock_skew_seconds must not be negative".to_string());
    }
    ConfigOutcome::Valid
}

fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(num) => {
            if num.is_i64() || num.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

pub fn select_jwk(
    token_empty: bool,
    alg: &Value,
    kid: &Value,
    unverified_iss: &Value,
    unverified_error_type: Option<&str>,
    allowed_algorithms: &[&str],
    key_ids_by_issuer: &Map<String, Value>,
) -> SelectJwkOutcome {
    if token_empty {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: "Token string must not be empty.".to_string(),
            warning: None,
        });
    }

    let alg_permitted = match alg.as_str() {
        Some(alg_str) => {
            SIGNING_ALGORITHMS.contains(&alg_str) && allowed_algorithms.contains(&alg_str)
        }
        None => false,
    };
    if !alg_permitted {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "algorithm_not_permitted"})),
        });
    }

    if let Some(exc_type) = unverified_error_type {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "signature_validation_failed", "exc_type": exc_type})),
        });
    }

    let Some(issuer) = unverified_iss.as_str() else {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "untrusted_or_missing_issuer"})),
        });
    };
    if issuer.is_empty() {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "untrusted_or_missing_issuer"})),
        });
    }
    let Some(issuer_keys_val) = key_ids_by_issuer.get(issuer) else {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "untrusted_or_missing_issuer"})),
        });
    };
    let Some(issuer_keys) = issuer_keys_val.as_array() else {
        return SelectJwkOutcome::Rejected("bad_key_ids");
    };
    for entry in issuer_keys {
        if !entry.is_null() && !entry.is_string() {
            return SelectJwkOutcome::Rejected("bad_key_ids");
        }
    }

    let candidates: Vec<usize> = match kid {
        Value::Null => (0..issuer_keys.len()).collect(),
        Value::String(kid_str) => issuer_keys
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| match entry.as_str() {
                Some(key_id) if key_id == kid_str => Some(idx),
                _ => None,
            })
            .collect(),
        other => {
            return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
                message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
                warning: Some(json!({
                    "code": "invalid_kid_type",
                    "kid_type": python_type_name(other),
                })),
            });
        }
    };

    if candidates.len() != 1 {
        return SelectJwkOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({
                "code": "key_lookup_mismatch",
                "issuer": issuer,
                "candidate_count": candidates.len(),
            })),
        });
    }

    SelectJwkOutcome::Selected {
        issuer: issuer.to_string(),
        key_index: candidates[0],
    }
}

fn require_string<'a>(
    claims: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a str, OidcTokenErrorPayload> {
    match claims.get(key) {
        Some(Value::String(s)) if !strip(s).is_empty() => Ok(s.as_str()),
        _ => Err(OidcTokenErrorPayload {
            message: format!("OIDC boundary: missing or empty '{key}' claim."),
            warning: None,
        }),
    }
}

fn coerce_audiences(aud_raw: Option<&Value>) -> Result<BTreeSet<String>, OidcTokenErrorPayload> {
    match aud_raw {
        Some(Value::String(s)) if !strip(s).is_empty() => {
            let mut set = BTreeSet::new();
            set.insert(strip(s).to_string());
            Ok(set)
        }
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut set = BTreeSet::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    let trimmed = strip(s);
                    if !trimmed.is_empty() {
                        set.insert(trimmed.to_string());
                    }
                }
            }
            if !set.is_empty() {
                return Ok(set);
            }
            Err(OidcTokenErrorPayload {
                message: "OIDC boundary: missing or empty 'aud' claim.".to_string(),
                warning: None,
            })
        }
        _ => Err(OidcTokenErrorPayload {
            message: "OIDC boundary: missing or empty 'aud' claim.".to_string(),
            warning: None,
        }),
    }
}

fn require_datetime(value: Option<&Value>, key: &str) -> Result<i64, OidcTokenErrorPayload> {
    if let Some(Value::Object(obj)) = value
        && obj.get("kind").and_then(Value::as_str) == Some("datetime")
        && let Some(micros) = obj.get("micros").and_then(Value::as_i64)
    {
        return Ok(micros);
    }
    Err(OidcTokenErrorPayload {
        message: format!("OIDC boundary: '{key}' claim must be a datetime."),
        warning: None,
    })
}

fn map_scope_token(token: &str) -> Option<&'static str> {
    match token {
        "dataviz:read" => Some("dataviz:read"),
        "dataviz:write" => Some("dataviz:write"),
        "jobs:run" => Some("jobs:run"),
        "admin:all" => Some("admin:all"),
        _ => None,
    }
}

fn parse_scopes(scope_raw: Option<&Value>) -> Vec<&'static str> {
    let Some(Value::String(raw)) = scope_raw else {
        return Vec::new();
    };
    split_whitespace(raw)
        .filter_map(map_scope_token)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn parse_roles(roles_raw: Option<&Value>) -> Vec<String> {
    let mut set = BTreeSet::new();
    match roles_raw {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    let trimmed = strip(s);
                    if !trimmed.is_empty() {
                        set.insert(trimmed.to_string());
                    }
                }
            }
        }
        Some(Value::String(raw)) => {
            set.extend(split_whitespace(raw).map(str::to_owned));
        }
        _ => {}
    }
    set.into_iter().collect()
}

pub fn validate_boundary_claims(
    trusted_issuers: &[&str],
    trusted_audiences: &[&str],
    clock_skew_seconds: i64,
    now_micros: i64,
    claims: &Map<String, Value>,
) -> BoundaryOutcome {
    match validate_boundary_config(trusted_issuers, trusted_audiences, clock_skew_seconds) {
        ConfigOutcome::Valid => {}
        ConfigOutcome::ValueError(msg) => return BoundaryOutcome::ValueError(msg),
    }

    let issuer_set: BTreeSet<&str> = trusted_issuers.iter().copied().collect();
    let audience_set: BTreeSet<&str> = trusted_audiences.iter().copied().collect();
    let skew_micros = (clock_skew_seconds as i128) * 1_000_000;
    let now_i128 = now_micros as i128;

    let sub = match require_string(claims, "sub") {
        Ok(v) => v,
        Err(err) => return BoundaryOutcome::TokenError(err),
    };
    let iss = match require_string(claims, "iss") {
        Ok(v) => v,
        Err(err) => return BoundaryOutcome::TokenError(err),
    };

    if !issuer_set.contains(iss) {
        return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "untrusted_issuer", "issuer": iss})),
        });
    }

    let audiences = match coerce_audiences(claims.get("aud")) {
        Ok(v) => v,
        Err(err) => return BoundaryOutcome::TokenError(err),
    };
    if !audiences
        .iter()
        .any(|aud| audience_set.contains(aud.as_str()))
    {
        let aud_list: Vec<String> = audiences.into_iter().collect();
        return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "audience_mismatch", "audiences": aud_list})),
        });
    }

    let exp_micros = match require_datetime(claims.get("exp"), "exp") {
        Ok(v) => v,
        Err(err) => return BoundaryOutcome::TokenError(err),
    };
    if (exp_micros as i128) + skew_micros <= now_i128 {
        return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({
                "code": "token_expired",
                "exp_micros": exp_micros,
                "now_micros": now_micros,
            })),
        });
    }

    if let Some(nbf_raw) = claims.get("nbf")
        && !nbf_raw.is_null()
    {
        let nbf_micros = match require_datetime(Some(nbf_raw), "nbf") {
            Ok(v) => v,
            Err(err) => return BoundaryOutcome::TokenError(err),
        };
        if now_i128 + skew_micros < (nbf_micros as i128) {
            return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
                message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
                warning: Some(json!({
                    "code": "token_not_yet_valid",
                    "nbf_micros": nbf_micros,
                    "now_micros": now_micros,
                })),
            });
        }
    }

    if let Some(iat_raw) = claims.get("iat")
        && !iat_raw.is_null()
    {
        let iat_micros = match require_datetime(Some(iat_raw), "iat") {
            Ok(v) => v,
            Err(err) => return BoundaryOutcome::TokenError(err),
        };
        if (iat_micros as i128) > now_i128 + skew_micros {
            return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
                message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
                warning: Some(json!({
                    "code": "token_issued_in_future",
                    "iat_micros": iat_micros,
                    "now_micros": now_micros,
                })),
            });
        }
    }

    let tenant_id = match claims.get("tenant_id") {
        Some(Value::String(s)) if !strip(s).is_empty() => strip(s).to_string(),
        _ => {
            return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
                message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
                warning: Some(json!({"code": "missing_or_empty_tenant_id"})),
            });
        }
    };

    let scopes = parse_scopes(claims.get("scope"));
    let roles = parse_roles(claims.get("roles"));
    let email = match claims.get("email") {
        Some(Value::String(s)) if claims.get("email_verified") == Some(&Value::Bool(true)) => {
            Some(s.clone())
        }
        _ => None,
    };

    let subject = strip(sub);
    let id = if issuer_set.len() > 1 {
        issuer_scoped_principal_id(strip(iss), subject)
    } else if subject.starts_with(&issuer_scoped_principal_id(strip(iss), "")) {
        return BoundaryOutcome::TokenError(OidcTokenErrorPayload {
            message: DEFAULT_TOKEN_ERROR_MESSAGE.to_string(),
            warning: Some(json!({"code": "ambiguous_subject"})),
        });
    } else {
        subject.to_string()
    };

    BoundaryOutcome::Principal(PrincipalData {
        id,
        tenant_id,
        issuer: strip(iss).to_string(),
        audiences: audiences.into_iter().collect(),
        scopes,
        roles,
        email,
        expires_at_micros: exp_micros,
    })
}

#[test]
fn expiry_is_exclusive_including_the_clock_skew() {
    let claims = json!({"sub":"a","aud":"api","iss":"issuer","tenant_id":"t","exp":{"kind":"datetime","micros":1000000}});
    let validate =
        |now| validate_boundary_claims(&["issuer"], &["api"], 30, now, claims.as_object().unwrap());
    assert!(matches!(
        validate(30_999_999),
        BoundaryOutcome::Principal(_)
    ));
    assert!(matches!(
        validate(31_000_000),
        BoundaryOutcome::TokenError(_)
    ));
}

#[test]
fn claims_strip_and_split_on_python_whitespace() {
    use serde_json::json;

    assert_eq!(
        parse_scopes(Some(&json!("\x1cdataviz:read\x1f"))),
        ["dataviz:read"],
    );
    assert_eq!(
        parse_roles(Some(&json!("\x1cviewer\x1doperator\x1e\x1f"))),
        ["operator", "viewer"],
    );
    let audiences = coerce_audiences(Some(&json!(["\x1caudience\x1f", "\x1d\x1e"])));
    assert!(matches!(audiences, Ok(value) if value == BTreeSet::from(["audience".to_owned()])));
}

#[test]
fn a_single_issuer_refuses_subjects_that_read_as_a_scoped_id() {
    use serde_json::json;

    let answer = |issuers: &[&str], subject: &str| {
        let claims = json!({
            "sub": subject,
            "iss": "https://auth.test",
            "aud": "dataviz-api",
            "exp": {"kind": "datetime", "micros": 60_000_000},
            "tenant_id": "tenant-a",
        });
        match validate_boundary_claims(issuers, &["dataviz-api"], 0, 0, claims.as_object().unwrap())
        {
            BoundaryOutcome::Principal(principal) => principal.id,
            BoundaryOutcome::TokenError(error) => error.warning.unwrap()["code"].to_string(),
            BoundaryOutcome::ValueError(error) => error,
        }
    };
    let single = ["https://auth.test"];
    assert_eq!(
        answer(&single, " https://auth.test#alice"),
        "\"ambiguous_subject\""
    );
    assert_eq!(
        answer(&single, "https://other.test#alice"),
        "https://other.test#alice"
    );
    assert_eq!(
        answer(
            &["https://auth.test", "https://b.test"],
            "https://auth.test#alice"
        ),
        "https://auth.test#https://auth.test#alice"
    );
}
