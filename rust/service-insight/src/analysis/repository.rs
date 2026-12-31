use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, SharedObjects};

use crate::analysis::contracts::StoredAnalysis;
use crate::analysis::freshness::ArtifactClient;
use crate::common::{ResourceRef, safe_artifact_segment, sha256_hex};

#[async_trait]
pub trait AnalysisRepository: Send + Sync {
    async fn save(&self, principal: &Principal, record: &StoredAnalysis) -> ServiceResult<()>;
    async fn get(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<StoredAnalysis>;
}

#[derive(Clone)]
pub struct ArtifactAnalysisRepository {
    artifacts: ArtifactClient,
}

impl ArtifactAnalysisRepository {
    pub fn new(objects: SharedObjects) -> Self {
        Self {
            artifacts: ArtifactClient::new(objects),
        }
    }

    pub fn blob_name(principal_id: &str) -> String {
        format!("analysis-{}.json", sha256_hex(principal_id.as_bytes()))
    }

    pub async fn purge_expired(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        let tenant = safe_artifact_segment(tenant_id, "tenant_id")?;
        let prefix = format!("{tenant}/{tenant}/");
        let objects = self.artifacts.objects();
        let keys = objects.list(&prefix).await?;
        let mut candidates: BTreeMap<String, String> = BTreeMap::new();
        for key in keys {
            if let Some(digest) = Self::expired_digest(objects, &tenant, &key, as_of).await {
                candidates.insert(key, digest);
            }
        }
        let mut count = 0usize;
        for (key, digest) in candidates {
            let current = objects.get(&key).await.ok().map(|bytes| sha256_hex(&bytes));
            if current.as_deref() != Some(digest.as_str()) {
                continue;
            }
            objects.delete(&key).await?;
            count += 1;
            tracing::info!(tenant = %tenant, key = %key, "analysis_gc_deleted");
        }
        Ok(count)
    }

    async fn expired_digest(
        objects: &SharedObjects,
        tenant_id: &str,
        key: &str,
        as_of: DateTime<Utc>,
    ) -> Option<String> {
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() != 5 || !is_analysis_filename(parts[4]) {
            return None;
        }
        let payload = match objects.get(key).await {
            Ok(bytes) => bytes,
            Err(_) => {
                tracing::warn!(tenant = %tenant_id, key = %key, "analysis_gc_skipped");
                return None;
            }
        };
        let record = match StoredAnalysis::from_json_bytes(&payload) {
            Ok(record) => record,
            Err(_) => {
                tracing::warn!(tenant = %tenant_id, key = %key, "analysis_gc_skipped");
                return None;
            }
        };
        let expected_name = Self::blob_name(&record.principal_id);
        let snapshot = &record.snapshot;
        if snapshot.tenant_id != tenant_id
            || snapshot.project_id != parts[2]
            || snapshot.snapshot_id != parts[3]
            || parts[4] != expected_name
        {
            tracing::warn!(tenant = %tenant_id, key = %key, "analysis_gc_identity_mismatch");
            return None;
        }
        if snapshot.expires_at > as_of {
            return None;
        }
        Some(sha256_hex(&payload))
    }
}

fn is_analysis_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("analysis-") else {
        return false;
    };
    let Some(hex_part) = rest.strip_suffix(".json") else {
        return false;
    };
    hex_part.len() == 64
        && hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[async_trait]
impl AnalysisRepository for ArtifactAnalysisRepository {
    async fn save(&self, principal: &Principal, record: &StoredAnalysis) -> ServiceResult<()> {
        let bytes = record.to_json_bytes()?;
        let validated = StoredAnalysis::from_json_bytes(&bytes)?;
        if validated.principal_id != principal.id
            || validated.snapshot.tenant_id != principal.tenant_id
        {
            return Err(ServiceError::access_denied());
        }
        let resource = ResourceRef::version(
            &principal.tenant_id,
            &validated.snapshot.project_id,
            &validated.snapshot.snapshot_id,
        );
        let name = Self::blob_name(&principal.id);
        dataviz_service_core::write_receipt::before_external_write().await?;
        self.artifacts
            .put(principal, &resource, &name, &bytes)
            .await?;
        Ok(())
    }

    async fn get(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<StoredAnalysis> {
        let resource = ResourceRef::version(&principal.tenant_id, project_id, snapshot_id);
        let name = Self::blob_name(&principal.id);
        let bytes = self.artifacts.get(principal, &resource, &name).await?;
        let record = StoredAnalysis::from_json_bytes(&bytes)?;
        if record.principal_id != principal.id
            || record.snapshot.tenant_id != principal.tenant_id
            || record.snapshot.project_id != project_id
            || record.snapshot.snapshot_id != snapshot_id
        {
            return Err(ServiceError::access_denied());
        }
        Ok(record)
    }
}
