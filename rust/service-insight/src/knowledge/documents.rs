use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::common::{
    AuthorizationPort, Clock, ResourceRef, SystemClock, require_principal_active_and_scope,
    sha256_hex, validate_public_https_reference,
};
use crate::knowledge::rag::{
    self, CandidateRow, DEFAULT_SNIPPET_CHARS, DocumentChunk, MAX_CANDIDATES,
};

pub const MAX_DOCUMENT_RESULTS: usize = 100;
const AGENT_CONTEXT_BUDGET_BYTES: usize = 24_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnterpriseDocument {
    pub id: String,
    pub source_id: String,
    pub title: String,
    pub text: String,
    pub source_url: String,
    #[serde(default = "default_doc_kind")]
    pub kind: String,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub observed_at: DateTime<Utc>,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing)]
    pub readers: Vec<String>,
}

fn default_doc_kind() -> String {
    "document".to_owned()
}

impl EnterpriseDocument {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.id.is_empty() || self.id.chars().count() > 512 {
            return Err(ServiceError::bad_request(
                "Document id must be 1..=512 chars.",
            ));
        }
        if self.source_id.is_empty() || self.source_id.chars().count() > 200 {
            return Err(ServiceError::bad_request(
                "source_id must be 1..=200 chars.",
            ));
        }
        if self.title.is_empty() || self.title.chars().count() > 1000 {
            return Err(ServiceError::bad_request("title must be 1..=1000 chars."));
        }
        if self.text.chars().count() > 100_000 {
            return Err(ServiceError::bad_request("text exceeds 100000 chars."));
        }
        if self.source_url.chars().count() > 2048 {
            return Err(ServiceError::bad_request("source_url exceeds 2048 chars."));
        }
        validate_public_https_reference(&self.source_url)?;
        if !matches!(
            self.kind.as_str(),
            "document" | "issue" | "event" | "metric" | "metadata"
        ) {
            return Err(ServiceError::bad_request("Invalid document kind."));
        }
        if self.readers.len() > 1000 {
            return Err(ServiceError::bad_request("readers exceeds 1000 entries."));
        }
        Ok(())
    }

    pub fn content_checksum(&self) -> ServiceResult<String> {
        let json = serde_json::to_string(self).map_err(ServiceError::internal)?;
        Ok(sha256_hex(json.as_bytes()))
    }

    pub fn chunks(&self) -> ServiceResult<Vec<DocumentChunk>> {
        rag::chunk_document(&self.source_id, &self.id, &self.title, &self.text)
    }

    pub fn metadata(&self) -> ServiceResult<Map<String, Value>> {
        let mut map = Map::new();
        map.insert("document_id".to_owned(), json!(self.id));
        map.insert("source_id".to_owned(), json!(self.source_id));
        map.insert("title".to_owned(), json!(self.title));
        map.insert("kind".to_owned(), json!(self.kind));
        map.insert("source_url".to_owned(), json!(self.source_url));
        map.insert(
            "content_checksum".to_owned(),
            json!(self.content_checksum()?),
        );
        map.insert(
            "updated_at".to_owned(),
            match self.updated_at {
                Some(ts) => json!(dataviz_service_core::time::isoformat(ts)),
                None => Value::Null,
            },
        );
        Ok(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateDocumentInput {
    pub document_id: String,
    pub title: String,
    pub text: String,
    pub source_url: String,
    #[serde(default)]
    pub content_checksum: Option<String>,
}

impl PrivateDocumentInput {
    pub fn validate(&self) -> ServiceResult<()> {
        let id_ok = !self.document_id.is_empty()
            && self.document_id.len() <= 100
            && self
                .document_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if !id_ok {
            return Err(ServiceError::bad_request("Invalid private document_id."));
        }
        if self.title.is_empty() || self.title.chars().count() > 1000 {
            return Err(ServiceError::bad_request("title must be 1..=1000 chars."));
        }
        if self.text.is_empty() || self.text.chars().count() > 32_000 {
            return Err(ServiceError::bad_request("text must be 1..=32000 chars."));
        }
        if self.source_url.chars().count() > 2048 {
            return Err(ServiceError::bad_request("source_url exceeds 2048 chars."));
        }
        validate_public_https_reference(&self.source_url)?;
        if let Some(ref checksum) = self.content_checksum
            && !crate::common::is_sha256_hex(checksum)
        {
            return Err(ServiceError::bad_request("Invalid content_checksum."));
        }
        Ok(())
    }
}

pub fn private_source(principal: &Principal, resource: &ResourceRef, document_id: &str) -> String {
    let identity = json!([
        resource.tenant_id,
        resource.project_id,
        principal.issuer,
        principal.id,
        document_id,
    ]);
    let encoded = format_python_json(&identity, false, true);
    format!("private_{}", sha256_hex(encoded.as_bytes()))
}

pub fn is_reserved_source(source_id: &str) -> bool {
    let Some(rest) = source_id.strip_prefix("private_") else {
        return false;
    };
    rest.len() == 64 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn check_private_write(
    existing: &[EnterpriseDocument],
    document: &EnterpriseDocument,
    expected: Option<&str>,
) -> ServiceResult<()> {
    if existing.is_empty() && expected.is_none() {
        return Ok(());
    }
    if existing.len() == 1
        && existing[0].id == document.id
        && existing[0].readers == document.readers
        && expected.is_some()
        && existing[0].content_checksum()?.as_str() == expected.unwrap_or("")
    {
        return Ok(());
    }
    Err(ServiceError::new(
        "Document changed. Read the current version.",
        409,
        "DOCUMENT_CONFLICT",
    ))
}

fn format_python_json(value: &Value, sort_keys: bool, ensure_ascii: bool) -> String {
    let mut out = String::new();
    write_python_json(value, sort_keys, ensure_ascii, &mut out);
    out
}

fn write_python_json(value: &Value, sort_keys: bool, ensure_ascii: bool, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let raw = n.to_string();
            if raw.contains('.') || raw.contains('e') || raw.contains('E') {
                if let Some(f) = n.as_f64() {
                    out.push_str(&dataviz_pycompat::float_repr(f));
                } else {
                    out.push_str(&raw);
                }
            } else {
                out.push_str(&raw);
            }
        }
        Value::String(s) => {
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\x08' => out.push_str("\\b"),
                    '\x0c' => out.push_str("\\f"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        out.push_str(&format!("\\u{:04x}", c as u32));
                    }
                    c if ensure_ascii && (c as u32) >= 0x7f => {
                        let mut buf = [0u16; 2];
                        for unit in c.encode_utf16(&mut buf) {
                            out.push_str(&format!("\\u{:04x}", unit));
                        }
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, sort_keys, ensure_ascii, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            if sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            out.push('{');
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(&Value::String(k.to_owned()), sort_keys, ensure_ascii, out);
                out.push_str(": ");
                write_python_json(v, sort_keys, ensure_ascii, out);
            }
            out.push('}');
        }
    }
}

fn context_reference(principal: &Principal, project_id: &str, items: &[Value]) -> String {
    let identity = json!([principal.tenant_id, project_id, principal.id, items]);
    let encoded = format_python_json(&identity, true, false);
    format!("documents:{}", sha256_hex(encoded.as_bytes()))
}

pub struct CandidateQuery<'a> {
    pub as_of: DateTime<Utc>,
    pub terms: &'a [String],
    pub identifier: &'a str,
    pub source_ids: Option<&'a [String]>,
    pub kinds: Option<&'a [String]>,
    pub require_all: bool,
}

