use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_pycompat::casefold;
use dataviz_service_core::{Database, Job, ServiceError, ServiceResult, TenantTransaction};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::common::ConnectorCredentialsPort;
use crate::knowledge::documents::{
    DocumentRepository, EnterpriseDocument, MAX_DOCUMENT_RESULTS, check_private_write,
};
use crate::knowledge::rag::{CandidateRow, MAX_CANDIDATES};

pub const CONNECTOR_BINDING_STALE: &str = "CONNECTOR_BINDING_STALE";

pub fn lease_lost_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 409, "LEASE_LOST")
}

pub fn refresh_schedule_changed_error() -> ServiceError {
    ServiceError::new(
        "Refresh deshabilitado o modificado",
        409,
        "REFRESH_SCHEDULE_CHANGED",
    )
}

pub struct RefreshJobCompletion<'a> {
    pub job: &'a Job,
    pub lease_token: &'a str,
    pub source_id: &'a str,
    pub documents: &'a [EnterpriseDocument],
    pub result: &'a Map<String, Value>,
    pub schedule_id: &'a str,
    pub generation: &'a str,
    pub binding_generation: Option<i64>,
}

#[derive(Clone)]
pub struct PostgresDocumentRepository {
    db: Database,
    credentials: Option<Arc<dyn ConnectorCredentialsPort>>,
}

impl PostgresDocumentRepository {
    pub fn new(db: Database, credentials: Option<Arc<dyn ConnectorCredentialsPort>>) -> Self {
        Self { db, credentials }
    }

    async fn generation(
        tx: &TenantTransaction,
        tenant: &str,
        project: &str,
        source: &str,
    ) -> ServiceResult<i64> {
        let row = tx
            .query_opt(
                "SELECT COALESCE(b.generation,1) AS generation FROM enterprise_source_bindings b
             FULL JOIN connector_credentials c USING (tenant_id,project_id,source_id)
             WHERE tenant_id=$1 AND project_id=$2 AND source_id=$3",
                &[&tenant, &project, &source],
            )
            .await?;
        Ok(row
            .map(|r| r.try_get("generation"))
            .transpose()?
            .unwrap_or(0))
    }

    async fn check_generation(
        tx: &TenantTransaction,
        tenant: &str,
        project: &str,
        source: &str,
        expected: i64,
    ) -> ServiceResult<()> {
        if Self::generation(tx, tenant, project, source).await? != expected {
            return Err(ServiceError::new(
                "Connector binding changed.",
                409,
                CONNECTOR_BINDING_STALE,
            ));
        }
        Ok(())
    }

    async fn enforce_binding_commit(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
        expected_binding_generation: Option<i64>,
    ) -> ServiceResult<()> {
        let readers: Vec<Vec<String>> = documents.iter().map(|d| d.readers.clone()).collect();
        if let Some(expected_gen) = expected_binding_generation {
            let Some(credentials) = &self.credentials else {
                return Err(ServiceError::new(
                    "Connector credential binding generation is stale or revoked.",
                    409,
                    CONNECTOR_BINDING_STALE,
                ));
            };
            return credentials
                .validate_commit(tenant_id, project_id, source_id, expected_gen, &readers)
                .await;
        }
        Ok(())
    }

    async fn source_allows_reader(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        principal_id: &str,
    ) -> ServiceResult<bool> {
        let Some(credentials) = &self.credentials else {
            return Ok(true);
        };
        if credentials
            .binding_generation(tenant_id, project_id, source_id)
            .await?
            == 0
        {
            return Ok(true);
        }
        let allowed = credentials
            .allowed_principals(tenant_id, project_id, source_id)
            .await?;
        Ok(allowed.is_some_and(|list| list.iter().any(|p| p == principal_id)))
    }

    fn decode_document_row(row: &Row) -> ServiceResult<EnterpriseDocument> {
        let Json(payload): Json<Value> = row.get("payload");
        let readers: Vec<String> = row.get("readers");
        let mut obj = payload
            .as_object()
            .cloned()
            .ok_or_else(|| ServiceError::internal("enterprise_documents payload not object"))?;
        obj.insert("readers".to_owned(), json!(readers));
        serde_json::from_value(Value::Object(obj))
            .map_err(|_| ServiceError::internal("enterprise_documents payload invalid"))
    }

