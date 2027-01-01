use dataviz_semantic_authoring::value::{Equality, values_equal};
use dataviz_service_core::{Job, JobStatus, ServiceError, ServiceResult, TenantTransaction};
use serde_json::{Map, Value};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row};
use uuid::Uuid;

use crate::canonical::job_input_sha256;
use crate::catalog::integer;
use crate::errors::{access_denied, quota_exceeded};
use crate::store::PostgresStore;

pub const DEFAULT_MAX_ATTEMPTS: i64 = 3;
pub const DEFAULT_LEASE_SECONDS: i64 = 300;

const IMPORT_JOB_TYPES: [&str; 3] = ["TABLEAU_IMPORT", "TABLEAU_TO_PBIP", "POWER_BI_IMPORT"];
const QUOTA_SQL: &str = "SELECT COALESCE(q.concurrent_jobs, 3)::bigint AS job_limit,
                          COALESCE(q.queued_jobs, 100)::bigint AS queue_limit,
                          count(j.id) FILTER (WHERE j.status='RUNNING') AS active_jobs,
                          count(j.id) FILTER (WHERE j.status='PENDING') AS queued_jobs
                    FROM tenants t
                    LEFT JOIN api_quotas q ON q.tenant_id=t.id
                    LEFT JOIN jobs j ON j.tenant_id=t.id AND j.status IN ('PENDING','RUNNING')
                    WHERE t.id=$1 GROUP BY q.concurrent_jobs, q.queued_jobs";

