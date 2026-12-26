use chrono::{DateTime, Utc};
use dataviz_service_core::external_source::{EntitySource, SourceOutcome};
use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::Value;
use tokio_postgres::{Client, Row};

use crate::grants::{ProjectAccess, workspace_lock};
use crate::store::PostgresStore;

const MAX_ENTITY_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct ExternalSourceRecord {
    pub source: EntitySource,
    pub username: Option<String>,
    pub credential_updated_at: Option<DateTime<Utc>>,
    pub loaded_at: Option<DateTime<Utc>>,
    pub loaded_rows: Option<i64>,
}

pub struct ExternalSecret {
    pub username: String,
    pub key_id: String,
    pub secret: Vec<u8>,
}

pub struct NewExternalSecret<'a> {
    pub server_key: &'a str,
    pub username: &'a str,
    pub key_id: &'a str,
    pub secret: &'a [u8],
}

fn record(row: &Row) -> ServiceResult<ExternalSourceRecord> {
    Ok(ExternalSourceRecord {
        source: serde_json::from_value(row.try_get("definition")?)
            .map_err(ServiceError::internal)?,
        username: row.try_get("username")?,
        credential_updated_at: row.try_get("credential_updated_at")?,
        loaded_at: row.try_get("loaded_at")?,
        loaded_rows: row.try_get("loaded_rows")?,
    })
}

pub(crate) async fn replace_external_sources(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
    sources: &[EntitySource],
) -> ServiceResult<()> {
    client
        .execute(
            "DELETE FROM external_sources WHERE tenant_id=$1 AND project_id=$2",
            &[&tenant_id, &project_id],
        )
        .await?;
    for source in sources {
        if !(1..=MAX_ENTITY_CHARS).contains(&source.entity.chars().count()) {
            continue;
        }
        let definition = serde_json::to_value(source).map_err(ServiceError::internal)?;
        let server_key = match &source.outcome {
            SourceOutcome::Ready { source } => Some(source.server.key()),
            SourceOutcome::Unsupported { .. } => None,
        };
        client
            .execute(
                "INSERT INTO external_sources(tenant_id,project_id,entity,definition,server_key)
                   VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                &[
                    &tenant_id,
                    &project_id,
                    &source.entity,
                    &definition,
                    &server_key,
                ],
            )
            .await?;
    }
    Ok(())
}

impl PostgresStore {
    pub async fn external_sources(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<ExternalSourceRecord>> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageConnections.as_str(), &[])
            .await?;
        let rows = transaction
            .query(
                "SELECT s.definition,s.loaded_at,s.loaded_rows,
                        c.username,c.updated_at AS credential_updated_at
                   FROM external_sources s
                   LEFT JOIN external_source_credentials c
                     ON c.tenant_id=s.tenant_id AND c.project_id=s.project_id
                    AND c.server_key=s.server_key
                   WHERE s.tenant_id=$1 AND s.project_id=$2 ORDER BY s.entity",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        rows.iter().map(record).collect()
    }

    pub async fn migration_warnings(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<Value>> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageConnections.as_str(), &[])
            .await?;
        let row = transaction
            .query_opt(
                "SELECT result->'warnings' AS warnings FROM jobs
                   WHERE tenant_id=$1 AND project_id=$2 AND status='COMPLETED'
                     AND job_type IN ('TABLEAU_IMPORT','POWER_BI_IMPORT')
                   ORDER BY completed_at DESC LIMIT 1",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        Ok(match row {
            Some(row) => match row.try_get::<_, Option<Value>>("warnings")? {
                Some(Value::Array(warnings)) => warnings,
                _ => Vec::new(),
            },
            None => Vec::new(),
        })
    }

    pub async fn external_secret(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
        server_key: &str,
    ) -> ServiceResult<Option<ExternalSecret>> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageConnections.as_str(), &[])
            .await?;
        let row = transaction
            .query_opt(
                "SELECT username,key_id,secret FROM external_source_credentials
                   WHERE tenant_id=$1 AND project_id=$2 AND server_key=$3",
                &[&tenant_id, &project_id, &server_key],
            )
            .await?;
        transaction.commit().await?;
        row.map(|row| {
            Ok(ExternalSecret {
                username: row.try_get("username")?,
                key_id: row.try_get("key_id")?,
                secret: row.try_get("secret")?,
            })
        })
        .transpose()
    }

    pub async fn save_external_secret(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
        new: NewExternalSecret<'_>,
    ) -> ServiceResult<()> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageConnections.as_str(), &[])
            .await?;
        workspace_lock(&transaction, tenant_id).await?;
        let saved = transaction
            .execute(
                "INSERT INTO external_source_credentials
                   (tenant_id,project_id,server_key,username,key_id,secret,updated_by)
                   SELECT $1,$2,$3,$4,$5,$6,$7 WHERE EXISTS (
                       SELECT 1 FROM external_sources
                       WHERE tenant_id=$1 AND project_id=$2 AND server_key=$3
                   )
                   ON CONFLICT (tenant_id,project_id,server_key) DO UPDATE
                     SET username=EXCLUDED.username,key_id=EXCLUDED.key_id,
                         secret=EXCLUDED.secret,updated_by=EXCLUDED.updated_by,
                         updated_at=now()",
                &[
                    &tenant_id,
                    &project_id,
                    &new.server_key,
                    &new.username,
                    &new.key_id,
                    &new.secret,
                    &actor_id,
                ],
            )
            .await?;
        if saved == 0 {
            return Err(ServiceError::not_found("Data source", new.server_key));
        }
        transaction.commit().await
    }

    pub async fn delete_external_secret(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
        server_key: &str,
    ) -> ServiceResult<bool> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageConnections.as_str(), &[])
            .await?;
        let deleted = transaction
            .execute(
                "DELETE FROM external_source_credentials
                   WHERE tenant_id=$1 AND project_id=$2 AND server_key=$3",
                &[&tenant_id, &project_id, &server_key],
            )
            .await?;
        transaction.commit().await?;
        Ok(deleted > 0)
    }
}