    async fn write_source_in_tx(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<()> {
        tx.execute(
            "DELETE FROM enterprise_documents WHERE tenant_id=$1::text AND project_id=$2::text AND source_id=$3::text",
            &[&tenant_id, &project_id, &source_id],
        )
        .await?;
        for item in documents {
            item.validate()?;
            let checksum = item.content_checksum()?;
            let payload = serde_json::to_value(item).map_err(ServiceError::internal)?;
            let search_text = casefold(&format!("{}\n{}", item.title, item.text));
            tx.execute(
                "INSERT INTO enterprise_documents \
                 (tenant_id,project_id,source_id,document_id,payload,readers,search_text,expires_at) \
                 VALUES ($1::text,$2::text,$3::text,$4::text,$5::jsonb,$6::text[],$7::text,$8::timestamptz)",
                &[
                    &tenant_id,
                    &project_id,
                    &source_id,
                    &item.id,
                    &Json(payload),
                    &item.readers,
                    &search_text,
                    &item.expires_at,
                ],
            )
            .await?;
            for chunk in item.chunks()? {
                let ordinal = chunk.ordinal as i32;
                let start_char = chunk.start_char as i32;
                let end_char = chunk.end_char as i32;
                let token_count = chunk.token_count as i32;
                tx.execute(
                    "INSERT INTO enterprise_document_chunks \
                     (tenant_id,project_id,source_id,document_id,ordinal,chunk_id,start_char,end_char,\
                      heading,body,document_checksum,content_checksum,token_count,search_vector) \
                     VALUES ($1::text,$2::text,$3::text,$4::text,$5::int,$6::text,$7::int,$8::int,\
                      $9::text,$10::text,$11::text,$12::text,$13::int,array_to_tsvector($14::text[]))",
                    &[
                        &tenant_id,
                        &project_id,
                        &source_id,
                        &item.id,
                        &ordinal,
                        &chunk.chunk_id,
                        &start_char,
                        &end_char,
                        &chunk.heading,
                        &chunk.body,
                        &checksum,
                        &chunk.content_checksum,
                        &token_count,
                        &chunk.lexemes,
                    ],
                )
                .await?;
            }
        }
        Ok(())
    }

    fn validate_snapshot_documents(
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<()> {
        let mut seen = BTreeSet::new();
        for item in documents {
            if item.source_id != source_id {
                return Err(ServiceError::bad_request(
                    "Documento ajeno al origen de sincronización",
                ));
            }
            if !seen.insert(item.id.as_str()) {
                return Err(ServiceError::bad_request(
                    "IDs duplicados en snapshot de origen",
                ));
            }
        }
        Ok(())
    }

    pub async fn replace_source_with_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
        expected_binding_generation: Option<i64>,
    ) -> ServiceResult<()> {
        Self::validate_snapshot_documents(source_id, documents)?;
        self.enforce_binding_commit(
            tenant_id,
            project_id,
            source_id,
            documents,
            expected_binding_generation,
        )
        .await?;
        let tx = self.db.transaction(tenant_id).await?;
        let project = tx
            .query_opt(
                "SELECT id FROM projects WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&tenant_id, &project_id],
            )
            .await?;
        if project.is_none() {
            return Err(ServiceError::bad_request(
                "Proyecto de conocimiento inexistente",
            ));
        }
        Self::check_generation(
            &tx,
            tenant_id,
            project_id,
            source_id,
            expected_binding_generation.unwrap_or(0),
        )
        .await?;
        Self::write_source_in_tx(&tx, tenant_id, project_id, source_id, documents).await?;
        tx.commit().await
    }

    async fn authorized_candidate_page(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        tsquery: &str,
        query: &crate::knowledge::documents::CandidateQuery<'_>,
    ) -> ServiceResult<Vec<CandidateRow>> {
        let as_of = query.as_of;
        let source_ids = query.source_ids;
        let kinds = query.kinds;
        let mut disallowed: BTreeSet<String> = match &self.credentials {
            Some(creds) => creds
                .disallowed_sources_for_reader(tenant_id, project_id, principal_id)
                .await?
                .into_iter()
                .collect(),
            None => BTreeSet::new(),
        };
        let limit = (MAX_CANDIDATES + 1) as i64;
        let has_sources = source_ids.is_some();
        let source_filter: Vec<String> = source_ids.unwrap_or(&[]).to_vec();
        let has_kinds = kinds.is_some();
        let kind_filter: Vec<String> = kinds.unwrap_or(&[]).to_vec();
        loop {
            let blocked: Vec<String> = disallowed.iter().cloned().collect();
            let tx = self.db.transaction(tenant_id).await?;
            let rows = tx
                .query(
                    "SELECT c.source_id,c.document_id,c.ordinal,c.chunk_id,c.start_char,c.heading,\
                            c.body,c.document_checksum,c.content_checksum AS chunk_checksum,\
                            d.payload->>'title' AS title \
                     FROM enterprise_documents d JOIN enterprise_document_chunks c \
                     USING (tenant_id,project_id,source_id,document_id) \
                     WHERE d.tenant_id=$1::text AND d.project_id=$2::text AND $3::text=ANY(d.readers) \
                       AND (d.expires_at IS NULL OR d.expires_at>$4::timestamptz) \
                       AND NOT (d.source_id=ANY($5::text[])) \
                       AND c.search_vector @@ $6::text::tsquery \
                       AND (NOT $7::boolean OR d.source_id=ANY($8::text[])) \
                       AND (NOT $9::boolean OR d.payload->>'kind'=ANY($10::text[])) \
                     ORDER BY c.source_id COLLATE \"C\",c.document_id COLLATE \"C\",c.ordinal,c.chunk_id COLLATE \"C\" \
                     LIMIT $11::bigint",
                    &[
                        &tenant_id,
                        &project_id,
                        &principal_id,
                        &as_of,
                        &blocked,
                        &tsquery,
                        &has_sources,
                        &source_filter,
                        &has_kinds,
                        &kind_filter,
                        &limit,
                    ],
                )
                .await?;
            let legacy = tx.query(
                "SELECT d.payload,d.readers,d.source_id,d.document_id FROM enterprise_documents d
                 WHERE d.tenant_id=$1 AND d.project_id=$2 AND $3=ANY(d.readers)
                   AND (d.expires_at IS NULL OR d.expires_at>$4)
                   AND NOT (d.source_id=ANY($5::text[]))
                   AND (NOT $7::boolean OR d.source_id=ANY($8::text[]))
                   AND (NOT $9::boolean OR d.payload->>'kind'=ANY($10::text[]))
                   AND NOT EXISTS (SELECT 1 FROM enterprise_document_chunks c WHERE
                       (c.tenant_id,c.project_id,c.source_id,c.document_id)=(d.tenant_id,d.project_id,d.source_id,d.document_id))
                 ORDER BY EXISTS (SELECT 1 FROM unnest($6::text[]) term WHERE strpos(d.search_text,term)>0) DESC,
                          d.source_id COLLATE \"C\",d.document_id COLLATE \"C\" LIMIT 32",
                &[&tenant_id,&project_id,&principal_id,&as_of,&blocked,&query.terms,&has_sources,&source_filter,&has_kinds,&kind_filter],
            ).await?;
            tx.commit().await?;
            let mut sources = BTreeSet::new();
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let source_id: String = row.get("source_id");
                sources.insert(source_id.clone());
                let ordinal: i32 = row.get("ordinal");
                let start_char: i32 = row.get("start_char");
                out.push(CandidateRow {
                    source_id,
                    document_id: row.get("document_id"),
                    ordinal: ordinal.max(0) as usize,
                    chunk_id: row.get("chunk_id"),
                    start_char: start_char.max(0) as usize,
                    title: row.get::<_, Option<String>>("title").unwrap_or_default(),
                    heading: row.get("heading"),
                    body: row.get("body"),
                    document_checksum: row.get("document_checksum"),
                    chunk_checksum: row.get("chunk_checksum"),
                });
            }
            for row in legacy {
                let doc = Self::decode_document_row(&row)?;
                if doc.source_id != row.try_get::<_, String>("source_id")?
                    || doc.id != row.try_get::<_, String>("document_id")?
                {
                    continue;
                }
                sources.insert(doc.source_id.clone());
                query.append_matches(&doc, &doc.content_checksum()?, &doc.chunks()?, &mut out);
            }
            let mut denied = Vec::new();
            for source in sources {
                if !self
                    .source_allows_reader(tenant_id, project_id, &source, principal_id)
                    .await?
                {
                    denied.push(source);
                }
            }
            if denied.is_empty() {
                out.sort_by(|a, b| {
                    (&a.source_id, &a.document_id, a.ordinal, &a.chunk_id).cmp(&(
                        &b.source_id,
                        &b.document_id,
                        b.ordinal,
                        &b.chunk_id,
                    ))
                });
                out.truncate(MAX_CANDIDATES + 1);
                return Ok(out);
            }
            disallowed.extend(denied);
        }
    }

