use crate::http::{blocking, parse};
use async_trait::async_trait;
use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, Scope, ServiceError, ServiceResult};
pub use dataviz_service_identity::identity::issuer_scoped_principal_id;
use dataviz_service_identity::identity::{self, BoundaryOutcome, ConfigOutcome, SelectJwkOutcome};
use jsonwebtoken::{
    Algorithm, DecodingKey, DecodingKeyKind, Validation,
    crypto::CryptoProvider,
    decode,
    jwk::{Jwk, ThumbprintHash},
};
use reqwest::{Client, Url, redirect};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const MAX_JWKS_BYTES: usize = 256 * 1024;
const REFRESH_COOLDOWN: Duration = Duration::from_secs(60);

fn bad_config() -> ServiceError {
    ServiceError::bad_request("Invalid OIDC verifier configuration.")
}

pub fn parse_issuer_keys(bytes: &[u8]) -> ServiceResult<Value> {
    parse(bytes, "INVALID_OIDC_CONFIGURATION").map_err(|_| bad_config())
}

pub(crate) fn oidc_detail(code: &str) -> Option<&'static str> {
    match code {
        "OIDC_TOKEN_INVALID" => Some(identity::DEFAULT_TOKEN_ERROR_MESSAGE),
        "OIDC_TENANT_REQUIRED" => {
            Some("Select an organization or ask an administrator to add you to one.")
        }
        "OIDC_ROLE_REQUIRED" => {
            Some("Accept a workspace invitation or ask an administrator for access.")
        }
        "OIDC_ACCESS_DENIED" => {
            Some("Access is unavailable for this organization. Contact your administrator.")
        }
        _ => None,
    }
}

pub(crate) fn onboarding_error(code: &str) -> ServiceError {
    crate::http::explained(403, code, oidc_detail(code).unwrap_or_default().to_owned())
}

pub(crate) fn tenant_error(error: ServiceError, tenant: &str) -> ServiceError {
    match (error.status, error.code.as_str()) {
        (404, "RESOURCE_NOT_FOUND")
            if error.message == ServiceError::not_found("Tenant", tenant).message =>
        {
            onboarding_error("OIDC_ACCESS_DENIED")
        }
        (403, "ACCESS_DENIED") if error.message == "Access denied. Tenant is suspended." => {
            onboarding_error("OIDC_ACCESS_DENIED")
        }
        (500, "INTERNAL_ERROR") => ServiceError::database_busy(),
        _ => error,
    }
}

#[async_trait]
pub trait TokenVerifier: Send + Sync {
    fn oidc(&self) -> bool {
        false
    }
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
    thumbprint: String,
}

struct KeySet {
    keys: Vec<Arc<Key>>,
    ids: Map<String, Value>,
}

struct Refresh {
    uri: Url,
    last_attempt: Mutex<Option<Instant>>,
    client: Client,
}

