use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value};
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;

use crate::canonical::{canonical_sha256, exact_integer, is_sha256, job_input_sha256};
use crate::catalog::integer;
use crate::lifecycle::safe_segment;
use crate::store::PostgresStore;

const BATCH: usize = 100;
const MIN_UPLOAD_GC_GRACE_SECONDS: f64 = 86400.0;
const PRUNE_UPLOAD_LINKS_SQL: &str = "DELETE FROM upload_links
    WHERE tenant_id=$1
      AND (
          (used_at IS NOT NULL AND used_at <= $2)
          OR (
              used_at IS NULL
              AND expires_at <= $2
              AND (
                  claimed_until IS NULL
                  OR (claimed_until <= $2 AND claimed_until <= $3)
              )
          )
      )";
const REFERENCED_UPLOAD_KEYS_SQL: &str = "SELECT DISTINCT source_key FROM (
        SELECT input->>'source_key' AS source_key
          FROM jobs
         WHERE tenant_id=$1
           AND jsonb_typeof(input) = 'object'
           AND jsonb_typeof(input->'source_key') = 'string'
        UNION ALL
        SELECT result->>'source_key' AS source_key
          FROM jobs
         WHERE tenant_id=$1
           AND jsonb_typeof(result) = 'object'
           AND jsonb_typeof(result->'source_key') = 'string'
        UNION ALL
        SELECT source_key
          FROM upload_links
         WHERE tenant_id=$1
           AND source_key IS NOT NULL
        UNION ALL
        SELECT key AS source_key
          FROM versions
         CROSS JOIN LATERAL (
             VALUES
                 (render_plan->>'source_key'),
                 (runtime_results->>'source_key'),
                 (runtime_results->'serving'->>'source_key'),
                 (semantic_model->>'source_key'),
                 (presentation_ir->>'source_key'),
                 (presentation_ir->'metadata'->>'source_key')
         ) AS refs(key)
         WHERE tenant_id=$1
           AND key IS NOT NULL
    ) AS referenced
    WHERE source_key IS NOT NULL";
const IDENTITY_TEXT: [&str; 6] = [
    "proposal_id",
    "proposal_type",
    "tenant_id",
    "project_id",
    "doc_id",
    "author",
];

struct ProposalColumns {
    text: Vec<Option<String>>,
    base_version: i64,
    base_checksum: Option<String>,
    head_checksum: Option<String>,
    proposal_sha256: Option<String>,
}

impl ProposalColumns {
    fn read(row: &Row) -> ServiceResult<Self> {
        let mut text = Vec::with_capacity(IDENTITY_TEXT.len());
        for key in IDENTITY_TEXT {
            text.push(row.try_get(key)?);
        }
        Ok(Self {
            text,
            base_version: integer(row, "base_version")?,
            base_checksum: row.try_get("base_checksum")?,
            head_checksum: row.try_get("head_checksum")?,
            proposal_sha256: row.try_get("proposal_sha256")?,
        })
    }

    fn owns(&self, identity: &Map<String, Value>, payload: &Map<String, Value>) -> bool {
        let value = |key: &str| identity.get(key).and_then(Value::as_str);
        let names = IDENTITY_TEXT.iter().zip(&self.text).all(|(key, column)| {
            value(key)
                .is_some_and(|name| !strip(name).is_empty() && column.as_deref() == Some(name))
        });
        let checksums = ["base_checksum", "head_checksum", "candidate_checksum"]
            .iter()
            .all(|key| value(key).is_some_and(is_sha256));
        let operations = ["semantic_ops", "presentation_ops", "interaction_ops"]
            .iter()
            .all(|key| {
                identity
                    .get(*key)
                    .and_then(Value::as_array)
                    .is_some_and(|operations| operations.iter().all(Value::is_object))
            });
        names
            && checksums
            && operations
            && value("proposal_type") == Some("authoring")
            && identity
                .get("base_version")
                .and_then(exact_integer)
                .is_some_and(|version| version >= 1 && version == self.base_version)
            && value("message").is_some()
            && identity
                .get("origin")
                .is_none_or(|origin| origin.as_str() == Some("native_agent"))
            && value("base_checksum") == self.base_checksum.as_deref()
            && value("head_checksum") == self.head_checksum.as_deref()
            && identity.get("candidate_checksum") == payload.get("candidate_checksum")
    }
}

