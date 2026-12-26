use dataviz_service_core::external_source::EntitySource;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value};
use tokio_postgres::Client;

use crate::canonical::canonical_sha256;
use crate::catalog::json_column;
use crate::errors::runtime_materialization;
use crate::external_sources::replace_external_sources;
use crate::ir::{CanonicalIr, IrSnapshot, blocking, validate_cross_ir_consistency};
use crate::jobs::{
    POPULATED_VERSION_COLUMNS, is_populated_version, is_untouched_start, lock_running_job,
};
use crate::snapshots::{PreparedSnapshots, snapshot_binding_digest};
use crate::store::PostgresStore;

#[derive(Debug, Clone, Default)]
pub struct Materialization {
    pub render_plan: Value,
    pub runtime_results: Option<Value>,
    pub datasets: Option<Value>,
    pub semantic_model: Option<Value>,
    pub presentation_ir: Option<Value>,
    pub interaction_ir: Option<Value>,
    pub credential_scan: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct VersionJobCompletion {
    pub job_id: String,
    pub lease_token: String,
    pub project_id: String,
    pub version_id: String,
    pub result: Value,
    pub materialization: Materialization,
    pub sources: Vec<EntitySource>,
}

struct MaterializedTarget<'a> {
    tenant_id: &'a str,
    project_id: Option<&'a str>,
    version_id: &'a str,
    keep_datasets: bool,
    overwrite_message: &'static str,
}

struct CanonicalColumns {
    semantic: Option<Value>,
    presentation: Option<Value>,
    interaction: Option<Value>,
    checksum: Option<String>,
}

fn invalid(message: &str) -> ServiceError {
    ServiceError::bad_request(message)
}

fn not_an_object(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_object())
}

impl Materialization {
    fn has_any_ir(&self) -> bool {
        self.semantic_model.is_some()
            || self.presentation_ir.is_some()
            || self.interaction_ir.is_some()
    }

    fn validate(&self) -> ServiceResult<()> {
        if !self.render_plan.is_object() {
            return Err(invalid("render_plan materialization is required"));
        }
        if not_an_object(self.runtime_results.as_ref()) {
            return Err(invalid("runtime_results materialization is invalid"));
        }
        if not_an_object(self.datasets.as_ref()) {
            return Err(invalid("datasets materialization is invalid"));
        }
        if not_an_object(self.semantic_model.as_ref()) {
            return Err(invalid("semantic_model materialization is invalid"));
        }
        if not_an_object(self.presentation_ir.as_ref()) {
            return Err(invalid("presentation_ir materialization is invalid"));
        }
        if not_an_object(self.interaction_ir.as_ref()) {
            return Err(invalid("interaction_ir materialization is invalid"));
        }
        if not_an_object(self.credential_scan.as_ref()) {
            return Err(invalid("credential_scan materialization is invalid"));
        }
        Ok(())
    }

    fn require_canonical_set(&self) -> ServiceResult<()> {
        let present = self.semantic_model.is_some();
        if present != self.presentation_ir.is_some() || present != self.interaction_ir.is_some() {
            return Err(invalid(
                "canonical version materialization requires all three IRs together",
            ));
        }
        Ok(())
    }

    async fn canonical_columns(&self) -> ServiceResult<CanonicalColumns> {
        let (Some(semantic), Some(presentation), Some(interaction)) = (
            self.semantic_model.clone(),
            self.presentation_ir.clone(),
            self.interaction_ir.clone(),
        ) else {
            return Ok(CanonicalColumns {
                semantic: self.semantic_model.clone(),
                presentation: self.presentation_ir.clone(),
                interaction: self.interaction_ir.clone(),
                checksum: None,
            });
        };
        let snapshot =
            blocking(move || canonical_snapshot(&semantic, &presentation, &interaction)).await?;
        Ok(CanonicalColumns {
            semantic: Some(snapshot.payload["semantic"].clone()),
            presentation: Some(snapshot.payload["presentation"].clone()),
            interaction: Some(snapshot.payload["interaction"].clone()),
            checksum: Some(snapshot.checksum),
        })
    }
}

fn canonical_snapshot(
    semantic: &Value,
    presentation: &Value,
    interaction: &Value,
) -> ServiceResult<IrSnapshot> {
    let ir = CanonicalIr::parse(semantic, presentation, interaction)
        .map_err(ServiceError::bad_request)?;
    validate_cross_ir_consistency(&ir)?;
    ir.snapshot()
}

fn is_legacy_dataset_wire(raw: Option<&Value>) -> bool {
    let Some(raw) = raw else {
        return true;
    };
    raw.as_object().is_some_and(|datasets| {
        datasets.values().all(|dataset| {
            dataset.as_object().is_some_and(|dataset| {
                ["name", "columns", "rows"]
                    .iter()
                    .all(|key| dataset.contains_key(*key))
            })
        })
    })
}