impl Refresh {
    fn new(value: &Value) -> ServiceResult<Self> {
        let uri = Url::parse(value.as_str().ok_or_else(bad_config)?).map_err(|_| bad_config())?;
        let internal = match uri.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private(),
            Some(url::Host::Ipv6(ip)) => {
                ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
            }
            Some(url::Host::Domain(name)) => {
                name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }
            None => return Err(bad_config()),
        };
        if !(uri.scheme() == "https" || (uri.scheme() == "http" && internal))
            || !uri.username().is_empty()
            || uri.password().is_some()
            || uri.fragment().is_some()
        {
            return Err(bad_config());
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| bad_config())?;
        Ok(Self {
            uri,
            client,
            last_attempt: Mutex::new(None),
        })
    }

    async fn fetch(&self) -> ServiceResult<Vec<u8>> {
        let mut response = self
            .client
            .get(self.uri.clone())
            .send()
            .await
            .map_err(|_| token_error())?;
        if response.status() != reqwest::StatusCode::OK
            || response
                .content_length()
                .is_some_and(|len| len > MAX_JWKS_BYTES as u64)
        {
            return Err(token_error());
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| token_error())? {
            if chunk.len() > MAX_JWKS_BYTES - data.len() {
                return Err(token_error());
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }
}

struct Issuer {
    tenants: BTreeSet<String>,
    refresh: Option<Refresh>,
}

struct Keys {
    issuers: BTreeMap<String, Issuer>,
    sets: RwLock<BTreeMap<String, Arc<KeySet>>>,
    audiences: Vec<String>,
    algorithms: Vec<String>,
    skew: i64,
}

#[derive(Clone)]
pub struct JwtVerifier(Arc<Keys>);

impl JwtVerifier {
    pub fn new(jwks_by_issuer: Value, audiences: Vec<String>) -> ServiceResult<Self> {
        Self::configured(jwks_by_issuer, audiences, identity::SIGNING_ALGORITHMS, 30)
    }

    pub fn configured(
        jwks_by_issuer: Value,
        audiences: Vec<String>,
        algorithms: &[&str],
        skew: i64,
    ) -> ServiceResult<Self> {
        let bad = bad_config;
        let sets = jwks_by_issuer.as_object().ok_or_else(bad)?;
        let trusted = audiences.iter().map(String::as_str).collect::<Vec<_>>();
        if let ConfigOutcome::ValueError(msg) =
            identity::validate_verifier_config(!sets.is_empty(), &trusted, algorithms)
        {
            return Err(ServiceError::bad_request(msg));
        }
        if algorithms.is_empty()
            || !(0..=i32::MAX as i64).contains(&skew)
            || trusted.iter().any(|s| s.trim().is_empty())
        {
            return Err(bad());
        }
        let mut issuers = BTreeMap::new();
        let invalid_tenants =
            || ServiceError::bad_request("Configure disjoint tenant_ids for every OIDC issuer.");
        let mut assigned = BTreeSet::new();
        let mut by_issuer = BTreeMap::new();
        for (issuer, set) in sets {
            let mut tenants = BTreeSet::new();
            if let Some(ids) = set.get("tenant_ids") {
                for value in ids.as_array().ok_or_else(invalid_tenants)? {
                    let id = value.as_str().ok_or_else(invalid_tenants)?;
                    if id.is_empty()
                        || id.trim() != id
                        || id == "*"
                        || id.contains(char::is_control)
                        || !assigned.insert(id)
                    {
                        return Err(invalid_tenants());
                    }
                    tenants.insert(id.to_owned());
                }
                if tenants.is_empty() {
                    return Err(invalid_tenants());
                }
            } else if sets.len() > 1 {
                return Err(invalid_tenants());
            }
            let refresh = set.get("jwks_uri").map(Refresh::new).transpose()?;
            issuers.insert(issuer.clone(), Issuer { tenants, refresh });
            let keys = KeySet::read(issuer, set)?;
            keys.install(issuer, &mut by_issuer)?;
        }
        Ok(Self(Arc::new(Keys {
            issuers,
            sets: RwLock::new(by_issuer),
            audiences,
            algorithms: algorithms.iter().map(|s| s.to_string()).collect(),
            skew,
        })))
    }
}

impl KeySet {
    fn read(issuer: &str, set: &Value) -> ServiceResult<Self> {
        let bad = bad_config;
        let entries = set["keys"].as_array().ok_or_else(bad)?;
        if issuer.trim().is_empty()
            || issuer != issuer.trim()
            || issuer.contains(char::is_control)
            || entries.is_empty()
            || entries.len() > 128
        {
            return Err(bad());
        }
        let mut ids = Map::new();
        let mut keys = Vec::new();
        let mut kids = Vec::new();
        for entry in entries {
            let (name, algorithm) = match entry["kty"].as_str() {
                Some("RSA") => ("RS256", Algorithm::RS256),
                Some("EC") if entry["crv"] == "P-256" => ("ES256", Algorithm::ES256),
                Some("EC") if entry["crv"] == "P-384" => ("ES384", Algorithm::ES384),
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
            match decoding.kind() {
                DecodingKeyKind::RsaModulusExponent { n, e } => {
                    if [n, e].iter().any(|bytes| {
                        bytes.is_empty()
                            || bytes[0] == 0
                            || bytes.last().is_some_and(|b| b & 1 == 0)
                    }) || e == &[1]
                    {
                        return Err(bad());
                    }
                }
                DecodingKeyKind::SecretOrDer(_) => {
                    if entry["x"].as_str().map(str::len) != entry["y"].as_str().map(str::len) {
                        return Err(bad());
                    }
                    let provider = CryptoProvider::try_get_default().ok_or_else(bad)?;
                    (provider.verifier_factory)(&algorithm, &decoding).map_err(|_| bad())?;
                }
            }
            let kid = json!(jwk.common.key_id);
            if kids.contains(&kid) || kid.as_str().is_some_and(|id| id.trim().is_empty()) {
                return Err(bad());
            }
            kids.push(kid);
            keys.push(Arc::new(Key {
                algorithm,
                decoding,
                thumbprint: jwk.thumbprint(ThumbprintHash::SHA256).map_err(|_| bad())?,
            }));
        }
        ids.insert(issuer.to_owned(), Value::Array(kids));
        Ok(Self { keys, ids })
    }

    fn install(self, issuer: &str, sets: &mut BTreeMap<String, Arc<KeySet>>) -> ServiceResult<()> {
        if sets.iter().any(|(name, set)| {
            name != issuer
                && set.keys.iter().any(|other| {
                    self.keys
                        .iter()
                        .any(|key| key.thumbprint == other.thumbprint)
                })
        }) {
            return Err(bad_config());
        }
        sets.insert(issuer.to_owned(), Arc::new(self));
        Ok(())
    }
}

impl Keys {
    fn parts(token: &str) -> ServiceResult<(Value, Value)> {
        let mut parts = token.trim().split('.');
        let mut part = || {
            let bytes = URL_SAFE_NO_PAD
                .decode(parts.next().ok_or_else(token_error)?)
                .map_err(|_| token_error())?;
            parse(&bytes, "OIDC_TOKEN_INVALID").map_err(|_| token_error())
        };
        let header = part()?;
        let claims = part()?;
        if parts.next().is_none_or(str::is_empty) || parts.next().is_some() {
            return Err(token_error());
        }
        Ok((header, claims))
    }

    fn validate(&self, token: &str, claims: Value, key: &Key) -> ServiceResult<Principal> {
        let issuer = claims["iss"].as_str().ok_or_else(token_error)?;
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

    fn select_key(&self, header: &Value, claims: &Value) -> ServiceResult<Arc<Key>> {
        let issuer = claims["iss"].as_str().ok_or_else(token_error)?;
        let set = self
            .sets
            .read()
            .map_err(|_| token_error())?
            .get(issuer)
            .cloned()
            .ok_or_else(token_error)?;
        let algorithms = self
            .algorithms
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let SelectJwkOutcome::Selected { key_index, .. } = identity::select_jwk(
            false,
            &header["alg"],
            &header["kid"],
            &claims["iss"],
            None,
            &algorithms,
            &set.ids,
        ) else {
            return Err(token_error());
        };
        set.keys.get(key_index).cloned().ok_or_else(token_error)
    }

    async fn rotate(
        self: &Arc<Self>,
        token: String,
        header: Value,
        claims: Value,
    ) -> ServiceResult<Principal> {
        let issuer = claims["iss"].as_str().ok_or_else(token_error)?.to_owned();
        let refresh = self
            .issuers
            .get(&issuer)
            .and_then(|entry| entry.refresh.as_ref())
            .ok_or_else(token_error)?;
        if header["kid"].as_str().is_none_or(|id| id.trim().is_empty())
            || !self.algorithms.iter().any(|alg| header["alg"] == *alg)
        {
            return Err(token_error());
        }
        let mut last = refresh.last_attempt.lock().await;
        let keys = self.clone();
        if let Ok(key) = self.select_key(&header, &claims) {
            drop(last);
            return blocking(move || keys.validate(&token, claims, &key)).await;
        }
        if last.is_some_and(|when| when.elapsed() < REFRESH_COOLDOWN) {
            return Err(token_error());
        }
        *last = Some(Instant::now());
        let bytes = refresh.fetch().await?;
        blocking(move || {
            let document = parse_issuer_keys(&bytes).map_err(|_| token_error())?;
            let next = KeySet::read(&issuer, &document).map_err(|_| token_error())?;
            {
                let mut sets = keys.sets.write().map_err(|_| token_error())?;
                next.install(&issuer, &mut sets)
                    .map_err(|_| token_error())?;
            }
            let key = keys.select_key(&header, &claims)?;
            keys.validate(&token, claims, &key)
        })
        .await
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
        let issuers = self.issuers.keys().map(String::as_str).collect::<Vec<_>>();
        let audiences = self
            .audiences
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let p = match identity::validate_boundary_claims(
            &issuers, &audiences, self.skew, now_micros, claims,
        ) {
            BoundaryOutcome::Principal(p) => p,
            BoundaryOutcome::TokenError(error)
                if error
                    .warning
                    .as_ref()
                    .is_some_and(|w| w["code"] == "missing_or_empty_tenant_id")
                    && claims
                        .get("tenant_id")
                        .is_none_or(|v| v.is_null() || v.is_string()) =>
            {
                return Err(onboarding_error("OIDC_TENANT_REQUIRED"));
            }
            _ => return Err(token_error()),
        };
        let issuer = self.issuers.get(&p.issuer).ok_or_else(token_error)?;
        if !issuer.tenants.is_empty() && !issuer.tenants.contains(&p.tenant_id) {
            return Err(onboarding_error("OIDC_ACCESS_DENIED"));
        }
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
    fn oidc(&self) -> bool {
        true
    }

    async fn verify(&self, token: &str) -> ServiceResult<Principal> {
        if token.len() > 65_536 {
            return Err(token_error());
        }
        let keys = self.0.clone();
        let token = token.to_owned();
        let result = blocking(move || {
            let (header, claims) = Keys::parts(&token)?;
            match keys.select_key(&header, &claims) {
                Ok(key) => keys.validate(&token, claims, &key).map(Ok),
                Err(_) => Ok(Err((token, header, claims))),
            }
        })
        .await?;
        match result {
            Ok(p) => Ok(p),
            Err((token, header, claims)) => self.0.rotate(token, header, claims).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyset() -> Value {
        let key = json!({"kty":"RSA","kid":"first","alg":"RS256","e":"AQAB","n":URL_SAFE_NO_PAD.encode([0x91;256])});
        let mut second = key.clone();
        second["kid"] = json!("second");
        let mut other = key.clone();
        other["n"] = json!(URL_SAFE_NO_PAD.encode([0x93; 256]));
        json!({"one":{"tenant_ids":["tenant"],"keys":[key,second]},"two":{"tenant_ids":["other"],"keys":[other]}})
    }

    #[test]
    fn issuer_tenant_bindings_cannot_be_missing_or_overlap() {
        for tenants in [
            Value::Null,
            json!([]),
            json!(["tenant"]),
            json!(["*"]),
            json!([" other "]),
        ] {
            let mut sets = keyset();
            sets["two"]["tenant_ids"] = tenants;
            assert!(JwtVerifier::new(sets, vec!["aud".into()]).is_err());
        }
        let mut sets = keyset();
        sets["two"].as_object_mut().unwrap().remove("tenant_ids");
        assert!(JwtVerifier::new(sets, vec!["aud".into()]).is_err());
    }

    #[test]
    fn separate_issuers_cannot_share_signing_material() {
        let mut sets = keyset();
        sets["two"]["keys"][0]["n"] = sets["one"]["keys"][0]["n"].clone();
        assert!(JwtVerifier::new(sets.clone(), vec!["aud".into()]).is_err());
        let mut padded = vec![0];
        padded.extend([0x91; 256]);
        sets["two"]["keys"][0]["n"] = json!(URL_SAFE_NO_PAD.encode(padded));
        assert!(JwtVerifier::new(sets, vec!["aud".into()]).is_err());
    }

    #[test]
    fn invalid_curve_points_are_rejected_before_replacing_a_trusted_set() {
        for (curve, width) in [("P-256", 32), ("P-384", 48)] {
            let zero = URL_SAFE_NO_PAD.encode(vec![0; width]);
            let set = json!({"keys":[{"kty":"EC","crv":curve,"x":zero,"y":zero}]});
            assert!(KeySet::read("issuer", &set).is_err());
        }
    }

    #[test]
    fn signed_tenant_claim_must_belong_to_its_issuer() {
        let verifier = JwtVerifier::new(keyset(), vec!["aud".into()]).unwrap();
        for tenant in ["other", "unassigned"] {
            let claims = json!({"iss":"one","sub":"alice","aud":"aud","exp":1000,"tenant_id":tenant,"roles":["owner"]});
            let e = verifier.0.principal(claims, 0).unwrap_err();
            assert_eq!((e.status, e.code.as_str()), (403, "OIDC_ACCESS_DENIED"));
        }
    }

    #[test]
    fn only_a_valid_identity_can_get_onboarding_errors() {
        let verifier = JwtVerifier::new(keyset(), vec!["aud".into()]).unwrap();
        let mut claims = json!({"iss":"one","sub":"alice","aud":"aud","exp":1000});
        assert_eq!(
            verifier.0.principal(claims.clone(), 0).unwrap_err().code,
            "OIDC_TENANT_REQUIRED"
        );
        claims["aud"] = json!("wrong");
        assert_eq!(
            verifier.0.principal(claims, 0).unwrap_err().code,
            "OIDC_TOKEN_INVALID"
        );
    }

    #[test]
    fn refresh_accepts_only_internal_http_or_https() {
        for uri in [
            "http://logto:3001/oidc/jwks",
            "http://127.0.0.1/keys",
            "http://10.0.0.1/keys",
            "http://172.31.255.255/keys",
            "http://192.168.1.2/keys",
            "http://[::1]/keys",
            "http://[fd00::1]/keys",
            "http://[fe80::1]/keys",
            "https://id.example/keys",
        ] {
            assert!(Refresh::new(&json!(uri)).is_ok(), "{uri}");
        }
        for uri in [
            "http://logto.example/keys",
            "http://logto./keys",
            "http://192.0.2.10/keys",
            "http://172.32.0.1/keys",
            "http://[2001:db8::1]/keys",
            "http://1server/keys",
        ] {
            assert!(Refresh::new(&json!(uri)).is_err(), "{uri}");
        }
    }

    #[test]
    fn insecure_or_ambiguous_refresh_settings_are_refused() {
        for uri in [
            "http://example.test/keys",
            "file:///keys",
            "https://user@example.test/key",
            "https://example.test/key#bad",
            "http://127.0.0.1.example.test/keys",
        ] {
            let mut sets = keyset();
            sets["one"]["jwks_uri"] = json!(uri);
            assert!(JwtVerifier::new(sets, vec!["aud".into()]).is_err());
        }
    }

    fn signing_key() -> jsonwebtoken::EncodingKey {
        ec_signer(Algorithm::ES256)
    }

    fn ec_signer(algorithm: Algorithm) -> jsonwebtoken::EncodingKey {
        let (prefix, blocks) = match algorithm {
            Algorithm::ES256 => (
                "3041020100301306072a8648ce3d020106082a8648ce3d030107042730250201010420",
                2,
            ),
            Algorithm::ES384 => (
                "304e020100301006072a8648ce3d020106052b81040022043730350201010430",
                3,
            ),
            _ => unreachable!(),
        };
        let mut der = hex::decode(prefix).unwrap();
        der.push(1);
        for _ in 0..blocks {
            der.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        }
        der.pop();
        jsonwebtoken::EncodingKey::from_ec_der(&der)
    }

    #[tokio::test]
    async fn logto_p384_signatures_require_the_matching_curve_and_algorithm() {
        let signing = ec_signer(Algorithm::ES384);
        let mut jwk = Jwk::from_encoding_key(&signing, Algorithm::ES384).unwrap();
        jwk.common.key_id = Some("logto".into());
        let mut header = jsonwebtoken::Header::new(Algorithm::ES384);
        header.kid = Some("logto".into());
        let claims = json!({"iss":"one","sub":"alice","aud":"aud","tenant_id":"tenant","exp":Utc::now().timestamp()+60});
        let token = jsonwebtoken::encode(&header, &claims, &signing).unwrap();
        let settings = json!({"one":{"keys":[jwk]}});
        let verifier = JwtVerifier::new(settings.clone(), vec!["aud".into()]).unwrap();
        assert_eq!(verifier.verify(&token).await.unwrap().id, "alice");
        let restricted =
            JwtVerifier::configured(settings.clone(), vec!["aud".into()], &["ES256"], 30).unwrap();
        assert!(restricted.verify(&token).await.is_err());
        let mut mixed = settings.clone();
        mixed["one"]["keys"][0]
            .as_object_mut()
            .unwrap()
            .remove("alg");
        mixed["one"]["keys"]
            .as_array_mut()
            .unwrap()
            .push(keyset()["one"]["keys"][0].clone());
        let verifier = JwtVerifier::new(mixed, vec!["aud".into()]).unwrap();
        assert_eq!(verifier.verify(&token).await.unwrap().id, "alice");
        let small = signing_key();
        let mut p256 = Jwk::from_encoding_key(&small, Algorithm::ES256).unwrap();
        p256.common.key_id = Some("logto".into());
        let other = JwtVerifier::new(json!({"one":{"keys":[p256]}}), vec!["aud".into()]).unwrap();
        assert!(other.verify(&token).await.is_err());
        header.alg = Algorithm::ES256;
        let wrong = jsonwebtoken::encode(&header, &claims, &small).unwrap();
        assert!(verifier.verify(&wrong).await.is_err());
        for (mut key, algorithm) in [(json!(jwk), "ES256"), (json!(p256), "ES384")] {
            key["alg"] = json!(algorithm);
            assert!(JwtVerifier::new(json!({"one":{"keys":[key]}}), vec!["aud".into()]).is_err());
        }
    }

    #[tokio::test]
    async fn signed_claims_enforce_exact_issuer_audience_expiry_and_verified_email() {
        let signing = signing_key();
        let jwk = Jwk::from_encoding_key(&signing, Algorithm::ES256).unwrap();
        let verifier =
            JwtVerifier::new(json!({"issuer":{"keys":[jwk]}}), vec!["api".into()]).unwrap();
        let header = jsonwebtoken::Header::new(Algorithm::ES256);
        let sign = |claims: &Value| jsonwebtoken::encode(&header, claims, &signing).unwrap();
        let now = Utc::now().timestamp();
        let mut claims = json!({"iss":"issuer","sub":"alice","aud":["other","api"],"exp":now+60,"tenant_id":"tenant","email":"user@example.test"});
        for (field, value) in [
            ("iss", json!("issuer/")),
            ("aud", json!("other")),
            ("aud", json!(" api ")),
            ("exp", json!(now - 60)),
            ("nbf", json!(now + 120)),
            ("iat", json!(now + 120)),
        ] {
            let mut invalid = claims.clone();
            invalid[field] = value;
            assert_eq!(
                verifier.verify(&sign(&invalid)).await.unwrap_err().code,
                "OIDC_TOKEN_INVALID",
                "{field}"
            );
        }
        for flag in [Value::Null, json!(false), json!("true"), json!(true)] {
            claims["email_verified"] = flag.clone();
            let principal = verifier.verify(&sign(&claims)).await.unwrap();
            assert_eq!(
                principal.email.as_deref(),
                (flag == true).then_some("user@example.test")
            );
        }
    }

    #[tokio::test]
    async fn unknown_kid_rotates_from_the_configured_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/keys", listener.local_addr().unwrap());
        let mut sets = keyset();
        sets["one"]["jwks_uri"] = json!(uri);
        let signing = signing_key();
        let mut jwk = Jwk::from_encoding_key(&signing, Algorithm::ES256).unwrap();
        jwk.common.key_id = Some("rotated".into());
        let mut conflicting = sets.clone();
        conflicting["two"]["keys"] = json!([jwk]);
        let rejected = JwtVerifier::new(conflicting, vec!["aud".into()]).unwrap();
        let verifier = JwtVerifier::new(sets, vec!["aud".into()]).unwrap();
        let body =
            json!({"keys":[jwk],"tenant_ids":["other"],"jwks_uri":"http://untrusted.example/keys"})
                .to_string();
        let app =
            axum::Router::new().route("/keys", axum::routing::get(move || async move { body }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut header = jsonwebtoken::Header::new(Algorithm::ES256);
        header.kid = Some("rotated".into());
        let claims = json!({"iss":"one","aud":"aud","sub":"alice","roles":["viewer"],"tenant_id":"tenant","exp":Utc::now().timestamp()+60});
        let token = jsonwebtoken::encode(&header, &claims, &signing).unwrap();
        assert_eq!(
            rejected.verify(&token).await.unwrap_err().code,
            "OIDC_TOKEN_INVALID"
        );
        assert!(
            rejected
                .0
                .select_key(&json!({"alg":"RS256","kid":"first"}), &claims)
                .is_ok()
        );
        let mut forged_header = header.clone();
        forged_header.kid = Some("unknown".into());
        let forged = jsonwebtoken::encode(&forged_header, &claims, &signing_key()).unwrap();
        assert_eq!(
            verifier.verify(&forged).await.unwrap_err().code,
            "OIDC_TOKEN_INVALID"
        );
        server.abort();
        assert_eq!(verifier.verify(&token).await.unwrap().id, "one#alice");
        let mut unassigned = claims.clone();
        unassigned.as_object_mut().unwrap().remove("tenant_id");
        let first = jsonwebtoken::encode(&header, &unassigned, &signing).unwrap();
        for _ in 0..2 {
            assert_eq!(
                verifier.verify(&first).await.unwrap_err().code,
                "OIDC_TENANT_REQUIRED"
            );
        }
        let mut foreign = claims;
        foreign["tenant_id"] = json!("other");
        let foreign = jsonwebtoken::encode(&header, &foreign, &signing).unwrap();
        assert_eq!(
            verifier.verify(&foreign).await.unwrap_err().code,
            "OIDC_ACCESS_DENIED"
        );
    }

    #[tokio::test]
    async fn failed_refresh_is_rate_limited_and_preserves_the_last_good_signer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let calls = hits.clone();
        let app = axum::Router::new().route(
            "/keys",
            axum::routing::get(move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                "{\"keys\":[]}"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/keys", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let signing = signing_key();
        let mut jwk = Jwk::from_encoding_key(&signing, Algorithm::ES256).unwrap();
        jwk.common.key_id = Some("current".into());
        let verifier = JwtVerifier::new(
            json!({"issuer":{"jwks_uri":uri,"keys":[jwk]}}),
            vec!["aud".into()],
        )
        .unwrap();
        let signed = |issuer: &str, kid: &str, key: &jsonwebtoken::EncodingKey| {
            let mut header = jsonwebtoken::Header::new(Algorithm::ES256);
            header.kid = Some(kid.to_owned());
            jsonwebtoken::encode(&header,&json!({"iss":issuer,"sub":"alice","aud":"aud","tenant_id":"tenant","exp":Utc::now().timestamp()+60}),key).unwrap()
        };
        let current = signed("issuer", "current", &signing);
        assert!(verifier.verify(&current).await.is_ok());
        assert!(
            verifier
                .verify(&signed("issuer", "current", &signing_key()))
                .await
                .is_err()
        );
        assert!(
            verifier
                .verify(&signed("unknown", "absent", &signing))
                .await
                .is_err()
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        for kid in ["new", "other", "another"] {
            let error = verifier
                .verify(&signed("issuer", kid, &signing))
                .await
                .unwrap_err();
            assert_eq!(error.code, "OIDC_TOKEN_INVALID");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(verifier.verify(&current).await.is_ok());
        server.abort();
    }

    #[tokio::test]
    async fn refresh_rejects_redirects_and_oversized_documents() {
        let app = axum::Router::new()
            .route(
                "/redirect",
                axum::routing::get(|| async { axum::response::Redirect::temporary("/keys") }),
            )
            .route("/keys", axum::routing::get(|| async { "{}" }))
            .route(
                "/oversized",
                axum::routing::get(|| async { vec![b' '; MAX_JWKS_BYTES + 1] }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for path in ["redirect", "oversized"] {
            let source = Refresh::new(&json!(format!("http://{address}/{path}"))).unwrap();
            assert!(source.fetch().await.is_err());
        }
        server.abort();
    }

    #[tokio::test]
    async fn only_an_unambiguous_key_from_the_claimed_issuer_can_be_used() {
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
        assert_eq!(verifier.verify(&input).await.unwrap_err().status, 401);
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
            ("tenant_id", json!(123)),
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
