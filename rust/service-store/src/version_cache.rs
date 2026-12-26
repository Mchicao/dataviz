use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

const MAX_ENTRIES: usize = 32;
const MAX_WEIGHT: usize = 32 << 20;
const NODE_WEIGHT: usize = 96;

struct Entry<T> {
    tenant: String,
    version: String,
    part: Option<String>,
    revision: String,
    weight: usize,
    value: Arc<T>,
}

impl<T> Entry<T> {
    fn holds(&self, tenant: &str, version: &str, part: Option<&str>) -> bool {
        self.tenant == tenant && self.version == version && self.part.as_deref() == part
    }
}

pub(crate) struct VersionCache<T>(Mutex<VecDeque<Entry<T>>>);

impl<T> Default for VersionCache<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T> VersionCache<T> {
    fn entries(&self) -> MutexGuard<'_, VecDeque<Entry<T>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(
        &self,
        tenant: &str,
        version: &str,
        part: Option<&str>,
        revision: &str,
    ) -> Option<Arc<T>> {
        let mut entries = self.entries();
        let position = entries
            .iter()
            .position(|entry| entry.holds(tenant, version, part) && entry.revision == revision)?;
        let entry = entries.remove(position)?;
        let value = entry.value.clone();
        entries.push_back(entry);
        Some(value)
    }

    pub fn put(
        &self,
        tenant: &str,
        version: &str,
        part: Option<&str>,
        revision: &str,
        weight: usize,
        value: Arc<T>,
    ) {
        let mut entries = self.entries();
        entries.retain(|entry| {
            !entry.holds(tenant, version, part)
                && (entry.tenant != tenant
                    || entry.version != version
                    || entry.revision == revision)
        });
        if weight > MAX_WEIGHT {
            return;
        }
        let mut held: usize = entries.iter().map(|entry| entry.weight).sum();
        while entries.len() >= MAX_ENTRIES || held + weight > MAX_WEIGHT {
            let Some(oldest) = entries.pop_front() else {
                break;
            };
            held -= oldest.weight;
        }
        entries.push_back(Entry {
            tenant: tenant.to_owned(),
            version: version.to_owned(),
            part: part.map(str::to_owned),
            revision: revision.to_owned(),
            weight,
            value,
        });
    }
}

pub(crate) fn weight(value: &Value) -> usize {
    NODE_WEIGHT
        + match value {
            Value::Null | Value::Bool(_) => 0,
            Value::Number(number) => number.as_str().len(),
            Value::String(text) => text.len(),
            Value::Array(items) => items.iter().map(weight).sum(),
            Value::Object(entries) => entries
                .iter()
                .map(|(key, item)| NODE_WEIGHT + key.len() + weight(item))
                .sum(),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_part_and_revision_of_the_same_tenant_is_reused() {
        let cache = VersionCache::default();
        let put = |tenant: &str, part: Option<&str>, revision: &str, value: u8| {
            cache.put(tenant, "v", part, revision, 1, Arc::new(value));
        };
        let get = |tenant: &str, part: Option<&str>, revision: &str| {
            cache.get(tenant, "v", part, revision).map(|value| *value)
        };
        put("a", None, "1", 1);
        put("a", Some("p"), "1", 2);
        assert_eq!(get("a", None, "1"), Some(1));
        assert_eq!(get("a", Some("p"), "1"), Some(2));
        assert_eq!(get("a", Some("q"), "1"), None);
        assert_eq!(get("b", None, "1"), None);
        assert_eq!(get("a", None, "2"), None);
        put("b", None, "1", 3);
        put("a", None, "2", 4);
        assert_eq!(get("a", None, "1"), None);
        assert_eq!(get("a", Some("p"), "1"), None);
        assert_eq!(get("b", None, "1"), Some(3));
    }

    #[test]
    fn entries_and_weight_are_bounded_and_the_oldest_leaves_first() {
        let cache = VersionCache::default();
        for number in 0..MAX_ENTRIES {
            cache.put("t", &number.to_string(), None, "1", 1, Arc::new(number));
        }
        assert!(cache.get("t", "0", None, "1").is_some());
        cache.put("t", "next", None, "1", 1, Arc::new(0));
        assert!(cache.get("t", "0", None, "1").is_some());
        assert!(cache.get("t", "1", None, "1").is_none());
        cache.put("t", "wide", None, "1", MAX_WEIGHT, Arc::new(0));
        assert_eq!(cache.entries().len(), 1);
        cache.put("t", "wider", None, "1", MAX_WEIGHT + 1, Arc::new(0));
        assert!(cache.get("t", "wider", None, "1").is_none());
        assert!(cache.get("t", "wide", None, "1").is_some());
    }

    #[test]
    fn weight_grows_with_every_node_key_and_text() {
        let small = weight(&serde_json::json!({"k": [1]}));
        assert!(small >= 4 * NODE_WEIGHT);
        assert!(weight(&serde_json::json!({"k": [1, "x".repeat(1000)]})) > small + 1000);
    }
}