    pub async fn purge_expired(&self, tenant_id: &str, as_of: DateTime<Utc>) -> ServiceResult<u64> {
        let tx = self.db.transaction(tenant_id).await?;
        let deleted = tx
            .execute(
                "DELETE FROM enterprise_documents WHERE tenant_id=$1::text AND expires_at<=$2::timestamptz",
                &[&tenant_id, &as_of],
            )
            .await?;
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn complete_refresh_job(
        &self,
        completion: &RefreshJobCompletion<'_>,
    ) -> ServiceResult<bool> {
        let job = completion.job;
        let source_id = completion.source_id;
        let documents = completion.documents;
        let schedule_id = completion.schedule_id;
        Self::validate_snapshot_documents(source_id, documents)?;
        let tx = self.db.transaction(&job.tenant_id).await?;
        let job_row = tx
            .query_opt(
                "SELECT id,created_at FROM jobs WHERE tenant_id=$1::text AND id=$2::text \
                 AND status='RUNNING' AND lease_token=$3::text \
                 AND lease_expires_at>clock_timestamp() FOR UPDATE",
                &[&job.tenant_id, &job.id, &completion.lease_token],
            )
            .await?;
        let Some(job_row) = job_row else {
            return Ok(false);
        };
        let created_at: DateTime<Utc> = job_row.get("created_at");
        let schedule_row = tx
            .query_opt(
                "SELECT id FROM enterprise_refresh_schedules WHERE tenant_id=$1::text AND id=$2::text \
                 AND generation=$3::text AND enabled AND project_id=$4::text \
                 AND version_id=$5::text AND source_id=$6::text FOR SHARE",
                &[
                    &job.tenant_id,
                    &schedule_id,
                    &completion.generation,
                    &job.project_id,
                    &job.version_id,
                    &source_id,
                ],
            )
            .await?;
        if schedule_row.is_none() {
            return Err(refresh_schedule_changed_error());
        }
        let project_row = tx
            .query_opt(
                "SELECT id FROM projects WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&job.tenant_id, &job.project_id],
            )
            .await?;
        if project_row.is_none() {
            return Ok(false);
        }
        let superseded = tx
            .query_opt(
                "SELECT id FROM jobs WHERE tenant_id=$1::text AND project_id=$2::text \
                 AND job_type='ENTERPRISE_REFRESH' AND status='COMPLETED' \
                 AND input->>'schedule_id'=$3::text AND created_at>$4::timestamptz LIMIT 1",
                &[&job.tenant_id, &job.project_id, &schedule_id, &created_at],
            )
            .await?
            .is_some();
        if !superseded {
            Self::check_generation(
                &tx,
                &job.tenant_id,
                &job.project_id,
                source_id,
                completion.binding_generation.unwrap_or(0),
            )
            .await?;
            self.enforce_binding_commit(
                &job.tenant_id,
                &job.project_id,
                source_id,
                documents,
                completion.binding_generation,
            )
            .await?;
            Self::write_source_in_tx(&tx, &job.tenant_id, &job.project_id, source_id, documents)
                .await?;
        }
        let mut outcome = completion.result.clone();
        outcome.insert("superseded".to_owned(), json!(superseded));
        let updated = tx
            .execute(
                "UPDATE jobs SET status='COMPLETED',result=$1::jsonb,completed_at=clock_timestamp(),\
                 lease_token=NULL,lease_expires_at=NULL WHERE tenant_id=$2::text AND id=$3::text \
                 AND lease_expires_at>clock_timestamp()",
                &[&Json(Value::Object(outcome)), &job.tenant_id, &job.id],
            )
            .await?;
        if updated != 1 {
            return Err(lease_lost_error(
                "Lease expirado durante la escritura: índice anterior conservado",
            ));
        }
        tx.commit().await?;
        Ok(true)
    }
}

#[async_trait]
impl DocumentRepository for PostgresDocumentRepository {
    async fn write_private(
        &self,
        tenant_id: &str,
        project_id: &str,
        document: &EnterpriseDocument,
        expected: Option<&str>,
    ) -> ServiceResult<()> {
        let source = &document.source_id;
        let tx = self.db.transaction(tenant_id).await?;
        let project = tx
            .query_opt(
                "SELECT id FROM projects WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&tenant_id, &project_id],
            )
            .await?;
        if project.is_none() {
            return Err(ServiceError::bad_request("Unknown project."));
        }
        if let Some(credentials) = &self.credentials
            && credentials
                .binding_generation(tenant_id, project_id, source)
                .await?
                != 0
        {
            return Err(ServiceError::bad_request("Reserved document source."));
        }
        let rows = tx
            .query(
                "SELECT payload,readers FROM enterprise_documents \
                 WHERE tenant_id=$1::text AND project_id=$2::text AND source_id=$3::text \
                 LIMIT 2 FOR UPDATE",
                &[&tenant_id, &project_id, source],
            )
            .await?;
        let mut existing = Vec::with_capacity(rows.len());
        for row in &rows {
            existing.push(Self::decode_document_row(row)?);
        }
        check_private_write(&existing, document, expected)?;
        Self::write_source_in_tx(
            &tx,
            tenant_id,
            project_id,
            source,
            std::slice::from_ref(document),
        )
        .await?;
        tx.commit().await
    }

