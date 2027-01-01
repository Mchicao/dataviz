use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::Value;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Row};
use uuid::Uuid;

use crate::authoring_read::StoredIr;
use crate::catalog::{integer, json_column, optional_integer};
use crate::errors::{publication_approval, publication_conflict};
use crate::grants::{ProjectAccess, workspace_lock};
use crate::ir::blocking;
use crate::publication_models::{
    ApprovalRecord, BoundSource, PublicationCandidate, PublicationKind, PublicationRecord,
    PublicationSide, PublicationSnapshot, publication_data_evidence, publication_diff_sha256,
    publication_version_diff_payload,
};
use crate::store::PostgresStore;

fn kind(row: &Row) -> ServiceResult<PublicationKind> {
    PublicationKind::parse(row.try_get("kind")?)
        .ok_or_else(|| ServiceError::internal("unknown stored publication kind"))
}

fn candidate_from_row(row: &Row) -> ServiceResult<PublicationCandidate> {
    Ok(PublicationCandidate {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        organization_id: row.try_get("organization_id")?,
        project_id: row.try_get("project_id")?,
        target_version: integer(row, "target_version")?,
        expected_published_version: optional_integer(row, "expected_published_version")?,
        kind: kind(row)?,
        target_checksum: row.try_get("target_checksum")?,
        diff_sha256: row.try_get("diff_sha256")?,
        requested_by: row.try_get("requested_by")?,
        requested_at: row.try_get("requested_at")?,
    })
}

fn approval_from_row(row: &Row) -> ServiceResult<ApprovalRecord> {
    Ok(ApprovalRecord {
        id: row.try_get("id")?,
        candidate_id: row.try_get("candidate_id")?,
        tenant_id: row.try_get("tenant_id")?,
        organization_id: row.try_get("organization_id")?,
        project_id: row.try_get("project_id")?,
        target_version: integer(row, "target_version")?,
        kind: kind(row)?,
        target_checksum: row.try_get("target_checksum")?,
        diff_sha256: row.try_get("diff_sha256")?,
        approved_by: row.try_get("approved_by")?,
        approved_at: row.try_get("approved_at")?,
    })
}

fn record_from_row(row: &Row) -> ServiceResult<PublicationRecord> {
    Ok(PublicationRecord {
        id: row.try_get("id")?,
        candidate_id: row.try_get("candidate_id")?,
        approval_id: row.try_get("approval_id")?,
        tenant_id: row.try_get("tenant_id")?,
        organization_id: row.try_get("organization_id")?,
        project_id: row.try_get("project_id")?,
        previous_version: optional_integer(row, "previous_version")?,
        target_version: integer(row, "target_version")?,
        kind: kind(row)?,
        target_checksum: row.try_get("target_checksum")?,
        diff_sha256: row.try_get("diff_sha256")?,
        approved_by: row.try_get("approved_by")?,
        approved_at: row.try_get("approved_at")?,
        published_by: row.try_get("published_by")?,
        published_at: row.try_get("published_at")?,
    })
}

fn bound_source(row: &Row) -> ServiceResult<BoundSource> {
    Ok(BoundSource {
        datasource: row.try_get("datasource")?,
        manifest_sha256: row.try_get("manifest_sha256")?,
        dataset_name: row.try_get("dataset_name")?,
        manifest: json_column(row, "manifest")?,
        logical_content_sha256: row.try_get("logical_content_sha256")?,
        total_rows: row.try_get("total_rows")?,
    })
}

