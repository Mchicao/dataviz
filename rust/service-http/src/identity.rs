use crate::http::{blocking, parse};
use async_trait::async_trait;
use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, Scope, ServiceError, ServiceResult};
pub use dataviz_service_identity::identity::issuer_scoped_principal_id;
use dataviz_service_identity::identity::{self, BoundaryOutcome, ConfigOutcome, SelectJwkOutcome};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, jwk::Jwk};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[async_trait]
pub trait TokenVerifier: Send + Sync {
    async fn verify(&self, token: &str) -> ServiceResult<Principal>;
}

pub fn token_error() -> ServiceError {
    ServiceError::new(
        identity::DEFAULT_TOKEN_ERROR_MESSAGE,
        401,
        "OIDC_TOKEN_INVALID",
    )
}

pub(crate) async fn authenticate(
    headers: &HeaderMap,
    verifier: &dyn TokenVerifier,
) -> ServiceResult<Principal> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .ok_or_else(token_error)?;
    let token = token.trim();
    if values.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return Err(token_error());
    }
    let p = verifier.verify(token).await?;
    if [&p.tenant_id, &p.id, &p.issuer]
        .iter()
        .any(|v| v.trim().is_empty() || v.contains('\0'))
    {
        return Err(token_error());
    }
    Ok(p)
}

struct Key {
    algorithm: Algorithm,
    decoding: DecodingKey,
}

struct Keys {
    by_issuer: BTreeMap<String, Vec<Key>>,
    ids: Map<String, Value>,
    audiences: Vec<String>,
    algorithms: Vec<String>,
    skew: i64,
}

#[derive(Clone)]
pub struct JwtVerifier(Arc<Keys>);

impl JwtVerifier {
    pub fn new(jwks_by_issuer: Value, audiences: Vec<String>) -> ServiceResult<Self> {
        Self::configured(jwks_by_issuer, audiences, &["RS256", "ES256"], 30)
    }

    pub fn configured(
        jwks_by_issuer: Value,
        audiences: Vec<String>,
        algorithms: &[&str],
        skew: i64,
    ) -> ServiceResult<Self> {
        let bad = || ServiceError::bad_request("Invalid OIDC verifier configuration.");
        let sets = jwks_by_issuer.as_object().ok_or_else(bad)?;
        let trusted = audiences.iter().map(String::as_str).collect::<Vec<_>>();
        if let ConfigOutcome::ValueError(msg) =
            identity::validate_verifier_config(!sets.is_empty(), &trusted, algorithms)
        {
            return Err(ServiceError::bad_request(msg));
        }
        if algorithms.is_empty()
            || algorithms.iter().any(|s| !matches!(*s, "RS256" | "ES256"))
            || !(0..=i32::MAX as i64).contains(&skew)
            || trusted.iter().any(|s| s.trim().is_empty())
        {
            return Err(bad());
        }
        let mut ids = Map::new();
        let mut by_issuer = BTreeMap::new();
        for (issuer, set) in sets {
            let entries = set["keys"].as_array().ok_or_else(bad)?;
            if issuer.trim().is_empty() || issuer != issuer.trim() || entries.is_empty() {
                return Err(bad());
            }
            let mut keys = Vec::new();
            let mut kids = Vec::new();
            for entry in entries {
                let (name, algorithm) = match entry["kty"].as_str() {
                    Some("RSA") => ("RS256", Algorithm::RS256),
                    Some("EC") if entry["crv"] == "P-256" => ("ES256", Algorithm::ES256),
                    _ => return Err(bad()),
                };
                if entry.get("alg").is_some_and(|a| a != name)
                    || entry.get("use").is_some_and(|u| u != "sig")
                    || entry.get("key_ops").is_some_and(|v| {
                        !v.as_array()
                            .is_some_and(|ops| ops.iter().any(|s| s == "verify"))
                    })
                {
                    return Err(bad());
                }
                let jwk: Jwk = serde_json::from_value(entry.clone()).map_err(|_| bad())?;
                let decoding = DecodingKey::from_jwk(&jwk).map_err(|_| bad())?;
                kids.push(json!(jwk.common.key_id));
                keys.push(Key {
                    algorithm,
                    decoding,
                });
            }
            ids.insert(issuer.clone(), Value::Array(kids));
            by_issuer.insert(issuer.clone(), keys);
        }
        Ok(Self(Arc::new(Keys {
            by_issuer,
            ids,
            audiences,
            algorithms: algorithms.iter().map(|s| s.to_string()).collect(),
            skew,
        })))
    }
}

