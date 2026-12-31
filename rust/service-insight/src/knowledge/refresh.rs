use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use dataviz_service_core::{
    Database, Job, Permission, Principal, Scope, ServiceError, ServiceResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::common::{
    AuthorizationPort, ConnectorResolver, EnterpriseReadContext, JobEnqueuer, JobRequest,
    PrincipalResolver, ProjectVersionAuthority, RefreshCheckpointWriter, ResourceRef,
    parse_rfc3339_aware, require_principal_active_and_scope,
};
use crate::knowledge::documents::EnterpriseDocument;
use crate::knowledge::postgres_documents::{
    PostgresDocumentRepository, RefreshJobCompletion, refresh_schedule_changed_error,
};

pub const JOB_TYPE_ENTERPRISE_REFRESH: &str = "ENTERPRISE_REFRESH";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshSchedule {
    pub tenant_id: String,
    pub id: String,
    pub project_id: String,
    pub version_id: String,
    pub source_id: String,
    pub principal_id: String,
    pub generation: String,
    pub interval_seconds: i32,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub next_due_at: DateTime<Utc>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl RefreshSchedule {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.source_id.is_empty() || self.source_id.chars().count() > 200 {
            return Err(ServiceError::bad_request(
                "source_id must be 1..=200 chars.",
            ));
        }
        if !(60..=604_800).contains(&self.interval_seconds) {
            return Err(ServiceError::bad_request(
                "interval_seconds must be between 60 and 604800.",
            ));
        }
        Ok(())
    }

    fn from_row(row: &Row) -> RefreshSchedule {
        Self {
            tenant_id: row.get("tenant_id"),
            id: row.get("id"),
            project_id: row.get("project_id"),
            version_id: row.get("version_id"),
            source_id: row.get("source_id"),
            principal_id: row.get("principal_id"),
            generation: row.get("generation"),
            interval_seconds: row.get("interval_seconds"),
            next_due_at: row.get("next_due_at"),
            enabled: row.get("enabled"),
        }
    }
}

pub async fn authorize_refresh(
    authorization: &Arc<dyn AuthorizationPort>,
    principal: &Principal,
    project_id: &str,
) -> ServiceResult<()> {
    require_principal_active_and_scope(principal, &[Scope::Write], Utc::now())?;
    let resource = ResourceRef::project(&principal.tenant_id, project_id);
    authorization
        .authorize(principal, Permission::ManageConnections, &resource)
        .await
}

pub struct SaveRefreshScheduleRequest<'a> {
    pub project_id: &'a str,
    pub version_id: &'a str,
    pub source_id: &'a str,
    pub interval_seconds: i32,
    pub next_due_at: Option<DateTime<Utc>>,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct PostgresRefreshScheduler {
    db: Database,
    authorization: Arc<dyn AuthorizationPort>,
    version_authority: Arc<dyn ProjectVersionAuthority>,
}

impl PostgresRefreshScheduler {
    pub fn new(
        db: Database,
        authorization: Arc<dyn AuthorizationPort>,
        version_authority: Arc<dyn ProjectVersionAuthority>,
    ) -> Self {
        Self {
            db,
            authorization,
            version_authority,
        }
    }

    pub async fn save(
        &self,
        principal: &Principal,
        request: &SaveRefreshScheduleRequest<'_>,
    ) -> ServiceResult<RefreshSchedule> {
        let project_id = request.project_id;
        let version_id = request.version_id;
        let source_id = request.source_id;
        authorize_refresh(&self.authorization, principal, project_id).await?;
        let version = self
            .version_authority
            .get_version(&principal.tenant_id, version_id)
            .await?;
        if version.project_id != project_id {
            return Err(ServiceError::access_denied());
        }
        let id = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("{}:{project_id}:{source_id}", principal.tenant_id).as_bytes(),
        )
        .to_string();
        let schedule = RefreshSchedule {
            tenant_id: principal.tenant_id.clone(),
            id,
            project_id: project_id.to_owned(),
            version_id: version_id.to_owned(),
            source_id: source_id.to_owned(),
            principal_id: principal.id.clone(),
            generation: Uuid::new_v4().to_string(),
            interval_seconds: request.interval_seconds,
            next_due_at: request.next_due_at.unwrap_or_else(Utc::now),
            enabled: request.enabled,
        };
        schedule.validate()?;
        let tx = self.db.transaction(&principal.tenant_id).await?;
        let written = tx
            .query_opt(
                "INSERT INTO enterprise_refresh_schedules AS s \
                 (tenant_id,id,project_id,version_id,source_id,principal_id,generation,\
                  interval_seconds,next_due_at,enabled,requested_due_at) \
                 VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7::text,$8::int,$9::timestamptz,$10::boolean,$11::timestamptz) \
                 ON CONFLICT (tenant_id,id) DO UPDATE SET version_id=EXCLUDED.version_id,\
                   principal_id=EXCLUDED.principal_id,generation=EXCLUDED.generation,\
                   interval_seconds=EXCLUDED.interval_seconds,next_due_at=EXCLUDED.next_due_at,\
                   enabled=EXCLUDED.enabled,requested_due_at=EXCLUDED.requested_due_at \
                 WHERE (s.version_id,s.principal_id,s.interval_seconds,s.enabled,s.requested_due_at) \
                   IS DISTINCT FROM (EXCLUDED.version_id,EXCLUDED.principal_id,\
                   EXCLUDED.interval_seconds,EXCLUDED.enabled,EXCLUDED.requested_due_at) \
                 RETURNING *",
                &[
                    &schedule.tenant_id,
                    &schedule.id,
                    &schedule.project_id,
                    &schedule.version_id,
                    &schedule.source_id,
                    &schedule.principal_id,
                    &schedule.generation,
                    &schedule.interval_seconds,
                    &schedule.next_due_at,
                    &schedule.enabled,
                    &request.next_due_at,
                ],
            )
            .await?;
        let row = match written {
            Some(row) => row,
            None => {
                tx.query_one(
                    "SELECT * FROM enterprise_refresh_schedules \
                     WHERE tenant_id=$1::text AND id=$2::text",
                    &[&schedule.tenant_id, &schedule.id],
                )
                .await?
            }
        };
        tx.commit().await?;
        Ok(RefreshSchedule::from_row(&row))
    }

    pub async fn get(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<RefreshSchedule>> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=$1::text AND id=$2::text",
                &[&tenant_id, &schedule_id],
            )
            .await?;
        tx.commit().await?;
        Ok(row.as_ref().map(RefreshSchedule::from_row))
    }

    pub async fn list(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<RefreshSchedule>> {
        let tx = self.db.transaction(tenant_id).await?;
        let rows = tx
            .query(
                "SELECT * FROM enterprise_refresh_schedules \
                 WHERE tenant_id=$1::text AND project_id=$2::text \
                 ORDER BY next_due_at,id",
                &[&tenant_id, &project_id],
            )
            .await?;
        tx.commit().await?;
        Ok(rows.iter().map(RefreshSchedule::from_row).collect())
    }

    pub async fn enqueue_due(
        &self,
        tenant_id: &str,
        enqueuer: &Arc<dyn JobEnqueuer>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
    ) -> ServiceResult<Vec<String>> {
        if !(1..=100).contains(&limit) {
            return Err(ServiceError::bad_request(
                "Tick requiere zona horaria y presupuesto acotado",
            ));
        }
        let now = as_of.unwrap_or_else(Utc::now);
        let limit_i64 = limit as i64;
        let mut jobs = Vec::new();
        let tx = self.db.transaction(tenant_id).await?;
        let rows = tx
            .query(
                "SELECT * FROM enterprise_refresh_schedules \
                 WHERE tenant_id=$1::text AND enabled AND next_due_at<=$2::timestamptz \
                 ORDER BY next_due_at,id LIMIT $3::bigint FOR UPDATE SKIP LOCKED",
                &[&tenant_id, &now, &limit_i64],
            )
            .await?;
        for row in &rows {
            let schedule = RefreshSchedule::from_row(row);
            let idempotency_key = format!(
                "refresh:{}:{}:{}",
                schedule.id,
                schedule.generation,
                dataviz_service_core::time::isoformat(schedule.next_due_at)
            );
            let payload = json!({
                "schedule_id": schedule.id,
                "generation": schedule.generation,
            });
            let job_id = Uuid::new_v4().to_string();
            let enqueued = enqueuer
                .enqueue_job(
                    tenant_id,
                    JobRequest {
                        job_id: &job_id,
                        project_id: &schedule.project_id,
                        version_id: &schedule.version_id,
                        job_type: JOB_TYPE_ENTERPRISE_REFRESH,
                        input_payload: &payload,
                        idempotency_key: &idempotency_key,
                    },
                )
                .await;
            match enqueued {
                Ok(created) => jobs.extend(created),
                Err(error) => {
                    tracing::error!(
                        tenant = tenant_id,
                        schedule = %schedule.id,
                        error_code = %error.code,
                        "refresh_schedule_enqueue_failed"
                    );
                    continue;
                }
            }
            let next_due = now + Duration::seconds(i64::from(schedule.interval_seconds));
            tx.execute(
                "UPDATE enterprise_refresh_schedules SET next_due_at=$1::timestamptz \
                 WHERE tenant_id=$2::text AND id=$3::text",
                &[&next_due, &tenant_id, &schedule.id],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(jobs)
    }
}

pub struct PreparedRefreshCommit {
    repository: PostgresDocumentRepository,
    authorization: Arc<dyn AuthorizationPort>,
    principal_resolver: Arc<dyn PrincipalResolver>,
    job: Job,
    schedule: RefreshSchedule,
    original_principal_id: String,
    documents: Vec<EnterpriseDocument>,
    outcome: Map<String, Value>,
    expected_binding_generation: Option<i64>,
}

impl PreparedRefreshCommit {
    pub async fn commit(&self, lease_token: &str) -> ServiceResult<bool> {
        let current = self
            .principal_resolver
            .resolve(&self.job.tenant_id, &self.schedule.principal_id)
            .await?;
        if current.id != self.original_principal_id || current.tenant_id != self.job.tenant_id {
            return Err(ServiceError::access_denied());
        }
        authorize_refresh(&self.authorization, &current, &self.job.project_id).await?;
        self.repository
            .complete_refresh_job(&RefreshJobCompletion {
                job: &self.job,
                lease_token,
                source_id: &self.schedule.source_id,
                documents: &self.documents,
                result: &self.outcome,
                schedule_id: &self.schedule.id,
                generation: &self.schedule.generation,
                binding_generation: self.expected_binding_generation,
            })
            .await
    }
}

pub struct EnterpriseRefreshHandler {
    scheduler: PostgresRefreshScheduler,
    repository: PostgresDocumentRepository,
    authorization: Arc<dyn AuthorizationPort>,
    principal_resolver: Arc<dyn PrincipalResolver>,
    connector_resolver: Arc<dyn ConnectorResolver>,
}

impl EnterpriseRefreshHandler {
    pub fn new(
        scheduler: PostgresRefreshScheduler,
        repository: PostgresDocumentRepository,
        authorization: Arc<dyn AuthorizationPort>,
        principal_resolver: Arc<dyn PrincipalResolver>,
        connector_resolver: Arc<dyn ConnectorResolver>,
    ) -> Self {
        Self {
            scheduler,
            repository,
            authorization,
            principal_resolver,
            connector_resolver,
        }
    }

    pub async fn execute(
        &self,
        job: &Job,
        input_payload: &Map<String, Value>,
        checkpoint: Option<Arc<dyn RefreshCheckpointWriter>>,
    ) -> ServiceResult<PreparedRefreshCommit> {
        if input_payload.len() != 2
            || !input_payload.contains_key("schedule_id")
            || !input_payload.contains_key("generation")
        {
            return Err(ServiceError::bad_request("Job de refresh inválido"));
        }
        let schedule_id = input_payload
            .get("schedule_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("Job de refresh inválido"))?;
        let generation = input_payload
            .get("generation")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("Job de refresh inválido"))?;
        let schedule = self
            .scheduler
            .get(&job.tenant_id, schedule_id)
            .await?
            .ok_or_else(refresh_schedule_changed_error)?;
        if !schedule.enabled
            || schedule.generation != generation
            || schedule.project_id != job.project_id
            || schedule.version_id != job.version_id
        {
            return Err(refresh_schedule_changed_error());
        }
        let principal = self
            .principal_resolver
            .resolve(&job.tenant_id, &schedule.principal_id)
            .await?;
        if principal.tenant_id != job.tenant_id || principal.id != schedule.principal_id {
            return Err(ServiceError::access_denied());
        }
        authorize_refresh(&self.authorization, &principal, &job.project_id).await?;
        let connector = self
            .connector_resolver
            .resolve(&job.tenant_id, &schedule.project_id, &schedule.source_id)
            .await?;
        let binding = connector.binding();
        if binding.tenant_id != job.tenant_id || binding.source_id != schedule.source_id {
            return Err(ServiceError::access_denied());
        }
        let expected_binding_generation = connector.binding_generation();
        let read_result = connector
            .read(
                EnterpriseReadContext::new(&job.tenant_id, &principal.id),
                checkpoint.clone(),
            )
            .await?;
        if !read_result.complete {
            return Err(ServiceError::new(
                "Lectura parcial: índice anterior conservado",
                409,
                "REFRESH_INCOMPLETE",
            ));
        }
        let mut documents = Vec::with_capacity(read_result.records.len());
        for record in &read_result.records {
            if record.tenant_id != job.tenant_id
                || record.source_id != schedule.source_id
                || record.allowed_principals != binding.allowed_principals
            {
                return Err(ServiceError::bad_request(
                    "Evidencia ajena al binding autorizado",
                ));
            }
            let updated_at = match record.source_updated_at.as_deref() {
                Some(raw) => Some(parse_rfc3339_aware(raw, "source_updated_at")?),
                None => None,
            };
            let doc = EnterpriseDocument {
                id: record.record_id.clone(),
                source_id: record.source_id.clone(),
                title: record.title.clone(),
                text: record.text.clone(),
                source_url: record.source_url.clone(),
                kind: record.kind.clone(),
                updated_at,
                observed_at: record.observed_at,
                expires_at: Some(record.expires_at),
                readers: record.allowed_principals.clone(),
            };
            doc.validate()?;
            documents.push(doc);
        }
        if let Some(writer) = checkpoint {
            writer
                .write(&json!({
                    "stage": "ready",
                    "source_id": schedule.source_id,
                    "documents": documents.len(),
                }))
                .await?;
        }
        let mut outcome = Map::new();
        outcome.insert("source_id".to_owned(), json!(schedule.source_id));
        outcome.insert("documents".to_owned(), json!(documents.len()));
        outcome.insert("pages".to_owned(), json!(read_result.pages_read));
        Ok(PreparedRefreshCommit {
            repository: self.repository.clone(),
            authorization: Arc::clone(&self.authorization),
            principal_resolver: Arc::clone(&self.principal_resolver),
            job: job.clone(),
            schedule,
            original_principal_id: principal.id,
            documents,
            outcome,
            expected_binding_generation,
        })
    }
}