async fn persist(
    client: &Client,
    target: &MaterializedTarget<'_>,
    materialization: &Materialization,
    datasets: Option<&Value>,
) -> ServiceResult<()> {
    let statement = format!(
        "SELECT {POPULATED_VERSION_COLUMNS}
                   FROM versions v
                   JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                   WHERE v.tenant_id = $1 AND v.id = $2
                     AND ($3::text IS NULL OR v.project_id = $3::text)
                   FOR UPDATE"
    );
    let row = client
        .query_opt(
            statement.as_str(),
            &[&target.tenant_id, &target.version_id, &target.project_id],
        )
        .await?
        .ok_or_else(|| ServiceError::not_found("Version", target.version_id))?;
    let dataset_assignment = if target.keep_datasets {
        "COALESCE($3::jsonb, datasets)"
    } else {
        "$3::jsonb"
    };
    let updated = if is_populated_version(&row)? {
        if materialization.has_any_ir() {
            return Err(ServiceError::idempotency_conflict(target.overwrite_message));
        }
        let statement = format!(
            "UPDATE versions
                       SET render_plan=$1, runtime_results=$2, datasets={dataset_assignment},
                           credential_scan=$4
                       WHERE tenant_id=$5 AND id=$6 AND ($7::text IS NULL OR project_id=$7::text)"
        );
        client
            .execute(
                statement.as_str(),
                &[
                    &materialization.render_plan,
                    &materialization.runtime_results,
                    &datasets,
                    &materialization.credential_scan,
                    &target.tenant_id,
                    &target.version_id,
                    &target.project_id,
                ],
            )
            .await?
    } else {
        let canonical = materialization.canonical_columns().await?;
        let statement = format!(
            "UPDATE versions
                       SET render_plan=$1, runtime_results=$2, datasets={dataset_assignment},
                           semantic_model=$4, presentation_ir=$5, interaction_ir=$6,
                           credential_scan=$7, checksum=COALESCE($8::text, checksum)
                       WHERE tenant_id=$9 AND id=$10 AND ($11::text IS NULL OR project_id=$11::text)"
        );
        client
            .execute(
                statement.as_str(),
                &[
                    &materialization.render_plan,
                    &materialization.runtime_results,
                    &datasets,
                    &canonical.semantic,
                    &canonical.presentation,
                    &canonical.interaction,
                    &materialization.credential_scan,
                    &canonical.checksum,
                    &target.tenant_id,
                    &target.version_id,
                    &target.project_id,
                ],
            )
            .await?
    };
    if updated != 1 {
        return Err(ServiceError::not_found("Version", target.version_id));
    }
    Ok(())
}

async fn starts_untouched(
    client: &Client,
    tenant_id: &str,
    completion: &VersionJobCompletion,
) -> ServiceResult<bool> {
    client
        .query_opt(
            "SELECT id FROM projects WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            &[&tenant_id, &completion.project_id],
        )
        .await?;
    let statement = format!(
        "SELECT {POPULATED_VERSION_COLUMNS}
                   FROM versions v
                   JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                   WHERE v.tenant_id = $1 AND v.id = $2 AND v.project_id = $3"
    );
    client
        .query_opt(
            statement.as_str(),
            &[&tenant_id, &completion.version_id, &completion.project_id],
        )
        .await?
        .as_ref()
        .map_or(Ok(false), is_untouched_start)
}

async fn insert_imported_version(
    client: &Client,
    tenant_id: &str,
    completion: &VersionJobCompletion,
    datasets: Option<&Value>,
) -> ServiceResult<String> {
    let materialization = &completion.materialization;
    let canonical = materialization.canonical_columns().await?;
    let version_id = format!("import-{}", completion.job_id);
    client
        .execute(
            "INSERT INTO versions(
                   tenant_id, project_id, id, version_number, checksum, is_active,
                   semantic_model, presentation_ir, interaction_ir, parent_version_id, message,
                   created_at, render_plan, runtime_results, datasets, credential_scan)
               SELECT $1,$2,$3,2,$4,true,$5,$6,$7,$8,
                      left('Imported from ' || COALESCE(input->>'source_name', 'a file'), 200),
                      now(),$9,$10,$11,$12
               FROM jobs WHERE tenant_id=$1 AND id=$13",
            &[
                &tenant_id,
                &completion.project_id,
                &version_id,
                &canonical.checksum,
                &canonical.semantic,
                &canonical.presentation,
                &canonical.interaction,
                &completion.version_id,
                &materialization.render_plan,
                &materialization.runtime_results,
                &datasets,
                &materialization.credential_scan,
                &completion.job_id,
            ],
        )
        .await?;
    client
        .execute(
            "UPDATE jobs SET version_id=$3 WHERE tenant_id=$1 AND id=$2",
            &[&tenant_id, &completion.job_id, &version_id],
        )
        .await?;
    Ok(version_id)
}

