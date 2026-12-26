use std::collections::BTreeMap;

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::array::Array;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_pycompat::strip as py_trim;
use serde_json::{Map, Value, json};

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::bridges::{CredentialBridgeOutcome, call_connector_credentials, random_bytes_12};
use crate::credentials::models::{
    CredentialDecryptionError, DEFAULT_KEY_ID, KEY_ID_ENV_VAR, MASTER_KEY_ENV_VAR,
    MASTER_KEYS_ENV_VAR, NONCE_BYTES,
};

pub struct CredentialCipher {
    aead: BTreeMap<String, Aes256Gcm>,
    active_key_id: String,
}

impl Clone for CredentialCipher {
    fn clone(&self) -> Self {
        Self {
            aead: self.aead.clone(),
            active_key_id: self.active_key_id.clone(),
        }
    }
}

impl CredentialCipher {
    pub fn new(
        keys: BTreeMap<String, Vec<u8>>,
        active_key_id: impl Into<String>,
    ) -> ServiceResult<Self> {
        let active_key_id = active_key_id.into();
        let encoded_keys: Vec<Value> = keys
            .iter()
            .map(|(k, v)| json!([k, v.len() as i64]))
            .collect();
        let mut fields = Map::new();
        fields.insert("keys".to_owned(), Value::Array(encoded_keys));
        fields.insert(
            "active_key_id".to_owned(),
            Value::String(active_key_id.clone()),
        );
        match call_connector_credentials("validate_cipher_keys", fields)? {
            CredentialBridgeOutcome::Ok(_) => {}
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        }
        let mut aead = BTreeMap::new();
        for (key_id, bytes) in keys {
            let cipher = Aes256Gcm::new_from_slice(&bytes).map_err(|_| {
                ServiceError::bad_request(
                    "master keys must be exactly 32 bytes with a non-empty id",
                )
            })?;
            aead.insert(key_id, cipher);
        }
        Ok(Self {
            aead,
            active_key_id,
        })
    }

    pub fn active_key_id(&self) -> &str {
        &self.active_key_id
    }

    pub fn known_key_ids(&self) -> Vec<String> {
        self.aead.keys().cloned().collect()
    }

    pub fn decode_key(raw: &str) -> ServiceResult<Vec<u8>> {
        let mut fields = Map::new();
        fields.insert("raw".to_owned(), Value::String(raw.to_owned()));
        match call_connector_credentials("validate_base64_key", fields)? {
            CredentialBridgeOutcome::Ok(_) => {}
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        }
        STANDARD.decode(raw).map_err(|_| {
            ServiceError::bad_request(format!(
                "{MASTER_KEY_ENV_VAR} must be base64-encoded 32 bytes"
            ))
        })
    }

    pub fn from_environment() -> ServiceResult<Option<Self>> {
        let raw_key_id = std::env::var(KEY_ID_ENV_VAR).unwrap_or_default();
        let trimmed_key_id = py_trim(&raw_key_id);
        let key_id = if trimmed_key_id.is_empty() {
            DEFAULT_KEY_ID.to_owned()
        } else {
            trimmed_key_id.to_owned()
        };

        let raw_keyring = std::env::var(MASTER_KEYS_ENV_VAR).unwrap_or_default();
        let trimmed_keyring = py_trim(&raw_keyring);
        if !trimmed_keyring.is_empty() {
            let parsed: Value = serde_json::from_str(trimmed_keyring).map_err(|_| {
                ServiceError::bad_request(format!(
                    "{MASTER_KEYS_ENV_VAR} must be a JSON object of base64 keys"
                ))
            })?;
            let Some(obj) = parsed.as_object() else {
                return Err(ServiceError::bad_request(format!(
                    "{MASTER_KEYS_ENV_VAR} must be a JSON object of base64 keys"
                )));
            };
            let mut keys = BTreeMap::new();
            for (name, val) in obj {
                let Some(encoded) = val.as_str() else {
                    return Err(ServiceError::bad_request(format!(
                        "{MASTER_KEYS_ENV_VAR} must be a JSON object of base64 keys"
                    )));
                };
                keys.insert(name.clone(), Self::decode_key(encoded)?);
            }
            return Self::new(keys, key_id).map(Some);
        }

        let raw_single = std::env::var(MASTER_KEY_ENV_VAR).unwrap_or_default();
        let trimmed_single = py_trim(&raw_single);
        if trimmed_single.is_empty() {
            return Ok(None);
        }
        let mut keys = BTreeMap::new();
        keys.insert(key_id.clone(), Self::decode_key(trimmed_single)?);
        Self::new(keys, key_id).map(Some)
    }

