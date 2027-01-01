use crate::{
    DatasetManifest, DatasetSnapshotStorage, canonical_json, digest,
    errors::*,
    manifest::{hash_valid, prefix},
    snapshots::hash,
};
use chrono::{DateTime, TimeDelta, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const DELETION_MINUTES: i64 = 30;
const FENCE_ABANDONED_MINUTES: i64 = 60;

type Uploaded = BTreeMap<String, DateTime<Utc>>;
type Keys = BTreeSet<String>;
pub struct CollectionScan {
    tenant: String,
    cutoff: DateTime<Utc>,
    pub(crate) candidates: Uploaded,
}
impl CollectionScan {
    pub fn candidates(&self) -> &Uploaded {
        &self.candidates
    }
}
fn fence(tenant: &str) -> ServiceResult<String> {
    prefix(tenant)?;
    Ok(format!("tenants/{tenant}/dataset-gc/fence.json"))
}
fn body(tenant: &str, owner: &str) -> ServiceResult<Vec<u8>> {
    canonical_json(&json!({"format_version":1,"tenant_id":tenant,"owner":owner}))
}
fn fenced() -> ServiceError {
    ServiceError::dataset_maintenance(
        "Dataset snapshot collection is fenced; recovery requires collector quiescence.",
    )
}
fn category(relative: &str) -> Option<(u8, &str)> {
    for (i, p) in ["logical/", "manifests/"].iter().enumerate() {
        if let Some(h) = relative
            .strip_prefix(*p)
            .and_then(|v| v.strip_suffix(".json"))
            .filter(|h| hash_valid(h))
        {
            return Some((i as u8, h));
        }
    }
    let (dir, h) = relative
        .strip_prefix("blobs/sha256/")?
        .strip_suffix(".parquet")?
        .split_once('/')?;
    (hash_valid(h) && dir == &h[..2]).then_some((2, h))
}
impl DatasetSnapshotStorage {
    pub async fn assert_publication_unfenced(&self, t: &str) -> ServiceResult<()> {
        if self.backend.exists(&fence(t)?).await? {
            Err(fenced())
        } else {
            Ok(())
        }
    }
    async fn verify_fence(&self, t: &str, owner: &str) -> ServiceResult<()> {
        if self.backend.get(&fence(t)?).await? != body(t, owner)? {
            return Err(material(
                "Dataset snapshot collection fence ownership mismatch.",
            ));
        }
        Ok(())
    }
    async fn fence_placed(&self, t: &str) -> ServiceResult<Option<DateTime<Utc>>> {
        let key = fence(t)?;
        Ok(self.backend.list_uploaded(&key).await?.remove(&key))
    }
    pub async fn begin_collection(&self, t: &str) -> ServiceResult<String> {
        self.begin_collection_at(t, Utc::now()).await
    }
    pub(crate) async fn begin_collection_at(
        &self,
        t: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<String> {
        if let Some(placed) = self.fence_placed(t).await?
            && (now - placed).num_minutes() >= FENCE_ABANDONED_MINUTES
        {
            match self.backend.delete(&fence(t)?).await {
                Err(e) if e.status != 404 => return Err(e),
                _ => tracing::warn!(tenant = t, %placed, "snapshot_gc_fence_reclaimed"),
            }
        }
        let owner = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let result = match self
            .backend
            .put_if_absent(&fence(t)?, &body(t, &owner)?)
            .await
        {
            Ok(false) => return Err(fenced()),
            Ok(true) => self.verify_fence(t, &owner).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            self.abort_collection(t, &owner).await;
            return Err(e);
        }
        Ok(owner)
    }
    pub async fn finish_collection(&self, t: &str, owner: &str) -> ServiceResult<()> {
        self.verify_fence(t, owner).await?;
        self.backend.delete(&fence(t)?).await
    }
    pub async fn abort_collection(&self, t: &str, owner: &str) {
        if let Err(e) = self.finish_collection(t, owner).await
            && e.status != 404
        {
            tracing::warn!("snapshot_gc_fence_cleanup_failed")
        }
    }
    async fn retained(
        &self,
        t: &str,
        bound: &Keys,
        cutoff: DateTime<Utc>,
    ) -> ServiceResult<(Uploaded, Keys)> {
        let p = format!("{}/", prefix(t)?);
        let uploaded = self.backend.list_uploaded(&p).await?;
        let mut retained = bound.clone();
        for (k, date) in &uploaded {
            let rel = k.strip_prefix(&p).ok_or_else(invalid)?;
            if bound.contains(k)
                || *date <= cutoff
                || !(rel.starts_with("logical/") || rel.starts_with("manifests/"))
            {
                continue;
            }
            let dir = self.temp().await?;
            let path = dir.path().join("retained");
            self.backend
                .download_to(k, &path, self.max_snapshot_bytes())
                .await?;
            let data = tokio::fs::read(path).await.map_err(io)?;
            let m: DatasetManifest = serde_json::from_slice(&data).map_err(|_| invalid())?;
            m.validate()?;
            if m.tenant_id != t {
                return Err(material("GC retained manifest tenant mismatch"));
            }
            retained.extend(m.files.into_iter().map(|v| v.reference));
            if rel.starts_with("logical/") {
                retained.insert(format!("{p}manifests/{}.json", digest(&data)));
            }
        }
        Ok((uploaded, retained))
    }
    pub async fn scan_unreachable(
        &self,
        t: &str,
        reachable: &Keys,
        as_of: DateTime<Utc>,
        grace: TimeDelta,
    ) -> ServiceResult<CollectionScan> {
        let cutoff = as_of
            .checked_sub_signed(grace)
            .filter(|d| *d <= as_of)
            .ok_or_else(invalid)?;
        let (uploaded, retained) = self.retained(t, reachable, cutoff).await?;
        let dir = self.temp().await?;
        let path = dir.path().join("verify-gc");
        let mut candidates = Uploaded::new();
        let p = format!("{}/", prefix(t)?);
        for (k, at) in uploaded {
            if retained.contains(&k) || at > cutoff {
                continue;
            }
            let Some((kind, h)) = k.strip_prefix(&p).and_then(category) else {
                continue;
            };
            self.backend
                .download_to(&k, &path, self.max_snapshot_bytes())
                .await?;
            let (actual, size) = hash(&path).await?;
            if kind == 0 {
                let m: DatasetManifest =
                    serde_json::from_slice(&tokio::fs::read(&path).await.map_err(io)?)
                        .map_err(|_| invalid())?;
                if m.tenant_id != t || m.logical_content_sha256 != h || m.sha256()? != actual {
                    return Err(material("GC logical index integrity mismatch"));
                }
                self.verify(
                    &format!("{p}manifests/{actual}.json"),
                    &actual,
                    size,
                    &dir.path().join("verify-index"),
                )
                .await?;
            } else if actual != h {
                return Err(material("GC object integrity mismatch"));
            }
            candidates.insert(k, at);
        }
        Ok(CollectionScan {
            tenant: t.into(),
            cutoff,
            candidates,
        })
    }
    pub(crate) async fn delete_until(
        &self,
        keys: &[String],
        deadline: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        for (deleted, k) in keys.iter().enumerate() {
            if Utc::now() >= deadline {
                tracing::warn!(remaining = keys.len() - deleted, "snapshot_gc_out_of_time");
                return Ok(deleted);
            }
            self.backend.delete(k).await?;
        }
        Ok(keys.len())
    }
    pub async fn collect_unreachable<F: std::future::Future<Output = ServiceResult<()>>>(
        &self,
        t: &str,
        reachable: &Keys,
        owner: &str,
        scan: CollectionScan,
        before_delete: impl FnOnce() -> F,
    ) -> ServiceResult<usize> {
        if scan.tenant != t {
            return Err(invalid());
        }
        self.verify_fence(t, owner).await?;
        if scan.candidates.is_empty() {
            return Ok(0);
        }
        let (uploaded, retained) = self.retained(t, reachable, scan.cutoff).await?;
        let mut keys = scan
            .candidates
            .into_iter()
            .filter(|(k, d)| uploaded.get(k) == Some(d) && !retained.contains(k))
            .map(|(k, _)| k)
            .collect::<Vec<_>>();
        keys.sort_by_key(|k| (!k.contains("/logical/"), !k.contains("/manifests/")));
        if keys.is_empty() {
            return Ok(0);
        }
        self.evict_tenant(t).await?;
        self.verify_fence(t, owner).await?;
        let deadline =
            self.fence_placed(t).await?.ok_or_else(fenced)? + TimeDelta::minutes(DELETION_MINUTES);
        before_delete().await?;
        let result = self.delete_until(&keys, deadline).await;
        self.evict_tenant(t).await?;
        result
    }
}
