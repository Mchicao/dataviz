use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::bridges::{CredentialBridgeOutcome, call_connector_credentials, exact_i64};
use crate::credentials::cipher::CredentialCipher;
use crate::credentials::models::{
    CONNECTOR_CREDENTIAL_INVALID, ConnectorCredentialSecret, CredentialRecord, CredentialRef,
    EnterpriseBinding, PutCredentialParams, ResolvedConnector, SourceBindingRecord,
};
use crate::credentials::repository::{ConnectorCredentialRecords, ConnectorFactory};

pub fn validate_binding_commit(
    expected_generation: i64,
    current_generation: i64,
    credential_present: bool,
    allowed_principals: Option<&[String]>,
    document_readers: &[Vec<String>],
) -> ServiceResult<i64> {
    let mut distinct = Vec::new();
    let mut seen = BTreeSet::new();
    for readers in document_readers {
        for reader in readers {
            if seen.insert(reader.as_str()) {
                distinct.push(Value::String(reader.clone()));
            }
        }
    }
    let mut fields = Map::new();
    fields.insert("expected_generation".to_owned(), json!(expected_generation));
    fields.insert("current_generation".to_owned(), json!(current_generation));
    fields.insert(
        "credential_present".to_owned(),
        Value::Bool(credential_present),
    );
    fields.insert(
        "allowed_principals".to_owned(),
        match allowed_principals {
            None => Value::Null,
            Some(list) => Value::Array(list.iter().map(|s| Value::String(s.clone())).collect()),
        },
    );
    fields.insert(
        "document_readers".to_owned(),
        Value::Array(vec![Value::Array(distinct)]),
    );
    let map = match call_connector_credentials("validate_binding_commit", fields)? {
        CredentialBridgeOutcome::Ok(map) => map,
        CredentialBridgeOutcome::DecryptionError => {
            return Err(ServiceError::internal("unexpected decryption error"));
        }
    };
    map.get("generation")
        .and_then(exact_i64)
        .ok_or_else(|| ServiceError::internal("missing generation in validate_binding_commit"))
}

fn invalid_credential_error() -> ServiceError {
    ServiceError::new(
        "The stored connector credential cannot be used with the configured key.",
        409,
        CONNECTOR_CREDENTIAL_INVALID,
    )
}

pub struct ConnectorCredentialService {
    store: Arc<dyn ConnectorCredentialRecords>,
    cipher: Option<CredentialCipher>,
}

impl ConnectorCredentialService {
    pub fn new(
        store: Arc<dyn ConnectorCredentialRecords>,
        cipher: Option<CredentialCipher>,
    ) -> Self {
        Self { store, cipher }
    }

    pub async fn binding_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64> {
        let map = self
            .store
            .source_bindings(tenant_id, project_id, Some(source_id))
            .await?;
        Ok(map.get(source_id).map_or(0, |row| row.generation))
    }

    pub async fn invalidate_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64> {
        self.store
            .invalidate_source_binding(tenant_id, project_id, source_id)
            .await
    }

    async fn binding_readers(
        &self,
        tenant_id: &str,
        project_id: &str,
        row: &SourceBindingRecord,
    ) -> ServiceResult<Option<Vec<String>>> {
        if !row.active {
            return Ok(None);
        }
        if let Some(allowed) = row.allowed_principals.as_ref() {
            return Ok(Some(allowed.clone()));
        }
        if row.binding_kind == "credential" && self.cipher.is_some() {
            match self.resolve(tenant_id, project_id, &row.source_id).await {
                Ok(connector) if connector.binding_generation == row.generation => {
                    return Ok(Some(connector.binding.allowed_principals));
                }
                Ok(_) | Err(_) => return Ok(None),
            }
        }
        Ok(None)
    }

