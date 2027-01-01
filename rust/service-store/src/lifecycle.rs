use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::Value;
use tokio_postgres::Client;

use crate::canonical::advisory_key;
use crate::errors::runtime_materialization;
use crate::snapshots::{BeforeDelete, DatasetManifest, TenantCache, snapshot_prefix};
use crate::store::{PostgresStore, StoreTransaction};

pub struct LifecycleLease {
    connection: Option<Client>,
    tenant_id: String,
    publication_version: Option<String>,
    exclusive: bool,
    started: Instant,
}

impl LifecycleLease {
    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }

    pub(crate) async fn confirm(&self) -> ServiceResult<()> {
        match &self.connection {
            Some(connection) if self.exclusive => Ok(connection.batch_execute("SELECT 1").await?),
            _ => Err(runtime_materialization(
                "Dataset collection requires its exclusive lease session.",
            )),
        }
    }
}

pub fn safe_segment(value: &str, field: &str) -> ServiceResult<String> {
    let segment = strip(value);
    let valid = (1..=255).contains(&segment.len())
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(segment.to_owned())
    } else {
        Err(ServiceError::bad_request(format!(
            "Invalid artifact key segment '{field}': must be 1-255 characters of [A-Za-z0-9._-]."
        )))
    }
}

struct CollectionGuard<'a> {
    lease: &'a LifecycleLease,
    cache: Option<&'a dyn TenantCache>,
    deletion_attempted: AtomicBool,
}

