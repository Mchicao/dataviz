use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::bridges::{CredentialBridgeOutcome, call_connector_credentials, exact_i64};

pub const MASTER_KEY_ENV_VAR: &str = "DATAVIZ_CONNECTOR_CREDENTIALS_KEY";
pub const MASTER_KEYS_ENV_VAR: &str = "DATAVIZ_CONNECTOR_CREDENTIALS_KEYS";
pub const KEY_ID_ENV_VAR: &str = "DATAVIZ_CONNECTOR_CREDENTIALS_KEY_ID";
pub const DEFAULT_KEY_ID: &str = "primary";
pub const NONCE_BYTES: usize = 12;

pub const CONNECTOR_CREDENTIALS_KEY_MISSING: &str = "CONNECTOR_CREDENTIALS_KEY_MISSING";
pub const CONNECTOR_CREDENTIAL_INVALID: &str = "CONNECTOR_CREDENTIAL_INVALID";
pub const CONNECTOR_BINDING_STALE: &str = "CONNECTOR_BINDING_STALE";
pub const REFRESH_CONNECTOR_UNRESOLVED: &str = "REFRESH_CONNECTOR_UNRESOLVED";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialDecryptionError;

impl fmt::Display for CredentialDecryptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential decryption failed")
    }
}

impl std::error::Error for CredentialDecryptionError {}

#[derive(Clone, PartialEq, Eq)]
pub struct ConnectorCredentialSecret {
    pub base_url: String,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub ttl_seconds: i64,
    pub auth_kind: String,
    pub token: String,
    hostname: String,
}

impl fmt::Debug for ConnectorCredentialSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectorCredentialSecret")
            .field("base_url", &self.base_url)
            .field("allowed_principals", &self.allowed_principals)
            .field("scope", &self.scope)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("auth_kind", &self.auth_kind)
            .field("token", &"[REDACTED]")
            .field("hostname", &self.hostname)
            .finish()
    }
}

#[derive(Serialize)]
struct SecretWire<'a> {
    base_url: &'a str,
    allowed_principals: &'a [String],
    scope: &'a str,
    ttl_seconds: i64,
    auth_kind: &'a str,
    token: &'a str,
}

impl ConnectorCredentialSecret {
    pub fn validate(payload: &Value) -> ServiceResult<Self> {
        let mut fields = Map::new();
        fields.insert("payload".to_owned(), payload.clone());
        let map = match call_connector_credentials("validate_secret", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        };
        Self::from_validated_map(map)
    }

    pub fn validate_json(raw_json: &str) -> ServiceResult<Self> {
        let mut fields = Map::new();
        fields.insert("raw_json".to_owned(), Value::String(raw_json.to_owned()));
        let map = match call_connector_credentials("validate_secret_json", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        };
        Self::from_validated_map(map)
    }

    fn from_validated_map(map: Map<String, Value>) -> ServiceResult<Self> {
        let base_url = map
            .get("base_url")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing validated base_url"))?
            .to_owned();
        let allowed_principals = map
            .get("allowed_principals")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("missing validated allowed_principals"))?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ServiceError::internal("invalid allowed_principals item"))
            })
            .collect::<ServiceResult<Vec<String>>>()?;
        let scope = map
            .get("scope")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing validated scope"))?
            .to_owned();
        let ttl_seconds = map
            .get("ttl_seconds")
            .and_then(exact_i64)
            .ok_or_else(|| ServiceError::internal("missing validated ttl_seconds"))?;
        let auth_kind = map
            .get("auth_kind")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing validated auth_kind"))?
            .to_owned();
        let token = map
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing validated token"))?
            .to_owned();
        let hostname = map
            .get("hostname")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing validated hostname"))?
            .to_owned();
        Ok(Self {
            base_url,
            allowed_principals,
            scope,
            ttl_seconds,
            auth_kind,
            token,
            hostname,
        })
    }

    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    pub fn to_json_bytes(&self) -> ServiceResult<Vec<u8>> {
        let wire = SecretWire {
            base_url: &self.base_url,
            allowed_principals: &self.allowed_principals,
            scope: &self.scope,
            ttl_seconds: self.ttl_seconds,
            auth_kind: &self.auth_kind,
            token: &self.token,
        };
        serde_json::to_vec(&wire).map_err(ServiceError::internal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub tenant_id: String,
    pub project_id: String,
    pub source_id: String,
    pub key_id: String,
    pub created_by: String,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::iso")]
    pub updated_at: DateTime<Utc>,
    pub binding_generation: i64,
    #[serde(skip_serializing)]
    pub ciphertext: Option<Vec<u8>>,
}

impl CredentialRecord {
    pub fn without_ciphertext(mut self) -> Self {
        self.ciphertext = None;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutCredentialParams {
    pub expected_generation: i64,
    pub key_id: String,
    pub ciphertext: Vec<u8>,
    pub created_by: String,
    pub allowed_principals: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBindingRecord {
    pub source_id: String,
    pub generation: i64,
    pub binding_kind: String,
    pub allowed_principals: Option<Vec<String>>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRef {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterpriseBinding {
    pub tenant_id: String,
    pub source_id: String,
    pub credential_ref: CredentialRef,
    pub allowed_principals: Vec<String>,
    pub scope: String,
    pub ttl_seconds: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedConnector {
    pub binding: EnterpriseBinding,
    pub base_url: String,
    pub allowed_hosts: Vec<String>,
    pub token: String,
    pub binding_generation: i64,
}

impl fmt::Debug for ResolvedConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedConnector")
            .field("binding", &self.binding)
            .field("base_url", &self.base_url)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("token", &"[REDACTED]")
            .field("binding_generation", &self.binding_generation)
            .finish()
    }
}
