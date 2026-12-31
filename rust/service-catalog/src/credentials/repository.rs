use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::Utc;

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::credentials::models::{
    CredentialRecord, PutCredentialParams, ResolvedConnector, SourceBindingRecord,
};

pub(super) fn check_generation(expected: i64, current: i64) -> ServiceResult<()> {
    if expected != current {
        return Err(ServiceError::new(
            "Connector binding changed.",
            409,
            super::CONNECTOR_BINDING_STALE,
        ));
    }
    Ok(())
}

#[async_trait]
pub trait ConnectorCredentialRecords: Send + Sync {
    async fn put_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        params: PutCredentialParams,
    ) -> ServiceResult<CredentialRecord>;

    async fn get_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        include_ciphertext: bool,
    ) -> ServiceResult<Option<CredentialRecord>>;

    async fn list_connector_credentials(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<CredentialRecord>>;

    async fn delete_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
    ) -> ServiceResult<bool>;

    async fn source_bindings(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: Option<&str>,
    ) -> ServiceResult<BTreeMap<String, SourceBindingRecord>>;

    async fn invalidate_source_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64>;
}

pub trait ConnectorFactory<C>: Send + Sync {
    fn build(&self, resolved: ResolvedConnector) -> ServiceResult<C>;
}

#[derive(Default)]
struct DurableMemoryState {
    credentials: BTreeMap<(String, String, String), CredentialRecord>,
    bindings: BTreeMap<(String, String, String), SourceBindingRecord>,
}

#[derive(Default)]
pub struct InMemoryDurableBindingRecords {
    state: Mutex<DurableMemoryState>,
}

impl InMemoryDurableBindingRecords {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn corrupt_ciphertext(&self, tenant_id: &str, project_id: &str, source_id: &str) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(row) = guard.credentials.get_mut(&(
                tenant_id.to_owned(),
                project_id.to_owned(),
                source_id.to_owned(),
            ))
            && let Some(bytes) = row.ciphertext.as_mut()
            && let Some(last) = bytes.last_mut()
        {
            *last ^= 0xff;
        }
    }

    pub fn set_key_id(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        key_id: impl Into<String>,
    ) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(row) = guard.credentials.get_mut(&(
                tenant_id.to_owned(),
                project_id.to_owned(),
                source_id.to_owned(),
            ))
        {
            row.key_id = key_id.into();
        }
    }

    pub fn insert_raw(&self, record: CredentialRecord) {
        if let Ok(mut guard) = self.state.lock() {
            guard.credentials.insert(
                (
                    record.tenant_id.clone(),
                    record.project_id.clone(),
                    record.source_id.clone(),
                ),
                record,
            );
        }
    }
}

#[async_trait]
impl ConnectorCredentialRecords for InMemoryDurableBindingRecords {
    async fn put_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        params: PutCredentialParams,
    ) -> ServiceResult<CredentialRecord> {
        let now = Utc::now();
        let key = (
            tenant_id.to_owned(),
            project_id.to_owned(),
            source_id.to_owned(),
        );
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        let current = guard
            .bindings
            .get(&key)
            .map_or(0, |binding| binding.generation);
        check_generation(params.expected_generation, current)?;
        let next_gen = current + 1;
        guard.bindings.insert(
            key.clone(),
            SourceBindingRecord {
                source_id: source_id.to_owned(),
                generation: next_gen,
                binding_kind: "credential".to_owned(),
                allowed_principals: params.allowed_principals,
                active: true,
            },
        );
        let created_at = guard
            .credentials
            .get(&key)
            .map_or(now, |prev| prev.created_at);
        let record = CredentialRecord {
            tenant_id: tenant_id.to_owned(),
            project_id: project_id.to_owned(),
            source_id: source_id.to_owned(),
            key_id: params.key_id,
            created_by: params.created_by,
            created_at,
            updated_at: now,
            binding_generation: next_gen,
            ciphertext: Some(params.ciphertext),
        };
        guard.credentials.insert(key, record.clone());
        Ok(record.without_ciphertext())
    }

    async fn get_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        include_ciphertext: bool,
    ) -> ServiceResult<Option<CredentialRecord>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        let key = (
            tenant_id.to_owned(),
            project_id.to_owned(),
            source_id.to_owned(),
        );
        let Some(row) = guard.credentials.get(&key) else {
            return Ok(None);
        };
        let binding = guard.bindings.get(&key);
        let mut record = row.clone();
        record.binding_generation = binding.map_or(1, |b| b.generation);
        if include_ciphertext {
            let active_credential =
                binding.is_none_or(|b| b.active && b.binding_kind == "credential");
            if !active_credential {
                return Ok(None);
            }
            Ok(Some(record))
        } else {
            Ok(Some(record.without_ciphertext()))
        }
    }

    async fn list_connector_credentials(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<CredentialRecord>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        Ok(guard
            .credentials
            .values()
            .filter(|row| row.tenant_id == tenant_id && row.project_id == project_id)
            .map(|row| {
                let key = (
                    row.tenant_id.clone(),
                    row.project_id.clone(),
                    row.source_id.clone(),
                );
                let mut copy = row.clone().without_ciphertext();
                copy.binding_generation = guard.bindings.get(&key).map_or(1, |b| b.generation);
                copy
            })
            .collect())
    }

    async fn delete_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
    ) -> ServiceResult<bool> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        let key = (
            tenant_id.to_owned(),
            project_id.to_owned(),
            source_id.to_owned(),
        );
        check_generation(
            expected_generation,
            guard.bindings.get(&key).map_or(0, |b| b.generation),
        )?;
        if guard.credentials.remove(&key).is_none() {
            return Ok(false);
        }
        let next_gen = guard.bindings.get(&key).map_or(1, |b| b.generation + 1);
        guard.bindings.insert(
            key,
            SourceBindingRecord {
                source_id: source_id.to_owned(),
                generation: next_gen,
                binding_kind: "credential".to_owned(),
                allowed_principals: None,
                active: false,
            },
        );
        Ok(true)
    }

    async fn source_bindings(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: Option<&str>,
    ) -> ServiceResult<BTreeMap<String, SourceBindingRecord>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        let mut out = BTreeMap::new();
        for ((t, p, s), binding) in &guard.bindings {
            if t == tenant_id && p == project_id && source_id.is_none_or(|only| only == s) {
                let active = binding.active
                    && (binding.binding_kind == "managed"
                        || guard
                            .credentials
                            .contains_key(&(t.clone(), p.clone(), s.clone())));
                out.insert(
                    s.clone(),
                    SourceBindingRecord {
                        source_id: binding.source_id.clone(),
                        generation: binding.generation,
                        binding_kind: binding.binding_kind.clone(),
                        allowed_principals: binding.allowed_principals.clone(),
                        active,
                    },
                );
            }
        }
        Ok(out)
    }

    async fn invalidate_source_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ServiceError::internal("durable credential lock poisoned"))?;
        let key = (
            tenant_id.to_owned(),
            project_id.to_owned(),
            source_id.to_owned(),
        );
        let (next_gen, binding_kind) = match guard.bindings.get(&key) {
            Some(existing) => (existing.generation + 1, existing.binding_kind.clone()),
            None => (1, "managed".to_owned()),
        };
        guard.bindings.insert(
            key,
            SourceBindingRecord {
                source_id: source_id.to_owned(),
                generation: next_gen,
                binding_kind,
                allowed_principals: None,
                active: false,
            },
        );
        Ok(next_gen)
    }
}
