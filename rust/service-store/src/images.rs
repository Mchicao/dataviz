use std::collections::BTreeMap;

use dataviz_service_core::{ObjectBackend, ServiceError, ServiceResult};

use crate::store::PostgresStore;
use crate::{is_sha256, safe_segment, sha256_hex};

pub(crate) fn prefix(tenant: &str) -> ServiceResult<String> {
    Ok(format!("{}/images/", safe_segment(tenant, "tenant_id")?))
}

pub(crate) fn key(tenant: &str, project: &str, digest: &str) -> ServiceResult<String> {
    if !is_sha256(digest) {
        return Err(ServiceError::bad_request("Invalid image digest"));
    }
    let project = safe_segment(project, "project_id")?;
    Ok(format!("{}{project}/{digest}", prefix(tenant)?))
}

async fn persist(
    storage: &dyn ObjectBackend,
    tenant: &str,
    project: &str,
    digest: &str,
    bytes: &[u8],
) -> ServiceResult<()> {
    let key = key(tenant, project, digest)?;
    if sha256_hex(bytes) != digest
        || (!storage.put_if_absent(&key, bytes).await? && storage.get(&key).await? != bytes)
    {
        return Err(ServiceError::internal("Dashboard image integrity failure"));
    }
    Ok(())
}

impl PostgresStore {
    fn images(&self) -> ServiceResult<&dyn ObjectBackend> {
        self.image_storage
            .as_deref()
            .ok_or_else(|| ServiceError::internal("Image storage is unavailable"))
    }

    pub(crate) async fn persist_images(
        &self,
        tenant: &str,
        project: &str,
        images: &BTreeMap<String, Vec<u8>>,
    ) -> ServiceResult<()> {
        for (digest, bytes) in images {
            persist(self.images()?, tenant, project, digest, bytes).await?;
        }
        Ok(())
    }

    pub async fn version_image(
        &self,
        tenant: &str,
        version: &str,
        digest: &str,
    ) -> ServiceResult<Vec<u8>> {
        let row = self
            .database
            .tenant_row(
                tenant,
                "SELECT project_id FROM versions
                 WHERE tenant_id=$1 AND id=$2 AND (EXISTS (
                    SELECT 1 FROM jsonb_array_elements(render_plan->'visuals') AS visual
                    WHERE visual->>'kind'='image' AND visual#>>'{image,sha256}'=$3
                 ) OR EXISTS (
                    SELECT 1 FROM jsonb_path_query(presentation_ir, '$.pages[*].properties.image.sha256') AS picture
                    WHERE picture #>> '{}'=$3
                 ))",
                &[&tenant, &version, &digest],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Image", digest))?;
        let project: String = row.try_get(0)?;
        let bytes = self.images()?.get(&key(tenant, &project, digest)?).await?;
        if sha256_hex(&bytes) != digest {
            return Err(ServiceError::internal("Dashboard image integrity failure"));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataviz_service_core::MemoryObjects;

    #[tokio::test]
    async fn images_are_immutable_and_project_scoped() {
        let storage = MemoryObjects::default();
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
        let digest = sha256_hex(bytes);
        for _ in 0..2 {
            persist(&storage, "one", "a", &digest, bytes).await.unwrap();
        }
        assert_eq!(storage.list("one/images/").await.unwrap().len(), 1);
        for (tenant, project) in [("two", "a"), ("one", "b")] {
            let other = key(tenant, project, &digest).unwrap();
            assert!(!storage.exists(&other).await.unwrap());
        }
        assert!(
            persist(&storage, "one", "a", &digest, b"wrong")
                .await
                .is_err()
        );
        assert!(key("one", "../a", &digest).is_err());
        assert!(key("one", "a", "../other").is_err());
    }
}
