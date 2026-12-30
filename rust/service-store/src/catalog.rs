use dataviz_service_core::{Project, ServiceError, ServiceResult, Tenant, Version};
use serde_json::Value;
use tokio_postgres::Row;

use crate::store::PostgresStore;

pub(crate) fn integer(row: &Row, column: &str) -> ServiceResult<i64> {
    Ok(i64::from(row.try_get::<_, i32>(column)?))
}

pub(crate) fn optional_integer(row: &Row, column: &str) -> ServiceResult<Option<i64>> {
    Ok(row.try_get::<_, Option<i32>>(column)?.map(i64::from))
}

pub(crate) fn json_column(row: &Row, column: &str) -> ServiceResult<Option<Value>> {
    let value: Option<Value> = row.try_get(column)?;
    Ok(value.filter(|value| !value.is_null()))
}

pub(crate) fn version_from_row(row: &Row) -> ServiceResult<Version> {
    Ok(Version {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        version_number: integer(row, "version_number")?,
        checksum: row.try_get("checksum")?,
        is_active: row.try_get("is_active")?,
        created_at: row.try_get("created_at")?,
    })
}

fn project_from_row(row: &Row) -> ServiceResult<Project> {
    Ok(Project {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        created_at: row.try_get("created_at")?,
    })
}

impl PostgresStore {
    pub async fn create_tenant(&self, tenant: Tenant) -> ServiceResult<Tenant> {
        let transaction = self.transaction(&tenant.id).await?;
        transaction
            .execute(
                "INSERT INTO tenants(id, name, status, quotas, created_at)
                   VALUES ($1, $2, $3, $4, $5)",
                &[
                    &tenant.id,
                    &tenant.name,
                    &tenant.status,
                    &Value::Object(tenant.quotas.clone()),
                    &tenant.created_at,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok(tenant)
    }

    pub async fn list_projects(&self, tenant_id: &str) -> ServiceResult<Vec<Project>> {
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                "SELECT id, tenant_id, name, description, created_at FROM projects
                 WHERE tenant_id = $1 ORDER BY created_at, id",
                &[&tenant_id],
            )
            .await?;
        rows.iter().map(project_from_row).collect()
    }

    pub async fn get_project(&self, tenant_id: &str, project_id: &str) -> ServiceResult<Project> {
        let row = self
            .database
            .tenant_row(
                tenant_id,
                "SELECT id, tenant_id, name, description, created_at FROM projects
                 WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &project_id],
            )
            .await?;
        project_from_row(&row.ok_or_else(|| ServiceError::not_found("Project", project_id))?)
    }

    pub async fn published_version_id(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<String>> {
        let row = self
            .database
            .tenant_row(
                tenant_id,
                "SELECT v.id FROM projects p JOIN versions v
                   ON v.tenant_id = p.tenant_id AND v.project_id = p.id
                  AND v.version_number = p.published_version
                 WHERE p.tenant_id = $1 AND p.id = $2",
                &[&tenant_id, &project_id],
            )
            .await?;
        row.map(|row| row.try_get("id").map_err(ServiceError::from))
            .transpose()
    }

    pub async fn create_project(&self, project: Project) -> ServiceResult<Project> {
        let transaction = self.transaction(&project.tenant_id).await?;
        transaction
            .execute(
                "INSERT INTO projects(tenant_id, id, name, description, created_at)
                   VALUES ($1, $2, $3, $4, $5)",
                &[
                    &project.tenant_id,
                    &project.id,
                    &project.name,
                    &project.description,
                    &project.created_at,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok(project)
    }

    pub async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<Version> {
        let row = self
            .database
            .tenant_row(
                tenant_id,
                "SELECT id, project_id, version_number, checksum, is_active, created_at
                   FROM versions WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &version_id],
            )
            .await?;
        version_from_row(&row.ok_or_else(|| ServiceError::not_found("Version", version_id))?)
    }

    pub async fn create_version(
        &self,
        tenant_id: &str,
        version: Version,
        render_plan: Option<&Value>,
        runtime_results: Option<&Value>,
    ) -> ServiceResult<Version> {
        let transaction = self.transaction(tenant_id).await?;
        transaction
            .execute(
                "INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       render_plan, runtime_results, created_at
                   ) VALUES ($1,$2,$3,$4::bigint,$5,$6,$7,$8,$9)",
                &[
                    &tenant_id,
                    &version.project_id,
                    &version.id,
                    &version.version_number,
                    &version.checksum,
                    &version.is_active,
                    &render_plan,
                    &runtime_results,
                    &version.created_at,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok(version)
    }

    pub async fn schema_version(&self) -> ServiceResult<Option<i64>> {
        let connection = self.database.connection().await?;
        let row = connection
            .query_one("SELECT max(version)::bigint FROM schema_migrations", &[])
            .await?;
        Ok(row.try_get(0)?)
    }
}
