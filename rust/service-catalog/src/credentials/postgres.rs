use std::collections::BTreeMap;

use async_trait::async_trait;

use dataviz_service_core::{Database, ServiceError, ServiceResult, TenantTransaction};

use crate::credentials::models::{CredentialRecord, PutCredentialParams, SourceBindingRecord};
use crate::credentials::repository::ConnectorCredentialRecords;

#[derive(Clone)]
pub struct PostgresConnectorCredentialStore {
    db: Database,
}

impl PostgresConnectorCredentialStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn source_bindings_in_tx(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        source_id: Option<&str>,
    ) -> ServiceResult<BTreeMap<String, SourceBindingRecord>> {
        let rows = tx
            .query(
                "SELECT source_id, COALESCE(b.generation, 1) AS generation, \
                 COALESCE(b.binding_kind, 'credential') AS binding_kind, \
                 b.allowed_principals, \
                 COALESCE(b.active, true) AND \
                   (b.binding_kind = 'managed' OR c.source_id IS NOT NULL) AS active \
                 FROM enterprise_source_bindings b \
                 FULL JOIN connector_credentials c USING (tenant_id, project_id, source_id) \
                 WHERE tenant_id = $1::text AND project_id = $2::text \
                   AND ($3::text IS NULL OR source_id = $3::text)",
                &[&tenant_id, &project_id, &source_id],
            )
            .await?;
        let mut out = BTreeMap::new();
        for row in rows {
            let sid: String = row.try_get("source_id")?;
            let record = SourceBindingRecord {
                source_id: sid.clone(),
                generation: row.try_get("generation")?,
                binding_kind: row.try_get("binding_kind")?,
                allowed_principals: row.try_get("allowed_principals")?,
                active: row.try_get("active")?,
            };
            out.insert(sid, record);
        }
        Ok(out)
    }

    pub async fn get_connector_credential_in_tx(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        include_ciphertext: bool,
    ) -> ServiceResult<Option<CredentialRecord>> {
        let row = if include_ciphertext {
            tx.query_opt(
                "SELECT c.tenant_id, c.project_id, c.source_id, c.key_id, c.created_by, \
                 c.created_at, c.updated_at, COALESCE(b.generation, 1) AS binding_generation, \
                 CASE WHEN b.generation IS NULL OR (b.active AND b.binding_kind = 'credential') \
                      THEN c.ciphertext END AS ciphertext \
                 FROM connector_credentials c \
                 LEFT JOIN enterprise_source_bindings b USING (tenant_id, project_id, source_id) \
                 WHERE c.tenant_id = $1::text AND c.project_id = $2::text AND c.source_id = $3::text",
                &[&tenant_id, &project_id, &source_id],
            )
            .await?
        } else {
            tx.query_opt(
                "SELECT c.tenant_id, c.project_id, c.source_id, c.key_id, c.created_by, \
                 c.created_at, c.updated_at, COALESCE(b.generation, 1) AS binding_generation \
                 FROM connector_credentials c \
                 LEFT JOIN enterprise_source_bindings b USING (tenant_id, project_id, source_id) \
                 WHERE c.tenant_id = $1::text AND c.project_id = $2::text AND c.source_id = $3::text",
                &[&tenant_id, &project_id, &source_id],
            )
            .await?
        };
        let Some(row) = row else {
            return Ok(None);
        };
        let ciphertext = if include_ciphertext {
            let ct: Option<Vec<u8>> = row.try_get("ciphertext")?;
            if ct.is_none() {
                return Ok(None);
            }
            ct
        } else {
            None
        };
        Ok(Some(CredentialRecord {
            tenant_id: row.try_get("tenant_id")?,
            project_id: row.try_get("project_id")?,
            source_id: row.try_get("source_id")?,
            key_id: row.try_get("key_id")?,
            created_by: row.try_get("created_by")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            binding_generation: row.try_get("binding_generation")?,
            ciphertext,
        }))
    }

    async fn lock_binding_project(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()> {
        let project = tx
            .query_opt(
                "SELECT id FROM projects WHERE tenant_id = $1::text AND id = $2::text FOR UPDATE",
                &[&tenant_id, &project_id],
            )
            .await?;
        if project.is_none() {
            return Err(ServiceError::not_found("project", project_id));
        }
        tx.execute(
            "INSERT INTO enterprise_source_bindings \
             (tenant_id, project_id, source_id, generation, binding_kind, active) \
             SELECT tenant_id, project_id, source_id, 1, 'credential', true \
             FROM connector_credentials \
             WHERE tenant_id = $1::text AND project_id = $2::text AND source_id = $3::text \
             ON CONFLICT (tenant_id, project_id, source_id) DO NOTHING",
            &[&tenant_id, &project_id, &source_id],
        )
        .await?;
        Ok(())
    }

    async fn check_generation(
        tx: &TenantTransaction,
        tenant: &str,
        project: &str,
        source: &str,
        expected: i64,
    ) -> ServiceResult<()> {
        let current = Self::source_bindings_in_tx(tx, tenant, project, Some(source)).await?;
        super::repository::check_generation(
            expected,
            current.get(source).map_or(0, |b| b.generation),
        )
    }

    async fn advance_binding(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        kind: &str,
        active: bool,
        allowed_principals: Option<&[String]>,
    ) -> ServiceResult<i64> {
        let principals_vec: Option<Vec<String>> = allowed_principals.map(<[String]>::to_vec);
        let row = tx
            .query_one(
                "INSERT INTO enterprise_source_bindings AS b \
                 (tenant_id, project_id, source_id, generation, binding_kind, active, allowed_principals) \
                 VALUES ($1::text, $2::text, $3::text, 1, $4::text, $5::boolean, $6::text[]) \
                 ON CONFLICT (tenant_id, project_id, source_id) DO UPDATE SET \
                     generation = b.generation + 1, \
                     binding_kind = CASE WHEN EXCLUDED.active THEN EXCLUDED.binding_kind ELSE b.binding_kind END, \
                     active = EXCLUDED.active, \
                     allowed_principals = EXCLUDED.allowed_principals, \
                     updated_at = clock_timestamp() \
                 RETURNING generation",
                &[
                    &tenant_id,
                    &project_id,
                    &source_id,
                    &kind,
                    &active,
                    &principals_vec,
                ],
            )
            .await?;
        Ok(row.try_get::<_, i64>("generation")?)
    }
}