impl PostgresStore {
    fn legacy_datasets(&self, datasets: Option<&Value>) -> Option<Value> {
        match self.storage() {
            Some(_) => None,
            None => Some(
                datasets
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new())),
            ),
        }
    }

    pub async fn materialize_version(
        &self,
        tenant_id: &str,
        version_id: &str,
        materialization: &Materialization,
    ) -> ServiceResult<()> {
        materialization.validate()?;
        let mut lease = self.publication_lease(tenant_id, version_id).await?;
        let prepared = self
            .prepare_snapshots(tenant_id, materialization.datasets.as_ref())
            .await?;
        let datasets = self.legacy_datasets(materialization.datasets.as_ref());
        let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
        let target = MaterializedTarget {
            tenant_id,
            project_id: None,
            version_id,
            keep_datasets: true,
            overwrite_message: "Canonical content of a durable or published version cannot be overwritten by materialization.",
        };
        persist(&transaction, &target, materialization, datasets.as_ref()).await?;
        if let Some(prepared) = &prepared {
            self.bind_prepared_snapshots(&transaction, tenant_id, version_id, prepared)
                .await?;
        }
        transaction.commit().await?;
        self.finish_lease(lease, true).await
    }

    async fn holds_version_job(
        &self,
        client: &Client,
        tenant_id: &str,
        completion: &VersionJobCompletion,
    ) -> ServiceResult<bool> {
        Ok(client
            .query_opt(
                "SELECT id FROM jobs
                           WHERE tenant_id=$1 AND id=$2 AND status='RUNNING'
                             AND lease_token=$3 AND lease_expires_at > clock_timestamp()
                             AND project_id=$4 AND version_id=$5",
                &[
                    &tenant_id,
                    &completion.job_id,
                    &completion.lease_token,
                    &completion.project_id,
                    &completion.version_id,
                ],
            )
            .await?
            .is_some())
    }

    async fn complete_version_job_in(
        &self,
        client: &Client,
        tenant_id: &str,
        completion: &VersionJobCompletion,
        prepared: Option<&PreparedSnapshots>,
    ) -> ServiceResult<bool> {
        if !lock_running_job(client, tenant_id, &completion.job_id).await? {
            return Ok(false);
        }
        let completed = client
            .query_opt(
                "UPDATE jobs
                   SET status='COMPLETED', result=$1, completed_at=clock_timestamp(),
                       error_code=NULL, error_message=NULL,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=$2 AND id=$3 AND status='RUNNING'
                     AND lease_token=$4 AND lease_expires_at > clock_timestamp()
                     AND project_id=$5 AND version_id=$6
                   RETURNING id",
                &[
                    &completion.result,
                    &tenant_id,
                    &completion.job_id,
                    &completion.lease_token,
                    &completion.project_id,
                    &completion.version_id,
                ],
            )
            .await?;
        if completed.is_none() {
            return Ok(false);
        }
        let materialization = &completion.materialization;
        materialization.validate()?;
        materialization.require_canonical_set()?;
        let datasets = self.legacy_datasets(materialization.datasets.as_ref());
        let target = MaterializedTarget {
            tenant_id,
            project_id: Some(&completion.project_id),
            version_id: &completion.version_id,
            keep_datasets: self.storage().is_some(),
            overwrite_message: "Canonical content of a durable or published version cannot be overwritten by job completion.",
        };
        let imported = if materialization.has_any_ir()
            && starts_untouched(client, tenant_id, completion).await?
        {
            Some(insert_imported_version(client, tenant_id, completion, datasets.as_ref()).await?)
        } else {
            persist(client, &target, materialization, datasets.as_ref()).await?;
            None
        };
        replace_external_sources(
            client,
            tenant_id,
            &completion.project_id,
            &completion.sources,
        )
        .await?;
        if let Some(prepared) = prepared {
            let version_id = imported.as_ref().unwrap_or(&completion.version_id);
            self.bind_prepared_snapshots(client, tenant_id, version_id, prepared)
                .await?;
        }
        Ok(true)
    }

    pub async fn complete_version_job(
        &self,
        tenant_id: &str,
        completion: &VersionJobCompletion,
    ) -> ServiceResult<bool> {
        self.complete_version_job_with_images(tenant_id, completion, &Default::default())
            .await
    }

    pub async fn complete_version_job_with_images(
        &self,
        tenant_id: &str,
        completion: &VersionJobCompletion,
        images: &std::collections::BTreeMap<String, Vec<u8>>,
    ) -> ServiceResult<bool> {
        let mut lease = self
            .publication_lease(tenant_id, &completion.version_id)
            .await?;
        let mut prepared = None;
        if self.storage().is_some() {
            let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
            let held = self
                .holds_version_job(&transaction, tenant_id, completion)
                .await?;
            transaction.commit().await?;
            if !held {
                self.finish_lease(lease, true).await?;
                return Ok(false);
            }
            let empty = Value::Object(Map::new());
            let datasets = completion
                .materialization
                .datasets
                .as_ref()
                .unwrap_or(&empty);
            prepared = self.prepare_snapshots(tenant_id, Some(datasets)).await?;
        }
        self.persist_images(tenant_id, &completion.project_id, images)
            .await?;
        let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
        let completed = self
            .complete_version_job_in(&transaction, tenant_id, completion, prepared.as_ref())
            .await?;
        transaction.commit().await?;
        self.finish_lease(lease, true).await?;
        Ok(completed)
    }

    pub async fn backfill_dataset_snapshots(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<String> {
        let mut lease = self.publication_lease(tenant_id, version_id).await?;
        let storage = self
            .storage()
            .ok_or_else(|| ServiceError::internal("Snapshot storage is not configured"))?;
        let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT datasets, dataset_binding_sha256 FROM versions WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &version_id],
            )
            .await?;
        transaction.commit().await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        if let Some(bound) = row.try_get::<_, Option<String>>("dataset_binding_sha256")? {
            self.finish_lease(lease, false).await?;
            return Ok(bound);
        }
        let raw = json_column(&row, "datasets")?;
        if !is_legacy_dataset_wire(raw.as_ref()) {
            return Err(runtime_materialization(
                "Legacy dataset payload is invalid for snapshot backfill.",
            ));
        }
        let raw = raw.unwrap_or(Value::Null);
        let (raw, fingerprint) = blocking(move || {
            let fingerprint = canonical_sha256(&raw)?;
            Ok((raw, fingerprint))
        })
        .await?;
        let mut legacy = Map::new();
        let mut restored = Map::new();
        let mut prepared = PreparedSnapshots::new();
        for (name, dataset) in raw.as_object().into_iter().flatten() {
            let dataset = storage.normalize_dataset(name, dataset).await?;
            prepared.insert(
                name.clone(),
                storage.prepare(tenant_id, name, &dataset).await?,
            );
            legacy.insert(name.clone(), dataset);
        }
        for (name, item) in &prepared {
            restored.insert(
                name.clone(),
                storage
                    .load(
                        tenant_id,
                        &item.manifest,
                        &item.dataset_name,
                        &item.manifest_sha256,
                    )
                    .await?,
            );
        }
        if !Self::same_dataset_wire(Value::Object(legacy), Value::Object(restored)).await? {
            return Err(runtime_materialization(
                "Snapshot backfill requires exact scalar wire equality; version remains on legacy reads.",
            ));
        }
        let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
        let current = transaction
            .query_opt(
                "SELECT datasets FROM versions WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant_id, &version_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        let current = json_column(&current, "datasets")?.unwrap_or(Value::Null);
        if blocking(move || canonical_sha256(&current)).await? != fingerprint {
            return Err(ServiceError::idempotency_conflict(
                "Legacy dataset changed during snapshot backfill.",
            ));
        }
        self.bind_prepared_snapshots(&transaction, tenant_id, version_id, &prepared)
            .await?;
        transaction.commit().await?;
        self.finish_lease(lease, false).await?;
        snapshot_binding_digest(&prepared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(materialization: &Materialization) -> String {
        materialization.validate().unwrap_err().message
    }

    #[test]
    fn job_materialization_is_validated_before_any_write() {
        let valid = Materialization {
            render_plan: json!({}),
            ..Materialization::default()
        };
        assert!(valid.validate().is_ok());
        assert_eq!(
            message(&Materialization::default()),
            "render_plan materialization is required"
        );
        assert_eq!(
            message(&Materialization {
                datasets: Some(json!([])),
                ..valid.clone()
            }),
            "datasets materialization is invalid"
        );
        let partial = Materialization {
            semantic_model: Some(json!({})),
            ..valid
        };
        assert_eq!(
            partial.require_canonical_set().unwrap_err().message,
            "canonical version materialization requires all three IRs together"
        );
    }

    #[test]
    fn legacy_dataset_wire_requires_name_columns_and_rows() {
        let complete = json!({"sales": {"name": "sales", "columns": [], "rows": []}});
        assert!(is_legacy_dataset_wire(None));
        assert!(is_legacy_dataset_wire(Some(&json!({}))));
        assert!(is_legacy_dataset_wire(Some(&complete)));
        for malformed in [
            json!([]),
            json!({"sales": []}),
            json!({"sales": {"name": "sales", "rows": []}}),
        ] {
            assert!(!is_legacy_dataset_wire(Some(&malformed)), "{malformed}");
        }
    }
}
