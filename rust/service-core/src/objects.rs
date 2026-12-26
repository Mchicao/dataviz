use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::{ServiceError, ServiceResult};

#[async_trait]
pub trait ObjectBackend: Send + Sync {
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> ServiceResult<bool>;
    async fn get(&self, key: &str) -> ServiceResult<Vec<u8>>;
    async fn delete(&self, key: &str) -> ServiceResult<()>;
    async fn exists(&self, key: &str) -> ServiceResult<bool>;
    async fn list(&self, prefix: &str) -> ServiceResult<Vec<String>>;
    async fn list_uploaded(&self, prefix: &str) -> ServiceResult<BTreeMap<String, DateTime<Utc>>>;
    async fn put_file_if_absent(&self, key: &str, source: &Path, size: u64) -> ServiceResult<bool>;
    async fn download_to(
        &self,
        key: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> ServiceResult<u64>;
    async fn ready(&self) -> bool;
}

pub type SharedObjects = Arc<dyn ObjectBackend>;

type Stored = BTreeMap<String, (Vec<u8>, DateTime<Utc>)>;

#[derive(Default)]
pub struct MemoryObjects {
    objects: Mutex<Stored>,
}

impl MemoryObjects {
    fn lock(&self) -> MutexGuard<'_, Stored> {
        self.objects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert_if_absent(&self, key: &str, data: impl Into<Vec<u8>>) -> ServiceResult<bool> {
        if key.is_empty() {
            return Err(ServiceError::bad_request("key must be a non-empty string"));
        }
        let mut objects = self.lock();
        if objects.contains_key(key) {
            return Ok(false);
        }
        objects.insert(key.to_owned(), (data.into(), Utc::now()));
        Ok(true)
    }
}

#[async_trait]
impl ObjectBackend for MemoryObjects {
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> ServiceResult<bool> {
        self.insert_if_absent(key, data)
    }

    async fn get(&self, key: &str) -> ServiceResult<Vec<u8>> {
        self.lock()
            .get(key)
            .map(|(data, _)| data.clone())
            .ok_or_else(|| ServiceError::not_found("object", key))
    }

    async fn delete(&self, key: &str) -> ServiceResult<()> {
        self.lock()
            .remove(key)
            .map(|_| ())
            .ok_or_else(|| ServiceError::not_found("object", key))
    }

    async fn exists(&self, key: &str) -> ServiceResult<bool> {
        Ok(self.lock().contains_key(key))
    }

    async fn list(&self, prefix: &str) -> ServiceResult<Vec<String>> {
        Ok(self.list_uploaded(prefix).await?.into_keys().collect())
    }

    async fn list_uploaded(&self, prefix: &str) -> ServiceResult<BTreeMap<String, DateTime<Utc>>> {
        Ok(self
            .lock()
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, (_, uploaded))| (key.clone(), *uploaded))
            .collect())
    }

    async fn put_file_if_absent(&self, key: &str, source: &Path, size: u64) -> ServiceResult<bool> {
        let data = tokio::fs::read(source)
            .await
            .map_err(ServiceError::internal)?;
        if data.len() as u64 != size {
            return Err(ServiceError::bad_request("Object size mismatch"));
        }
        self.insert_if_absent(key, data)
    }

    async fn download_to(
        &self,
        key: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> ServiceResult<u64> {
        let data = self.get(key).await?;
        let size = data.len() as u64;
        if size > max_bytes {
            return Err(ServiceError::bad_request("Object exceeds download budget"));
        }
        tokio::fs::write(destination, data)
            .await
            .map_err(ServiceError::internal)?;
        Ok(size)
    }

    async fn ready(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_upload_keeps_its_allocation_and_cannot_replace_an_existing_key() {
        let objects = MemoryObjects::default();
        let data = vec![1, 2, 3];
        let allocation = data.as_ptr();
        assert!(objects.insert_if_absent("upload", data).unwrap());
        assert_eq!(objects.lock()["upload"].0.as_ptr(), allocation);
        assert!(!objects.insert_if_absent("upload", vec![4]).unwrap());
        assert_eq!(objects.lock()["upload"].0, [1, 2, 3]);
        assert!(objects.insert_if_absent("", vec![5]).is_err());
    }

    #[tokio::test]
    async fn stored_objects_are_immutable_and_listed_by_prefix() {
        let objects = MemoryObjects::default();
        assert!(objects.put_if_absent("a/1", b"first").await.unwrap());
        assert!(!objects.put_if_absent("a/1", b"second").await.unwrap());
        assert!(objects.put_if_absent("b/1", b"other").await.unwrap());
        assert_eq!(objects.get("a/1").await.unwrap(), b"first");
        assert_eq!(objects.list("a/").await.unwrap(), ["a/1"]);
        objects.delete("a/1").await.unwrap();
        assert_eq!(objects.get("a/1").await.unwrap_err().status, 404);
    }
}