    async fn candidates(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        query: &crate::knowledge::documents::CandidateQuery<'_>,
    ) -> ServiceResult<Vec<CandidateRow>> {
        let operator = if query.require_all { " & " } else { " | " };
        let clean_id = query
            .identifier
            .strip_prefix('@')
            .unwrap_or(query.identifier);
        if query.terms.is_empty()
            || !query
                .terms
                .iter()
                .all(|t| !t.is_empty() && t.chars().all(dataviz_pycompat::is_alnum))
            || clean_id.is_empty()
            || !clean_id.chars().all(dataviz_pycompat::is_alnum)
        {
            return Err(ServiceError::bad_request("Invalid search terms."));
        }
        let expression = query
            .terms
            .iter()
            .map(|t| format!("'{t}'"))
            .collect::<Vec<_>>()
            .join(operator);
        let tsquery = format!("({expression}) | '{}'", query.identifier);
        self.authorized_candidate_page(tenant_id, project_id, principal_id, &tsquery, query)
            .await
    }

    async fn replace_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<()> {
        self.replace_source_with_generation(tenant_id, project_id, source_id, documents, None)
            .await
    }

    async fn revoke_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()> {
        self.revoke_source_if_generation(tenant_id, project_id, source_id, None)
            .await
    }

    async fn revoke_source_if_generation(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        expected: Option<i64>,
    ) -> ServiceResult<()> {
        let tx = self.db.transaction(tenant_id).await?;
        let expected = match expected {
            Some(value) => value,
            None => Self::generation(&tx, tenant_id, project_id, source_id).await?,
        };
        tx.execute(
            "UPDATE enterprise_refresh_schedules SET enabled=false \
             WHERE tenant_id=$1::text AND project_id=$2::text AND source_id=$3::text",
            &[&tenant_id, &project_id, &source_id],
        )
        .await?;
        tx.query_opt(
            "SELECT id FROM projects WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
            &[&tenant_id, &project_id],
        )
        .await?
        .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        Self::check_generation(&tx, tenant_id, project_id, source_id, expected).await?;
        tx.execute("INSERT INTO enterprise_source_bindings AS b (tenant_id,project_id,source_id,generation,binding_kind,active)
            VALUES ($1,$2,$3,$4::bigint+1,CASE WHEN $4::bigint=0 THEN 'managed' ELSE 'credential' END,false)
            ON CONFLICT (tenant_id,project_id,source_id) DO UPDATE SET generation=b.generation+1,active=false,allowed_principals=NULL,updated_at=clock_timestamp() WHERE b.active",
            &[&tenant_id,&project_id,&source_id,&expected]).await?;
        tx.execute(
            "DELETE FROM enterprise_documents \
             WHERE tenant_id=$1::text AND project_id=$2::text AND source_id=$3::text",
            &[&tenant_id, &project_id, &source_id],
        )
        .await?;
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await
    }