#[async_trait]
impl ConnectorCredentialRecords for PostgresConnectorCredentialStore {
    async fn put_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        params: PutCredentialParams,
    ) -> ServiceResult<CredentialRecord> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock_binding_project(&tx, tenant_id, project_id, source_id).await?;
        Self::check_generation(
            &tx,
            tenant_id,
            project_id,
            source_id,
            params.expected_generation,
        )
        .await?;
        let row = tx
            .query_one(
                "INSERT INTO connector_credentials \
                 (tenant_id, project_id, source_id, key_id, ciphertext, created_by) \
                 VALUES ($1::text, $2::text, $3::text, $4::text, $5::bytea, $6::text) \
                 ON CONFLICT (tenant_id, project_id, source_id) DO UPDATE SET \
                     key_id = EXCLUDED.key_id, \
                     ciphertext = EXCLUDED.ciphertext, \
                     created_by = EXCLUDED.created_by, \
                     updated_at = now() \
                 RETURNING tenant_id, project_id, source_id, key_id, created_by, created_at, updated_at",
                &[
                    &tenant_id,
                    &project_id,
                    &source_id,
                    &params.key_id,
                    &params.ciphertext,
                    &params.created_by,
                ],
            )
            .await?;
        let generation = Self::advance_binding(
            &tx,
            tenant_id,
            project_id,
            source_id,
            "credential",
            true,
            params.allowed_principals.as_deref(),
        )
        .await?;
        let record = CredentialRecord {
            tenant_id: row.try_get("tenant_id")?,
            project_id: row.try_get("project_id")?,
            source_id: row.try_get("source_id")?,
            key_id: row.try_get("key_id")?,
            created_by: row.try_get("created_by")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            binding_generation: generation,
            ciphertext: None,
        };
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(record)
    }

    async fn get_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        include_ciphertext: bool,
    ) -> ServiceResult<Option<CredentialRecord>> {
        let tx = self.db.transaction(tenant_id).await?;
        let record = Self::get_connector_credential_in_tx(
            &tx,
            tenant_id,
            project_id,
            source_id,
            include_ciphertext,
        )
        .await?;
        tx.commit().await?;
        Ok(record)
    }

    async fn list_connector_credentials(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<CredentialRecord>> {
        let tx = self.db.transaction(tenant_id).await?;
        let rows = tx
            .query(
                "SELECT c.tenant_id, c.project_id, c.source_id, c.key_id, c.created_by, \
                 c.created_at, c.updated_at, COALESCE(b.generation, 1) AS binding_generation \
                 FROM connector_credentials c \
                 LEFT JOIN enterprise_source_bindings b USING (tenant_id, project_id, source_id) \
                 WHERE c.tenant_id = $1::text AND c.project_id = $2::text \
                 ORDER BY c.source_id",
                &[&tenant_id, &project_id],
            )
            .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(CredentialRecord {
                tenant_id: row.try_get("tenant_id")?,
                project_id: row.try_get("project_id")?,
                source_id: row.try_get("source_id")?,
                key_id: row.try_get("key_id")?,
                created_by: row.try_get("created_by")?,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
                binding_generation: row.try_get("binding_generation")?,
                ciphertext: None,
            });
        }
        Ok(out)
    }

    async fn delete_connector_credential(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected_generation: i64,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock_binding_project(&tx, tenant_id, project_id, source_id).await?;
        Self::check_generation(&tx, tenant_id, project_id, source_id, expected_generation).await?;
        let deleted = tx
            .query_opt(
                "DELETE FROM connector_credentials \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND source_id = $3::text \
                 RETURNING source_id",
                &[&tenant_id, &project_id, &source_id],
            )
            .await?;
        if deleted.is_none() {
            tx.commit().await?;
            return Ok(false);
        }
        Self::advance_binding(
            &tx,
            tenant_id,
            project_id,
            source_id,
            "credential",
            false,
            None,
        )
        .await?;
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn source_bindings(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: Option<&str>,
    ) -> ServiceResult<BTreeMap<String, SourceBindingRecord>> {
        let tx = self.db.transaction(tenant_id).await?;
        let bindings = Self::source_bindings_in_tx(&tx, tenant_id, project_id, source_id).await?;
        tx.commit().await?;
        Ok(bindings)
    }

    async fn invalidate_source_binding(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<i64> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock_binding_project(&tx, tenant_id, project_id, source_id).await?;
        let generation = Self::advance_binding(
            &tx, tenant_id, project_id, source_id, "managed", false, None,
        )
        .await?;
        tx.commit().await?;
        Ok(generation)
    }
}