async fn publication_version_side(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
    version_number: i64,
    label: &'static str,
) -> ServiceResult<(PublicationSide, String)> {
    let row = client
        .query_opt(
            "SELECT id, checksum, semantic_model, presentation_ir, interaction_ir,
                      dataset_binding_sha256,
                      COALESCE(datasets NOT IN ('{}'::jsonb, 'null'::jsonb), false)
                          AS has_legacy_data
               FROM versions
               WHERE tenant_id=$1 AND project_id=$2 AND version_number=$3::bigint
               FOR SHARE",
            &[&tenant_id, &project_id, &version_number],
        )
        .await?
        .ok_or_else(|| {
            publication_conflict(format!("Authoritative {label} version does not exist."))
        })?;
    let version_id: String = row.try_get("id")?;
    let snapshot = StoredIr::read(&row)?.canonical().await?;
    if row.try_get::<_, &str>("checksum")? != snapshot.checksum {
        return Err(publication_conflict(format!(
            "The durable {label} checksum does not match its canonical three-IR content."
        )));
    }
    let bindings = client
        .query(
            "SELECT b.datasource, b.manifest_sha256, b.dataset_name,
                      s.manifest, s.logical_content_sha256, s.total_rows
               FROM version_dataset_bindings b
               LEFT JOIN dataset_snapshots s
                 ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256
               WHERE b.tenant_id=$1 AND b.version_id=$2
               ORDER BY b.datasource COLLATE \"C\"",
            &[&tenant_id, &version_id],
        )
        .await?;
    let sources = bindings
        .iter()
        .map(bound_source)
        .collect::<ServiceResult<Vec<_>>>()?;
    let data = publication_data_evidence(
        tenant_id,
        row.try_get("dataset_binding_sha256")?,
        row.try_get("has_legacy_data")?,
        sources,
    )?;
    let side = PublicationSide {
        version: version_number,
        ir: snapshot.payload,
        data,
    };
    Ok((side, snapshot.checksum))
}

async fn publication_review(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
    target_version: i64,
    base_version: Option<i64>,
) -> ServiceResult<(String, Value)> {
    let (target, checksum) =
        publication_version_side(client, tenant_id, project_id, target_version, "target").await?;
    let base = match base_version {
        Some(version) => Some(
            publication_version_side(client, tenant_id, project_id, version, "base")
                .await?
                .0,
        ),
        None => None,
    };
    Ok((checksum, publication_version_diff_payload(base, target)))
}

async fn candidate_row(
    client: &Client,
    tenant_id: &str,
    candidate_id: &str,
) -> ServiceResult<Option<Row>> {
    Ok(client
        .query_opt(
            "SELECT * FROM publication_candidates WHERE tenant_id=$1 AND id=$2",
            &[&tenant_id, &candidate_id],
        )
        .await?)
}

async fn approval_row(
    client: &Client,
    tenant_id: &str,
    approval_id: &str,
) -> ServiceResult<Option<Row>> {
    Ok(client
        .query_opt(
            "SELECT * FROM publication_approvals WHERE tenant_id=$1 AND id=$2",
            &[&tenant_id, &approval_id],
        )
        .await?)
}

fn validate_approval(
    approval: &ApprovalRecord,
    candidate: &PublicationCandidate,
) -> ServiceResult<()> {
    if approval.candidate_id != candidate.id {
        return Err(publication_approval(
            "Approval belongs to a different publication candidate.",
        ));
    }
    if approval.target_checksum != candidate.target_checksum
        || approval.diff_sha256 != candidate.diff_sha256
        || approval.target_version != candidate.target_version
        || approval.kind != candidate.kind
    {
        return Err(publication_approval(
            "Approval immutable identity does not match the publication candidate.",
        ));
    }
    Ok(())
}

async fn activation_replay(
    client: &Client,
    tenant_id: &str,
    candidate_id: &str,
    approval_id: &str,
    published_by: &str,
) -> ServiceResult<Option<PublicationRecord>> {
    let replay = client
        .query_opt(
            "SELECT * FROM publication_records WHERE tenant_id=$1 AND approval_id=$2",
            &[&tenant_id, &approval_id],
        )
        .await?;
    let Some(replay) = replay else {
        return Ok(None);
    };
    let record = record_from_row(&replay)?;
    if record.candidate_id != candidate_id || record.published_by != published_by {
        return Err(ServiceError::idempotency_conflict(
            "Publication approval was already consumed by a different activation.",
        ));
    }
    Ok(Some(record))
}

