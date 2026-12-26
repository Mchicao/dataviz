use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, SharedObjects};
use serde::{Deserialize, Serialize};

use crate::analysis::contracts::FreshnessStatus;
use crate::common::{ResourceRef, artifact_key, sha256_hex};

pub const SOURCE_VALIDITY_SECONDS: i64 = 86_400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceObservation {
    pub version_id: String,
    pub datasource: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub checked_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub valid_until: DateTime<Utc>,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub source_updated_at: Option<DateTime<Utc>>,
}

impl SourceObservation {
    pub fn materialized(version_id: &str, datasource: &str, checked_at: DateTime<Utc>) -> Self {
        Self {
            version_id: version_id.to_owned(),
            datasource: datasource.to_owned(),
            checked_at,
            valid_until: checked_at + Duration::seconds(SOURCE_VALIDITY_SECONDS),
            source_updated_at: None,
        }
    }

    pub fn validate(&self) -> ServiceResult<()> {
        if self.valid_until <= self.checked_at {
            return Err(ServiceError::bad_request(
                "La vigencia debe seguir a la comprobación del origen.",
            ));
        }
        if let Some(updated_at) = self.source_updated_at
            && updated_at > self.checked_at
        {
            return Err(ServiceError::bad_request(
                "El origen no puede declarar una actualización futura.",
            ));
        }
        Ok(())
    }

    pub fn order_key(&self) -> String {
        let moment = self.checked_at;
        format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}{:06}",
            moment.year(),
            moment.month(),
            moment.day(),
            moment.hour(),
            moment.minute(),
            moment.second(),
            moment.timestamp_subsec_micros()
        )
    }
}

pub fn evaluate_freshness(
    observation: Option<&SourceObservation>,
    now: DateTime<Utc>,
) -> FreshnessStatus {
    match observation {
        None => FreshnessStatus::Unknown,
        Some(obs) if now < obs.valid_until => FreshnessStatus::Fresh,
        Some(_) => FreshnessStatus::Stale,
    }
}

pub fn artifact_immutable_error() -> ServiceError {
    ServiceError::new("Artifact version is immutable.", 409, "ARTIFACT_IMMUTABLE")
}

#[derive(Clone)]
pub struct ArtifactClient {
    objects: SharedObjects,
}

impl ArtifactClient {
    pub fn new(objects: SharedObjects) -> Self {
        Self { objects }
    }

    pub fn objects(&self) -> &SharedObjects {
        &self.objects
    }

    pub fn require_same_tenant(principal: &Principal, resource: &ResourceRef) -> ServiceResult<()> {
        if principal.tenant_id != resource.tenant_id {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }

    pub async fn put(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        name: &str,
        data: &[u8],
    ) -> ServiceResult<String> {
        Self::require_same_tenant(principal, resource)?;
        let key = artifact_key(resource, Some(name))?;
        if !self.objects.put_if_absent(&key, data).await? {
            return Err(artifact_immutable_error());
        }
        Ok(key)
    }

    pub async fn get(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        name: &str,
    ) -> ServiceResult<Vec<u8>> {
        Self::require_same_tenant(principal, resource)?;
        let key = artifact_key(resource, Some(name))?;
        self.objects.get(&key).await
    }

    pub async fn latest(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        prefix_name: &str,
    ) -> ServiceResult<Option<String>> {
        Self::require_same_tenant(principal, resource)?;
        let prefix = artifact_key(resource, Some(prefix_name))?;
        let keys = self.objects.list(&prefix).await?;
        Ok(keys
            .into_iter()
            .max()
            .and_then(|key| key.rsplit('/').next().map(str::to_owned)))
    }
}

#[derive(Clone)]
pub struct ArtifactSourceObservations {
    artifacts: ArtifactClient,
}

impl ArtifactSourceObservations {
    pub fn new(objects: SharedObjects) -> Self {
        Self {
            artifacts: ArtifactClient::new(objects),
        }
    }

    pub fn base_name(datasource: &str) -> String {
        format!(
            "source-observation-{}.json",
            sha256_hex(datasource.as_bytes())
        )
    }

    pub async fn record(
        &self,
        principal: &Principal,
        project_id: &str,
        observation: &SourceObservation,
    ) -> ServiceResult<()> {
        observation.validate()?;
        let resource =
            ResourceRef::version(&principal.tenant_id, project_id, &observation.version_id);
        let base = Self::base_name(&observation.datasource);
        let name = format!("{base}-{}", observation.order_key());
        let bytes = serde_json::to_vec(observation).map_err(ServiceError::internal)?;
        match self
            .artifacts
            .put(principal, &resource, &name, &bytes)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if err.status == 409 && err.code == "ARTIFACT_IMMUTABLE" => {
                let existing_bytes = self.artifacts.get(principal, &resource, &name).await?;
                let existing: SourceObservation =
                    serde_json::from_slice(&existing_bytes).map_err(|_| {
                        ServiceError::bad_request("Stored source observation is invalid.")
                    })?;
                existing.validate()?;
                if &existing != observation {
                    return Err(err);
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    pub async fn read(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: &str,
        datasource: &str,
    ) -> ServiceResult<Option<SourceObservation>> {
        let resource = ResourceRef::version(&principal.tenant_id, project_id, version_id);
        let base = Self::base_name(datasource);
        let latest = self
            .artifacts
            .latest(principal, &resource, &format!("{base}-"))
            .await?;
        let target_name = latest.as_deref().unwrap_or(base.as_str());
        let raw = match self.artifacts.get(principal, &resource, target_name).await {
            Ok(bytes) => bytes,
            Err(err) if err.status == 404 && latest.is_none() => return Ok(None),
            Err(err) => return Err(err),
        };
        let observation: SourceObservation = serde_json::from_slice(&raw)
            .map_err(|_| ServiceError::bad_request("Stored source observation is invalid."))?;
        observation.validate()?;
        if observation.version_id != version_id || observation.datasource != datasource {
            return Err(ServiceError::bad_request(
                "Atestación ajena a la versión o al datasource.",
            ));
        }
        if let Some(latest_name) = latest.as_deref() {
            let expected_name = format!("{base}-{}", observation.order_key());
            if latest_name != expected_name {
                return Err(ServiceError::bad_request(
                    "Atestación ajena a la versión o al datasource.",
                ));
            }
            let legacy_raw = match self.artifacts.get(principal, &resource, &base).await {
                Ok(bytes) => bytes,
                Err(err) if err.status == 404 => return Ok(Some(observation)),
                Err(err) => return Err(err),
            };
            let legacy: SourceObservation = serde_json::from_slice(&legacy_raw)
                .map_err(|_| ServiceError::bad_request("Stored source observation is invalid."))?;
            legacy.validate()?;
            if legacy.version_id != version_id || legacy.datasource != datasource {
                return Err(ServiceError::bad_request(
                    "Atestación ajena a la versión o al datasource.",
                ));
            }
            if observation.checked_at <= legacy.checked_at {
                return Ok(Some(legacy));
            }
        }
        Ok(Some(observation))
    }
}
