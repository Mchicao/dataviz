use super::*;
use dataviz_semantic_authoring::SemanticModel;
use std::{
    collections::VecDeque,
    sync::{Mutex, OnceLock, PoisonError},
};

const MAX_VERSIONS: usize = 4;

struct Entry<T> {
    tenant: String,
    version: String,
    revision: String,
    value: Arc<T>,
}
pub(super) struct VersionCache<T>(Mutex<VecDeque<Entry<T>>>);

impl<T> Default for VersionCache<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}
impl<T> VersionCache<T> {
    fn entries(&self) -> std::sync::MutexGuard<'_, VecDeque<Entry<T>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn get(&self, tenant: &str, version: &str, revision: &str) -> Option<Arc<T>> {
        let mut entries = self.entries();
        let position = entries
            .iter()
            .position(|e| e.tenant == tenant && e.version == version && e.revision == revision)?;
        let entry = entries.remove(position)?;
        let value = entry.value.clone();
        entries.push_back(entry);
        Some(value)
    }
    pub fn put(&self, tenant: &str, version: &str, revision: String, value: T) -> Arc<T> {
        let value = Arc::new(value);
        let mut entries = self.entries();
        entries.retain(|e| e.tenant != tenant || e.version != version);
        if entries.len() >= MAX_VERSIONS {
            entries.pop_front();
        }
        entries.push_back(Entry {
            tenant: tenant.to_owned(),
            version: version.to_owned(),
            revision,
            value: value.clone(),
        });
        value
    }
}

pub(super) struct VersionModel {
    pub authored: Option<SemanticModel>,
    queried: OnceLock<Option<Arc<q::SemanticModel>>>,
}
impl VersionModel {
    pub fn new(authored: Option<SemanticModel>) -> Self {
        Self {
            authored,
            queried: OnceLock::new(),
        }
    }
    pub fn queried(&self) -> ServiceResult<Option<Arc<q::SemanticModel>>> {
        if let Some(known) = self.queried.get() {
            return Ok(known.clone());
        }
        let parsed = self
            .authored
            .as_ref()
            .map(|model| from_value(model.to_value()).map(Arc::new))
            .transpose()?;
        Ok(self.queried.get_or_init(|| parsed).clone())
    }
}

pub(super) async fn current_revision(
    store: &st::PostgresStore,
    tenant: &str,
    version: &str,
) -> ServiceResult<Option<String>> {
    let row = store
        .database()
        .tenant_row(
            tenant,
            "SELECT xmin::text || ':' || ctid::text FROM versions WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &version],
        )
        .await?;
    Ok(row.map(|row| row.try_get(0)).transpose()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_revision_of_the_same_tenant_is_reused() {
        let cache = VersionCache::default();
        cache.put("a", "v", "1".into(), 10);
        assert_eq!(cache.get("a", "v", "1").as_deref(), Some(&10));
        assert!(cache.get("b", "v", "1").is_none());
        assert!(cache.get("a", "v", "2").is_none());
        cache.put("a", "v", "2".into(), 20);
        assert!(cache.get("a", "v", "1").is_none());
        for n in 1..MAX_VERSIONS {
            cache.put("a", &format!("v{n}"), "1".into(), n);
        }
        assert_eq!(cache.get("a", "v", "2").as_deref(), Some(&20));
        cache.put("a", "last", "1".into(), 0);
        assert!(cache.get("a", "v1", "1").is_none());
        assert!(cache.get("a", "v", "2").is_some());
    }
}