    async fn get_documents(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        references: &[(String, String)],
    ) -> ServiceResult<Vec<EnterpriseDocument>> {
        if references.len() > MAX_DOCUMENT_RESULTS {
            return Err(ServiceError::bad_request("Límite de citas excedido"));
        }
        if references.is_empty() {
            return Ok(Vec::new());
        }
        let mut allowed_sources = Vec::new();
        let mut allowed_docs = Vec::new();
        for (source_id, doc_id) in references {
            if self
                .source_allows_reader(tenant_id, project_id, source_id, principal_id)
                .await?
            {
                allowed_sources.push(source_id.clone());
                allowed_docs.push(doc_id.clone());
            }
        }
        if allowed_sources.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self.db.transaction(tenant_id).await?;
        let rows = tx
            .query(
                "SELECT payload,readers FROM enterprise_documents \
                 WHERE tenant_id=$1::text AND project_id=$2::text AND $3::text=ANY(readers) \
                   AND (source_id,document_id) IN (SELECT * FROM unnest($4::text[],$5::text[]))",
                &[
                    &tenant_id,
                    &project_id,
                    &principal_id,
                    &allowed_sources,
                    &allowed_docs,
                ],
            )
            .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let doc = Self::decode_document_row(row)?;
            if self
                .source_allows_reader(tenant_id, project_id, &doc.source_id, principal_id)
                .await?
            {
                out.push(doc);
            }
        }
        Ok(out)
    }
}