impl Keys {
    fn verify(&self, token: &str) -> ServiceResult<Principal> {
        if token.len() > 65_536 {
            return Err(token_error());
        }
        let mut parts = token.trim().split('.');
        let mut part = || {
            let bytes = URL_SAFE_NO_PAD
                .decode(parts.next().ok_or_else(token_error)?)
                .map_err(|_| token_error())?;
            parse(&bytes, "OIDC_TOKEN_INVALID").map_err(|_| token_error())
        };
        let header = part()?;
        let claims = part()?;
        let (issuer, key) = self.select_key(&header, &claims)?;
        let mut validation = Validation::new(key.algorithm);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&self.audiences);
        validation.set_required_spec_claims(&["sub", "iss", "aud", "exp"]);
        validation.leeway = self.skew as u64;
        validation.validate_nbf = true;
        if validation.leeway >= Utc::now().timestamp().max(0) as u64 {
            return Err(token_error());
        }
        decode::<serde::de::IgnoredAny>(token.trim(), &key.decoding, &validation)
            .map_err(|_| token_error())?;
        self.principal(claims, Utc::now().timestamp_micros())
    }
    fn select_key(&self, header: &Value, claims: &Value) -> ServiceResult<(String, &Key)> {
        let algorithms = self
            .algorithms
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let SelectJwkOutcome::Selected { issuer, key_index } = identity::select_jwk(
            false,
            &header["alg"],
            &header["kid"],
            &claims["iss"],
            None,
            &algorithms,
            &self.ids,
        ) else {
            return Err(token_error());
        };
        let key = self
            .by_issuer
            .get(&issuer)
            .and_then(|keys| keys.get(key_index))
            .ok_or_else(token_error)?;
        Ok((issuer, key))
    }
    fn principal(&self, mut claims: Value, now_micros: i64) -> ServiceResult<Principal> {
        let claims = claims.as_object_mut().ok_or_else(token_error)?;
        for field in ["exp", "iat", "nbf"] {
            if let Some(v) = claims.get_mut(field) {
                let seconds = v
                    .as_f64()
                    .filter(|s| s.is_finite() && s.abs() < 253_402_300_800.0)
                    .ok_or_else(token_error)?;
                *v = json!({"kind":"datetime", "micros":(seconds*1e6).round_ties_even() as i64});
            }
        }
        let issuers = self
            .by_issuer
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let audiences = self
            .audiences
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let BoundaryOutcome::Principal(p) =
            identity::validate_boundary_claims(&issuers, &audiences, self.skew, now_micros, claims)
        else {
            return Err(token_error());
        };
        Ok(Principal {
            id: p.id,
            tenant_id: p.tenant_id,
            issuer: p.issuer,
            audiences: p.audiences.into_iter().collect(),
            scopes: p.scopes.into_iter().filter_map(Scope::parse).collect(),
            roles: p.roles.into_iter().collect(),
            email: p.email,
            expires_at: DateTime::from_timestamp_micros(p.expires_at_micros)
                .ok_or_else(token_error)?,
        })
    }
}

#[async_trait]
impl TokenVerifier for JwtVerifier {
    async fn verify(&self, token: &str) -> ServiceResult<Principal> {
        let keys = self.0.clone();
        let token = token.to_owned();
        blocking(move || keys.verify(&token)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyset() -> Value {
        let key = json!({"kty":"RSA","kid":"first","alg":"RS256","e":"AQAB","n":URL_SAFE_NO_PAD.encode([0x91;256])});
        let mut second = key.clone();
        second["kid"] = json!("second");
        json!({"one":{"keys":[key,second]},"two":{"keys":[key]}})
    }

    #[test]
    fn only_an_unambiguous_key_from_the_claimed_issuer_can_be_used() {
        for alg in ["none", "None", "HS256", "hs512"] {
            assert!(JwtVerifier::configured(keyset(), vec!["aud".into()], &[alg], 0).is_err());
        }
        let verifier = JwtVerifier::new(keyset(), vec!["aud".into()]).unwrap();
        let keys = &verifier.0;
        let first = json!({"iss":"one"});
        let second = json!({"iss":"two"});
        let header = json!({"alg":"RS256"});
        assert!(keys.select_key(&header, &first).is_err());
        assert!(keys.select_key(&header, &second).is_ok());
        let named = json!({"alg":"RS256","kid":"second"});
        assert!(keys.select_key(&named, &first).is_ok());
        assert!(keys.select_key(&named, &second).is_err());
        assert!(keys.select_key(&header, &json!({"iss":"unknown"})).is_err());
        assert!(
            keys.select_key(&json!({"alg":"RS256","kid":12}), &first)
                .is_err()
        );
        assert!(keys.select_key(&json!({"alg":"none"}), &second).is_err());
        let input = format!(
            "{}.{}.AA",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(second.to_string())
        );
        assert_eq!(keys.verify(&input).unwrap_err().status, 401);
    }

    #[test]
    fn signed_claims_still_require_tenant_audience_and_valid_numeric_dates() {
        let verifier =
            JwtVerifier::configured(keyset(), vec!["aud".into()], &["RS256"], 0).unwrap();
        let now = 1_700_000_000_i64;
        let original = json!({"iss":"one","aud":["aud"],"sub":"alice","tenant_id":"tenant","scope":"dataviz:read external","exp":now+60,"nbf":now-60,"iat":now});
        let principal = verifier
            .0
            .principal(original.clone(), now * 1_000_000)
            .unwrap();
        assert_eq!(principal.id, "one#alice");
        assert_eq!(
            principal.scopes,
            std::collections::BTreeSet::from([Scope::Read])
        );
        for (field, value) in [
            ("exp", json!(now - 10)),
            ("iat", json!(now + 1)),
            ("nbf", json!(now + 1)),
            ("exp", json!(true)),
            ("exp", json!({"kind":"datetime","micros":0})),
            ("tenant_id", json!(" ")),
            ("aud", json!("other")),
            ("iss", json!("other")),
        ] {
            let mut claims = original.clone();
            claims[field] = value;
            assert_eq!(
                verifier
                    .0
                    .principal(claims, now * 1_000_000)
                    .unwrap_err()
                    .code,
                "OIDC_TOKEN_INVALID"
            );
        }
    }
}