#[derive(Debug, Clone)]
pub struct PassageSearchParams<'a> {
    pub query: &'a str,
    pub limit: usize,
    pub source_ids: Option<&'a [String]>,
    pub kinds: Option<&'a [String]>,
    pub include_context: bool,
}

#[derive(Debug, Clone)]
pub struct DocumentWindowParams<'a> {
    pub source_id: &'a str,
    pub document_id: &'a str,
    pub chunk_id: Option<&'a str>,
    pub neighbor_chunks: usize,
    pub char_start: usize,
    pub max_chars: usize,
}

#[async_trait]
pub trait DocumentRepository: Send + Sync {
    async fn write_private(
        &self,
        tenant_id: &str,
        project_id: &str,
        document: &EnterpriseDocument,
        expected: Option<&str>,
    ) -> ServiceResult<()>;

    async fn candidates(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        query: &CandidateQuery<'_>,
    ) -> ServiceResult<Vec<CandidateRow>>;

    async fn replace_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<()>;

    async fn revoke_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()>;

    async fn get_documents(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        references: &[(String, String)],
    ) -> ServiceResult<Vec<EnterpriseDocument>>;

    async fn get_document(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        source_id: &str,
        document_id: &str,
    ) -> ServiceResult<Option<EnterpriseDocument>> {
        let refs = vec![(source_id.to_owned(), document_id.to_owned())];
        let docs = self
            .get_documents(tenant_id, project_id, principal_id, &refs)
            .await?;
        Ok(docs.into_iter().next())
    }
}

