use dataviz_service_core::{Principal, ServiceError, ServiceResult, UploadLink, UploadLinkState};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::canonical::advisory_key;
use crate::store::PostgresStore;

const MAX_OPEN_LINKS: i64 = 10;
const COLUMNS: &str = "id, tenant_id, project_id, principal_id, issuer, source_name, expires_at,
    source_key, size_bytes,
    CASE WHEN used_at IS NOT NULL THEN 'completed'
         WHEN claimed_until > now() THEN 'uploading'
         WHEN expires_at > now() THEN 'open'
         ELSE 'expired' END AS state";

fn link(row: &Row) -> ServiceResult<UploadLink> {
    Ok(UploadLink {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        project_id: row.try_get("project_id")?,
        principal_id: row.try_get("principal_id")?,
        issuer: row.try_get("issuer")?,
        source_name: row.try_get("source_name")?,
        expires_at: row.try_get("expires_at")?,
        state: UploadLinkState::parse(row.try_get("state")?)
            .ok_or_else(|| ServiceError::internal("unknown upload link state"))?,
        source_key: row.try_get("source_key")?,
        size_bytes: row.try_get("size_bytes")?,
    })
}

impl PostgresStore {
    pub async fn create_upload_link(
        &self,
        principal: &Principal,
        project_id: &str,
        source_name: &str,
        token_sha256: &str,
    ) -> ServiceResult<UploadLink> {
        let (tenant_id, principal_id) = (&principal.tenant_id, &principal.id);
        let transaction = self.transaction(tenant_id).await?;
        let key = advisory_key(&format!("dataviz:upload-links:{tenant_id}:{principal_id}"));
        transaction
            .execute("SELECT pg_advisory_xact_lock($1::bigint)", &[&key])
            .await?;
        let open: i64 = transaction
            .query_one(
                "SELECT count(*) FROM upload_links
                   WHERE tenant_id=$1 AND principal_id=$2 AND used_at IS NULL AND expires_at > now()",
                &[tenant_id, principal_id],
            )
            .await?
            .try_get(0)?;
        if open >= MAX_OPEN_LINKS {
            return Err(ServiceError::new(
                "Too many open upload links.",
                429,
                "UPLOAD_LINKS_LIMIT",
            ));
        }
        let statement = format!(
            "INSERT INTO upload_links(
                 tenant_id,id,token_sha256,project_id,principal_id,issuer,source_name,expires_at)
               SELECT tenant_id,$2,$3,id,$5,$6,$7,now() + interval '15 minutes'
                 FROM projects WHERE tenant_id=$1 AND id=$4
               RETURNING {COLUMNS}"
        );
        let row = transaction
            .query_opt(
                &statement,
                &[
                    tenant_id,
                    &Uuid::new_v4().to_string(),
                    &token_sha256,
                    &project_id,
                    principal_id,
                    &principal.issuer,
                    &source_name,
                ],
            )
            .await?
            .ok_or_else(ServiceError::access_denied)?;
        let created = link(&row)?;
        dataviz_service_core::write_receipt::record_write(&transaction).await?;
        transaction.commit().await?;
        Ok(created)
    }

    pub async fn upload_link(
        &self,
        principal: &Principal,
        project_id: &str,
        link_id: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        let statement = format!(
            "SELECT {COLUMNS} FROM upload_links
               WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND principal_id=$4 AND issuer=$5"
        );
        self.database
            .tenant_row(
                &principal.tenant_id,
                &statement,
                &[
                    &principal.tenant_id,
                    &project_id,
                    &link_id,
                    &principal.id,
                    &principal.issuer,
                ],
            )
            .await?
            .as_ref()
            .map(link)
            .transpose()
    }

    pub async fn usable_upload_link(
        &self,
        tenant_id: &str,
        token_sha256: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        let statement = format!(
            "SELECT {COLUMNS} FROM upload_links
               WHERE tenant_id=$1 AND token_sha256=$2 AND used_at IS NULL AND expires_at > now()"
        );
        self.database
            .tenant_row(tenant_id, &statement, &[&tenant_id, &token_sha256])
            .await?
            .as_ref()
            .map(link)
            .transpose()
    }

    async fn change_upload_link(
        &self,
        tenant_id: &str,
        statement: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> ServiceResult<bool> {
        let transaction = self.transaction(tenant_id).await?;
        let changed = transaction.execute(statement, params).await?;
        transaction.commit().await?;
        Ok(changed == 1)
    }

    pub async fn claim_upload_link(
        &self,
        tenant_id: &str,
        link_id: &str,
        claim_id: &str,
        seconds: i32,
    ) -> ServiceResult<bool> {
        self.change_upload_link(
            tenant_id,
            "UPDATE upload_links
                SET claim_id=$3, claimed_until=now() + make_interval(secs => $4::integer)
              WHERE tenant_id=$1 AND id=$2 AND used_at IS NULL AND expires_at > now()
                AND (claimed_until IS NULL OR claimed_until <= now())",
            &[&tenant_id, &link_id, &claim_id, &seconds],
        )
        .await
    }

    pub async fn hold_upload_link(
        &self,
        tenant_id: &str,
        link_id: &str,
        claim_id: &str,
        seconds: i32,
    ) -> ServiceResult<bool> {
        self.change_upload_link(
            tenant_id,
            "UPDATE upload_links SET claimed_until=now() + make_interval(secs => $4::integer)
              WHERE tenant_id=$1 AND id=$2 AND claim_id=$3 AND used_at IS NULL",
            &[&tenant_id, &link_id, &claim_id, &seconds],
        )
        .await
    }

    pub async fn release_upload_link(
        &self,
        tenant_id: &str,
        link_id: &str,
        claim_id: &str,
    ) -> ServiceResult<bool> {
        self.change_upload_link(
            tenant_id,
            "UPDATE upload_links SET claim_id=NULL, claimed_until=NULL
              WHERE tenant_id=$1 AND id=$2 AND claim_id=$3 AND used_at IS NULL",
            &[&tenant_id, &link_id, &claim_id],
        )
        .await
    }

    pub async fn complete_upload_link(
        &self,
        tenant_id: &str,
        link_id: &str,
        claim_id: &str,
        source_key: &str,
        size_bytes: i64,
    ) -> ServiceResult<bool> {
        self.change_upload_link(
            tenant_id,
            "UPDATE upload_links
                SET used_at=now(), source_key=$4, size_bytes=$5, claim_id=NULL, claimed_until=NULL
              WHERE tenant_id=$1 AND id=$2 AND claim_id=$3 AND used_at IS NULL",
            &[&tenant_id, &link_id, &claim_id, &source_key, &size_bytes],
        )
        .await
    }
}
