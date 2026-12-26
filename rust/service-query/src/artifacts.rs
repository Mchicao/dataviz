use crate::digest;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, SharedObjects};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceRef {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub resource: ResourceRef,
    pub name: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct ArtifactVersion {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: Option<String>,
    pub version_id: String,
    pub name: String,
    pub object_key: String,
    pub size_bytes: usize,
    pub checksum: String,
    pub created_at: DateTime<Utc>,
}
fn segment<'a>(value: &'a str, label: &str) -> ServiceResult<&'a str> {
    let v = value.trim();
    if matches!(v, "" | "." | "..")
        || v.len() > 255
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(ServiceError::bad_request(format!(
            "Invalid artifact key segment '{label}': must be 1-255 characters of [A-Za-z0-9._-]."
        )));
    }
    Ok(v)
}
impl ResourceRef {
    fn authorize(&self, p: &Principal) -> ServiceResult<()> {
        if self.tenant_id != p.tenant_id || self.tenant_id.trim() != self.tenant_id {
            return Err(ServiceError::new(
                "Access denied: artifact belongs to a different tenant.",
                403,
                "ACCESS_DENIED",
            ));
        }
        Ok(())
    }
    pub fn prefix(&self) -> ServiceResult<String> {
        let mut path = format!(
            "{}/{}/",
            segment(&self.tenant_id, "tenant_id")?,
            segment(&self.organization_id, "organization_id")?
        );
        for (label, v) in [
            ("project_id", &self.project_id),
            ("version_id", &self.version_id),
        ] {
            if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
                path.push_str(segment(s, label)?);
                path.push('/')
            }
        }
        Ok(path)
    }
}
impl ArtifactRef {
    pub fn object_key(&self) -> ServiceResult<String> {
        if self
            .resource
            .version_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(ServiceError::bad_request(
                "ArtifactRef.resource.version_id is required",
            ));
        }
        Ok(format!(
            "{}{}",
            self.resource.prefix()?,
            segment(&self.name, "name")?
        ))
    }
}
fn immutable() -> ServiceError {
    ServiceError::new("Artifact version is immutable.", 409, "ARTIFACT_IMMUTABLE")
}
pub struct ArtifactService(pub SharedObjects);
impl ArtifactService {
    pub async fn put(
        &self,
        p: &Principal,
        r: &ArtifactRef,
        data: &[u8],
    ) -> ServiceResult<ArtifactVersion> {
        let resource = &r.resource;
        resource.authorize(p)?;
        let key = r.object_key()?;
        if !self.0.put_if_absent(&key, data).await? {
            return Err(immutable());
        }
        Ok(ArtifactVersion {
            tenant_id: resource.tenant_id.clone(),
            organization_id: resource.organization_id.clone(),
            project_id: resource.project_id.clone(),
            version_id: resource.version_id.clone().unwrap_or_default(),
            name: r.name.trim().into(),
            object_key: key,
            size_bytes: data.len(),
            checksum: digest(data),
            created_at: Utc::now(),
        })
    }
    pub async fn get(&self, p: &Principal, r: &ArtifactRef) -> ServiceResult<Vec<u8>> {
        r.resource.authorize(p)?;
        self.0.get(&r.object_key()?).await
    }
    pub async fn list(&self, p: &Principal, r: &ResourceRef) -> ServiceResult<Vec<String>> {
        r.authorize(p)?;
        self.0.list(&r.prefix()?).await
    }
    pub async fn latest(
        &self,
        p: &Principal,
        r: &ArtifactRef,
    ) -> ServiceResult<Option<ArtifactRef>> {
        r.resource.authorize(p)?;
        let Some(k) = self.0.list(&r.object_key()?).await?.into_iter().max() else {
            return Ok(None);
        };
        Ok(Some(ArtifactRef {
            resource: r.resource.clone(),
            name: segment(k.rsplit('/').next().unwrap_or_default(), "name")?.into(),
        }))
    }
    pub async fn delete(&self, p: &Principal, r: &ArtifactRef) -> ServiceResult<()> {
        r.resource.authorize(p)?;
        let key = r.object_key()?;
        Err(if self.0.exists(&key).await? {
            immutable()
        } else {
            ServiceError::not_found("artifact", &key)
        })
    }
}