type DocKey = (String, String, String, String);

#[derive(Clone)]
struct StoredDoc {
    doc: EnterpriseDocument,
    doc_checksum: String,
    chunks: Vec<DocumentChunk>,
}

#[derive(Default)]
pub struct MemoryDocumentRepository {
    docs: Mutex<BTreeMap<DocKey, StoredDoc>>,
}

impl MemoryDocumentRepository {
    fn validate_and_build(
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<Vec<StoredDoc>> {
        let mut ids = BTreeSet::new();
        let mut built = Vec::with_capacity(documents.len());
        for item in documents {
            if item.source_id != source_id {
                return Err(ServiceError::bad_request(
                    "Documento ajeno al origen de sincronización",
                ));
            }
            if !ids.insert(item.id.as_str()) {
                return Err(ServiceError::bad_request(
                    "IDs duplicados en snapshot de origen",
                ));
            }
            item.validate()?;
            let doc_checksum = item.content_checksum()?;
            let chunks = item.chunks()?;
            built.push(StoredDoc {
                doc: item.clone(),
                doc_checksum,
                chunks,
            });
        }
        Ok(built)
    }

    fn replace_in_map(
        map: &mut BTreeMap<DocKey, StoredDoc>,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        built: Vec<StoredDoc>,
    ) {
        map.retain(|k, _| !(k.0 == tenant_id && k.1 == project_id && k.2 == source_id));
        for entry in built {
            let key = (
                tenant_id.to_owned(),
                project_id.to_owned(),
                source_id.to_owned(),
                entry.doc.id.clone(),
            );
            map.insert(key, entry);
        }
    }
}

#[async_trait]
impl DocumentRepository for MemoryDocumentRepository {
    async fn write_private(
        &self,
        tenant_id: &str,
        project_id: &str,
        document: &EnterpriseDocument,
        expected: Option<&str>,
    ) -> ServiceResult<()> {
        let built = Self::validate_and_build(&document.source_id, std::slice::from_ref(document))?;
        let mut map = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        let existing: Vec<EnterpriseDocument> = map
            .iter()
            .filter(|(k, _)| k.0 == tenant_id && k.1 == project_id && k.2 == document.source_id)
            .take(2)
            .map(|(_, v)| v.doc.clone())
            .collect();
        check_private_write(&existing, document, expected)?;
        Self::replace_in_map(&mut map, tenant_id, project_id, &document.source_id, built);
        Ok(())
    }

    async fn candidates(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        query: &CandidateQuery<'_>,
    ) -> ServiceResult<Vec<CandidateRow>> {
        let map = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows = Vec::new();
        for (key, stored) in map.iter() {
            if key.0 != tenant_id || key.1 != project_id {
                continue;
            }
            if !stored.doc.readers.iter().any(|r| r == principal_id) {
                continue;
            }
            if stored.doc.expires_at.is_some_and(|exp| exp <= query.as_of) {
                continue;
            }
            if let Some(allowed_sources) = query.source_ids
                && !allowed_sources.iter().any(|s| s == &stored.doc.source_id)
            {
                continue;
            }
            if let Some(allowed_kinds) = query.kinds
                && !allowed_kinds.iter().any(|k| k == &stored.doc.kind)
            {
                continue;
            }
            for chunk in &stored.chunks {
                let lexemes: BTreeSet<&str> = chunk.lexemes.iter().map(String::as_str).collect();
                let id_hit = lexemes.contains(query.identifier);
                let term_hits = query
                    .terms
                    .iter()
                    .filter(|t| lexemes.contains(t.as_str()))
                    .count();
                let matched = if query.require_all {
                    term_hits >= query.terms.len() || id_hit
                } else {
                    term_hits > 0 || id_hit
                };
                if !matched {
                    continue;
                }
                rows.push(CandidateRow {
                    source_id: stored.doc.source_id.clone(),
                    document_id: stored.doc.id.clone(),
                    ordinal: chunk.ordinal,
                    chunk_id: chunk.chunk_id.clone(),
                    start_char: chunk.start_char,
                    title: stored.doc.title.clone(),
                    heading: chunk.heading.clone(),
                    body: chunk.body.clone(),
                    document_checksum: stored.doc_checksum.clone(),
                    chunk_checksum: chunk.content_checksum.clone(),
                });
            }
        }
        rows.sort_by(|a, b| {
            (&a.source_id, &a.document_id, a.ordinal, &a.chunk_id).cmp(&(
                &b.source_id,
                &b.document_id,
                b.ordinal,
                &b.chunk_id,
            ))
        });
        rows.truncate(MAX_CANDIDATES + 1);
        Ok(rows)
    }

