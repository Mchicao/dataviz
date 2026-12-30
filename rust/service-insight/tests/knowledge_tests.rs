use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use dataviz_service_insight::knowledge::models::check_scalar_metadata;
use dataviz_service_insight::{
    AssetKind, AssetState, AuthorizationPort, Clock, DocumentRepository, DocumentWindowParams,
    EnterpriseDocument, EnterpriseKnowledgeService, KnowledgeAsset, KnowledgeReadRepository,
    KnowledgeReadService, MAX_LINEAGE_EDGES, MAX_LIST_LIMIT, MemoryDocumentRepository,
    PassageSearchParams, PlannedKnowledgeProjection, PrivateDocumentInput, ProjectVersionAuthority,
    ProjectionInput, ResourceRef, VersionRecord, chunk_document, prepare_query, private_source,
    publication_version_checksum, rank_and_snippet, resolve_postgres_projection_plan,
};
use serde_json::{Map, Value, json};

struct FixedClock(Mutex<DateTime<Utc>>);

impl FixedClock {
    fn new(now: DateTime<Utc>) -> Self {
        Self(Mutex::new(now))
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Grant = (String, String, Permission, Option<String>, Option<String>);

#[derive(Default)]
struct FakeAuth {
    grants: Mutex<BTreeSet<Grant>>,
}

impl FakeAuth {
    fn grant(&self, tenant: &str, principal: &str, permission: Permission, project: Option<&str>) {
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((
                tenant.to_owned(),
                principal.to_owned(),
                permission,
                project.map(str::to_owned),
                None,
            ));
    }

    fn revoke_all(&self) {
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[async_trait]
impl AuthorizationPort for FakeAuth {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()> {
        if principal.tenant_id != resource.tenant_id {
            return Err(ServiceError::access_denied());
        }
        let grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = grants.iter().any(|(t, p, perm, proj, ver)| {
            t == &resource.tenant_id
                && p == &principal.id
                && *perm == permission
                && (proj.is_none() || proj.as_deref() == resource.project_id.as_deref())
                && (ver.is_none() || ver.as_deref() == resource.version_id.as_deref())
        });
        if ok {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }

    async fn authorization_grants(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        Ok((BTreeSet::new(), BTreeSet::new()))
    }
}

fn make_principal(id: &str, tenant: &str, issuer: &str, scopes: &[Scope]) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: issuer.to_owned(),
        audiences: BTreeSet::new(),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc.with_ymd_and_hms(2035, 1, 1, 0, 0, 0).unwrap(),
    }
}

fn make_doc(
    id: &str,
    source: &str,
    title: &str,
    text: &str,
    readers: &[&str],
    now: DateTime<Utc>,
) -> EnterpriseDocument {
    EnterpriseDocument {
        id: id.to_owned(),
        source_id: source.to_owned(),
        title: title.to_owned(),
        text: text.to_owned(),
        source_url: "https://example.test/issue".to_owned(),
        kind: "issue".to_owned(),
        updated_at: None,
        observed_at: now,
        expires_at: None,
        readers: readers.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn chunk_partition_unicode_and_query_budgets() {
    let repeated = "# État\r\n⚡🔎 Cafe\u{0301} Straße\r\n\r\n".repeat(300);
    let emoji = "🚀".repeat(5000);
    for text in [repeated.as_str(), emoji.as_str(), ""] {
        let chars: Vec<char> = text.chars().collect();
        let chunks = chunk_document("jira", "OPS-1", "Résumé", text).unwrap();
        assert!((1..=128).contains(&chunks.len()));
        let mut start = 0usize;
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.ordinal, i);
            assert_eq!(chunk.start_char, start);
            assert_eq!(
                chunk.body,
                chars[start..chunk.end_char].iter().collect::<String>()
            );
            assert!(chunk.body.chars().count() <= 1600);
            assert!(chunk.lexemes.contains(&"resume".to_owned()));
            start = chunk.end_char;
        }
        assert_eq!(start, chars.len());
    }
    let prepared = prepare_query("\"CAFÉ Straße\" cafe\u{0301}").unwrap();
    assert_eq!(prepared.terms, vec!["cafe", "strasse"]);
    assert!(prepare_query("").is_err());
    assert!(prepare_query("🚀").is_err());
    assert!(prepare_query(&"x".repeat(501)).is_err());
    let too_many = (0..21).map(|i| i.to_string()).collect::<Vec<_>>().join(" ");
    assert!(prepare_query(&too_many).is_err());
    assert!(rank_and_snippet("cpu", &[], 801).is_err());
}

#[test]
fn ranking_oracle_ties_and_phrase() {
    let row = |id: &str, body: &str| dataviz_service_insight::CandidateRow {
        source_id: "s".to_owned(),
        document_id: id.to_owned(),
        ordinal: 0,
        chunk_id: "c".to_owned(),
        start_char: 10,
        title: String::new(),
        heading: String::new(),
        body: body.to_owned(),
        document_checksum: String::new(),
        chunk_checksum: String::new(),
    };
    let rows = vec![
        row("b", "cpu disk"),
        row("a", "cpu disk"),
        row("c", "cpu cpu"),
    ];
    let hits = rank_and_snippet("cpu", &rows, 480).unwrap();
    assert_eq!(
        hits.iter().map(|h| h.index).collect::<Vec<_>>(),
        vec![2, 1, 0]
    );
    assert!((hits[0].score - 0.18360566485871854).abs() < 1e-9);
    assert!((hits[1].score - 0.13353139262452257).abs() < 1e-9);
    let body_b = format!("{}CPU disk", "🚀".repeat(900));
    let rows2 = vec![row("a", "disk CPU"), row("b", &body_b)];
    let hit = &rank_and_snippet("\"cpu disk\"", &rows2, 20).unwrap()[0];
    assert_eq!(hit.index, 1);
    assert_eq!(hit.char_start, 898);
    assert_eq!(hit.char_end, 918);
    assert!(hit.snippet.ends_with("CPU disk"));
}

#[test]
fn private_source_matches_python_digest() {
    let principal = make_principal("user", "tenant", "https://issuer.test", &[Scope::Read]);
    let resource = ResourceRef::project("tenant", "project");
    assert_eq!(
        private_source(&principal, &resource, "policy"),
        "private_7e7b5109ce560e8314525f9a05a1d1b264f1665c2d0d90ce5af840b88b14f4fe"
    );
}

#[tokio::test]
async fn private_documents_isolate_readers_and_check_revisions() {
    let now = Utc.with_ymd_and_hms(2026, 10, 8, 12, 0, 0).unwrap();
    let auth = Arc::new(FakeAuth::default());
    let repo = Arc::new(MemoryDocumentRepository::default());
    let service =
        EnterpriseKnowledgeService::with_clock(auth.clone(), repo, Arc::new(FixedClock::new(now)));
    let owner = make_principal(
        "curator",
        "tenant",
        "https://issuer.test",
        &[Scope::Read, Scope::Write],
    );
    let reader = make_principal("reader", "tenant", "https://issuer.test", &[Scope::Read]);
    let other_issuer = make_principal(
        "curator",
        "tenant",
        "https://other.test",
        &[Scope::Read, Scope::Write],
    );
    auth.grant(
        "tenant",
        "curator",
        Permission::ManageConnections,
        Some("project"),
    );
    auth.grant("tenant", "curator", Permission::Read, Some("project"));
    auth.grant("tenant", "reader", Permission::Read, Some("project"));
    let resource = ResourceRef::project("tenant", "project");
    let input = PrivateDocumentInput {
        document_id: "policy".to_owned(),
        title: "Operations".to_owned(),
        text: "Quarterly margin".to_owned(),
        source_url: "https://example.test/rules".to_owned(),
        content_checksum: None,
    };
    let meta = service
        .index_private(&owner, &resource, &input)
        .await
        .unwrap();
    let source_id = meta["source_id"].as_str().unwrap().to_owned();
    let checksum = meta["content_checksum"].as_str().unwrap().to_owned();
    assert!(!meta.contains_key("text"));
    assert!(!meta.contains_key("readers"));
    let owner_hits = service
        .search_passages(
            &owner,
            &resource,
            &PassageSearchParams {
                query: "margin",
                limit: 8,
                source_ids: None,
                kinds: None,
                include_context: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(owner_hits["items"].as_array().unwrap().len(), 1);
    let reader_hits = service
        .search_passages(
            &reader,
            &resource,
            &PassageSearchParams {
                query: "margin",
                limit: 8,
                source_ids: None,
                kinds: None,
                include_context: false,
            },
        )
        .await
        .unwrap();
    assert!(reader_hits["items"].as_array().unwrap().is_empty());
    let win_params = DocumentWindowParams {
        source_id: &source_id,
        document_id: "policy",
        chunk_id: None,
        neighbor_chunks: 1,
        char_start: 0,
        max_chars: 1000,
    };
    assert_eq!(
        service
            .get_document_window(&reader, &resource, &win_params)
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        service
            .get_document_window(&other_issuer, &resource, &win_params)
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        service
            .index_private(&owner, &resource, &input)
            .await
            .unwrap_err()
            .status,
        409
    );
    let update = PrivateDocumentInput {
        text: "Annual turnover".to_owned(),
        content_checksum: Some(checksum),
        ..input.clone()
    };
    service
        .index_private(&owner, &resource, &update)
        .await
        .unwrap();
    assert_eq!(
        service
            .index_private(&owner, &resource, &update)
            .await
            .unwrap_err()
            .status,
        409
    );
}

#[tokio::test]
async fn acl_precedes_ranking_and_context_revalidation_catches_tampering() {
    let now = Utc.with_ymd_and_hms(2026, 10, 8, 12, 0, 0).unwrap();
    let auth = Arc::new(FakeAuth::default());
    let repo = Arc::new(MemoryDocumentRepository::default());
    let service = EnterpriseKnowledgeService::with_clock(
        auth.clone(),
        repo.clone(),
        Arc::new(FixedClock::new(now)),
    );
    let reader = make_principal("reader", "tenant", "https://issuer.test", &[Scope::Read]);
    auth.grant("tenant", "reader", Permission::Read, Some("project"));
    let mut expired = make_doc("b", "jira", "Report", "Secret expired", &["reader"], now);
    expired.expires_at = Some(now - Duration::seconds(1));
    repo.replace_source(
        "tenant",
        "project",
        "jira",
        &[
            make_doc("a", "jira", "Report", "Secret hidden", &["other"], now),
            expired,
            make_doc("z", "jira", "Report", "Secret network", &["reader"], now),
        ],
    )
    .await
    .unwrap();
    let ctx = service.context(&reader, "project", "secret").await.unwrap();
    assert_eq!(ctx["evidence_available"], true);
    assert_eq!(ctx["payload"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["payload"]["items"][0]["document_id"], "z");
    service
        .validate_context(&reader, "project", &ctx)
        .await
        .unwrap();
    let mut tampered = ctx.clone();
    tampered["payload"]["items"][0]["snippet"] = json!("forged");
    assert_eq!(
        service
            .validate_context(&reader, "project", &tampered)
            .await
            .unwrap_err()
            .status,
        403
    );
    auth.revoke_all();
    assert_eq!(
        service
            .validate_context(&reader, "project", &ctx)
            .await
            .unwrap_err()
            .status,
        403
    );
}

struct FakeKnowledgeRepo {
    assets: Mutex<BTreeMap<(String, String), KnowledgeAsset>>,
    asset_versions: Mutex<BTreeMap<String, String>>,
    metrics: Mutex<BTreeMap<(String, String), Map<String, Value>>>,
}

impl Default for FakeKnowledgeRepo {
    fn default() -> Self {
        Self {
            assets: Mutex::new(BTreeMap::new()),
            asset_versions: Mutex::new(BTreeMap::new()),
            metrics: Mutex::new(BTreeMap::new()),
        }
    }
}

#[async_trait]
impl KnowledgeReadRepository for FakeKnowledgeRepo {
    async fn get_asset(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<KnowledgeAsset>> {
        Ok(self
            .assets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(tenant_id.to_owned(), asset_id.to_owned()))
            .cloned())
    }

    async fn get_asset_version_ref(
        &self,
        _tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<String>> {
        Ok(self
            .asset_versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(asset_id)
            .cloned())
    }

    async fn list_assets(
        &self,
        tenant_id: &str,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        let map = self.assets.lock().unwrap_or_else(PoisonError::into_inner);
        let matches: Vec<KnowledgeAsset> = map
            .iter()
            .filter(|((t, _), asset)| {
                t == tenant_id
                    && asset.state != AssetState::Deleted
                    && asset_kind.is_none_or(|k| asset.asset_kind == k)
            })
            .map(|(_, a)| a.clone())
            .collect();
        let has_more = offset + limit < matches.len();
        let page = matches.into_iter().skip(offset).take(limit).collect();
        Ok((page, has_more))
    }

    async fn list_assets_for_scope(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: Option<&str>,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        let (all, _) = self
            .list_assets(tenant_id, asset_kind, usize::MAX / 2, 0)
            .await?;
        let versions = self
            .asset_versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let matches: Vec<KnowledgeAsset> = all
            .into_iter()
            .filter(|asset| {
                project_id == "project-a"
                    && versions.get(&asset.asset_id).is_some_and(|version| {
                        version == "local-version" && version_id.is_none_or(|id| id == version)
                    })
            })
            .collect();
        let has_more = offset + limit < matches.len();
        let page = matches.into_iter().skip(offset).take(limit).collect();
        Ok((page, has_more))
    }

    async fn describe_metric_for_scope(
        &self,
        tenant_id: &str,
        metric_id: &str,
        project_id: Option<&str>,
        _version_id: Option<&str>,
        lineage_limit: usize,
    ) -> ServiceResult<Map<String, Value>> {
        if project_id != Some("project-a") {
            return Err(ServiceError::bad_request("metric not found in project"));
        }
        let mut detail = self
            .metrics
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(tenant_id.to_owned(), metric_id.to_owned()))
            .cloned()
            .ok_or_else(|| ServiceError::bad_request("metric not found in tenant"))?;
        if let Some(edges) = detail.get_mut("used_by").and_then(Value::as_array_mut) {
            edges.truncate(lineage_limit);
        }
        Ok(detail)
    }
}

struct FakeVersionAuthority(BTreeMap<String, String>);

#[async_trait]
impl ProjectVersionAuthority for FakeVersionAuthority {
    async fn get_version(
        &self,
        _tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionRecord> {
        let project_id = self
            .0
            .get(version_id)
            .cloned()
            .ok_or_else(|| ServiceError::not_found("version", version_id))?;
        Ok(VersionRecord {
            id: version_id.to_owned(),
            project_id,
            version_number: 1,
            checksum: "a".repeat(64),
            semantic_model: None,
            presentation_ir: None,
            interaction_ir: None,
        })
    }
}

fn sample_asset(id: &str, tenant: &str, kind: AssetKind, state: AssetState) -> KnowledgeAsset {
    let now = Utc.with_ymd_and_hms(2026, 9, 4, 12, 0, 0).unwrap();
    let natural_key = match kind {
        AssetKind::SourceArtifact => format!("tableau:{}", "a".repeat(64)),
        AssetKind::Dataset => "postgres:public-orders".to_owned(),
        _ => format!("insight:{}", "b".repeat(64)),
    };
    let fingerprint = if kind == AssetKind::SourceArtifact {
        "a".repeat(64)
    } else {
        "b".repeat(64)
    };
    KnowledgeAsset {
        schema_version: "1.0.0".to_owned(),
        asset_id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        asset_kind: kind,
        natural_key,
        display_name: "Asset".to_owned(),
        description: None,
        content_fingerprint: fingerprint,
        origin_kind: if kind == AssetKind::SourceArtifact {
            "tableau".to_owned()
        } else {
            "unknown".to_owned()
        },
        first_seen_at: now,
        last_seen_at: now,
        state,
        created_by: "user:alice".to_owned(),
    }
}

#[tokio::test]
async fn knowledge_read_service_enforces_scope_and_caps_lineage() {
    let auth = Arc::new(FakeAuth::default());
    let repo = Arc::new(FakeKnowledgeRepo::default());
    let mut versions = BTreeMap::new();
    versions.insert("local-version".to_owned(), "project-a".to_owned());
    let authority = Arc::new(FakeVersionAuthority(versions));
    let service = KnowledgeReadService::new(auth.clone(), repo.clone(), Some(authority));
    let user = make_principal("u1", "tenant-a", "https://issuer.example", &[Scope::Read]);
    let resource = ResourceRef::project("tenant-a", "project-a");
    assert_eq!(
        service
            .list_assets(&user, &resource, None, 10, 0, None)
            .await
            .unwrap_err()
            .status,
        403
    );
    auth.grant("tenant-a", "u1", Permission::Read, Some("project-a"));
    let mut edges = Vec::new();
    for i in 0..(MAX_LINEAGE_EDGES + 5) {
        let id = format!("00000000-0000-0000-0000-{i:012x}");
        let asset = sample_asset(&id, "tenant-a", AssetKind::Dataset, AssetState::Active);
        repo.assets
            .lock()
            .unwrap()
            .insert(("tenant-a".to_owned(), id.clone()), asset);
        repo.asset_versions
            .lock()
            .unwrap()
            .insert(id.clone(), "local-version".to_owned());
        edges.push(json!({"edge_id": format!("e{i}"), "from_asset_id": id}));
    }
    let deleted = sample_asset(
        "10000000-0000-0000-0000-000000000001",
        "tenant-a",
        AssetKind::Dataset,
        AssetState::Deleted,
    );
    repo.assets
        .lock()
        .unwrap()
        .insert(("tenant-a".to_owned(), deleted.asset_id.clone()), deleted);
    let unowned = sample_asset(
        "20000000-0000-0000-0000-000000000001",
        "tenant-a",
        AssetKind::Dataset,
        AssetState::Active,
    );
    repo.assets.lock().unwrap().insert(
        ("tenant-a".to_owned(), unowned.asset_id.clone()),
        unowned.clone(),
    );
    let page = service
        .list_assets(&user, &resource, Some(AssetKind::Dataset), 10_000, 0, None)
        .await
        .unwrap();
    assert_eq!(page.limit, MAX_LIST_LIMIT);
    assert_eq!(page.items.len(), MAX_LIST_LIMIT);
    assert!(page.has_more);
    let rest = service
        .list_assets(&user, &resource, None, 100, 100, None)
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 5);
    assert!(!rest.has_more);
    assert_eq!(
        service
            .get_asset(&user, &resource, &unowned.asset_id, None)
            .await
            .unwrap_err()
            .status,
        404
    );
    let mut detail = Map::new();
    detail.insert(
        "metric".to_owned(),
        json!({"metric_id": "m1", "canonical_version_id": "local-version"}),
    );
    detail.insert("used_by".to_owned(), Value::Array(edges));
    repo.metrics
        .lock()
        .unwrap()
        .insert(("tenant-a".to_owned(), "m1".to_owned()), detail);
    let env = service
        .get_metric(&user, &resource, "m1", Some("project-a"))
        .await
        .unwrap();
    assert_eq!(env.used_by.len(), MAX_LINEAGE_EDGES);
    assert!(env.lineage_truncated);
    assert_eq!(
        service
            .get_metric(&user, &resource, "m2", Some("project-a"))
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        service
            .get_metric(&user, &resource, "m1", Some("other"))
            .await
            .unwrap_err()
            .status,
        403
    );
    let no_auth = KnowledgeReadService::new(auth, repo, None);
    assert_eq!(
        no_auth
            .list_assets(&user, &resource, None, 10, 0, None)
            .await
            .unwrap_err()
            .status,
        403
    );
}

fn sales_model() -> Value {
    json!({
        "schema_version": "2.0.0",
        "name": "SalesModel",
        "description": "",
        "entities": [{
            "name": "Sales",
            "description": "Sales rows",
            "grain": {"fields": ["Market"], "description": ""},
            "hidden": false,
            "fields": [{
                "name": "Revenue",
                "data_type": "decimal",
                "is_key": false,
                "nullable": true,
                "hidden": false,
                "description": "",
                "source_column": "Revenue",
                "expression": null
            }, {
                "name": "Market",
                "data_type": "string",
                "is_key": false,
                "nullable": true,
                "hidden": false,
                "description": "",
                "source_column": "Market",
                "expression": null
            }]
        }],
        "relationships": [],
        "metrics": [{
            "name": "TotalRevenue",
            "expression": {
                "kind": "agg",
                "value": null,
                "data_type": null,
                "name": "sum",
                "entity": null,
                "op": null,
                "distinct": false,
                "children": [{
                    "kind": "field_ref",
                    "value": null,
                    "data_type": null,
                    "name": "Revenue",
                    "entity": "Sales",
                    "op": null,
                    "distinct": false,
                    "children": []
                }]
            },
            "entity": "Sales",
            "data_type": "decimal",
            "format_string": "",
            "description": "",
            "hidden": false
        }],
        "parameters": [],
        "filters": [],
        "rls_intents": []
    })
}

fn projected(
    semantic: &Value,
    declared: Option<&str>,
) -> ServiceResult<PlannedKnowledgeProjection> {
    let presentation = json!({
        "schema_version": "1.0.0",
        "doc_id": "doc-1",
        "title": "Sales",
        "theme": {
            "font_family": "Inter",
            "font_size_pt": 11,
            "primary_color": "#126ca8",
            "background_color": "#ffffff",
            "card_background_color": "#ffffff",
            "text_color": "#172536",
            "color_palette": [],
            "border_color": "#d0d7de",
            "border_width_px": 1,
            "border_radius_px": 4,
            "shadow_enabled": false
        },
        "pages": [],
        "metadata": {}
    });
    let interaction = json!({
        "schema_version": "1.0.0",
        "doc_id": "doc-1",
        "global_filters": [],
        "pages": [],
        "metadata": {}
    });
    let checksum = publication_version_checksum(semantic, &presentation, &interaction)?;
    resolve_postgres_projection_plan(&ProjectionInput {
        semantic,
        presentation: &presentation,
        interaction: &interaction,
        declared_checksum: declared.unwrap_or(&checksum),
        tenant_id: "tenant-a",
        version_id: "v1",
        origin_kind: "tableau",
        created_by: "user:author",
        owner: "user:owner",
        observed_at: Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap(),
        semantic_asset_id_override: None,
    })
}

#[test]
fn in_process_projection_plan_matches_canonical_ir() {
    let plan = projected(&sales_model(), None).unwrap();
    assert!(plan.omitted.is_empty());
    assert_eq!(plan.tables.len(), 1);
    assert_eq!(plan.columns.len(), 2);
    assert_eq!(plan.metric_assets.len(), 1);
    assert_eq!(plan.metric_entries.len(), 1);
    assert!(projected(&sales_model(), Some(&"0".repeat(64))).is_err());
}

#[test]
fn unsafe_columns_and_metrics_are_left_out_and_reported() {
    let oversized = "a".repeat(513);
    for name in [
        "Net\tRevenue",
        "token=abc",
        "postgres://user:pw@host/db",
        &oversized,
    ] {
        let mut semantic = sales_model();
        semantic["entities"][0]["fields"][0]["name"] = json!(name);
        semantic["metrics"][0]["name"] = json!(name);
        let plan = projected(&semantic, None).unwrap();
        assert_eq!(
            plan.omitted,
            ["entities/0/fields/0", "metrics/0"],
            "{name:?}"
        );
        assert_eq!(plan.tables.len(), 1);
        assert_eq!(plan.columns.len(), 1);
        assert_eq!(plan.columns[0].display_name, "Market");
        assert_eq!(plan.semantic_entities.len(), 2);
        assert_eq!(plan.semantic_entities[0].grain.as_deref(), Some("Market"));
        assert!(plan.metric_assets.is_empty() && plan.metric_entries.is_empty());
        assert!(!serde_json::to_string(&plan).unwrap().contains(name));
    }
}

#[test]
fn an_unsafe_grain_name_never_reaches_the_catalogue() {
    for name in ["Mar\tket", "token=abc"] {
        let mut semantic = sales_model();
        semantic["entities"][0]["fields"][1]["name"] = json!(name);
        semantic["entities"][0]["grain"]["fields"][0] = json!(name);
        let plan = projected(&semantic, None).unwrap();
        assert_eq!(plan.semantic_entities[0].grain, None);
        assert!(plan.omitted.contains(&"entities/0/grain".to_owned()));
        assert!(plan.omitted.contains(&"entities/0/fields/1".to_owned()));
        assert_eq!(plan.columns.len(), 1);
    }
}

#[test]
fn an_unsafe_table_or_relationship_name_still_refuses_the_model() {
    let mut semantic = sales_model();
    semantic["entities"][0]["name"] = json!("Sa\tles");
    assert_eq!(projected(&semantic, None).unwrap_err().status, 400);
    let mut semantic = sales_model();
    semantic["relationships"] = json!([{"name": "a\tb"}]);
    assert_eq!(projected(&semantic, None).unwrap_err().status, 400);
}

fn named_asset(name: &str) -> KnowledgeAsset {
    let mut asset = sample_asset(
        "00000000-0000-0000-0000-000000000001",
        "tenant",
        AssetKind::Column,
        AssetState::Active,
    );
    asset.natural_key =
        format!("00000000-0000-0000-0000-000000000002:entities/Sales/fields/{name}");
    asset.display_name = name.to_owned();
    asset
}

#[test]
fn ordinary_business_names_are_accepted() {
    for name in [
        "Secretaría",
        "Create Date",
        "Token count",
        "Update date",
        "Select region",
        "Drop rate",
        "Vacuum",
        "Price @ cost",
        "Margin % (net)",
        "Revenue/Cost",
    ] {
        named_asset(name).validate().unwrap();
        check_scalar_metadata(name, "display_name").unwrap();
    }
}

#[test]
fn unsafe_or_oversized_names_are_rejected() {
    let oversized = "a".repeat(513);
    for name in ["", "  ", "a\0b", "a\u{1b}b", "a\nb", "\u{85}", &oversized] {
        let refused = named_asset(name).validate().unwrap_err();
        assert_eq!(refused.status, 400, "{name:?}");
    }
    for text in [
        "a\0b",
        "a\u{7f}b",
        "token=abc",
        "Token count, token: abc",
        "\"secret\": \"abc\"",
        "postgres://user:pw@host/db",
        "see a@b.test user:pw@host",
        "select * from users",
        "Total; drop table users",
        "delete from users",
        "with x as (select 1) select 1",
        "-- note",
        "bearer abc123",
    ] {
        let refused = check_scalar_metadata(text, "description").unwrap_err();
        assert_eq!(refused.status, 400, "{text:?}");
    }
    check_scalar_metadata("First line\nSecond line", "description").unwrap();
}
