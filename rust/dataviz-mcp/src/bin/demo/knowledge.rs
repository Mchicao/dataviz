use super::store::Store;
use async_trait::async_trait;
use chrono::Utc;
use dataviz_service_authoring as mcp;
use dataviz_service_core::{Principal, ServiceResult};
use dataviz_service_insight::{self as insight, DocumentRepository};
use serde_json::Value;
use std::sync::Arc;

struct Knowledge(insight::EnterpriseKnowledgeService);

pub(super) async fn documents(
    store: Arc<Store>,
    docs: &[Value],
) -> ServiceResult<Arc<dyn mcp::DocumentSearch>> {
    let repo = Arc::new(insight::MemoryDocumentRepository::default());
    let p = &store.principal;
    let now = Utc::now();
    let document =
        |source: &str, id: &str, title: &str, text: &str, kind: &str| insight::EnterpriseDocument {
            source_id: source.into(),
            id: id.into(),
            title: title.into(),
            text: text.into(),
            kind: kind.into(),
            source_url: if source == "synthetic-healthcare" {
                format!("https://synthetic.invalid/healthcare/{id}")
            } else {
                format!("https://synthetic.example/{source}/{id}")
            },
            observed_at: now,
            updated_at: None,
            expires_at: Some(p.expires_at),
            readers: vec![p.id.clone()],
        };
    if store.project == "synthetic-healthcare" {
        let entries = docs
            .iter()
            .map(|d| {
                document(
                    store.project,
                    d["id"].as_str().unwrap(),
                    d["title"].as_str().unwrap(),
                    d["text"].as_str().unwrap(),
                    "document",
                )
            })
            .collect::<Vec<_>>();
        repo.replace_source(&p.tenant_id, store.project, store.project, &entries)
            .await?;
    } else {
        for item in [
            document(
                "jira",
                "OPS-1",
                "Regresión de CPU en billing",
                "El ticket registra CPU alta en billing. No cuantifica impacto comercial ni demuestra causalidad.",
                "issue",
            ),
            document(
                "dynatrace",
                "DT-1",
                "Alerta de CPU en billing",
                "Evento sintético de CPU alta en billing. No identifica clientes afectados ni contiene pérdidas económicas.",
                "event",
            ),
        ] {
            repo.replace_source(
                &p.tenant_id,
                store.project,
                &item.source_id,
                std::slice::from_ref(&item),
            )
            .await?;
        }
    }
    Ok(Arc::new(Knowledge(
        insight::EnterpriseKnowledgeService::new(store, repo),
    )))
}

#[async_trait]
impl mcp::DocumentSearch for Knowledge {
    async fn search_passages(
        &self,
        p: &Principal,
        r: &mcp::ResourceRef,
        q: mcp::PassageSearch,
    ) -> ServiceResult<Value> {
        self.0
            .search_passages(
                p,
                &insight::ResourceRef::project(&r.tenant_id, &r.project_id),
                &insight::PassageSearchParams {
                    query: &q.query,
                    limit: q.limit,
                    source_ids: q.source_ids.as_deref(),
                    kinds: q.kinds.as_deref(),
                    include_context: q.include_context,
                },
            )
            .await
    }
    async fn get_document_window(
        &self,
        p: &Principal,
        r: &mcp::ResourceRef,
        q: mcp::DocumentWindow,
    ) -> ServiceResult<Value> {
        self.0
            .get_document_window(
                p,
                &insight::ResourceRef::project(&r.tenant_id, &r.project_id),
                &insight::DocumentWindowParams {
                    source_id: &q.source_id,
                    document_id: &q.document_id,
                    chunk_id: q.chunk_id.as_deref(),
                    neighbor_chunks: q.neighbor_chunks,
                    char_start: q.char_start,
                    max_chars: q.max_chars,
                },
            )
            .await
    }
}