fn retained_proposal_payload(columns: &ProposalColumns, payload: &Value) -> Option<Value> {
    let payload = payload.as_object()?;
    let identity = payload.get("identity")?;
    if !columns.owns(identity.as_object()?, payload) {
        return None;
    }
    let digest = canonical_sha256(identity).ok()?;
    if columns.proposal_sha256.as_deref() != Some(digest.as_str()) {
        return None;
    }
    Some(Value::Object(
        payload
            .iter()
            .filter(|(key, _)| key.as_str() != "candidate")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    ))
}

fn retained_job_input(job_type: &str, original: &Map<String, Value>) -> Value {
    let mut retained = Map::new();
    if job_type == "ENTERPRISE_REFRESH"
        && let Some(schedule) = original.get("schedule_id")
    {
        retained.insert("schedule_id".to_owned(), schedule.clone());
    }
    Value::Object(retained)
}

fn cutoff(now: DateTime<Utc>, older_than: TimeDelta) -> ServiceResult<DateTime<Utc>> {
    now.checked_sub_signed(older_than)
        .ok_or_else(|| ServiceError::bad_request("retention window is out of range"))
}

fn upload_prefix(tenant: &str) -> ServiceResult<String> {
    Ok(format!("{}/uploads/", safe_segment(tenant, "tenant_id")?))
}

fn is_tenant_upload_key(tenant: &str, key: &str) -> bool {
    if key.contains('\\') || key.chars().any(|character| character < ' ') {
        return false;
    }
    let mut parts = key.split('/');
    if parts.next() != Some(tenant) || parts.next() != Some("uploads") {
        return false;
    }
    let rest: Vec<_> = parts.collect();
    rest.len() >= 2
        && rest
            .iter()
            .all(|part| !part.is_empty() && !matches!(*part, "." | ".."))
}

fn expired_upload(
    tenant: &str,
    key: &str,
    uploaded: DateTime<Utc>,
    cutoff: DateTime<Utc>,
    referenced: &BTreeSet<String>,
) -> bool {
    uploaded < cutoff && !referenced.contains(key) && is_tenant_upload_key(tenant, key)
}

fn upload_gc_cutoff(grace_seconds: f64, as_of: DateTime<Utc>) -> ServiceResult<DateTime<Utc>> {
    let seconds = grace_seconds.max(MIN_UPLOAD_GC_GRACE_SECONDS);
    let grace = TimeDelta::microseconds((seconds * 1e6) as i64);
    as_of
        .checked_sub_signed(grace)
        .ok_or_else(|| ServiceError::internal("upload collection grace is out of range"))
}

impl PostgresStore {
    pub async fn prune_terminal_jobs(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        let cutoff = cutoff(now, older_than)?;
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(
                "SELECT id, job_type, input FROM jobs
                    WHERE tenant_id=$1 AND status IN ('COMPLETED','FAILED','CANCELLED')
                      AND completed_at IS NOT NULL AND completed_at <= $2
                      AND input_sha256 IS NULL
                      AND jsonb_typeof(input) = 'object'
                    ORDER BY completed_at, id LIMIT 100 FOR UPDATE SKIP LOCKED",
                &[&tenant_id, &cutoff],
            )
            .await?;
        for row in &rows {
            let id: &str = row.try_get("id")?;
            let original: Value = row.try_get("input")?;
            let Value::Object(input) = &original else {
                return Err(ServiceError::internal("job input is not an object"));
            };
            let retained = retained_job_input(row.try_get("job_type")?, input);
            let digest = job_input_sha256(&original)?;
            transaction
                .execute(
                    "UPDATE jobs SET input_sha256=$1, input=$2, checkpoint=NULL
                       WHERE tenant_id=$3 AND id=$4",
                    &[&digest, &retained, &tenant_id, &id],
                )
                .await?;
        }
        transaction.commit().await?;
        Ok(rows.len())
    }

