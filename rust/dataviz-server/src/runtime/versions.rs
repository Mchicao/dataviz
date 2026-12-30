use super::*;
use dataviz_semantic_authoring::SemanticModel;
use std::{
    any::Any,
    collections::VecDeque,
    sync::{Mutex, OnceLock, PoisonError},
};

const MAX_ENTRIES: usize = 32;
const MAX_WEIGHT: usize = 32 << 20;

type Document = dyn Any + Send + Sync;
struct Entry {
    tenant: String,
    version: String,
    revision: String,
    weight: usize,
    value: Arc<Document>,
}
impl Entry {
    fn holds(&self, tenant: &str, version: &str) -> bool {
        self.tenant == tenant && self.version == version
    }
}
#[derive(Default)]
pub(super) struct VersionCache(Mutex<VecDeque<Entry>>);

impl VersionCache {
    fn entries(&self) -> std::sync::MutexGuard<'_, VecDeque<Entry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn get<T: Any + Send + Sync>(
        &self,
        tenant: &str,
        version: &str,
        revision: &str,
    ) -> Option<Arc<T>> {
        let mut entries = self.entries();
        let position = entries.iter().position(|e| {
            e.holds(tenant, version) && e.revision == revision && (*e.value).is::<T>()
        })?;
        let entry = entries.remove(position)?;
        let value = entry.value.clone();
        entries.push_back(entry);
        value.downcast().ok()
    }
    pub fn put<T: Any + Send + Sync>(
        &self,
        tenant: &str,
        version: &str,
        revision: String,
        weight: usize,
        value: Arc<T>,
    ) {
        let mut entries = self.entries();
        entries.retain(|e| {
            !e.holds(tenant, version) || (e.revision == revision && !(*e.value).is::<T>())
        });
        let mut held = weight + entries.iter().map(|e| e.weight).sum::<usize>();
        while entries.len() >= MAX_ENTRIES || held > MAX_WEIGHT {
            let oldest = entries.iter().position(|e| !e.holds(tenant, version));
            let Some(oldest) = oldest.and_then(|position| entries.remove(position)) else {
                break;
            };
            held -= oldest.weight;
        }
        entries.push_back(Entry {
            tenant: tenant.to_owned(),
            version: version.to_owned(),
            revision,
            weight,
            value,
        });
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

    fn put(cache: &VersionCache, tenant: &str, version: &str, revision: &str, weight: usize) {
        cache.put(tenant, version, revision.into(), weight, Arc::new(weight));
    }
    fn found(cache: &VersionCache, tenant: &str, version: &str, revision: &str) -> Option<usize> {
        cache
            .get::<usize>(tenant, version, revision)
            .map(|value| *value)
    }

    #[test]
    fn only_the_same_revision_of_the_same_tenant_is_reused() {
        let cache = VersionCache::default();
        put(&cache, "a", "v", "1", 10);
        assert_eq!(found(&cache, "a", "v", "1"), Some(10));
        assert!(found(&cache, "b", "v", "1").is_none());
        assert!(found(&cache, "a", "v", "2").is_none());
        assert!(cache.get::<String>("a", "v", "1").is_none());
        cache.put("a", "v", "1".into(), 1, Arc::new("model".to_owned()));
        assert_eq!(found(&cache, "a", "v", "1"), Some(10));
        put(&cache, "a", "v", "2", 20);
        assert!(found(&cache, "a", "v", "1").is_none());
        assert!(cache.get::<String>("a", "v", "1").is_none());
        assert_eq!(found(&cache, "a", "v", "2"), Some(20));
    }

    #[test]
    fn many_small_versions_are_kept_within_one_weight() {
        let cache = VersionCache::default();
        for n in 0..MAX_ENTRIES {
            put(&cache, "a", &n.to_string(), "1", 1);
        }
        assert_eq!(found(&cache, "a", "0", "1"), Some(1));
        put(&cache, "a", "next", "1", 1);
        assert!(found(&cache, "a", "0", "1").is_some());
        assert!(found(&cache, "a", "1", "1").is_none());
        put(&cache, "a", "half", "1", MAX_WEIGHT / 2);
        put(&cache, "a", "rest", "1", MAX_WEIGHT / 2);
        assert_eq!(cache.entries().len(), 2);
        put(&cache, "a", "more", "1", 1);
        assert!(found(&cache, "a", "half", "1").is_none());
        assert!(found(&cache, "a", "rest", "1").is_some());
    }

    #[test]
    fn the_newest_version_stays_whole_even_above_the_weight() {
        let cache = VersionCache::default();
        put(&cache, "a", "old", "1", 1);
        put(&cache, "a", "wide", "1", MAX_WEIGHT + 1);
        cache.put("a", "wide", "1".into(), 1, Arc::new("model".to_owned()));
        assert_eq!(cache.entries().len(), 2);
        assert!(found(&cache, "a", "wide", "1").is_some());
        assert!(cache.get::<String>("a", "wide", "1").is_some());
        put(&cache, "a", "old", "1", 1);
        assert!(found(&cache, "a", "wide", "1").is_none());
        assert!(found(&cache, "a", "old", "1").is_some());
    }
}
