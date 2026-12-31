use crate::{ServiceError, ServiceResult, TenantTransaction};
use std::sync::Arc;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WriteReceipt {
    pub tenant: String,
    pub principal: String,
    pub operation: String,
    pub key_digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnresolvedWrite {
    Pending,
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VerifiedWriteOutcome {
    Applied,
    NoEffectAfterQuiescence,
}

tokio::task_local! {
    static ATOMIC_WRITE: WriteReceipt;
    static EXTERNAL_WRITE: Arc<dyn ExternalWrite>;
}

#[async_trait::async_trait]
pub trait ExternalWrite: Send + Sync {
    async fn reserve(&self) -> ServiceResult<()>;
}

pub async fn with_external_write<T>(
    write: Arc<dyn ExternalWrite>,
    action: impl Future<Output = T>,
) -> T {
    EXTERNAL_WRITE.scope(write, action).await
}

pub async fn before_external_write() -> ServiceResult<()> {
    if let Ok(write) = EXTERNAL_WRITE.try_with(Arc::clone) {
        write.reserve().await?;
    }
    Ok(())
}

pub async fn record_write(tx: &TenantTransaction) -> ServiceResult<()> {
    if let Ok(receipt) = ATOMIC_WRITE.try_with(Clone::clone) {
        receipt.claim(tx, "completed").await?;
    }
    Ok(())
}

impl WriteReceipt {
    pub async fn atomic<T>(&self, action: impl Future<Output = T>) -> T {
        ATOMIC_WRITE.scope(self.clone(), action).await
    }

    pub async fn check(&self, tx: &TenantTransaction) -> ServiceResult<()> {
        let row = tx.query_opt(
            "SELECT state,attempt FROM write_receipts WHERE tenant_id=$1 AND principal_id=$2 AND operation=$3 AND key_digest=$4",
            &[&self.tenant, &self.principal, &self.operation, &self.key_digest],
        ).await?;
        let Some(row) = row else { return Ok(()) };
        match row.try_get::<_, &str>(0)? {
            "retryable" => Ok(()),
            "completed" => Err(ServiceError::new(
                "Write already completed.",
                409,
                "DUPLICATE_WRITE",
            )),
            state => {
                self.report_unresolved(row.try_get(1)?, state);
                Err(Self::uncertain())
            }
        }
    }

    pub fn report_unresolved(&self, attempt: i64, state: &str) {
        tracing::warn!(tenant = ?self.tenant, principal = ?self.principal, operation = ?self.operation, key_digest = ?self.key_digest, attempt, state, "write_reconciliation_required");
    }

    pub fn uncertain() -> ServiceError {
        ServiceError::new(
            "Verify the prior outcome before retrying.",
            409,
            "WRITE_RECONCILIATION_REQUIRED",
        )
    }

    pub async fn reserve(&self, tx: &TenantTransaction) -> ServiceResult<i64> {
        self.claim(tx, "pending").await
    }

    async fn claim(&self, tx: &TenantTransaction, state: &str) -> ServiceResult<i64> {
        let row = tx
            .query_opt(
                "INSERT INTO write_receipts(tenant_id,principal_id,operation,key_digest,state)
             VALUES ($1,$2,$3,$4,$5)
             ON CONFLICT (tenant_id,principal_id,operation,key_digest) DO UPDATE
             SET state=EXCLUDED.state,attempt=write_receipts.attempt+1,updated_at=now()
             WHERE write_receipts.state='retryable' RETURNING attempt",
                &[
                    &self.tenant,
                    &self.principal,
                    &self.operation,
                    &self.key_digest,
                    &state,
                ],
            )
            .await?;
        if let Some(row) = row {
            return Ok(row.try_get(0)?);
        }
        self.check(tx).await?;
        Err(Self::uncertain())
    }
}