#[async_trait]
impl BeforeDelete for CollectionGuard<'_> {
    async fn before_delete(&self) -> ServiceResult<()> {
        self.lease.confirm().await?;
        if let Some(cache) = self.cache {
            cache.evict_tenant(self.lease.tenant_id()).await?;
        }
        self.deletion_attempted.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn expired_image(
    tenant: &str,
    key: &str,
    uploaded: DateTime<Utc>,
    cutoff: DateTime<Utc>,
    reachable: &BTreeSet<String>,
) -> bool {
    if uploaded >= cutoff || reachable.contains(key) {
        return false;
    }
    let Some((project, digest)) = key
        .rsplit_once('/')
        .and_then(|(path, hash)| path.rsplit_once('/').map(|(_, project)| (project, hash)))
    else {
        return false;
    };
    crate::images::key(tenant, project, digest).as_deref().ok() == Some(key)
}

pub(crate) fn maintenance_active() -> ServiceError {
    ServiceError::dataset_maintenance("Dataset lifecycle maintenance is active; retry operation.")
}

impl PostgresStore {
    pub async fn lifecycle_lease(&self, tenant_id: &str) -> ServiceResult<LifecycleLease> {
        self.acquire_lease(tenant_id, None, false)
            .await?
            .ok_or_else(maintenance_active)
    }

    pub async fn publication_lease(
        &self,
        tenant_id: &str,
        publication_version: &str,
    ) -> ServiceResult<LifecycleLease> {
        self.acquire_lease(tenant_id, Some(publication_version), false)
            .await?
            .ok_or_else(maintenance_active)
    }

    pub(crate) async fn acquire_lease(
        &self,
        tenant_id: &str,
        publication_version: Option<&str>,
        exclusive: bool,
    ) -> ServiceResult<Option<LifecycleLease>> {
        let mut lease = LifecycleLease {
            connection: None,
            tenant_id: tenant_id.to_owned(),
            publication_version: publication_version.map(str::to_owned),
            exclusive,
            started: Instant::now(),
        };
        if !self.lifecycle.enabled {
            return if exclusive {
                Err(ServiceError::internal("GC requires lifecycle coordination"))
            } else {
                Ok(Some(lease))
            };
        }
        lease.tenant_id = safe_segment(tenant_id, "tenant_id")?;
        let key = advisory_key(&format!("dataviz:lifecycle:{}", lease.tenant_id));
        let connection = self.database.dedicated().await?;
        lease.started = Instant::now();
        let statement = if exclusive {
            "SELECT pg_try_advisory_lock($1::bigint)"
        } else {
            "SELECT pg_try_advisory_lock_shared($1::bigint)"
        };
        let acquired: bool = connection.query_one(statement, &[&key]).await?.try_get(0)?;
        if !acquired {
            return Ok(None);
        }
        if publication_version.is_some()
            && let Some(storage) = self.storage()
        {
            storage
                .assert_publication_unfenced(&lease.tenant_id)
                .await?;
        }
        lease.connection = Some(connection);
        Ok(Some(lease))
    }

    pub async fn lease_transaction<'a>(
        &self,
        lease: &'a mut LifecycleLease,
        tenant_id: &str,
    ) -> ServiceResult<StoreTransaction<'a>> {
        let publishes = lease.publication_version.is_some() && lease.tenant_id == tenant_id;
        match &mut lease.connection {
            Some(connection) if publishes => {
                let transaction = connection.transaction().await?;
                transaction
                    .execute(
                        "SELECT set_config('app.tenant_id', $1, true)",
                        &[&tenant_id],
                    )
                    .await?;
                Ok(StoreTransaction::Leased(transaction))
            }
            _ => Ok(StoreTransaction::Pooled(
                self.database.transaction(tenant_id).await?,
            )),
        }
    }

    async fn publication_is_bound(
        &self,
        lease: &mut LifecycleLease,
        version_id: &str,
    ) -> ServiceResult<bool> {
        let tenant_id = lease.tenant_id.clone();
        let transaction = self.lease_transaction(lease, &tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT dataset_binding_sha256 FROM versions
                                    WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &version_id],
            )
            .await?;
        transaction.commit().await?;
        match row {
            Some(row) => Ok(row.try_get::<_, Option<String>>(0)?.is_some()),
            None => Ok(false),
        }
    }

    pub async fn finish_lease(
        &self,
        mut lease: LifecycleLease,
        finished: bool,
    ) -> ServiceResult<()> {
        let Some(connection) = &lease.connection else {
            return Ok(());
        };
        connection.batch_execute("SELECT 1").await?;
        if lease.exclusive || lease.started.elapsed().as_secs_f64() <= self.lifecycle.lease_seconds
        {
            return Ok(());
        }
        let version = lease.publication_version.clone();
        let committed = match &version {
            _ if finished => true,
            Some(version) => self.publication_is_bound(&mut lease, version).await?,
            None => false,
        };
        if !committed {
            return Err(runtime_materialization(
                "Dataset lifecycle lease budget exceeded.",
            ));
        }
        tracing::warn!(
            tenant = %lease.tenant_id,
            version = version.as_deref().unwrap_or_default(),
            lease_expired = true,
            "snapshot_publication"
        );
        Ok(())
    }

    pub async fn reachable_snapshot_keys(
        &self,
        tenant_id: &str,
    ) -> ServiceResult<BTreeSet<String>> {
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(
                "SELECT s.manifest_key,s.manifest_sha256,s.manifest FROM dataset_snapshots s
                WHERE s.tenant_id=$1 AND EXISTS (SELECT 1 FROM version_dataset_bindings b
                WHERE b.tenant_id=s.tenant_id AND b.manifest_sha256=s.manifest_sha256)",
                &[&tenant_id],
            )
            .await?;
        transaction.commit().await?;
        let prefix = snapshot_prefix(tenant_id)?;
        let mut reachable = BTreeSet::new();
        for row in rows {
            let key: String = row.try_get("manifest_key")?;
            let expected: String = row.try_get("manifest_sha256")?;
            let manifest = DatasetManifest::from_value(&row.try_get::<_, Value>("manifest")?)?;
            let digest = manifest.sha256()?;
            if manifest.tenant_id != tenant_id
                || digest != expected
                || key != format!("{prefix}/manifests/{digest}.json")
            {
                return Err(runtime_materialization(
                    "Invalid retained snapshot identity.",
                ));
            }
            reachable.insert(key);
            reachable.extend(manifest.files.into_iter().map(|file| file.reference));
            reachable.insert(format!(
                "{prefix}/logical/{}.json",
                manifest.logical_content_sha256
            ));
        }
        Ok(reachable)
    }

    async fn collect_images(
        &self,
        lease: &LifecycleLease,
        cutoff: DateTime<Utc>,
    ) -> ServiceResult<i64> {
        let Some(storage) = &self.image_storage else {
            return Ok(0);
        };
        let tenant = lease.tenant_id();
        let prefix = crate::images::prefix(tenant)?;
        let uploaded = storage.list_uploaded(&prefix).await?;
        if uploaded.is_empty() {
            return Ok(0);
        }
        let transaction = self.transaction(tenant).await?;
        let rows = transaction
            .query(
                "SELECT DISTINCT project_id, digest #>> '{}' FROM versions
                 CROSS JOIN LATERAL (
                     SELECT jsonb_path_query(render_plan, '$.visuals[*].image.sha256') AS digest
                     UNION ALL
                     SELECT jsonb_path_query(presentation_ir, '$.pages[*].visuals[*].properties.image.sha256')
                     UNION ALL
                     SELECT jsonb_path_query(presentation_ir, '$.pages[*].properties.image.sha256')
                 ) AS refs
                 WHERE tenant_id=$1 AND jsonb_typeof(digest)='string'",
                &[&tenant],
            )
            .await?;
        transaction.commit().await?;
        let mut reachable = BTreeSet::new();
        for row in rows {
            let project: &str = row.try_get(0)?;
            let digest: &str = row.try_get(1)?;
            if crate::is_sha256(digest) {
                reachable.insert(crate::images::key(tenant, project, digest)?);
            }
        }
        let mut deleted = 0;
        for (key, timestamp) in uploaded {
            if expired_image(tenant, &key, timestamp, cutoff, &reachable) {
                lease.confirm().await?;
                storage.delete(&key).await?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    pub async fn collect_snapshot_garbage(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<i64> {
        let Some(storage) = self.storage() else {
            tracing::warn!(tenant = tenant_id, "snapshot_gc_not_configured");
            return Err(ServiceError::internal("Snapshot storage is not configured"));
        };
        let grace = TimeDelta::microseconds((self.lifecycle.gc_grace_seconds * 1e6) as i64);
        let cutoff = as_of
            .checked_sub_signed(grace)
            .ok_or_else(|| ServiceError::internal("snapshot collection grace is out of range"))?;
        let reachable = self.reachable_snapshot_keys(tenant_id).await?;
        let scan = match storage
            .scan_unreachable(tenant_id, &reachable, cutoff)
            .await
        {
            Ok(scan) => Some(scan),
            Err(error) if matches!(error.status, 400 | 404) => None,
            Err(error) => return Err(error),
        };
        let Some(lease) = self.acquire_lease(tenant_id, None, true).await? else {
            tracing::info!(tenant = tenant_id, "snapshot_gc_busy");
            return Ok(0);
        };
        let fence = storage.begin_collection(tenant_id).await?;
        let guard = CollectionGuard {
            lease: &lease,
            cache: self.tenant_cache.as_deref(),
            deletion_attempted: AtomicBool::new(false),
        };
        let outcome: ServiceResult<i64> = async {
            lease.confirm().await?;
            let reachable = self.reachable_snapshot_keys(tenant_id).await?;
            let deleted = storage
                .collect_unreachable(tenant_id, &reachable, cutoff, &fence, &guard, scan.as_ref())
                .await?;
            lease.confirm().await?;
            storage.finish_collection(tenant_id, &fence).await?;
            Ok(deleted)
        }
        .await;
        if outcome.is_err() && !guard.deletion_attempted.load(Ordering::SeqCst) {
            storage.abort_collection(tenant_id, &fence).await;
        }
        let deleted = outcome? + self.collect_images(&lease, cutoff).await?;
        self.finish_lease(lease, true).await?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_collection_preserves_references_grace_and_foreign_objects() {
        let now = Utc::now();
        let old = now - TimeDelta::hours(2);
        let hash = crate::sha256_hex(b"image");
        let key = crate::images::key("t", "project", &hash).unwrap();
        let foreign = crate::images::key("other", "project", &hash).unwrap();
        let mut reachable = BTreeSet::from([key.clone()]);
        assert!(!expired_image("t", &key, old, now, &reachable));
        reachable.clear();
        assert!(!expired_image("t", &key, now, now, &reachable));
        assert!(!expired_image("t", &foreign, old, now, &reachable));
        assert!(!expired_image("t", "t/images/bad", old, now, &reachable));
        assert!(expired_image("t", &key, old, now, &reachable));
    }

    #[test]
    fn lease_segments_are_trimmed_and_bounded() {
        assert_eq!(safe_segment(" tenant-a ", "tenant_id").unwrap(), "tenant-a");
        for invalid in ["", "  ", ".", "..", "a/b", "a\\b", "a\nb", "ñ"] {
            assert!(safe_segment(invalid, "tenant_id").is_err(), "{invalid}");
        }
        assert!(safe_segment(&"a".repeat(256), "tenant_id").is_err());
    }
}