async fn validate_reviewed_content(
    client: &Client,
    tenant_id: &str,
    candidate: &PublicationCandidate,
    current: Option<i64>,
) -> ServiceResult<()> {
    let (target_checksum, diff) = publication_review(
        client,
        tenant_id,
        &candidate.project_id,
        candidate.target_version,
        current,
    )
    .await?;
    if candidate.target_checksum != target_checksum {
        return Err(publication_conflict(
            "The authoritative target version changed after the candidate was reviewed.",
        ));
    }
    let diff_sha256 = blocking(move || publication_diff_sha256(&diff)).await?;
    if diff_sha256 != candidate.diff_sha256 {
        return Err(publication_conflict(
            "The authoritative reviewed diff (three-IR or data evidence) changed after candidate creation; recreate the publication candidate.",
        ));
    }
    if candidate.kind == PublicationKind::Rollback {
        client
            .query_opt(
                "SELECT 1 FROM publication_records
                       WHERE tenant_id=$1 AND project_id=$2 AND target_version=$3::bigint
                       LIMIT 1",
                &[&tenant_id, &candidate.project_id, &candidate.target_version],
            )
            .await?
            .ok_or_else(|| {
                publication_conflict("Rollback target was never published by this authority.")
            })?;
    }
    Ok(())
}

async fn insert_record(
    client: &Client,
    tenant_id: &str,
    candidate: &PublicationCandidate,
    approval: &ApprovalRecord,
    current: Option<i64>,
    published_by: &str,
) -> ServiceResult<PublicationRecord> {
    let row = client
        .query_one(
            "INSERT INTO publication_records(
                           id, candidate_id, approval_id, tenant_id, organization_id,
                           project_id, previous_version, target_version, kind,
                           target_checksum, diff_sha256, approved_by, approved_at,
                           published_by, published_at
                       ) VALUES ($1,$2,$3,$4,$5,$6,$7::bigint,$8::bigint,$9,$10,$11,$12,$13,$14,now())
                       RETURNING *",
            &[
                &Uuid::new_v4().to_string(),
                &candidate.id,
                &approval.id,
                &tenant_id,
                &candidate.organization_id,
                &candidate.project_id,
                &current,
                &candidate.target_version,
                &candidate.kind.as_str(),
                &candidate.target_checksum,
                &candidate.diff_sha256,
                &approval.approved_by,
                &approval.approved_at,
                &published_by,
            ],
        )
        .await
        .map_err(|error| {
            if error.code() == Some(&SqlState::UNIQUE_VIOLATION) {
                ServiceError::idempotency_conflict(
                    "Publication approval has already been consumed.",
                )
            } else {
                error.into()
            }
        })?;
    record_from_row(&row)
}

async fn move_pointer(
    client: &Client,
    record: &PublicationRecord,
    current: Option<i64>,
) -> ServiceResult<()> {
    let moved = client
        .execute(
            "UPDATE projects SET published_version=$1::bigint, published_record_id=$2
                   WHERE tenant_id=$3 AND id=$4
                     AND published_version IS NOT DISTINCT FROM $5::bigint",
            &[
                &record.target_version,
                &record.id,
                &record.tenant_id,
                &record.project_id,
                &current,
            ],
        )
        .await?;
    if moved != 1 {
        return Err(publication_conflict(
            "Project publication pointer changed during activation.",
        ));
    }
    Ok(())
}

async fn existing_approval(
    client: &Client,
    approval: &ApprovalRecord,
) -> ServiceResult<ApprovalRecord> {
    let existing = client
        .query_opt(
            "SELECT a.* FROM publication_approvals a
                       WHERE a.tenant_id=$1 AND a.candidate_id=$2",
            &[&approval.tenant_id, &approval.candidate_id],
        )
        .await?;
    if let Some(existing) = existing {
        return approval_from_row(&existing);
    }
    let candidate = client
        .query_opt(
            "SELECT requested_by FROM publication_candidates WHERE tenant_id=$1 AND id=$2",
            &[&approval.tenant_id, &approval.candidate_id],
        )
        .await?
        .ok_or_else(|| ServiceError::not_found("publication_candidate", &approval.candidate_id))?;
    if candidate.try_get::<_, &str>(0)? == approval.approved_by {
        return Err(publication_approval(
            "The publication requester cannot approve the same candidate.",
        ));
    }
    Err(ServiceError::idempotency_conflict(
        "Publication approval identity conflicts with an existing approval.",
    ))
}

