use std::collections::BTreeSet;

use dataviz_pycompat::{casefold, strip};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::common::sha256_hex;

pub const PROTOCOL: &str = dataviz_knowledge_rag::PROTOCOL;
pub const MAX_CANDIDATES: usize = 512;
pub const DEFAULT_SNIPPET_CHARS: usize = 480;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedQuery {
    pub terms: Vec<String>,
    pub phrases: Vec<Vec<String>>,
    pub identifier: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentChunk {
    pub ordinal: usize,
    pub chunk_id: String,
    pub start_char: usize,
    pub end_char: usize,
    pub heading: String,
    pub body: String,
    pub content_checksum: String,
    pub token_count: usize,
    pub lexemes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRow {
    pub source_id: String,
    pub document_id: String,
    pub ordinal: usize,
    pub chunk_id: String,
    pub start_char: usize,
    pub title: String,
    pub heading: String,
    pub body: String,
    #[serde(default)]
    pub document_checksum: String,
    #[serde(default)]
    pub chunk_checksum: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedHit {
    pub index: usize,
    pub score: f64,
    pub snippet: String,
    pub char_start: usize,
    pub char_end: usize,
}

fn chunk_id_digest(
    source_id: &str,
    document_id: &str,
    ordinal: usize,
    start_char: usize,
    checksum: &str,
) -> String {
    sha256_hex(
        format!("rag-v1\0{source_id}\0{document_id}\0{ordinal}\0{start_char}\0{checksum}")
            .as_bytes(),
    )
}

fn dispatch_rag(request: Value) -> ServiceResult<Value> {
    let encoded = serde_json::to_vec(&request)
        .map_err(|_| ServiceError::bad_request("Invalid knowledge retrieval input."))?;
    let raw = dataviz_knowledge_rag::run(&encoded);
    let response: Value = serde_json::from_slice(&raw)
        .map_err(|_| ServiceError::internal("knowledge rag returned invalid JSON"))?;
    if response.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(ServiceError::internal("knowledge rag protocol mismatch"));
    }
    match response.get("status").and_then(Value::as_str) {
        Some("ok") => response
            .get("result")
            .cloned()
            .ok_or_else(|| ServiceError::internal("knowledge rag missing result")),
        Some("rejected") => {
            let reason = response
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("rejected");
            if matches!(
                reason,
                "empty_query"
                    | "query_budget"
                    | "term_budget"
                    | "document_budget"
                    | "candidate_budget"
                    | "ranking_budget"
            ) {
                Err(ServiceError::bad_request(
                    "Invalid knowledge retrieval input.",
                ))
            } else {
                Err(ServiceError::internal(format!(
                    "knowledge rag rejected: {reason}"
                )))
            }
        }
        _ => Err(ServiceError::internal(
            "knowledge rag returned unexpected status",
        )),
    }
}

pub fn prepare_query(query: &str) -> ServiceResult<PreparedQuery> {
    let char_len = query.chars().count();
    if char_len == 0 || char_len > 500 {
        return Err(ServiceError::bad_request(
            "Invalid knowledge retrieval input.",
        ));
    }
    let result = dispatch_rag(json!({
        "protocol": PROTOCOL,
        "op": "prepare_query",
        "query": query,
    }))?;
    let prepared: PreparedQuery = serde_json::from_value(result)
        .map_err(|_| ServiceError::internal("Invalid knowledge query response."))?;
    let expected_identifier = format!(
        "@{}",
        sha256_hex(casefold(strip(query).trim_matches('"')).as_bytes())
    );
    let unique: BTreeSet<&str> = prepared.terms.iter().map(String::as_str).collect();
    if prepared.terms.is_empty()
        || prepared.terms.len() > 20
        || unique.len() != prepared.terms.len()
        || prepared
            .terms
            .iter()
            .any(|t| t.len() > 384 || !t.chars().all(dataviz_pycompat::is_alnum))
        || prepared.identifier != expected_identifier
    {
        return Err(ServiceError::internal("Invalid knowledge query response."));
    }
    Ok(prepared)
}

pub fn chunk_document(
    source_id: &str,
    document_id: &str,
    title: &str,
    text: &str,
) -> ServiceResult<Vec<DocumentChunk>> {
    let text_chars: Vec<char> = text.chars().collect();
    if source_id.is_empty()
        || source_id.chars().count() > 200
        || document_id.is_empty()
        || document_id.chars().count() > 512
        || source_id.contains('\0')
        || document_id.contains('\0')
        || title.is_empty()
        || title.chars().count() > 1000
        || text_chars.len() > 100_000
    {
        return Err(ServiceError::bad_request(
            "Invalid knowledge retrieval input.",
        ));
    }
    let result = dispatch_rag(json!({
        "protocol": PROTOCOL,
        "op": "chunk_document",
        "document": {
            "source_id": source_id,
            "document_id": document_id,
            "title": title,
            "text": text,
        }
    }))?;
    let chunks_val = result
        .get("chunks")
        .cloned()
        .ok_or_else(|| ServiceError::internal("Invalid knowledge chunks."))?;
    let chunks: Vec<DocumentChunk> = serde_json::from_value(chunks_val)
        .map_err(|_| ServiceError::internal("Invalid knowledge chunks."))?;
    if chunks.is_empty() || chunks.len() > 128 {
        return Err(ServiceError::internal("Invalid knowledge chunks."));
    }
    let mut start = 0usize;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        let max_end = (start + 1600).min(text_chars.len());
        if chunk.ordinal != ordinal
            || chunk.start_char != start
            || chunk.end_char < start
            || chunk.end_char > max_end
            || (!text_chars.is_empty() && start == chunk.end_char)
        {
            return Err(ServiceError::internal("Invalid knowledge chunk span."));
        }
        let expected_body: String = text_chars[start..chunk.end_char].iter().collect();
        let expected_checksum = sha256_hex(expected_body.as_bytes());
        let expected_id =
            chunk_id_digest(source_id, document_id, ordinal, start, &expected_checksum);
        if chunk.body != expected_body
            || chunk.content_checksum != expected_checksum
            || chunk.chunk_id != expected_id
            || chunk.heading.chars().count() > 200
            || chunk
                .lexemes
                .iter()
                .any(|t| t.is_empty() || t.contains('\0') || t.len() > 384)
        {
            return Err(ServiceError::internal("Invalid knowledge chunk span."));
        }
        start = chunk.end_char;
    }
    if start != text_chars.len() {
        return Err(ServiceError::internal("Incomplete knowledge chunks."));
    }
    Ok(chunks)
}

pub fn rank_and_snippet(
    query: &str,
    candidates: &[CandidateRow],
    max_chars: usize,
) -> ServiceResult<Vec<RankedHit>> {
    let query_chars = query.chars().count();
    if query_chars == 0
        || query_chars > 500
        || candidates.len() > MAX_CANDIDATES
        || !(1..=800).contains(&max_chars)
    {
        return Err(ServiceError::bad_request(
            "Invalid knowledge ranking budget.",
        ));
    }
    let mut wire_rows = Vec::with_capacity(candidates.len());
    for row in candidates {
        let body_chars = row.body.chars().count();
        if body_chars > 1600
            || row.title.chars().count() > 1000
            || row.heading.chars().count() > 200
            || row.ordinal >= 128
            || row.start_char > 100_000usize.saturating_sub(body_chars)
            || row.source_id.chars().count() > 200
            || row.document_id.chars().count() > 512
            || row.chunk_id.len() > 128
        {
            return Err(ServiceError::bad_request(
                "Invalid knowledge retrieval input.",
            ));
        }
        wire_rows.push(json!({
            "source_id": row.source_id,
            "document_id": row.document_id,
            "ordinal": row.ordinal,
            "chunk_id": row.chunk_id,
            "start_char": row.start_char,
            "title": row.title,
            "heading": row.heading,
            "body": row.body,
        }));
    }
    let result = dispatch_rag(json!({
        "protocol": PROTOCOL,
        "op": "rank_and_snippet",
        "query": query,
        "candidates": wire_rows,
        "max_chars": max_chars,
    }))?;
    let hits_val = result
        .get("hits")
        .cloned()
        .ok_or_else(|| ServiceError::internal("Invalid knowledge ranking."))?;
    let hits: Vec<RankedHit> = serde_json::from_value(hits_val)
        .map_err(|_| ServiceError::internal("Invalid knowledge ranking."))?;
    if hits.len() != candidates.len() {
        return Err(ServiceError::internal("Invalid knowledge ranking."));
    }
    let mut seen = BTreeSet::new();
    for hit in &hits {
        if hit.index >= candidates.len() || !seen.insert(hit.index) || !hit.score.is_finite() {
            return Err(ServiceError::internal("Invalid knowledge ranking index."));
        }
        let row = &candidates[hit.index];
        let body_chars: Vec<char> = row.body.chars().collect();
        let base = row.start_char;
        let expected_len = max_chars.min(body_chars.len());
        if hit.char_start < base
            || hit.char_end < hit.char_start
            || hit.char_end > base + body_chars.len()
            || hit.char_end - hit.char_start != expected_len
        {
            return Err(ServiceError::internal("Invalid knowledge ranking result."));
        }
        let expected_snippet: String = body_chars[hit.char_start - base..hit.char_end - base]
            .iter()
            .collect();
        if hit.snippet != expected_snippet {
            return Err(ServiceError::internal("Invalid knowledge ranking result."));
        }
    }
    Ok(hits)
}

pub fn fuse_rrf(lists: &[Vec<String>]) -> Vec<(String, f64)> {
    dataviz_knowledge_rag::fuse_rrf(lists)
}
