use super::*;

struct Knowledge;

#[async_trait]
impl KnowledgeRepository for Knowledge {
    async fn get_asset_version_ref(&self, tenant: &str, id: &str) -> ServiceResult<Option<String>> {
        assert_eq!(tenant, "tenant-a");
        Ok(match id {
            "asset-a" | "asset-c" => Some("project-a-v1".into()),
            "asset-b" => Some("project-b-v1".into()),
            _ => None,
        })
    }
}

#[async_trait]
impl KnowledgeRead for Knowledge {
    async fn list_assets(
        &self,
        p: &Principal,
        r: &ResourceRef,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<Value> {
        assert_eq!(p.tenant_id, r.tenant_id);
        assert_eq!(r.project_id, PROJECT);
        let items: Vec<_> = ["asset-a", "asset-c"]
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|id| json!({"asset_id":id}))
            .collect();
        Ok(
            json!({"schema_version":"1.0.0","tenant_id":r.tenant_id,"asset_kind":kind,"as_of":now(),"has_more":offset+items.len()<2,"items":items}),
        )
    }
    async fn get_asset(&self, _: &Principal, _: &ResourceRef, id: &str) -> ServiceResult<Value> {
        assert_ne!(id, "asset-b");
        Ok(json!({"asset":{"asset_id":id}}))
    }
    async fn get_metric(&self, _: &Principal, _: &ResourceRef, id: &str) -> ServiceResult<Value> {
        let version = if id == "foreign" {
            "project-b-v1"
        } else {
            "project-a-v1"
        };
        Ok(
            json!({"metric":{"metric_id":id,"canonical_version_id":version},"used_by":[],"business_rules":[],"insights":[],"lineage_depth":1,"lineage_truncated":false}),
        )
    }
}

#[async_trait]
impl DocumentSearch for Knowledge {
    async fn search_passages(
        &self,
        _: &Principal,
        r: &ResourceRef,
        request: PassageSearch,
    ) -> ServiceResult<Value> {
        assert_eq!(r.project_id, PROJECT);
        if request.query == "budget" {
            assert_eq!(request.limit, 25);
            return Ok(json!({"items":vec![json!({"snippet":"ñ".repeat(1800)});12]}));
        }
        assert_eq!(
            request,
            PassageSearch {
                query: "latency".into(),
                limit: 5,
                source_ids: Some(vec!["runbook".into()]),
                kinds: Some(vec!["document".into()]),
                include_context: true
            }
        );
        Ok(
            json!({"items":[{"id":"DOC-SAFE","snippet":"Latency under 50ms."},{"id":"DOC-SECRET","snippet":"password=synthetic"}]}),
        )
    }
    async fn get_document_window(
        &self,
        _: &Principal,
        _: &ResourceRef,
        r: DocumentWindow,
    ) -> ServiceResult<Value> {
        assert_eq!(r.source_id, "runbook");
        match r.document_id.as_str() {
            "DOC-ES" => Ok(
                json!({"text":"ñ".repeat(14000),"char_start":50,"char_end":14050,"next_char_start":null}),
            ),
            "DOC-1" => Ok(
                json!({"text":"beta","chunk_ids":[r.chunk_id],"char_start":r.char_start,"char_end":r.char_start+r.max_chars,"next_char_start":r.char_start+r.max_chars}),
            ),
            "unsafe" => Ok(json!({"text":"password=synthetic"})),
            _ => Err(ServiceError::not_found("document", "unavailable")),
        }
    }
}

#[async_trait]
impl LegacySearch for Knowledge {
    async fn search(
        &self,
        _: &Principal,
        project: &str,
        query: &str,
        limit: usize,
    ) -> ServiceResult<Value> {
        assert_eq!((project, query, limit), (PROJECT, "ok", 7));
        Ok(json!({"items":[{"id":"legacy-1"}]}))
    }
}

fn configured(store: &Arc<Fixture>) -> McpSession {
    let mut services = store.services();
    services.knowledge = Some(Arc::new(Knowledge));
    services.knowledge_repository = Some(Arc::new(Knowledge));
    services.enterprise_knowledge = Some(Arc::new(Knowledge));
    DataVizMcpAdapter::new(services).session(&principal())
}