    pub async fn prune_settled_proposals(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        let cutoff = cutoff(now, older_than)?;
        let mut after: Option<(DateTime<Utc>, String)> = None;
        let mut compacted = 0;
        while compacted < BATCH {
            let transaction = self.transaction(tenant_id).await?;
            let mut parameters: Vec<&(dyn ToSql + Sync)> = vec![&tenant_id, &cutoff];
            let continuation = match &after {
                Some((decided_at, proposal_id)) => {
                    parameters.push(decided_at);
                    parameters.push(proposal_id);
                    " AND (decided_at, proposal_id) > ($3,$4)"
                }
                None => "",
            };
            let statement = format!(
                "SELECT * FROM agent_proposals
                        WHERE tenant_id=$1 AND status IN ('approved','rejected')
                          AND decided_at IS NOT NULL AND decided_at <= $2
                          AND proposal_payload ? 'candidate'{continuation}
                        ORDER BY decided_at, proposal_id LIMIT 100 FOR UPDATE SKIP LOCKED"
            );
            let rows = transaction.query(statement.as_str(), &parameters).await?;
            for row in &rows {
                let payload: Value = row.try_get("proposal_payload")?;
                let Some(retained) =
                    retained_proposal_payload(&ProposalColumns::read(row)?, &payload)
                else {
                    continue;
                };
                let proposal_id: &str = row.try_get("proposal_id")?;
                transaction
                    .execute(
                        "UPDATE agent_proposals SET proposal_payload=$1
                           WHERE tenant_id=$2 AND proposal_id=$3",
                        &[&retained, &tenant_id, &proposal_id],
                    )
                    .await?;
                compacted += 1;
                if compacted == BATCH {
                    break;
                }
            }
            transaction.commit().await?;
            let Some(last) = rows.last().filter(|_| rows.len() >= BATCH) else {
                break;
            };
            after = Some((last.try_get("decided_at")?, last.try_get("proposal_id")?));
        }
        Ok(compacted)
    }

    pub async fn prune_api_usage(
        &self,
        tenant_id: &str,
        older_than: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        let cutoff = cutoff(now, older_than)?;
        let transaction = self.transaction(tenant_id).await?;
        let deleted = transaction
            .execute(
                "DELETE FROM api_usage WHERE tenant_id=$1 AND bucket_start <= $2",
                &[&tenant_id, &cutoff],
            )
            .await?;
        transaction
            .execute(
                "DELETE FROM api_principal_usage WHERE tenant_id=$1 AND bucket_start <= $2",
                &[&tenant_id, &cutoff],
            )
            .await?;
        transaction
            .execute(PRUNE_UPLOAD_LINKS_SQL, &[&tenant_id, &cutoff, &now])
            .await?;
        transaction.commit().await?;
        Ok(deleted)
    }

    async fn referenced_upload_keys(&self, tenant_id: &str) -> ServiceResult<BTreeSet<String>> {
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(REFERENCED_UPLOAD_KEYS_SQL, &[&tenant_id])
            .await?;
        transaction.commit().await?;
        let mut referenced = BTreeSet::new();
        for row in rows {
            referenced.insert(row.try_get::<_, String>(0)?);
        }
        Ok(referenced)
    }

    pub async fn upload_key_referenced(&self, tenant_id: &str, key: &str) -> ServiceResult<bool> {
        let transaction = self.transaction(tenant_id).await?;
        let statement = format!(
            "SELECT EXISTS (SELECT 1 FROM ({REFERENCED_UPLOAD_KEYS_SQL}) AS refs WHERE source_key=$2)"
        );
        let referenced: bool = transaction
            .query_one(statement.as_str(), &[&tenant_id, &key])
            .await?
            .try_get(0)?;
        transaction.commit().await?;
        Ok(referenced)
    }