const WORKER_ACTIVITY_SQL: &str = "WITH moment AS MATERIALIZED (SELECT clock_timestamp() AS now),
    work(since) AS (
        SELECT greatest(created_at, lease_expires_at) FROM jobs, moment
         WHERE tenant_id=$1
           AND (status='RUNNING' OR (status='PENDING' AND attempt < max_attempts))
           AND (lease_expires_at IS NULL OR lease_expires_at <= now)
        UNION ALL
        SELECT greatest(next_attempt_at, lease_expires_at) FROM tabular_refresh_runs, moment
         WHERE tenant_id=$1 AND status IN ('pending','running') AND next_attempt_at <= now
           AND (lease_expires_at IS NULL OR lease_expires_at <= now)
        UNION ALL
        SELECT next_due_at FROM tabular_refresh_schedules s, moment
         WHERE tenant_id=$1 AND enabled AND next_due_at <= now AND NOT EXISTS (
             SELECT 1 FROM tabular_refresh_runs r WHERE r.tenant_id=s.tenant_id
              AND r.schedule_id=s.id AND r.status IN ('pending','running'))
        UNION ALL
        SELECT next_due_at FROM enterprise_refresh_schedules, moment
         WHERE tenant_id=$1 AND enabled AND next_due_at <= now
    ),
    finished(at) AS (
        SELECT completed_at FROM jobs WHERE tenant_id=$1 AND status IN ('COMPLETED','FAILED')
        UNION ALL
        SELECT finished_at FROM tabular_refresh_runs
         WHERE tenant_id=$1 AND status IN ('succeeded','failed')
    )
    SELECT
        (SELECT extract(epoch FROM max(now - since))::float8 FROM work, moment
          WHERE EXISTS (SELECT 1 FROM tenants WHERE id=$1 AND status='active')),
        EXISTS (SELECT 1 FROM jobs, moment
                 WHERE tenant_id=$1 AND status='RUNNING' AND lease_expires_at > now)
        OR EXISTS (SELECT 1 FROM tabular_refresh_runs, moment
                 WHERE tenant_id=$1 AND status='running' AND lease_expires_at > now),
        (SELECT extract(epoch FROM min(now - at))::float8 FROM finished, moment)";

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerActivity {
    pub waiting_seconds: Option<f64>,
    pub busy: bool,
    pub finished_seconds: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct JobRequest {
    pub tenant_id: String,
    pub job_id: String,
    pub project_id: String,
    pub version_id: String,
    pub job_type: String,
    pub input_payload: Map<String, Value>,
    pub idempotency_key: String,
    pub max_attempts: i64,
}

pub(crate) fn job_from_row(row: &Row) -> ServiceResult<Job> {
    let status: &str = row.try_get("status")?;
    Ok(Job {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        project_id: row.try_get("project_id")?,
        version_id: row.try_get("version_id")?,
        job_type: row.try_get("job_type")?,
        status: JobStatus::parse(status)
            .ok_or_else(|| ServiceError::internal("unknown stored job status"))?,
        idempotency_key: row.try_get("idempotency_key")?,
        created_at: row.try_get("created_at")?,
        started_at: row.try_get("started_at")?,
        completed_at: row.try_get("completed_at")?,
        error_code: row.try_get("error_code")?,
        error_message: row.try_get("error_message")?,
    })
}

pub(crate) fn is_populated_version(row: &Row) -> ServiceResult<bool> {
    let populated: bool = row.try_get("has_canonical_ir")?;
    let authored: bool = row.try_get("is_authored")?;
    let published: bool = row.try_get("is_published")?;
    Ok(populated || authored || published)
}

pub(crate) fn is_untouched_start(row: &Row) -> ServiceResult<bool> {
    let untouched: bool = row.try_get("is_untouched_start")?;
    let published: bool = row.try_get("is_published")?;
    Ok(untouched && !published)
}

pub(crate) const POPULATED_VERSION_COLUMNS: &str = "v.id,
                          (v.semantic_model IS NOT NULL OR v.presentation_ir IS NOT NULL
                              OR v.interaction_ir IS NOT NULL) AS has_canonical_ir,
                          (v.parent_version_id IS NOT NULL OR v.created_by IS NOT NULL) AS is_authored,
                          COALESCE(v.version_number = p.published_version, false) AS is_published,
                          COALESCE(
                              v.version_number = 1 AND v.parent_version_id IS NULL
                              AND v.render_plan IS NULL AND v.runtime_results IS NULL
                              AND v.semantic_model->'entities' = '[]'::jsonb
                              AND v.semantic_model->'relationships' = '[]'::jsonb
                              AND v.semantic_model->'metrics' = '[]'::jsonb
                              AND v.semantic_model->'parameters' = '[]'::jsonb
                              AND v.semantic_model->'filters' = '[]'::jsonb
                              AND v.semantic_model->'rls_intents' = '[]'::jsonb
                              AND NOT jsonb_path_exists(
                                  v.presentation_ir, '$.pages[*].visuals[*]')
                              AND NOT EXISTS (
                                  SELECT 1 FROM versions later
                                  WHERE later.tenant_id = v.tenant_id
                                    AND later.project_id = v.project_id AND later.id <> v.id),
                              false) AS is_untouched_start";

fn lease_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn lock_tenant(transaction: &TenantTransaction, tenant_id: &str) -> ServiceResult<bool> {
    let row = transaction
        .query_opt(
            "SELECT status FROM tenants WHERE id = $1 FOR UPDATE",
            &[&tenant_id],
        )
        .await?
        .ok_or_else(|| ServiceError::not_found("Tenant", tenant_id))?;
    Ok(row.try_get::<_, &str>(0)? == "active")
}

struct JobQuota {
    job_limit: i64,
    queue_limit: i64,
    active_jobs: i64,
    queued_jobs: i64,
}

async fn job_quota(transaction: &TenantTransaction, tenant_id: &str) -> ServiceResult<JobQuota> {
    let row = transaction
        .query_opt(QUOTA_SQL, &[&tenant_id])
        .await?
        .ok_or_else(|| ServiceError::not_found("Tenant", tenant_id))?;
    Ok(JobQuota {
        job_limit: row.try_get("job_limit")?,
        queue_limit: row.try_get("queue_limit")?,
        active_jobs: row.try_get("active_jobs")?,
        queued_jobs: row.try_get("queued_jobs")?,
    })
}

pub(crate) async fn lock_running_job(
    client: &Client,
    tenant_id: &str,
    job_id: &str,
) -> ServiceResult<bool> {
    Ok(client
        .query_opt(
            "SELECT id FROM jobs WHERE tenant_id=$1 AND id=$2 AND status='RUNNING' FOR UPDATE",
            &[&tenant_id, &job_id],
        )
        .await?
        .is_some())
}

fn positive_lease(lease_seconds: i64) -> ServiceResult<()> {
    if lease_seconds <= 0 {
        return Err(ServiceError::bad_request("lease_seconds must be positive"));
    }
    Ok(())
}

impl JobRequest {
    fn matches(&self, row: &Row) -> ServiceResult<bool> {
        let started_from = row.try_get::<_, Option<&str>>("started_from")?;
        if row.try_get::<_, &str>("project_id")? != self.project_id
            || (row.try_get::<_, &str>("version_id")? != self.version_id
                && started_from != Some(self.version_id.as_str()))
            || row.try_get::<_, &str>("job_type")? != self.job_type
            || integer(row, "max_attempts")? != self.max_attempts
        {
            return Ok(false);
        }
        let payload = Value::Object(self.input_payload.clone());
        match row.try_get::<_, Option<&str>>("input_sha256")? {
            Some(digest) => Ok(digest == job_input_sha256(&payload)?),
            None => Ok(values_equal(
                &row.try_get("input")?,
                &payload,
                Equality::Python,
            )),
        }
    }
}

impl PostgresStore {
    pub async fn enqueue_job(&self, request: &JobRequest) -> ServiceResult<(Job, bool)> {
        let tenant_id = request.tenant_id.as_str();
        let transaction = self.transaction(tenant_id).await?;
        if !lock_tenant(&transaction, tenant_id).await? {
            return Err(access_denied("Access denied. Tenant is suspended."));
        }
        let existing = transaction
            .query_opt(
                "SELECT j.*, v.parent_version_id AS started_from FROM jobs j
                   JOIN versions v ON v.tenant_id = j.tenant_id AND v.id = j.version_id
                   WHERE j.tenant_id = $1 AND j.idempotency_key = $2",
                &[&tenant_id, &request.idempotency_key],
            )
            .await?;
        if let Some(existing) = existing {
            if !request.matches(&existing)? {
                return Err(ServiceError::idempotency_conflict(
                    "The idempotency key was already used for a different job request.",
                ));
            }
            transaction.commit().await?;
            return Ok((job_from_row(&existing)?, false));
        }
        if self.lifecycle.enabled
            && let Some(storage) = &self.image_storage
            && let Some(key) = request
                .input_payload
                .get("source_key")
                .and_then(Value::as_str)
            && key.starts_with(&format!("{tenant_id}/uploads/"))
        {
            let lock = crate::canonical::advisory_key(&format!("dataviz:lifecycle:{tenant_id}"));
            let held: bool = transaction
                .query_one(
                    "SELECT pg_try_advisory_xact_lock_shared($1::bigint)",
                    &[&lock],
                )
                .await?
                .try_get(0)?;
            if !held {
                return Err(crate::lifecycle::maintenance_active());
            }
            if !storage.exists(key).await? {
                return Err(ServiceError::not_found("Upload", "source"));
            }
        }
        let JobQuota {
            job_limit,
            queue_limit,
            queued_jobs,
            ..
        } = job_quota(&transaction, tenant_id).await?;
        if job_limit == 0 {
            return Err(quota_exceeded("Jobs are disabled for this workspace."));
        }
        if queued_jobs >= queue_limit {
            return Err(quota_exceeded(format!(
                "The job queue is full ({queue_limit} waiting). Try again when some jobs finish."
            )));
        }
        if IMPORT_JOB_TYPES.contains(&request.job_type.as_str()) {
            let statement = format!(
                "SELECT {POPULATED_VERSION_COLUMNS}
                       FROM versions v
                       JOIN projects p ON p.tenant_id = v.tenant_id AND p.id = v.project_id
                       WHERE v.tenant_id = $1 AND v.project_id = $2 AND v.id = $3"
            );
            let target = transaction
                .query_opt(
                    statement.as_str(),
                    &[&tenant_id, &request.project_id, &request.version_id],
                )
                .await?;
            if let Some(target) = target
                && is_populated_version(&target)?
                && !is_untouched_start(&target)?
            {
                return Err(ServiceError::idempotency_conflict(
                    "Cannot enqueue import job for an already populated or authored version. Create a new project to import another dashboard.",
                ));
            }
        }
        let row = transaction
            .query_one(
                "INSERT INTO jobs(
                       tenant_id,id,project_id,version_id,job_type,input,status,
                       idempotency_key,max_attempts
                   ) VALUES ($1,$2,$3,$4,$5,$6,'PENDING',$7,$8::bigint)
                   RETURNING *",
                &[
                    &tenant_id,
                    &request.job_id,
                    &request.project_id,
                    &request.version_id,
                    &request.job_type,
                    &Value::Object(request.input_payload.clone()),
                    &request.idempotency_key,
                    &request.max_attempts,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok((job_from_row(&row)?, true))
    }

    async fn job_row(
        &self,
        tenant_id: &str,
        job_id: &str,
        statement: &'static str,
    ) -> ServiceResult<Row> {
        let row = self
            .database
            .tenant_row(tenant_id, statement, &[&tenant_id, &job_id])
            .await?;
        row.ok_or_else(|| ServiceError::not_found("Job", job_id))
    }

    pub async fn get_job(&self, tenant_id: &str, job_id: &str) -> ServiceResult<Job> {
        let statement = "SELECT id, tenant_id, project_id, version_id, job_type, status,
                                idempotency_key, created_at, started_at, completed_at,
                                error_code, error_message
                           FROM jobs WHERE tenant_id = $1 AND id = $2";
        job_from_row(&self.job_row(tenant_id, job_id, statement).await?)
    }

    pub async fn get_job_input(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let statement = "SELECT input FROM jobs WHERE tenant_id = $1 AND id = $2";
        match self
            .job_row(tenant_id, job_id, statement)
            .await?
            .try_get(0)?
        {
            Value::Object(input) => Ok(input),
            _ => Err(ServiceError::internal("stored job input is not an object")),
        }
    }

    pub async fn get_job_checkpoint(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Option<Map<String, Value>>> {
        let statement = "SELECT checkpoint FROM jobs WHERE tenant_id = $1 AND id = $2";
        match self
            .job_row(tenant_id, job_id, statement)
            .await?
            .try_get(0)?
        {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(checkpoint)) => Ok(Some(checkpoint)),
            Some(_) => Err(ServiceError::internal(
                "stored job checkpoint is not an object",
            )),
        }
    }

    pub async fn jobs_ahead(&self, tenant_id: &str, job_id: &str) -> ServiceResult<Option<i64>> {
        let row = self
            .database
            .tenant_row(
                tenant_id,
                "SELECT (SELECT count(*) FROM jobs earlier
                          WHERE earlier.tenant_id = j.tenant_id AND earlier.status = 'PENDING'
                            AND earlier.attempt < earlier.max_attempts
                     AND (earlier.lease_expires_at IS NULL OR earlier.lease_expires_at <= clock_timestamp())
                     AND (earlier.created_at, earlier.id) < (j.created_at, j.id)) AS ahead
                   FROM jobs j
                   WHERE j.tenant_id = $1 AND j.id = $2 AND j.status = 'PENDING'",
                &[&tenant_id, &job_id],
            )
            .await?;
        Ok(row.map(|row| row.try_get(0)).transpose()?)
    }

    pub async fn count_jobs_by_status(&self, tenant_id: &str, status: &str) -> ServiceResult<i64> {
        let transaction = self.transaction(tenant_id).await?;
        let row = transaction
            .query_one(
                "SELECT count(*) AS n FROM jobs WHERE tenant_id = $1 AND status = $2",
                &[&tenant_id, &status],
            )
            .await?;
        transaction.commit().await?;
        Ok(row.try_get(0)?)
    }

    pub async fn claim_job(
        &self,
        tenant_id: &str,
        lease_seconds: i64,
    ) -> ServiceResult<Option<(Job, String)>> {
        positive_lease(lease_seconds)?;
        let transaction = self.transaction(tenant_id).await?;
        if !lock_tenant(&transaction, tenant_id).await? {
            transaction.commit().await?;
            return Ok(None);
        }
        let quota = job_quota(&transaction, tenant_id).await?;
        if quota.active_jobs >= quota.job_limit {
            transaction.commit().await?;
            return Ok(None);
        }
        let pending = transaction
            .query_opt(
                "SELECT id FROM jobs
                   WHERE tenant_id = $1 AND status = 'PENDING' AND attempt < max_attempts
                     AND (lease_expires_at IS NULL OR lease_expires_at <= clock_timestamp())
                   ORDER BY created_at, id
                   FOR UPDATE SKIP LOCKED LIMIT 1",
                &[&tenant_id],
            )
            .await?;
        let Some(pending) = pending else {
            transaction.commit().await?;
            return Ok(None);
        };
        let token = lease_token();
        let claimed = transaction
            .query_one(
                "UPDATE jobs SET status='RUNNING', lease_token=$1,
                   lease_expires_at=clock_timestamp() + $2::bigint * interval '1 second', attempt=attempt+1,
                   error_code=NULL, error_message=NULL,
                   started_at=COALESCE(started_at, now())
                   WHERE tenant_id=$3 AND id=$4 RETURNING *",
                &[
                    &token,
                    &lease_seconds,
                    &tenant_id,
                    &pending.try_get::<_, &str>(0)?,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok(Some((job_from_row(&claimed)?, token)))
    }

    async fn update_running_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        statement: &str,
        parameters: &[&(dyn ToSql + Sync)],
    ) -> ServiceResult<bool> {
        let transaction = self.transaction(tenant_id).await?;
        let updated = lock_running_job(&transaction, tenant_id, job_id).await?
            && transaction.execute(statement, parameters).await? == 1;
        transaction.commit().await?;
        Ok(updated)
    }

    pub async fn heartbeat_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        lease_seconds: i64,
    ) -> ServiceResult<bool> {
        positive_lease(lease_seconds)?;
        self.update_running_job(
            tenant_id,
            job_id,
            "UPDATE jobs SET lease_expires_at = clock_timestamp() + $1::bigint * interval '1 second'
                   WHERE tenant_id = $2 AND id = $3 AND status = 'RUNNING'
                     AND lease_token = $4 AND lease_expires_at > clock_timestamp()",
            &[&lease_seconds, &tenant_id, &job_id, &lease_token],
        )
        .await
    }

    pub async fn checkpoint_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        checkpoint: &Value,
    ) -> ServiceResult<bool> {
        self.update_running_job(
            tenant_id,
            job_id,
            "UPDATE jobs SET checkpoint = $1
                   WHERE tenant_id = $2 AND id = $3 AND status = 'RUNNING'
                     AND lease_token = $4 AND lease_expires_at > clock_timestamp()",
            &[checkpoint, &tenant_id, &job_id, &lease_token],
        )
        .await
    }

    pub async fn complete_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        result: &Value,
    ) -> ServiceResult<bool> {
        self.update_running_job(
            tenant_id,
            job_id,
            "UPDATE jobs SET status='COMPLETED', result=$1, completed_at=clock_timestamp(),
                       error_code=NULL, error_message=NULL,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=$2 AND id=$3 AND status='RUNNING'
                     AND lease_token=$4 AND lease_expires_at > clock_timestamp()",
            &[result, &tenant_id, &job_id, &lease_token],
        )
        .await
    }

    pub async fn fail_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        error_code: &str,
        error_message: &str,
        retryable: bool,
    ) -> ServiceResult<bool> {
        self.update_running_job(
            tenant_id,
            job_id,
            "UPDATE jobs
                   SET status = CASE WHEN $1::boolean AND attempt < max_attempts THEN 'PENDING'
                                     ELSE 'FAILED' END,
                       error_code=$2, error_message=$3,
                       completed_at=CASE WHEN $1::boolean AND attempt < max_attempts
                                         THEN NULL ELSE clock_timestamp() END,
                       lease_token=NULL,
                       lease_expires_at=CASE WHEN $1::boolean AND attempt < max_attempts
                                             THEN clock_timestamp()
                                                  + LEAST(300, 5 * power(6, attempt - 1))
                                                    * interval '1 second' END
                   WHERE tenant_id=$4 AND id=$5 AND status='RUNNING'
                     AND lease_token=$6 AND lease_expires_at > clock_timestamp()",
            &[
                &retryable,
                &error_code,
                &error_message,
                &tenant_id,
                &job_id,
                &lease_token,
            ],
        )
        .await
    }

    pub async fn cancel_job(&self, tenant_id: &str, job_id: &str) -> ServiceResult<bool> {
        let transaction = self.transaction(tenant_id).await?;
        let cancelled = transaction
            .execute(
                "UPDATE jobs SET status='CANCELLED', completed_at=now(), error_code=NULL, error_message=NULL,
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=$1 AND id=$2 AND status IN ('PENDING','RUNNING')",
                &[&tenant_id, &job_id],
            )
            .await?;
        transaction.commit().await?;
        Ok(cancelled == 1)
    }

    pub async fn active_tenants(&self) -> ServiceResult<Vec<String>> {
        let connection = self.database().connection().await?;
        connection
            .query("SELECT id FROM public.active_tenant_ids() AS id", &[])
            .await?
            .iter()
            .map(|row| Ok(row.try_get(0)?))
            .collect()
    }

    pub async fn worker_activity(&self, tenant_id: &str) -> ServiceResult<WorkerActivity> {
        let transaction = self.transaction(tenant_id).await?;
        let row = transaction
            .query_one(WORKER_ACTIVITY_SQL, &[&tenant_id])
            .await?;
        transaction.commit().await?;
        Ok(WorkerActivity {
            waiting_seconds: row.try_get(0)?,
            busy: row.try_get(1)?,
            finished_seconds: row.try_get(2)?,
        })
    }

    pub async fn recover_expired_jobs(&self, tenant_id: &str) -> ServiceResult<(u64, u64)> {
        let transaction = self.transaction(tenant_id).await?;
        let active = transaction
            .query_opt(
                "SELECT id FROM tenants WHERE id=$1 AND status='active' FOR SHARE",
                &[&tenant_id],
            )
            .await?;
        if active.is_none() {
            transaction.commit().await?;
            return Ok((0, 0));
        }
        let requeued = transaction
            .execute(
                "UPDATE jobs SET status='PENDING', lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=$1 AND status='RUNNING' AND lease_expires_at <= now()
                     AND attempt < max_attempts",
                &[&tenant_id],
            )
            .await?;
        let failed = transaction
            .execute(
                "UPDATE jobs SET status='FAILED', completed_at=now(),
                       error_code='ATTEMPTS_EXHAUSTED',
                       error_message='The execution retry budget was exhausted.',
                       lease_token=NULL, lease_expires_at=NULL
                   WHERE tenant_id=$1 AND status='RUNNING' AND lease_expires_at <= now()
                     AND attempt >= max_attempts",
                &[&tenant_id],
            )
            .await?;
        transaction.commit().await?;
        Ok((requeued, failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn lease_tokens_are_url_safe_and_unique() {
        let tokens: HashSet<String> = (0..256).map(|_| lease_token()).collect();
        assert_eq!(tokens.len(), 256);
        for token in &tokens {
            assert_eq!(token.len(), 64);
            assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }
}