#[tokio::test]
async fn knowledge_validates_project_membership_and_limits() {
    let store = fixture();
    let s = configured(&store);
    for (offset, expected) in [(0, "asset-a"), (1, "asset-c")] {
        let page = s
            .call(
                PROJECT,
                "knowledge_list_assets",
                json!({"limit":1,"offset":offset}),
            )
            .await
            .unwrap();
        assert_eq!(page["items"][0]["asset_id"], expected);
        assert_eq!(page["has_more"], offset == 0);
        assert!(page.get("tenant_id").is_none());
    }
    for (limit, expected) in [(-1, 1), (150, 100)] {
        assert_eq!(
            s.call(PROJECT, "knowledge_list_assets", json!({"limit":limit}))
                .await
                .unwrap()["limit"],
            expected
        );
    }
    let metric = s
        .call(
            PROJECT,
            "knowledge_get_metric",
            json!({"metric_id":"revenue"}),
        )
        .await
        .unwrap();
    assert_eq!(metric["lineage_depth"], 1);
    for (name, args) in [
        ("knowledge_get_asset", json!({"asset_id":"asset-b"})),
        ("knowledge_get_metric", json!({"metric_id":"foreign"})),
    ] {
        failure(&s, name, args.clone(), "MCP_RESOURCE_UNAVAILABLE").await;
        failure(&store.session(), name, args, "MCP_KNOWLEDGE_UNAVAILABLE").await;
    }
    failure(
        &s,
        "knowledge_list_assets",
        json!({"asset_kind":"unknown"}),
        "MCP_INVALID_ARGUMENT",
    )
    .await;
    failure(
        &store.session(),
        "knowledge_list_assets",
        json!({}),
        "MCP_KNOWLEDGE_UNAVAILABLE",
    )
    .await;
}

#[tokio::test]
async fn filters_passages_before_budgeting_and_reauthorizes_delivery() {
    let store = fixture();
    let s = configured(&store);
    let name = "knowledge_search";
    let request = json!({"search":" latency ","source_ids":[" runbook ","runbook"],"kinds":["document"],"top_k":5,"include_context":true});
    let result = s.call(PROJECT, name, request.clone()).await.unwrap();
    assert_eq!(result["redacted_count"], 1);
    assert_eq!(
        result["items"],
        json!([{"id":"DOC-SAFE","snippet":"Latency under 50ms."}])
    );
    let page = s
        .call(PROJECT, name, json!({"search":"budget","limit":100}))
        .await
        .unwrap();
    assert!(safety::sdk_result_fits(&page));
    assert_eq!(page["truncated_by_budget"], true);
    assert!((1..12).contains(&page["items"].as_array().unwrap().len()));
    assert_eq!(store.quota.load(SeqCst), 2);
    store.deny_at.store(6, SeqCst);
    failure(&s, name, request, "MCP_ACCESS_DENIED").await;
    let mut services = fixture().services();
    services.knowledge_search = Some(Arc::new(Knowledge));
    let legacy = DataVizMcpAdapter::new(services).session(&principal());
    assert_eq!(
        legacy
            .call(PROJECT, name, json!({"search":"ok","limit":7}))
            .await
            .unwrap()["items"][0]["id"],
        "legacy-1"
    );
}

#[tokio::test]
async fn document_budget_uses_unicode_character_offsets_and_blocks_secrets() {
    let s = configured(&fixture());
    let name = "knowledge_get_document";
    let request =
        json!({"source_id":" runbook ","document_id":"DOC-ES","char_start":50,"max_chars":16000});
    let result = s.call(PROJECT, name, request).await.unwrap();
    assert_eq!(result["char_end"], 5143);
    assert_eq!(result["next_char_start"], result["char_end"]);
    assert_eq!(
        result["char_end"],
        50 + result["text"].as_str().unwrap().chars().count()
    );
    assert!(safety::sdk_result_fits(&result));
    let window = s.call(PROJECT,name,json!({"source_id":"runbook","document_id":"DOC-1","char_start":10,"max_chars":250,"chunk_id":"c-1"})).await.unwrap();
    assert_eq!(window["char_end"], 260);
    assert_eq!(window["chunk_ids"], json!(["c-1"]));
    for id in ["NO-SUCH-DOC", "DOC-RESTRICTED"] {
        assert_eq!(
            failure(
                &s,
                name,
                json!({"source_id":"runbook","document_id":id}),
                "MCP_NOT_FOUND"
            )
            .await
            .status,
            404
        );
    }
    failure(
        &s,
        name,
        json!({"source_id":"runbook","document_id":"unsafe"}),
        "MCP_OUTPUT_BLOCKED",
    )
    .await;
    for (key, value) in [
        ("max_chars", json!(199)),
        ("neighbor_chunks", json!(3)),
        ("char_start", json!(false)),
    ] {
        failure(
            &s,
            name,
            json!({"source_id":"runbook","document_id":"DOC-1",(key):value}),
            "MCP_INVALID_ARGUMENT",
        )
        .await;
    }
}

#[test]
fn response_budget_preserves_first_hit_and_drops_context_before_slicing() {
    let input = json!({"items":[{"snippet":"𐍈".repeat(8000),"context_before":"x".repeat(60000),"context_after":"feature"}]});
    let result = safety::trim_knowledge_search_budget(input).unwrap();
    assert!(result["items"][0]["context_before"].is_null());
    assert!(result["items"][0]["context_after"].is_null());
    assert!(!result["items"][0]["snippet"].as_str().unwrap().is_empty());
    assert!(safety::sdk_result_fits(&result));
    let window = safety::trim_document_window_budget(
        json!({"text":"abc","chunks":vec!["界".repeat(1000);10],"has_more":false}),
    )
    .unwrap();
    assert_eq!(window["has_more"], true);
    assert!(safety::sdk_result_fits(&window));
}