    async fn collect_abandoned_staging(
        &self,
        lease: &crate::lifecycle::LifecycleLease,
        cutoff: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        let Some(storage) = &self.image_storage else {
            return Ok(0);
        };
        let tenant = lease.tenant_id();
        let mut removed = 0;
        let mut candidates = std::collections::BTreeMap::<_, Vec<_>>::new();
        for (key, uploaded) in storage
            .list_uploaded(&format!("{tenant}/projects/"))
            .await?
        {
            if uploaded >= cutoff || key.contains('\\') || key.chars().any(char::is_control) {
                continue;
            }
            let parts = key.split('/').collect::<Vec<_>>();
            let [
                owner,
                "projects",
                project,
                "versions",
                version,
                "staging",
                job,
                _,
                ..,
            ] = parts.as_slice()
            else {
                continue;
            };
            if *owner != tenant || parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
                continue;
            }
            candidates
                .entry((project.to_string(), version.to_string(), job.to_string()))
                .or_default()
                .push(key);
        }
        for ((project, version, job), keys) in candidates {
            let tx = self.transaction(tenant).await?;
            let expired = tx
                .query(
                    "SELECT key FROM jobs j CROSS JOIN unnest($5::text[]) AS key
                 WHERE j.tenant_id=$1 AND j.project_id=$2 AND j.id=$3 AND j.completed_at < $4
                   AND j.status IN ('COMPLETED','FAILED','CANCELLED')
                   AND (j.version_id=$6 OR EXISTS (
                       SELECT 1 FROM versions v WHERE v.tenant_id=j.tenant_id AND v.id=j.version_id
                       AND v.parent_version_id=$6 AND v.project_id=j.project_id))
                   AND (j.status<>'COMPLETED' OR jsonb_typeof(j.result->'artifact_keys')='array')
                   AND NOT EXISTS (SELECT 1 FROM jobs ref WHERE ref.tenant_id=j.tenant_id
                                  AND (ref.result->'artifact_keys') ? key)",
                    &[&tenant, &project, &job, &cutoff, &keys, &version],
                )
                .await?;
            tx.commit().await?;
            for row in expired {
                lease.confirm().await?;
                match storage.delete(row.try_get(0)?).await {
                    Ok(()) => removed += 1,
                    Err(error) if error.status == 404 => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(removed)
    }

    pub async fn collect_abandoned_uploads(
        &self,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        let Some(lease) = self.acquire_lease(tenant_id, None, true).await? else {
            tracing::info!(tenant = %tenant_id, "upload_gc_busy");
            return Ok(0);
        };
        let tenant = lease.tenant_id();
        let cutoff = upload_gc_cutoff(self.lifecycle.gc_grace_seconds, as_of)?;
        lease.confirm().await?;
        let transaction = self.transaction(tenant).await?;
        let mut removed = transaction
            .execute(PRUNE_UPLOAD_LINKS_SQL, &[&tenant, &cutoff, &as_of])
            .await?;
        transaction.commit().await?;
        let Some(storage) = &self.image_storage else {
            return Ok(removed);
        };
        removed += self.collect_abandoned_staging(&lease, cutoff).await?;
        let prefix = upload_prefix(tenant)?;
        let uploaded = storage.list_uploaded(&prefix).await?;
        if uploaded.is_empty() {
            return Ok(removed);
        }
        let referenced = self.referenced_upload_keys(tenant).await?;
        for (object_key, timestamp) in uploaded {
            if expired_upload(tenant, &object_key, timestamp, cutoff, &referenced) {
                lease.confirm().await?;
                match storage.delete(&object_key).await {
                    Ok(()) => removed += 1,
                    Err(error) if error.status == 404 => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (ProposalColumns, Value) {
        let checksum = "a".repeat(64);
        let identity = json!({
            "proposal_id": "p1", "proposal_type": "authoring", "tenant_id": "t1",
            "project_id": "project", "doc_id": "project", "base_version": 1,
            "base_checksum": checksum, "head_checksum": checksum,
            "candidate_checksum": checksum, "author": "agent", "message": "",
            "semantic_ops": [{"kind": "add"}], "presentation_ops": [], "interaction_ops": [],
        });
        let columns = ProposalColumns {
            text: ["p1", "authoring", "t1", "project", "project", "agent"]
                .map(|value| Some(value.to_owned()))
                .to_vec(),
            base_version: 1,
            base_checksum: Some(checksum.clone()),
            head_checksum: Some(checksum.clone()),
            proposal_sha256: Some(canonical_sha256(&identity).unwrap()),
        };
        let payload = json!({
            "identity": identity, "candidate": {"semantic": {}}, "candidate_checksum": checksum,
        });
        (columns, payload)
    }

    #[test]
    fn verified_proposals_drop_only_the_candidate() {
        let (columns, payload) = fixture();
        let retained = retained_proposal_payload(&columns, &payload).unwrap();
        assert_eq!(retained["identity"], payload["identity"]);
        assert_eq!(
            retained["candidate_checksum"],
            payload["candidate_checksum"]
        );
        assert!(retained.get("candidate").is_none());
    }

    #[test]
    fn unverifiable_proposals_are_left_untouched() {
        for (pointer, value) in [
            ("/identity/author", json!("other")),
            ("/identity/base_version", json!(true)),
            ("/identity/base_version", json!(1.0)),
            ("/identity/message", json!("tampered")),
            ("/identity/semantic_ops", json!(["add"])),
            ("/identity/head_checksum", json!("A")),
            ("/candidate_checksum", json!("b")),
        ] {
            let (columns, mut payload) = fixture();
            *payload.pointer_mut(pointer).unwrap() = value;
            assert!(
                retained_proposal_payload(&columns, &payload).is_none(),
                "{pointer}"
            );
        }
    }

    #[test]
    fn only_refresh_jobs_retain_their_schedule() {
        let input = json!({"schedule_id": "s1", "secret": "x"});
        let input = input.as_object().unwrap();
        assert_eq!(
            retained_job_input("ENTERPRISE_REFRESH", input),
            json!({"schedule_id": "s1"})
        );
        assert_eq!(retained_job_input("TABLEAU_IMPORT", input), json!({}));
    }

    #[test]
    fn upload_collection_preserves_references_safe_age_and_foreign_tenants() {
        let now = Utc::now();
        let cutoff = upload_gc_cutoff(60.0, now).unwrap();
        assert_eq!(now - cutoff, TimeDelta::hours(24));
        let old = cutoff - TimeDelta::minutes(1);
        let fresh = cutoff + TimeDelta::minutes(1);
        let key = "tenant-a/uploads/project-1/owner/file.twbx";
        let foreign = "tenant-b/uploads/project-1/owner/file.twbx";
        let referenced = BTreeSet::from([key.to_owned()]);
        assert!(!expired_upload("tenant-a", key, old, cutoff, &referenced));
        let empty = BTreeSet::new();
        assert!(!expired_upload("tenant-a", key, fresh, cutoff, &empty));
        assert!(!expired_upload("tenant-a", key, cutoff, cutoff, &empty));
        assert!(!expired_upload("tenant-a", foreign, old, cutoff, &empty));
        assert!(!expired_upload(
            "tenant-a",
            "tenant-a/images/project-1/file",
            old,
            cutoff,
            &empty
        ));
        assert!(!expired_upload(
            "tenant-a",
            "tenant-a/uploads/only-one",
            old,
            cutoff,
            &empty
        ));
        assert!(!expired_upload(
            "tenant-a",
            "tenant-a/uploads/../escape/file.twbx",
            old,
            cutoff,
            &empty
        ));
        assert!(expired_upload("tenant-a", key, old, cutoff, &empty));
        let workspace_key = "tenant-a/uploads/_workspace/tenant-a/owner/file.twbx";
        let csv_key = "tenant-a/uploads/project-1/csv/owner/file.csv";
        assert!(expired_upload(
            "tenant-a",
            workspace_key,
            old,
            cutoff,
            &empty
        ));
        assert!(expired_upload("tenant-a", csv_key, old, cutoff, &empty));
        let referenced_workspace = BTreeSet::from([workspace_key.to_owned()]);
        assert!(!expired_upload(
            "tenant-a",
            workspace_key,
            old,
            cutoff,
            &referenced_workspace
        ));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL"]
    async fn abandoned_uploads_and_finished_links_are_collected_per_tenant() {
        use std::collections::BTreeSet;
        use std::sync::Arc;

        use dataviz_service_core::{
            MemoryObjects, ObjectBackend, Principal, Project, SharedObjects, Tenant, Version,
        };
        use uuid::Uuid;

        use crate::{JobRequest, LifecycleSettings, StoreOptions, sha256_hex};

        let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
        let objects = Arc::new(MemoryObjects::default());
        let shared: SharedObjects = objects.clone();
        let store = PostgresStore::new(
            &dsn,
            StoreOptions {
                lifecycle: LifecycleSettings {
                    enabled: true,
                    ..LifecycleSettings::default()
                },
                image_storage: Some(shared),
                ..StoreOptions::default()
            },
        )
        .await
        .unwrap();
        store.migrate().await.unwrap();

        let seed = async |tag: &str| {
            let tenant = format!("t_{tag}_{}", Uuid::new_v4().simple());
            let project = format!("p_{tag}_{}", Uuid::new_v4().simple());
            let version = format!("v_{tag}_{}", Uuid::new_v4().simple());
            let now = Utc::now();
            store
                .create_tenant(Tenant {
                    id: tenant.clone(),
                    name: tenant.clone(),
                    status: "active".into(),
                    quotas: Map::new(),
                    created_at: now,
                })
                .await
                .unwrap();
            store
                .create_project(Project {
                    id: project.clone(),
                    tenant_id: tenant.clone(),
                    name: project.clone(),
                    description: None,
                    created_at: now,
                })
                .await
                .unwrap();
            store
                .create_version(
                    &tenant,
                    Version {
                        id: version.clone(),
                        project_id: project.clone(),
                        version_number: 1,
                        checksum: "0".repeat(64),
                        is_active: true,
                        created_at: now,
                    },
                    None,
                    None,
                )
                .await
                .unwrap();
            (tenant, project, version)
        };

        let (tenant_a, project_a, version_a) = seed("a").await;
        let (tenant_b, project_b, _) = seed("b").await;
        let person = |tenant: &str| Principal {
            id: "uploader".into(),
            tenant_id: tenant.into(),
            issuer: "https://auth.dataviz.test".into(),
            audiences: BTreeSet::new(),
            scopes: BTreeSet::new(),
            roles: BTreeSet::new(),
            email: None,
            expires_at: Utc::now() + TimeDelta::hours(1),
        };
        let person_a = person(&tenant_a);
        let person_b = person(&tenant_b);

        let key_abandoned = format!("{tenant_a}/uploads/{project_a}/owner/abandoned.twbx");
        let key_job = format!("{tenant_a}/uploads/{project_a}/owner/job.twbx");
        let key_link_recent = format!("{tenant_a}/uploads/{project_a}/owner/link-recent.twbx");
        let key_link_old = format!("{tenant_a}/uploads/{project_a}/owner/link-old.twbx");
        let key_version = format!("{tenant_a}/uploads/{project_a}/owner/version.twbx");
        let key_other_tenant = format!("{tenant_b}/uploads/{project_b}/owner/abandoned.twbx");
        for key in [
            &key_abandoned,
            &key_job,
            &key_link_recent,
            &key_link_old,
            &key_version,
            &key_other_tenant,
        ] {
            objects.put_if_absent(key, b"payload").await.unwrap();
        }

        let mut job_input = Map::new();
        job_input.insert("source_key".into(), json!(key_job));
        store
            .enqueue_job(&JobRequest {
                tenant_id: tenant_a.clone(),
                job_id: "job-1".into(),
                project_id: project_a.clone(),
                version_id: version_a.clone(),
                job_type: "TABLEAU_IMPORT".into(),
                input_payload: job_input,
                idempotency_key: "idem-1".into(),
                max_attempts: 3,
            })
            .await
            .unwrap();

        let tx = store.transaction(&tenant_a).await.unwrap();
        tx.execute(
            "UPDATE versions SET semantic_model='{}'::jsonb, presentation_ir=$1, interaction_ir='{}'::jsonb WHERE tenant_id=$2 AND id=$3",
            &[
                &json!({"metadata": {"source_key": key_version}}),
                &tenant_a,
                &version_a,
            ],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mk_link = async |p: &Principal, proj: &str, tok: &str| {
            let digest = sha256_hex(tok.as_bytes());
            store
                .create_upload_link(p, proj, "Sales.twb", &digest)
                .await
        };
        let in_progress = mk_link(&person_a, &project_a, "in-progress").await.unwrap();
        assert!(
            store
                .claim_upload_link(&tenant_a, &in_progress.id, "c-live", 3600)
                .await
                .unwrap()
        );
        let expired_unused = mk_link(&person_a, &project_a, "expired").await.unwrap();
        let finished_old = mk_link(&person_a, &project_a, "done-old").await.unwrap();
        assert!(
            store
                .claim_upload_link(&tenant_a, &finished_old.id, "c-old", 60)
                .await
                .unwrap()
        );
        assert!(
            store
                .complete_upload_link(&tenant_a, &finished_old.id, "c-old", &key_link_old, 7)
                .await
                .unwrap()
        );
        let finished_recent = mk_link(&person_a, &project_a, "done-recent").await.unwrap();
        assert!(
            store
                .claim_upload_link(&tenant_a, &finished_recent.id, "c-new", 60)
                .await
                .unwrap()
        );
        assert!(
            store
                .complete_upload_link(&tenant_a, &finished_recent.id, "c-new", &key_link_recent, 7)
                .await
                .unwrap()
        );
        let other_expired = mk_link(&person_b, &project_b, "other-exp").await.unwrap();

        let tx = store.transaction(&tenant_a).await.unwrap();
        tx.execute(
            "UPDATE upload_links SET created_at=now() - interval '4 hours', expires_at=now() - interval '3 hours', claimed_until=now() + interval '4 hours' WHERE tenant_id=$1 AND id=$2",
            &[&tenant_a, &in_progress.id],
        )
        .await
        .unwrap();
        tx.execute(
            "UPDATE upload_links SET created_at=now() - interval '4 hours', expires_at=now() - interval '3 hours' WHERE tenant_id=$1 AND id=$2",
            &[&tenant_a, &expired_unused.id],
        )
        .await
        .unwrap();
        tx.execute(
            "UPDATE upload_links SET created_at=now() - interval '4 hours', expires_at=now() - interval '3 hours', used_at=now() - interval '3 hours' WHERE tenant_id=$1 AND id=$2",
            &[&tenant_a, &finished_old.id],
        )
        .await
        .unwrap();
        tx.execute(
            "UPDATE upload_links SET created_at=now() - interval '4 hours', expires_at=now() - interval '3 hours', used_at=now() + interval '2 hours' WHERE tenant_id=$1 AND id=$2",
            &[&tenant_a, &finished_recent.id],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let tx_b = store.transaction(&tenant_b).await.unwrap();
        tx_b.execute(
            "UPDATE upload_links SET created_at=now() - interval '4 hours', expires_at=now() - interval '3 hours' WHERE tenant_id=$1 AND id=$2",
            &[&tenant_b, &other_expired.id],
        )
        .await
        .unwrap();
        tx_b.commit().await.unwrap();

        let future = Utc::now() + TimeDelta::hours(25);
        let held = store.lifecycle_lease(&tenant_a).await.unwrap();
        assert_eq!(
            store
                .collect_abandoned_uploads(&tenant_a, future)
                .await
                .unwrap(),
            0
        );
        assert!(objects.exists(&key_abandoned).await.unwrap());
        store.finish_lease(held, true).await.unwrap();

        let removed = store
            .collect_abandoned_uploads(&tenant_a, future)
            .await
            .unwrap();
        assert_eq!(removed, 4);

        assert!(!objects.exists(&key_abandoned).await.unwrap());
        assert!(!objects.exists(&key_link_old).await.unwrap());
        assert!(objects.exists(&key_job).await.unwrap());
        assert!(objects.exists(&key_link_recent).await.unwrap());
        assert!(objects.exists(&key_version).await.unwrap());
        assert!(objects.exists(&key_other_tenant).await.unwrap());

        let check_link =
            async |p: &Principal, proj: &str, id: &str| store.upload_link(p, proj, id).await;
        assert!(
            check_link(&person_a, &project_a, &in_progress.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            check_link(&person_a, &project_a, &finished_recent.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            check_link(&person_a, &project_a, &expired_unused.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            check_link(&person_a, &project_a, &finished_old.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            check_link(&person_b, &project_b, &other_expired.id)
                .await
                .unwrap()
                .is_some()
        );

        let just_now = Utc::now();
        let key_recent_unreferenced = format!("{tenant_a}/uploads/{project_a}/owner/recent.twbx");
        objects
            .put_if_absent(&key_recent_unreferenced, b"recent")
            .await
            .unwrap();
        assert_eq!(
            store
                .collect_abandoned_uploads(&tenant_a, just_now)
                .await
                .unwrap(),
            0
        );
        assert!(objects.exists(&key_recent_unreferenced).await.unwrap());

        store.close().await;
    }
}
