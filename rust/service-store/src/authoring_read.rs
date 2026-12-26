use std::sync::Arc;

use chrono::{DateTime, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::Serialize;
use serde_json::Value;
use tokio_postgres::Row;

use crate::catalog::{integer, json_column, optional_integer};
use crate::ir::{IrSnapshot, blocking, canonical_ir_snapshot};
use crate::store::PostgresStore;
use crate::version_cache::weight;

pub const MAX_HISTORY_LIMIT: i64 = 100;

const METADATA_COLUMNS: &str =
    "id, version_number, checksum, parent_version_id, created_by, message, created_at";
const REVISION: &str = "versions.xmin::text || ':' || versions.ctid::text AS revision";
const WAS_PUBLISHED: &str = "EXISTS (SELECT 1 FROM publication_records r
    WHERE r.tenant_id=versions.tenant_id AND r.project_id=versions.project_id
      AND r.target_version=versions.version_number)";
const HEAD_MISMATCH: &str =
    "The durable authoring head checksum does not match its canonical three-IR content.";

#[derive(Debug, Clone, Serialize)]
pub struct HistoryAnchor {
    pub id: String,
    pub version_number: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryContext {
    pub anchor: Option<HistoryAnchor>,
    pub published_version: Option<i64>,
    pub published_version_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionMetadata {
    pub id: String,
    pub version_number: i64,
    pub checksum: String,
    pub parent_version_id: Option<String>,
    pub created_by: Option<String>,
    pub message: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrDocuments {
    pub semantic: Arc<Value>,
    pub presentation: Arc<Value>,
    pub interaction: Arc<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionDetail {
    #[serde(flatten)]
    pub metadata: VersionMetadata,
    #[serde(flatten)]
    pub documents: Option<IrDocuments>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthoringHead {
    pub id: String,
    pub version_number: i64,
    pub checksum: String,
    pub semantic: Arc<Value>,
    pub presentation: Arc<Value>,
    pub interaction: Arc<Value>,
    pub parent_version_id: Option<String>,
    pub created_by: Option<String>,
    pub message: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthoringState {
    pub project_id: String,
    pub published_version: Option<i64>,
    pub head: AuthoringHead,
    pub history: Vec<VersionDetail>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistorySummaries {
    pub project_id: String,
    pub published_version: Option<i64>,
    pub history: Vec<VersionMetadata>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthoringStateSummary {
    pub project_id: String,
    pub published_version: Option<i64>,
    pub history: Vec<VersionMetadata>,
    pub head: AuthoringHead,
}

pub(crate) struct StoredIr {
    pub semantic: Option<Value>,
    pub presentation: Option<Value>,
    pub interaction: Option<Value>,
}

impl StoredIr {
    pub fn read(row: &Row) -> ServiceResult<Self> {
        Ok(Self {
            semantic: json_column(row, "semantic_model")?,
            presentation: json_column(row, "presentation_ir")?,
            interaction: json_column(row, "interaction_ir")?,
        })
    }

    pub fn is_complete(&self) -> bool {
        [&self.semantic, &self.presentation, &self.interaction]
            .into_iter()
            .all(|document| document.is_some())
    }

    pub fn snapshot(&self) -> ServiceResult<IrSnapshot> {
        canonical_ir_snapshot(
            self.semantic.as_ref(),
            self.presentation.as_ref(),
            self.interaction.as_ref(),
        )
    }

    pub async fn canonical(self) -> ServiceResult<IrSnapshot> {
        blocking(move || self.snapshot()).await
    }
}

impl IrDocuments {
    fn new(snapshot: IrSnapshot) -> Self {
        Self {
            semantic: Arc::new(snapshot.ir.semantic.to_value()),
            presentation: Arc::new(snapshot.ir.presentation),
            interaction: Arc::new(snapshot.ir.interaction),
        }
    }

    fn weight(&self) -> usize {
        weight(&self.semantic) + weight(&self.presentation) + weight(&self.interaction)
    }
}

impl AuthoringHead {
    fn new(metadata: VersionMetadata, documents: IrDocuments) -> Self {
        Self {
            id: metadata.id,
            version_number: metadata.version_number,
            checksum: metadata.checksum,
            semantic: documents.semantic,
            presentation: documents.presentation,
            interaction: documents.interaction,
            parent_version_id: metadata.parent_version_id,
            created_by: metadata.created_by,
            message: metadata.message,
            created_at: metadata.created_at,
        }
    }
}

fn metadata(row: &Row) -> ServiceResult<VersionMetadata> {
    Ok(VersionMetadata {
        id: row.try_get("id")?,
        version_number: integer(row, "version_number")?,
        checksum: row.try_get("checksum")?,
        parent_version_id: row.try_get("parent_version_id")?,
        created_by: row.try_get("created_by")?,
        message: row.try_get("message")?,
        created_at: row.try_get("created_at")?,
    })
}

struct ProjectRows {
    published_version: Option<i64>,
    pointer_resolves: bool,
    head: Option<(VersionMetadata, String)>,
    history: Vec<VersionMetadata>,
}

fn publication_invalid() -> ServiceError {
    authoring_read_error(
        "The publication pointer is not available.",
        "AUTHORING_PUBLICATION_INVALID",
    )
}

fn authoring_read_error(message: &str, code: &str) -> ServiceError {
    ServiceError::new(message, 409, code)
}

fn authoring_state(
    project_id: String,
    published_version: Option<i64>,
    rows: Vec<(VersionMetadata, StoredIr)>,
) -> ServiceResult<AuthoringState> {
    let Some((head, stored)) = rows.last() else {
        return Err(ServiceError::not_found("Project version", &project_id));
    };
    let snapshot = stored.snapshot()?;
    if head.checksum != snapshot.checksum {
        return Err(ServiceError::idempotency_conflict(HEAD_MISMATCH));
    }
    let documents = IrDocuments::new(snapshot);
    let head = AuthoringHead::new(head.clone(), documents.clone());
    let last = rows.len() - 1;
    let mut history = Vec::with_capacity(rows.len());
    for (index, (metadata, stored)) in rows.into_iter().enumerate() {
        let documents = if !stored.is_complete() {
            None
        } else if index == last {
            Some(documents.clone())
        } else {
            Some(IrDocuments::new(stored.snapshot()?))
        };
        history.push(VersionDetail {
            metadata,
            documents,
        });
    }
    Ok(AuthoringState {
        project_id,
        published_version,
        head,
        history,
    })
}

impl PostgresStore {
    pub async fn get_authoring_history_context(
        &self,
        tenant_id: &str,
        project_id: &str,
        anchor: Option<&HistoryAnchor>,
        published_only: bool,
    ) -> ServiceResult<HistoryContext> {
        let statement = format!(
            "SELECT p.published_version, anchor.id AS anchor_id, anchor.version_number AS anchor_number,
                    (SELECT v.id FROM versions v WHERE v.tenant_id=$1 AND v.project_id=$2
                       AND v.version_number=p.published_version) AS published_version_id
             FROM projects p LEFT JOIN LATERAL (
                 SELECT id, version_number FROM versions WHERE tenant_id=$1 AND project_id=$2
                   AND ($3::text IS NULL OR (id=$3 AND version_number=$4::bigint))
                   AND (NOT $5::boolean OR {WAS_PUBLISHED})
                 ORDER BY version_number DESC LIMIT 1) anchor ON true
             WHERE p.tenant_id=$1 AND p.id=$2"
        );
        let row = self
            .database
            .tenant_row(
                tenant_id,
                &statement,
                &[
                    &tenant_id,
                    &project_id,
                    &anchor.map(|anchor| anchor.id.as_str()),
                    &anchor.map(|anchor| anchor.version_number),
                    &published_only,
                ],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Project", project_id))?;
        let found = match row.try_get::<_, Option<String>>("anchor_id")? {
            Some(id) => Some(HistoryAnchor {
                id,
                version_number: integer(&row, "anchor_number")?,
            }),
            None if anchor.is_some() => {
                return Err(authoring_read_error(
                    "The history anchor is no longer available; restart the traversal.",
                    "AUTHORING_HISTORY_RESTART_REQUIRED",
                ));
            }
            None => None,
        };
        let published_version = optional_integer(&row, "published_version")?;
        let published_version_id: Option<String> = row.try_get("published_version_id")?;
        if published_version.is_some() && published_version_id.is_none() {
            return Err(publication_invalid());
        }
        Ok(HistoryContext {
            anchor: found,
            published_version,
            published_version_id,
        })
    }

    pub async fn list_authoring_version_metadata(
        &self,
        tenant_id: &str,
        project_id: &str,
        anchor_number: i64,
        before_number: Option<i64>,
        limit: i64,
        published_only: bool,
    ) -> ServiceResult<Vec<VersionMetadata>> {
        if !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
            return Err(ServiceError::bad_request(
                "limit must be an integer between 1 and 100",
            ));
        }
        let statement = format!(
            "SELECT {METADATA_COLUMNS}
                FROM versions WHERE tenant_id=$1 AND project_id=$2 AND version_number<=$3::bigint
                AND ($4::bigint IS NULL OR version_number<$4::bigint)
                AND (NOT $6::boolean OR {WAS_PUBLISHED})
                ORDER BY version_number DESC LIMIT $5::bigint"
        );
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                &statement,
                &[
                    &tenant_id,
                    &project_id,
                    &anchor_number,
                    &before_number,
                    &(limit + 1),
                    &published_only,
                ],
            )
            .await?;
        rows.iter().map(metadata).collect()
    }

    pub async fn get_authoring_version_detail(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionDetail> {
        let statement = format!(
            "SELECT {METADATA_COLUMNS}, {REVISION} FROM versions
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3"
        );
        let row = self
            .database
            .tenant_row(
                tenant_id,
                &statement,
                &[&tenant_id, &project_id, &version_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        let (metadata, documents) = self
            .verified_documents(
                tenant_id,
                project_id,
                (metadata(&row)?, row.try_get("revision")?),
                "The requested version checksum does not match its canonical snapshot.",
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        Ok(VersionDetail {
            metadata,
            documents: Some(documents),
        })
    }

    async fn verified_documents(
        &self,
        tenant_id: &str,
        project_id: &str,
        (found, revision): (VersionMetadata, String),
        mismatch: &str,
    ) -> ServiceResult<Option<(VersionMetadata, IrDocuments)>> {
        if let Some(documents) = self.documents.get(tenant_id, &found.id, None, &revision) {
            return Ok(Some((found, (*documents).clone())));
        }
        let statement = format!(
            "SELECT {METADATA_COLUMNS}, {REVISION}, semantic_model, presentation_ir, interaction_ir
                FROM versions WHERE tenant_id=$1 AND project_id=$2 AND id=$3"
        );
        let row = self
            .database
            .tenant_row(tenant_id, &statement, &[&tenant_id, &project_id, &found.id])
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let found = metadata(&row)?;
        let revision: String = row.try_get("revision")?;
        let stored = StoredIr::read(&row)?;
        let expected = found.checksum.clone();
        let mismatch = mismatch.to_owned();
        let (documents, weight) = blocking(move || {
            let snapshot = stored.snapshot()?;
            if expected != snapshot.checksum {
                return Err(ServiceError::idempotency_conflict(mismatch));
            }
            let documents = IrDocuments::new(snapshot);
            let weight = documents.weight();
            Ok((documents, weight))
        })
        .await?;
        self.documents.put(
            tenant_id,
            &found.id,
            None,
            &revision,
            weight,
            Arc::new(documents.clone()),
        );
        Ok(Some((found, documents)))
    }

    async fn project_rows(
        &self,
        tenant_id: &str,
        project_id: &str,
        published_only: bool,
        history_limit: i64,
    ) -> ServiceResult<ProjectRows> {
        let statement = format!(
            "SELECT p.published_version, v.*,
                    p.published_version IS NULL OR EXISTS (SELECT 1 FROM versions t
                        WHERE t.tenant_id=$1 AND t.project_id=$2
                          AND t.version_number=p.published_version) AS pointer_resolves
             FROM projects p LEFT JOIN LATERAL (
                 (SELECT {METADATA_COLUMNS}, {REVISION}, true AS is_head FROM versions
                    WHERE tenant_id=$1 AND project_id=$2
                      AND (NOT $3::boolean OR version_number=p.published_version)
                    ORDER BY version_number DESC LIMIT 1)
                 UNION ALL
                 (SELECT {METADATA_COLUMNS}, {REVISION}, false AS is_head FROM versions
                    WHERE tenant_id=$1 AND project_id=$2 AND (NOT $3::boolean OR {WAS_PUBLISHED})
                    ORDER BY version_number DESC LIMIT $4::bigint)
             ) v ON true
             WHERE p.tenant_id=$1 AND p.id=$2
             ORDER BY v.is_head DESC, v.version_number"
        );
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                &statement,
                &[&tenant_id, &project_id, &published_only, &history_limit],
            )
            .await?;
        let first = rows
            .first()
            .ok_or_else(|| ServiceError::not_found("Project", project_id))?;
        let mut found = ProjectRows {
            published_version: optional_integer(first, "published_version")?,
            pointer_resolves: first.try_get("pointer_resolves")?,
            head: None,
            history: Vec::with_capacity(rows.len()),
        };
        for row in &rows {
            match row.try_get::<_, Option<bool>>("is_head")? {
                Some(true) => found.head = Some((metadata(row)?, row.try_get("revision")?)),
                Some(false) => found.history.push(metadata(row)?),
                None => {}
            }
        }
        Ok(found)
    }

    async fn verified_head(
        &self,
        tenant_id: &str,
        project_id: &str,
        head: Option<(VersionMetadata, String)>,
    ) -> ServiceResult<AuthoringHead> {
        let missing = || ServiceError::not_found("Project version", project_id);
        let (metadata, documents) = self
            .verified_documents(
                tenant_id,
                project_id,
                head.ok_or_else(missing)?,
                HEAD_MISMATCH,
            )
            .await?
            .ok_or_else(missing)?;
        Ok(AuthoringHead::new(metadata, documents))
    }

    pub async fn get_authoring_head(
        &self,
        tenant_id: &str,
        project_id: &str,
        published_only: bool,
    ) -> ServiceResult<AuthoringHead> {
        let found = self
            .project_rows(tenant_id, project_id, published_only, 0)
            .await?;
        self.verified_head(tenant_id, project_id, found.head).await
    }

    pub async fn get_authoring_state(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<AuthoringState> {
        let transaction = self.transaction(tenant_id).await?;
        let project = transaction
            .query_opt(
                "SELECT published_version FROM projects WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &project_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Project", project_id))?;
        let statement = format!(
            "SELECT {METADATA_COLUMNS}, semantic_model, presentation_ir, interaction_ir
                   FROM versions
                   WHERE tenant_id=$1 AND project_id=$2
                   ORDER BY version_number"
        );
        let rows = transaction
            .query(statement.as_str(), &[&tenant_id, &project_id])
            .await?;
        transaction.commit().await?;
        let published_version = optional_integer(&project, "published_version")?;
        let rows = rows
            .iter()
            .map(|row| Ok((metadata(row)?, StoredIr::read(row)?)))
            .collect::<ServiceResult<Vec<_>>>()?;
        let project_id = project_id.to_owned();
        blocking(move || authoring_state(project_id, published_version, rows)).await
    }

    pub async fn get_authoring_history_summaries(
        &self,
        tenant_id: &str,
        project_id: &str,
        anchor: Option<&HistoryAnchor>,
        published_only: bool,
    ) -> ServiceResult<HistorySummaries> {
        let context = self
            .get_authoring_history_context(tenant_id, project_id, anchor, published_only)
            .await?;
        let anchor = context
            .anchor
            .ok_or_else(|| ServiceError::not_found("Project version", project_id))?;
        let mut history = self
            .list_authoring_version_metadata(
                tenant_id,
                project_id,
                anchor.version_number,
                None,
                MAX_HISTORY_LIMIT,
                published_only,
            )
            .await?;
        history.truncate(MAX_HISTORY_LIMIT as usize);
        history.reverse();
        Ok(HistorySummaries {
            project_id: project_id.to_owned(),
            published_version: context.published_version,
            history,
        })
    }

    pub async fn get_authoring_state_summary(
        &self,
        tenant_id: &str,
        project_id: &str,
        published_only: bool,
    ) -> ServiceResult<AuthoringStateSummary> {
        let found = self
            .project_rows(tenant_id, project_id, published_only, MAX_HISTORY_LIMIT)
            .await?;
        let head = self
            .verified_head(tenant_id, project_id, found.head)
            .await?;
        if !found.pointer_resolves {
            return Err(publication_invalid());
        }
        if found.history.is_empty() {
            return Err(ServiceError::not_found("Project version", project_id));
        }
        Ok(AuthoringStateSummary {
            project_id: project_id.to_owned(),
            published_version: found.published_version,
            history: found.history,
            head,
        })
    }
}