impl PostgresStore {
    pub async fn resolve_publication_snapshot(
        &self,
        tenant_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        target_version: i64,
        base_version: Option<i64>,
    ) -> ServiceResult<PublicationSnapshot> {
        let project_id = project_id.filter(|id| !id.is_empty()).ok_or_else(|| {
            ServiceError::bad_request("publication resource must identify a project")
        })?;
        let transaction = self.transaction(tenant_id).await?;
        let (checksum, diff_payload) = publication_review(
            &transaction,
            tenant_id,
            project_id,
            target_version,
            base_version,
        )
        .await?;
        transaction.commit().await?;
        PublicationSnapshot {
            tenant_id: tenant_id.to_owned(),
            organization_id: organization_id.to_owned(),
            project_id: project_id.to_owned(),
            target_version,
            checksum,
            diff_payload,
        }
        .validated()
    }

    pub async fn save_publication_candidate(
        &self,
        candidate: PublicationCandidate,
    ) -> ServiceResult<PublicationCandidate> {
        let candidate = candidate.validated()?;
        let transaction = self.transaction(&candidate.tenant_id).await?;
        let inserted = transaction
            .query_opt(
                "INSERT INTO publication_candidates(
                           id, tenant_id, organization_id, project_id, target_version,
                           expected_published_version, kind, target_checksum, diff_sha256,
                           requested_by, requested_at
                       ) VALUES ($1,$2,$3,$4,$5::bigint,$6::bigint,$7,$8,$9,$10,$11)
                       ON CONFLICT (tenant_id,id) DO NOTHING
                       RETURNING *",
                &[
                    &candidate.id,
                    &candidate.tenant_id,
                    &candidate.organization_id,
                    &candidate.project_id,
                    &candidate.target_version,
                    &candidate.expected_published_version,
                    &candidate.kind.as_str(),
                    &candidate.target_checksum,
                    &candidate.diff_sha256,
                    &candidate.requested_by,
                    &candidate.requested_at,
                ],
            )
            .await
            .map_err(|error| {
                if error.code() == Some(&SqlState::FOREIGN_KEY_VIOLATION) {
                    publication_conflict(
                        "Publication target does not reference an existing durable project/version.",
                    )
                } else {
                    error.into()
                }
            })?;
        let saved = match inserted {
            Some(row) => candidate_from_row(&row)?,
            None => {
                let row = candidate_row(&transaction, &candidate.tenant_id, &candidate.id)
                    .await?
                    .ok_or_else(|| {
                        ServiceError::internal("PostgreSQL did not return a publication candidate")
                    })?;
                let existing = candidate_from_row(&row)?;
                if !existing.same_identity(&candidate) {
                    return Err(ServiceError::idempotency_conflict(
                        "Publication candidate id already exists with a different immutable identity.",
                    ));
                }
                existing
            }
        };
        transaction.commit().await?;
        Ok(saved)
    }

    pub async fn get_publication_candidate(
        &self,
        tenant_id: &str,
        candidate_id: &str,
    ) -> ServiceResult<PublicationCandidate> {
        let transaction = self.transaction(tenant_id).await?;
        let row = candidate_row(&transaction, tenant_id, candidate_id).await?;
        transaction.commit().await?;
        candidate_from_row(
            &row.ok_or_else(|| ServiceError::not_found("publication_candidate", candidate_id))?,
        )
    }

    pub async fn open_publication_requests(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<(PublicationCandidate, Option<String>)>> {
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(
                "SELECT c.*, a.id AS approval_id
                   FROM publication_candidates c
                   JOIN projects p ON p.tenant_id=c.tenant_id AND p.id=c.project_id
                   LEFT JOIN publication_approvals a
                     ON a.tenant_id=c.tenant_id AND a.candidate_id=c.id
                   WHERE c.tenant_id=$1 AND c.project_id=$2
                     AND c.expected_published_version IS NOT DISTINCT FROM p.published_version
                     AND NOT EXISTS (
                         SELECT 1 FROM publication_records r
                         WHERE r.tenant_id=c.tenant_id AND r.candidate_id=c.id
                     )
                   ORDER BY c.requested_at DESC, c.id
                   LIMIT 100",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        rows.iter()
            .map(|row| Ok((candidate_from_row(row)?, row.try_get("approval_id")?)))
            .collect()
    }

    pub async fn save_publication_approval(
        &self,
        approval: &ApprovalRecord,
    ) -> ServiceResult<ApprovalRecord> {
        let transaction = self.transaction(&approval.tenant_id).await?;
        let inserted = transaction
            .query_opt(
                "INSERT INTO publication_approvals(
                       id, candidate_id, tenant_id, organization_id, project_id,
                       target_version, kind, target_checksum, diff_sha256,
                       approved_by, approved_at
                   )
                   SELECT $1::text, c.id, c.tenant_id, c.organization_id, c.project_id,
                          c.target_version, c.kind, c.target_checksum, c.diff_sha256,
                          $2::text, $3::timestamptz
                   FROM publication_candidates c
                   WHERE c.tenant_id=$4 AND c.id=$5 AND c.requested_by <> $2::text
                   ON CONFLICT DO NOTHING
                   RETURNING *",
                &[
                    &approval.id,
                    &approval.approved_by,
                    &approval.approved_at,
                    &approval.tenant_id,
                    &approval.candidate_id,
                ],
            )
            .await?;
        let saved = match inserted {
            Some(row) => approval_from_row(&row)?,
            None => existing_approval(&transaction, approval).await?,
        };
        transaction.commit().await?;
        Ok(saved)
    }

    pub async fn get_publication_approval(
        &self,
        tenant_id: &str,
        approval_id: &str,
    ) -> ServiceResult<ApprovalRecord> {
        let transaction = self.transaction(tenant_id).await?;
        let row = approval_row(&transaction, tenant_id, approval_id).await?;
        transaction.commit().await?;
        approval_from_row(
            &row.ok_or_else(|| ServiceError::not_found("publication_approval", approval_id))?,
        )
    }

    pub async fn activate_publication(
        &self,
        tenant_id: &str,
        candidate_id: &str,
        approval_id: &str,
        published_by: &str,
    ) -> ServiceResult<PublicationRecord> {
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        let candidate = candidate_row(&transaction, tenant_id, candidate_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("publication_candidate", candidate_id))?;
        let candidate = candidate_from_row(&candidate)?;
        let permission = match candidate.kind {
            PublicationKind::Rollback => Permission::Revert,
            PublicationKind::Publish => Permission::Publish,
        };
        ProjectAccess {
            tenant_id,
            actor_id: published_by,
            project_id: &candidate.project_id,
            organization_id: &candidate.organization_id,
        }
        .require(&transaction, permission.as_str(), &[])
        .await?;
        let approval = approval_row(&transaction, tenant_id, approval_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("publication_approval", approval_id))?;
        let approval = approval_from_row(&approval)?;
        validate_approval(&approval, &candidate)?;
        let project = transaction
            .query_opt(
                "SELECT published_version, published_record_id FROM projects
                   WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant_id, &candidate.project_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Project", &candidate.project_id))?;
        if let Some(record) = activation_replay(
            &transaction,
            tenant_id,
            candidate_id,
            approval_id,
            published_by,
        )
        .await?
        {
            transaction.commit().await?;
            return Ok(record);
        }
        let current = optional_integer(&project, "published_version")?;
        let replaced = transaction
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM publication_records
                   WHERE tenant_id=$1 AND project_id=$2 AND published_at >= $3
                     AND target_version IS DISTINCT FROM $4::bigint)",
                &[
                    &tenant_id,
                    &candidate.project_id,
                    &candidate.requested_at,
                    &candidate.expected_published_version,
                ],
            )
            .await?
            .try_get::<_, bool>(0)?;
        if replaced || current != candidate.expected_published_version {
            return Err(publication_conflict(
                "Publication candidate is stale because the published version changed after review.",
            ));
        }
        validate_reviewed_content(&transaction, tenant_id, &candidate, current).await?;
        let record = insert_record(
            &transaction,
            tenant_id,
            &candidate,
            &approval,
            current,
            published_by,
        )
        .await?;
        move_pointer(&transaction, &record, current).await?;
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn get_published_version(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<i64>> {
        let transaction = self.transaction(tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT published_version FROM projects WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Project", project_id))?;
        optional_integer(&row, "published_version")
    }

    pub async fn get_publication_history(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<PublicationRecord>> {
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(
                "SELECT * FROM publication_records
                   WHERE tenant_id=$1 AND project_id=$2
                   ORDER BY published_at, id",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        rows.iter().map(record_from_row).collect()
    }
}