    pub async fn allowed_principals(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Option<Vec<String>>> {
        let map = self
            .store
            .source_bindings(tenant_id, project_id, Some(source_id))
            .await?;
        let Some(row) = map.get(source_id) else {
            return Ok(None);
        };
        self.binding_readers(tenant_id, project_id, row).await
    }

    pub async fn disallowed_sources_for_reader(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<String>> {
        let bindings = self
            .store
            .source_bindings(tenant_id, project_id, None)
            .await?;
        let mut disallowed = Vec::new();
        for (source_id, row) in bindings {
            let allowed = self.binding_readers(tenant_id, project_id, &row).await?;
            if !allowed
                .as_deref()
                .is_some_and(|list| list.iter().any(|p| p == principal_id))
            {
                disallowed.push(source_id);
            }
        }
        Ok(disallowed)
    }

    pub async fn validate_commit(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
        document_readers: &[Vec<String>],
    ) -> ServiceResult<i64> {
        let map = self
            .store
            .source_bindings(tenant_id, project_id, Some(source_id))
            .await?;
        let (current_generation, allowed) = match map.get(source_id) {
            Some(row) => {
                let allowed = self.binding_readers(tenant_id, project_id, row).await?;
                (row.generation, allowed)
            }
            None => (0, None),
        };
        validate_binding_commit(
            expected_generation,
            current_generation,
            allowed.is_some(),
            allowed.as_deref(),
            document_readers,
        )
    }

    pub async fn save(
        &self,
        principal_tenant_id: &str,
        principal_id: &str,
        project_id: &str,
        source_id: &str,
        secret: &ConnectorCredentialSecret,
    ) -> ServiceResult<CredentialRecord> {
        self.save_if_generation(
            principal_tenant_id,
            principal_id,
            project_id,
            source_id,
            secret,
            None,
        )
        .await
    }

    pub async fn save_if_generation(
        &self,
        principal_tenant_id: &str,
        principal_id: &str,
        project_id: &str,
        source_id: &str,
        secret: &ConnectorCredentialSecret,
        expected: Option<i64>,
    ) -> ServiceResult<CredentialRecord> {
        let mut fields = Map::new();
        fields.insert("has_cipher".to_owned(), Value::Bool(self.cipher.is_some()));
        fields.insert(
            "tenant_id".to_owned(),
            Value::String(principal_tenant_id.to_owned()),
        );
        fields.insert(
            "project_id".to_owned(),
            Value::String(project_id.to_owned()),
        );
        fields.insert("source_id".to_owned(), Value::String(source_id.to_owned()));
        let map = match call_connector_credentials("prepare_save", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => {
                return Err(ServiceError::internal("unexpected decryption error"));
            }
        };
        let aad = map
            .get("aad")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing aad in prepare_save"))?;
        let cipher = self
            .cipher
            .as_ref()
            .ok_or_else(|| ServiceError::internal("missing cipher after prepare_save"))?;
        let expected_generation = match expected {
            Some(generation) => generation,
            None => {
                self.binding_generation(principal_tenant_id, project_id, source_id)
                    .await?
            }
        };
        let plaintext = secret.to_json_bytes()?;
        let (key_id, ciphertext) = cipher.encrypt_with_aad(aad.as_bytes(), &plaintext)?;
        self.store
            .put_connector_credential(
                principal_tenant_id,
                project_id,
                source_id,
                PutCredentialParams {
                    expected_generation,
                    key_id,
                    ciphertext,
                    created_by: principal_id.to_owned(),
                    allowed_principals: Some(secret.allowed_principals.clone()),
                },
            )
            .await
    }

    pub async fn get(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Option<CredentialRecord>> {
        self.store
            .get_connector_credential(tenant_id, project_id, source_id, false)
            .await
    }

    pub async fn list(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<CredentialRecord>> {
        self.store
            .list_connector_credentials(tenant_id, project_id)
            .await
    }

    pub async fn delete(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<bool> {
        self.delete_if_generation(tenant_id, project_id, source_id, None)
            .await
    }

    pub async fn delete_if_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected: Option<i64>,
    ) -> ServiceResult<bool> {
        let expected_generation = match expected {
            Some(generation) => generation,
            None => {
                self.binding_generation(tenant_id, project_id, source_id)
                    .await?
            }
        };
        self.store
            .delete_connector_credential(tenant_id, project_id, source_id, expected_generation)
            .await
    }

    pub async fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<ResolvedConnector> {
        let record = if self.cipher.is_some() {
            self.store
                .get_connector_credential(tenant_id, project_id, source_id, true)
                .await?
        } else {
            None
        };
        let generation = record.as_ref().map_or(0, |rec| rec.binding_generation);
        let known_key_ids: Vec<Value> = self
            .cipher
            .as_ref()
            .map(CredentialCipher::known_key_ids)
            .unwrap_or_default()
            .into_iter()
            .map(Value::String)
            .collect();
        let key_id = record
            .as_ref()
            .map(|rec| rec.key_id.clone())
            .unwrap_or_default();
        let blob = record.as_ref().and_then(|rec| rec.ciphertext.as_deref());
        let mut fields = Map::new();
        fields.insert("has_cipher".to_owned(), Value::Bool(self.cipher.is_some()));
        fields.insert("has_record".to_owned(), Value::Bool(record.is_some()));
        fields.insert("tenant_id".to_owned(), Value::String(tenant_id.to_owned()));
        fields.insert("source_id".to_owned(), Value::String(source_id.to_owned()));
        fields.insert("key_id".to_owned(), Value::String(key_id.clone()));
        fields.insert("known_key_ids".to_owned(), Value::Array(known_key_ids));
        fields.insert("blob_is_bytes".to_owned(), Value::Bool(blob.is_some()));
        fields.insert(
            "blob_len".to_owned(),
            json!(blob.map_or(0, <[u8]>::len) as i64),
        );
        let map = match call_connector_credentials("prepare_resolve", fields)? {
            CredentialBridgeOutcome::Ok(map) => map,
            CredentialBridgeOutcome::DecryptionError => return Err(invalid_credential_error()),
        };
        let aad = map
            .get("aad")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("missing aad in prepare_resolve"))?;
        let cipher = self.cipher.as_ref().ok_or_else(invalid_credential_error)?;
        let blob = blob.ok_or_else(invalid_credential_error)?;
        let plaintext = cipher
            .decrypt_with_aad(&key_id, blob, aad.as_bytes())
            .map_err(|_| invalid_credential_error())?;
        let raw_json = std::str::from_utf8(&plaintext).map_err(|_| invalid_credential_error())?;
        let secret = ConnectorCredentialSecret::validate_json(raw_json)
            .map_err(|_| invalid_credential_error())?;
        let hostname = secret.hostname().to_owned();
        Ok(ResolvedConnector {
            binding: EnterpriseBinding {
                tenant_id: tenant_id.to_owned(),
                source_id: source_id.to_owned(),
                credential_ref: CredentialRef {
                    name: "stored".to_owned(),
                },
                allowed_principals: secret.allowed_principals,
                scope: secret.scope,
                ttl_seconds: secret.ttl_seconds,
            },
            base_url: secret.base_url,
            allowed_hosts: vec![hostname],
            token: secret.token,
            binding_generation: generation,
        })
    }

    pub async fn resolve_with<C>(
        &self,
        factory: &dyn ConnectorFactory<C>,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<C> {
        let resolved = self.resolve(tenant_id, project_id, source_id).await?;
        factory.build(resolved)
    }
}