    async fn replace_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
        documents: &[EnterpriseDocument],
    ) -> ServiceResult<()> {
        let built = Self::validate_and_build(source_id, documents)?;
        let mut map = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        Self::replace_in_map(&mut map, tenant_id, project_id, source_id, built);
        Ok(())
    }

    async fn revoke_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<()> {
        let mut map = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|k, _| !(k.0 == tenant_id && k.1 == project_id && k.2 == source_id));
        Ok(())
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
        let map = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        for (source_id, doc_id) in references {
            let key = (
                tenant_id.to_owned(),
                project_id.to_owned(),
                source_id.clone(),
                doc_id.clone(),
            );
            if let Some(stored) = map.get(&key)
                && stored.doc.readers.iter().any(|r| r == principal_id)
            {
                out.push(stored.doc.clone());
            }
        }
        Ok(out)
    }
}

pub struct EnterpriseKnowledgeService {
    authorization: Arc<dyn AuthorizationPort>,
    repository: Arc<dyn DocumentRepository>,
    clock: Arc<dyn Clock>,
}

impl EnterpriseKnowledgeService {
    pub fn new(
        authorization: Arc<dyn AuthorizationPort>,
        repository: Arc<dyn DocumentRepository>,
    ) -> Self {
        Self::with_clock(authorization, repository, Arc::new(SystemClock))
    }