    pub fn aad(&self, tenant_id: &str, source_id: &str) -> ServiceResult<Vec<u8>> {
        let mut fields = Map::new();
        fields.insert("tenant_id".to_owned(), Value::String(tenant_id.to_owned()));
        fields.insert("source_id".to_owned(), Value::String(source_id.to_owned()));
        let map = match call_connector_credentials("build_aad", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        };
        let aad = map
            .get("aad")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing aad in response"))?;
        Ok(aad.as_bytes().to_vec())
    }

    pub fn encrypt_with_nonce_and_aad(
        &self,
        nonce_bytes: [u8; NONCE_BYTES],
        aad: &[u8],
        plaintext: &[u8],
    ) -> ServiceResult<(String, Vec<u8>)> {
        let cipher = self
            .aead
            .get(&self.active_key_id)
            .ok_or_else(|| ServiceError::internal("active credential cipher key missing"))?;
        let nonce = Array(nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| ServiceError::internal("credential encryption failed"))?;
        let mut out = Vec::with_capacity(NONCE_BYTES + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok((self.active_key_id.clone(), out))
    }

    pub fn encrypt_with_aad(
        &self,
        aad: &[u8],
        plaintext: &[u8],
    ) -> ServiceResult<(String, Vec<u8>)> {
        let nonce_bytes = random_bytes_12()?;
        self.encrypt_with_nonce_and_aad(nonce_bytes, aad, plaintext)
    }

    pub fn encrypt(
        &self,
        tenant_id: &str,
        source_id: &str,
        plaintext: &[u8],
    ) -> ServiceResult<(String, Vec<u8>)> {
        let aad = self.aad(tenant_id, source_id)?;
        self.encrypt_with_aad(&aad, plaintext)
    }

    pub fn decrypt_with_aad(
        &self,
        key_id: &str,
        blob: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>, CredentialDecryptionError> {
        let cipher = self.aead.get(key_id).ok_or(CredentialDecryptionError)?;
        if blob.len() <= NONCE_BYTES {
            return Err(CredentialDecryptionError);
        }
        let nonce_slice: [u8; NONCE_BYTES] = blob[..NONCE_BYTES]
            .try_into()
            .map_err(|_| CredentialDecryptionError)?;
        let nonce = Array(nonce_slice);
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &blob[NONCE_BYTES..],
                    aad,
                },
            )
            .map_err(|_| CredentialDecryptionError)
    }

    pub fn decrypt(
        &self,
        tenant_id: &str,
        source_id: &str,
        key_id: &str,
        blob: &[u8],
    ) -> ServiceResult<Result<Vec<u8>, CredentialDecryptionError>> {
        let known: Vec<Value> = self.aead.keys().map(|k| Value::String(k.clone())).collect();
        let mut fields = Map::new();
        fields.insert("tenant_id".to_owned(), Value::String(tenant_id.to_owned()));
        fields.insert("source_id".to_owned(), Value::String(source_id.to_owned()));
        fields.insert("key_id".to_owned(), Value::String(key_id.to_owned()));
        fields.insert("known_key_ids".to_owned(), Value::Array(known));
        fields.insert("blob_is_bytes".to_owned(), Value::Bool(true));
        fields.insert("blob_len".to_owned(), json!(blob.len() as i64));
        let map = match call_connector_credentials("validate_decrypt_envelope", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => {
                return Ok(Err(CredentialDecryptionError));
            }
        };
        let aad = map
            .get("aad")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing aad in validate_decrypt_envelope"))?;
        Ok(self.decrypt_with_aad(key_id, blob, aad.as_bytes()))
    }
}