    pub fn with_clock(
        authorization: Arc<dyn AuthorizationPort>,
        repository: Arc<dyn DocumentRepository>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            authorization,
            repository,
            clock,
        }
    }

    async fn authorize(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        permission: Permission,
    ) -> ServiceResult<()> {
        let required_scope = if permission == Permission::Read {
            Scope::Read
        } else {
            Scope::Write
        };
        require_principal_active_and_scope(principal, &[required_scope], self.clock.now())?;
        self.authorization
            .authorize(principal, permission, resource)
            .await
    }

    pub async fn index_private(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        payload: &PrivateDocumentInput,
    ) -> ServiceResult<Map<String, Value>> {
        self.authorize(principal, resource, Permission::ManageConnections)
            .await?;
        self.authorize(principal, resource, Permission::Read)
            .await?;
        payload.validate()?;
        let project_id = resource
            .project_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| ServiceError::bad_request("Expected a project, title and text."))?;
        if payload.title.trim().is_empty() || payload.text.trim().is_empty() {
            return Err(ServiceError::bad_request(
                "Expected a project, title and text.",
            ));
        }
        let source = private_source(principal, resource, &payload.document_id);
        let document = EnterpriseDocument {
            id: payload.document_id.clone(),
            source_id: source,
            title: payload.title.clone(),
            text: payload.text.clone(),
            source_url: payload.source_url.clone(),
            kind: "document".to_owned(),
            updated_at: None,
            observed_at: self.clock.now(),
            expires_at: None,
            readers: vec![principal.id.clone()],
        };
        self.repository
            .write_private(
                &resource.tenant_id,
                project_id,
                &document,
                payload.content_checksum.as_deref(),
            )
            .await?;
        document.metadata()
    }

    pub async fn synchronize(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        source_id: &str,
        documents: &[EnterpriseDocument],
        complete: bool,
    ) -> ServiceResult<()> {
        self.authorize(principal, resource, Permission::ManageConnections)
            .await?;
        if !complete {
            return Err(ServiceError::bad_request(
                "Snapshot parcial: no puede reemplazar el índice",
            ));
        }
        if is_reserved_source(source_id) {
            return Err(ServiceError::bad_request("Reserved document source."));
        }
        let project_id = resource
            .project_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                ServiceError::bad_request("Origen vacío o límite de ingestión excedido")
            })?;
        if source_id.trim().is_empty() || documents.len() > 10_000 {
            return Err(ServiceError::bad_request(
                "Origen vacío o límite de ingestión excedido",
            ));
        }
        self.repository
            .replace_source(&resource.tenant_id, project_id, source_id, documents)
            .await
    }

    pub async fn revoke_source(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        source_id: &str,
    ) -> ServiceResult<()> {
        self.authorize(principal, resource, Permission::ManageConnections)
            .await?;
        let project_id = resource
            .project_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| ServiceError::bad_request("Revocación requiere proyecto"))?;
        if source_id.trim().is_empty()
            || source_id.chars().count() > 200
            || source_id.contains('\0')
            || is_reserved_source(source_id)
        {
            return Err(ServiceError::bad_request("Invalid knowledge source."));
        }
        self.repository
            .revoke_source(&resource.tenant_id, project_id, source_id)
            .await
    }

    pub async fn search_passages(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        params: &PassageSearchParams<'_>,
    ) -> ServiceResult<Value> {
        self.passages(principal, resource, params, false).await
    }

    async fn passages(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        params: &PassageSearchParams<'_>,
        for_agent: bool,
    ) -> ServiceResult<Value> {
        self.authorize(principal, resource, Permission::Read)
            .await?;
        let project_id = resource
            .project_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| ServiceError::bad_request("Invalid knowledge search."))?;
        if !(1..=25).contains(&params.limit) {
            return Err(ServiceError::bad_request("Invalid knowledge search."));
        }
        for (values, max_count, max_size) in [
            (params.source_ids, 20usize, 200usize),
            (params.kinds, 10, 64),
        ] {
            if let Some(items) = values
                && (items.is_empty()
                    || items.len() > max_count
                    || items.iter().any(|v| {
                        v.trim().is_empty() || v.chars().count() > max_size || v.contains('\0')
                    }))
            {
                return Err(ServiceError::bad_request("Invalid knowledge filters."));
            }
        }
        let prepared = rag::prepare_query(params.query)?;
        let as_of = self.clock.now();
        let mut candidates = self
            .repository
            .candidates(
                &resource.tenant_id,
                project_id,
                &principal.id,
                &CandidateQuery {
                    as_of,
                    terms: &prepared.terms,
                    identifier: &prepared.identifier,
                    source_ids: params.source_ids,
                    kinds: params.kinds,
                    require_all: for_agent,
                },
            )
            .await?;
        let mut truncated = candidates.len() > MAX_CANDIDATES;
        candidates.truncate(MAX_CANDIDATES);
        let hits = rag::rank_and_snippet(params.query, &candidates, DEFAULT_SNIPPET_CHARS)?;
        let mut selected = Vec::new();
        let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        for hit in hits {
            let row = &candidates[hit.index];
            let key = (row.source_id.clone(), row.document_id.clone());
            let current_count = counts.get(&key).copied().unwrap_or(0);
            if for_agent && current_count >= 2 {
                truncated = true;
                continue;
            }
            if selected.len() == params.limit {
                truncated = true;
                break;
            }
            counts.insert(key.clone(), current_count + 1);
            selected.push((key, row, hit));
        }
        let refs: Vec<(String, String)> = counts.keys().cloned().collect();
        let current = self.current_documents(principal, resource, &refs).await?;
        let mut metadata_by_key: BTreeMap<(String, String), Map<String, Value>> = BTreeMap::new();
        for (key, doc) in &current {
            metadata_by_key.insert(key.clone(), doc.metadata()?);
        }
        let mut items = Vec::with_capacity(selected.len());
        for (key, row, hit) in selected {
            let Some(doc) = current.get(&key) else {
                return Err(ServiceError::access_denied());
            };
            let Some(meta) = metadata_by_key.get(&key) else {
                return Err(ServiceError::access_denied());
            };
            let doc_chars: Vec<char> = doc.text.chars().collect();
            let start = hit.char_start;
            let end = hit.char_end;
            let slice: String = if start <= end && end <= doc_chars.len() {
                doc_chars[start..end].iter().collect()
            } else {
                return Err(ServiceError::access_denied());
            };
            if meta.get("content_checksum").and_then(Value::as_str)
                != Some(row.document_checksum.as_str())
                || slice != hit.snippet
            {
                return Err(ServiceError::access_denied());
            }
            let context_before = if params.include_context && start > 0 {
                let low = start.saturating_sub(240);
                Some(doc_chars[low..start].iter().collect::<String>())
            } else {
                None
            };
            let context_after = if params.include_context && end < doc_chars.len() {
                let high = (end + 240).min(doc_chars.len());
                Some(doc_chars[end..high].iter().collect::<String>())
            } else {
                None
            };
            let mut item = meta.clone();
            item.insert("id".to_owned(), json!(doc.id));
            item.insert("chunk_id".to_owned(), json!(row.chunk_id));
            item.insert("chunk_ix".to_owned(), json!(row.ordinal));
            item.insert("score".to_owned(), json!(hit.score));
            item.insert("snippet".to_owned(), json!(hit.snippet));
            item.insert("char_start".to_owned(), json!(start));
            item.insert("char_end".to_owned(), json!(end));
            item.insert("chunk_checksum".to_owned(), json!(row.chunk_checksum));
            item.insert(
                "observed_at".to_owned(),
                json!(dataviz_service_core::time::isoformat(doc.observed_at)),
            );
            item.insert("context_before".to_owned(), json!(context_before));
            item.insert("context_after".to_owned(), json!(context_after));
            items.push(Value::Object(item));
        }
        self.authorize(principal, resource, Permission::Read)
            .await?;
        Ok(json!({
            "schema_version": "2.0.0",
            "project_id": project_id,
            "as_of": dataviz_service_core::time::isoformat(as_of),
            "query": params.query.trim(),
            "retrieval_version": "rag-v1",
            "truncated": truncated,
            "items": items,
        }))
    }

    async fn current_documents(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        references: &[(String, String)],
    ) -> ServiceResult<BTreeMap<(String, String), EnterpriseDocument>> {
        let project_id = resource.project_id.as_deref().unwrap_or("");
        let docs = self
            .repository
            .get_documents(&resource.tenant_id, project_id, &principal.id, references)
            .await?;
        let now = self.clock.now();
        let mut out = BTreeMap::new();
        for doc in docs {
            if !doc.readers.iter().any(|r| r == &principal.id) {
                continue;
            }
            if doc.expires_at.is_some_and(|exp| exp <= now) {
                continue;
            }
            if is_reserved_source(&doc.source_id)
                && doc.source_id != private_source(principal, resource, &doc.id)
            {
                continue;
            }
            out.insert((doc.source_id.clone(), doc.id.clone()), doc);
        }
        Ok(out)
    }

    pub async fn get_document_window(
        &self,
        principal: &Principal,
        resource: &ResourceRef,
        params: &DocumentWindowParams<'_>,
    ) -> ServiceResult<Value> {
        let missing = || ServiceError::not_found("document", params.document_id);
        if self
            .authorize(principal, resource, Permission::Read)
            .await
            .is_err()
        {
            return Err(missing());
        }
        let Some(project_id) = resource.project_id.as_deref().filter(|p| !p.is_empty()) else {
            return Err(missing());
        };
        for (value, max_len) in [
            (params.source_id, 200usize),
            (params.document_id, 512),
            (params.chunk_id.unwrap_or("x"), 512),
        ] {
            if value.trim().is_empty() || value.chars().count() > max_len || value.contains('\0') {
                return Err(ServiceError::bad_request("Invalid document reference."));
            }
        }
        if params.neighbor_chunks > 2 || !(200..=16_000).contains(&params.max_chars) {
            return Err(ServiceError::bad_request("Invalid document window."));
        }
        let as_of = self.clock.now();
        let ref_pair = (params.source_id.to_owned(), params.document_id.to_owned());
        let current = self
            .current_documents(principal, resource, std::slice::from_ref(&ref_pair))
            .await?;
        let Some(doc) = current.get(&ref_pair) else {
            return Err(missing());
        };
        let chunks = doc.chunks()?;
        let doc_chars: Vec<char> = doc.text.chars().collect();
        let total = doc_chars.len();
        let mut start = params.char_start.min(total);
        let mut stop = total;
        if let Some(target_chunk_id) = params.chunk_id {
            let Some(ix) = chunks
                .iter()
                .find(|c| c.chunk_id == target_chunk_id)
                .map(|c| c.ordinal)
            else {
                return Err(missing());
            };
            let low_bound = chunks[ix.saturating_sub(params.neighbor_chunks)].start_char;
            stop = chunks[(ix + params.neighbor_chunks).min(chunks.len() - 1)].end_char;
            let target = &chunks[ix];
            let target_low = low_bound.max(
                target
                    .start_char
                    .min(target.end_char.saturating_sub(params.max_chars)),
            );
            start = stop.min(start.max(target_low));
        }
        let end = (start + params.max_chars).min(stop);
        let ids: Vec<String> = chunks
            .iter()
            .filter(|c| total == 0 || (c.start_char < end && c.end_char > start))
            .map(|c| c.chunk_id.clone())
            .collect();
        if self
            .authorize(principal, resource, Permission::Read)
            .await
            .is_err()
        {
            return Err(missing());
        }
        if doc.expires_at.is_some_and(|exp| exp <= self.clock.now()) {
            return Err(missing());
        }
        let text: String = doc_chars[start..end].iter().collect();
        let mut out = doc.metadata()?;
        out.insert("schema_version".to_owned(), json!("1.0.0"));
        out.insert("project_id".to_owned(), json!(project_id));
        out.insert(
            "as_of".to_owned(),
            json!(dataviz_service_core::time::isoformat(as_of)),
        );
        out.insert("total_chars".to_owned(), json!(total));
        out.insert("char_start".to_owned(), json!(start));
        out.insert("char_end".to_owned(), json!(end));
        out.insert("chunk_ids".to_owned(), json!(ids));
        out.insert("text".to_owned(), json!(text));
        out.insert("has_more".to_owned(), json!(end < stop));
        out.insert(
            "next_char_start".to_owned(),
            if end < stop { json!(end) } else { Value::Null },
        );
        Ok(Value::Object(out))
    }

    pub async fn context(
        &self,
        principal: &Principal,
        project_id: &str,
        query: &str,
    ) -> ServiceResult<Value> {
        let resource = ResourceRef::project(&principal.tenant_id, project_id);
        let mut payload = self
            .passages(
                principal,
                &resource,
                &PassageSearchParams {
                    query,
                    limit: 10,
                    source_ids: None,
                    kinds: None,
                    include_context: false,
                },
                true,
            )
            .await?;
        let mut budget = AGENT_CONTEXT_BUDGET_BYTES as isize;
        let mut truncated = payload
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut kept = Vec::new();
        if let Some(items) = payload.get("items").and_then(Value::as_array) {
            for item in items {
                let mut entry = item.clone();
                if let Some(obj) = entry.as_object_mut() {
                    let snippet = obj.get("snippet").cloned().unwrap_or(Value::Null);
                    obj.insert("text".to_owned(), snippet);
                }
                let encoded = format_python_json(&entry, false, false);
                budget -= encoded.len() as isize + 2;
                if budget < 0 {
                    truncated = true;
                    break;
                }
                kept.push(entry);
            }
        }
        let reference = context_reference(principal, project_id, &kept);
        let evidence_available = !kept.is_empty();
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("items".to_owned(), Value::Array(kept));
            obj.insert("truncated".to_owned(), json!(truncated));
        }
        Ok(json!({
            "kind": "enterprise_documents",
            "reference": reference,
            "evidence_available": evidence_available,
            "payload": payload,
        }))
    }

    pub async fn validate_context(
        &self,
        principal: &Principal,
        project_id: &str,
        context: &Value,
    ) -> ServiceResult<()> {
        let resource = ResourceRef::project(&principal.tenant_id, project_id);
        self.authorize(principal, &resource, Permission::Read)
            .await?;
        let payload = context
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(ServiceError::access_denied)?;
        if project_id.is_empty()
            || context.get("kind").and_then(Value::as_str) != Some("enterprise_documents")
            || payload.get("project_id").and_then(Value::as_str) != Some(project_id)
            || payload.get("schema_version").and_then(Value::as_str) != Some("2.0.0")
            || payload.get("retrieval_version").and_then(Value::as_str) != Some("rag-v1")
        {
            return Err(ServiceError::access_denied());
        }
        let items = payload
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(ServiceError::access_denied)?;
        if items.len() > 10
            || context.get("evidence_available").and_then(Value::as_bool) != Some(!items.is_empty())
        {
            return Err(ServiceError::access_denied());
        }
        let mut refs = Vec::with_capacity(items.len());
        let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        for item in items {
            let source_id = item
                .get("source_id")
                .and_then(Value::as_str)
                .ok_or_else(ServiceError::access_denied)?;
            let doc_id = item
                .get("document_id")
                .and_then(Value::as_str)
                .ok_or_else(ServiceError::access_denied)?;
            let pair = (source_id.to_owned(), doc_id.to_owned());
            *counts.entry(pair.clone()).or_insert(0) += 1;
            refs.push(pair);
        }
        if counts.values().any(|&n| n > 2) {
            return Err(ServiceError::access_denied());
        }
        let unique_refs: Vec<(String, String)> = counts.keys().cloned().collect();
        let current = self
            .current_documents(principal, &resource, &unique_refs)
            .await?;
        let mut chunks_cache: BTreeMap<(String, String), Vec<DocumentChunk>> = BTreeMap::new();
        let mut seen: BTreeSet<((String, String), usize)> = BTreeSet::new();
        for (key, item) in refs.iter().zip(items.iter()) {
            let Some(doc) = current.get(key) else {
                return Err(ServiceError::access_denied());
            };
            let meta = doc.metadata()?;
            for (meta_key, meta_val) in &meta {
                if item.get(meta_key) != Some(meta_val) {
                    return Err(ServiceError::access_denied());
                }
            }
            if item.get("id").and_then(Value::as_str) != Some(doc.id.as_str())
                || item.get("observed_at").and_then(Value::as_str)
                    != Some(dataviz_service_core::time::isoformat(doc.observed_at).as_str())
            {
                return Err(ServiceError::access_denied());
            }
            let doc_chunks = match chunks_cache.get(key) {
                Some(cached) => cached,
                None => {
                    let built = doc.chunks()?;
                    chunks_cache.insert(key.clone(), built);
                    &chunks_cache[key]
                }
            };
            let Some(ix) = item.get("chunk_ix").and_then(Value::as_u64) else {
                return Err(ServiceError::access_denied());
            };
            let ix = ix as usize;
            if ix >= doc_chunks.len() || !seen.insert((key.clone(), ix)) {
                return Err(ServiceError::access_denied());
            }
            let chunk = &doc_chunks[ix];
            let Some(start) = item.get("char_start").and_then(Value::as_u64) else {
                return Err(ServiceError::access_denied());
            };
            let Some(end) = item.get("char_end").and_then(Value::as_u64) else {
                return Err(ServiceError::access_denied());
            };
            let start = start as usize;
            let end = end as usize;
            let body_char_len = chunk.body.chars().count();
            let doc_chars: Vec<char> = doc.text.chars().collect();
            let expected_len = DEFAULT_SNIPPET_CHARS.min(body_char_len);
            if chunk.chunk_id != item.get("chunk_id").and_then(Value::as_str).unwrap_or("")
                || chunk.content_checksum
                    != item
                        .get("chunk_checksum")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                || start < chunk.start_char
                || end < start
                || end > chunk.end_char
                || end - start != expected_len
                || end > doc_chars.len()
            {
                return Err(ServiceError::access_denied());
            }
            let expected_text: String = doc_chars[start..end].iter().collect();
            if item.get("snippet").and_then(Value::as_str) != Some(expected_text.as_str())
                || item.get("text").and_then(Value::as_str) != Some(expected_text.as_str())
                || item.get("context_before").is_some_and(|v| !v.is_null())
                || item.get("context_after").is_some_and(|v| !v.is_null())
            {
                return Err(ServiceError::access_denied());
            }
        }
        let expected_ref = context_reference(principal, project_id, items);
        if context.get("reference").and_then(Value::as_str) != Some(expected_ref.as_str()) {
            return Err(ServiceError::access_denied());
        }
        self.authorize(principal, &resource, Permission::Read).await
    }
}
