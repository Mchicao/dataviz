use super::*;
use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use dataviz_service_core::{MemoryObjects, Principal, ServiceError, ServiceResult, Version};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) fn principal(name: &str) -> Principal {
    Principal {
        id: name.into(),
        tenant_id: "tenant".into(),
        issuer: "local".into(),
        audiences: BTreeSet::new(),
        scopes: BTreeSet::new(),
        roles: BTreeSet::from(["owners".into()]),
        email: None,
        expires_at: Utc::now() + TimeDelta::hours(1),
    }
}
pub(super) fn query(v: Value) -> QuerySpec {
    serde_json::from_value(v).unwrap()
}
pub(super) fn totals() -> QuerySpec {
    query(
        json!({"from_datasource":"fact","select":[{"expression":{"kind":"field_ref","name":"k"}},{"expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]},"alias":"total"}],"group_by":[{"kind":"field_ref","name":"k"}],"sort_by":[{"expression":{"kind":"field_ref","name":"total"},"direction":"desc"}]}),
    )
}
pub(super) fn dataset() -> Dataset {
    decode_dataset(&json!({"name":"fact","columns":["k","amount","owner"],"rows":[{"k":"b","amount":2,"owner":"u"},{"k":"a","amount":5,"owner":"u"},{"k":"b","amount":3,"owner":"u"},{"k":"b","amount":600,"owner":"v"},{"k":null,"amount":1,"owner":null}]}),"fact").unwrap()
}
pub(super) fn security() -> Value {
    json!({"entities":[{"name":"fact","fields":[{"name":"owner"},{"name":"k"},{"name":"amount"}]}],"rls_intents":[{"entity":"fact","roles":["owners"],"expression":{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"owner"},{"kind":"principal"}]}}]})
}
pub(super) fn storage(root: &tempfile::TempDir) -> DatasetSnapshotStorage {
    DatasetSnapshotStorage::new(
        Arc::new(MemoryObjects::default()),
        SnapshotOptions {
            staging_directory: root.path().join("stage"),
            ..Default::default()
        },
    )
    .unwrap()
}
pub(super) fn engine(root: &tempfile::TempDir, cap: usize) -> Arc<DuckDBQueryExecutor> {
    Arc::new(
        DuckDBQueryExecutor::new(
            DuckDBLimits {
                max_result_rows: cap,
                threads: 1,
                ..Default::default()
            },
            root.path().join("work"),
        )
        .unwrap(),
    )
}
#[test]
fn python_hash_and_scalar_wire_format() {
    assert_eq!(
        runtime_materialization_token("tenant", "v1", "1:(0,1)").unwrap(),
        "d76efe28369cb566db3ab6b1289ce8ded405bfbee508fced1b7b5f5191643dd7"
    );
    assert_eq!(
        runtime_materialization_token("ten\"ñ", "v😀", "12:(0,1)").unwrap(),
        "6fb21fc9c708df6e0f6d09a78aa49a97dcf57cb647e6901705873eba82ff8dac"
    );
    assert_eq!(
        runtime_materialization_token("t\u{7f}", "v", "1:(0,1)").unwrap(),
        "cae2bb8f6d644bf217592a350717d0ea77647a0056ef33d6b220675c005b566c"
    );
    assert_eq!(
        String::from_utf8(canonical_json(&json!({"z":[1.0,0.000001,-0.0],"a":"café"})).unwrap())
            .unwrap(),
        r#"{"a":"café","z":[1.0,1e-06,-0.0]}"#
    );
    let raw = json!({"name":"t","columns":["money","day","instant","when"],"rows":[{"money":"1.2300","day":"2026-01-01","instant":"2026-01-01T00:00:00.123456789+00:00","when":"2026-01-01T00:00:00.000123"}],"scalar_encoding_version":1,"scalar_types":{"0":{"money":"decimal","day":"date","instant":"timestamp","when":"datetime"}}});
    let d = decode_dataset(&raw, "t").unwrap();
    assert_eq!(d.encode().unwrap(), raw);
    for index in ["00", "-1", "1"] {
        let mut bad = raw.clone();
        bad["scalar_types"][index] = json!({});
        assert!(decode_dataset(&bad, "t").is_err())
    }
}
#[test]
fn relative_dates_use_one_anchor_and_policy_limits_apply_to_outputs() {
    let model: SemanticModel = serde_json::from_value(
        json!({"entities":[{"name":"fact","fields":[{"name":"day","data_type":"date"}]}]}),
    )
    .unwrap();
    let mut q = query(
        json!({"from_datasource":"fact","filters":[{"op":"relative_date","expression":{"kind":"field_ref","name":"day"},"values":["last",2,"day",true]}]}),
    );
    q.expand_relative_dates(&model, "2024-03-01".parse().unwrap())
        .unwrap();
    assert_eq!(q.filters[0].values, vec![json!("2024-02-29")]);
    assert_eq!(q.filters[1].values, vec![json!("2024-03-02")]);
    let live = query(
        json!({"from_datasource":"fact","filters":[{"op":"relative_date","expression":{"kind":"field_ref","name":"day"},"values":["periods",-2,"calendar_quarter",0]}]}),
    );
    for (anchor, start, end) in [
        ("2024-03-31", "2023-07-01", "2024-04-01"),
        ("2024-04-01", "2023-10-01", "2024-07-01"),
    ] {
        let mut resolved = live.clone();
        resolved
            .expand_relative_dates(&model, anchor.parse().unwrap())
            .unwrap();
        assert_eq!(resolved.filters[0].op, "gte");
        assert_eq!(resolved.filters[0].values, vec![json!(start)]);
        assert_eq!(resolved.filters[1].op, "lt");
        assert_eq!(resolved.filters[1].values, vec![json!(end)]);
    }
    let policy = QueryPolicy {
        default_limit: Some(2),
        max_limit: Some(3),
        ..Default::default()
    };
    assert_eq!(plan_query(q, &policy).unwrap().query.limit, Some(2));
    let mut q = totals();
    q.limit = Some(200);
    assert_eq!(plan_query(q, &policy).unwrap().query.limit, Some(3));
}
#[test]
fn text_equality_ignores_case_like_the_snapshot_engine() {
    let model: SemanticModel = serde_json::from_value(json!({"entities":[{"name":"fact","fields":[
        {"name":"k","data_type":"string"},{"name":"v","data_type":"integer"}]}]}))
    .unwrap();
    let roles = BTreeSet::new();
    let access = rls::Access {
        tenant: "tenant",
        principal: None,
        roles: &roles,
    };
    let q = query(json!({"from_datasource":"fact",
        "select":[{"expression":{"kind":"field_ref","name":"k"},"alias":"k"}],
        "filters":[{"op":"eq","values":[true],"expression":{"kind":"binary","op":"eq",
            "data_type":"string","children":[
                {"kind":"field_ref","name":"k"},{"kind":"literal","value":"B"}]}}]}));
    let end = Instant::now() + Duration::from_secs(5);
    let result = executor::execute(&q, &model, &dataset(), &access, 10, end).unwrap();
    assert!(!result.rows.is_empty());
}
#[test]
fn runtime_applies_rls_before_grouping_and_uses_grants_only() {
    let m: SemanticModel = serde_json::from_value(security()).unwrap();
    let p = principal("u");
    let roles = BTreeSet::from(["owners".into()]);
    let mut a = rls::Access {
        tenant: "tenant",
        principal: Some(&p),
        roles: &roles,
    };
    let mut q = totals();
    q.limit = Some(1);
    let end = Instant::now() + Duration::from_secs(5);
    let r = executor::execute(&q, &m, &dataset(), &a, 1, end).unwrap();
    assert_eq!(r.encode().unwrap()["rows"], json!([{"k":"b","total":5}]));
    assert!(r.window.unwrap().has_more);
    let empty = BTreeSet::new();
    a.roles = &empty;
    assert!(
        executor::execute(&q, &m, &dataset(), &a, 1, end)
            .unwrap()
            .rows
            .is_empty()
    );
    a.tenant = "elsewhere";
    assert_eq!(
        executor::execute(&q, &m, &dataset(), &a, 1, end)
            .unwrap_err()
            .status,
        403
    );
}
#[tokio::test]
async fn stored_data_is_verified_without_holding_every_row() {
    let root = tempfile::tempdir().unwrap();
    let objects = Arc::new(MemoryObjects::default());
    let limited = |max_memory_bytes| {
        let mut options = SnapshotOptions {
            staging_directory: root.path().join("stage"),
            ..Default::default()
        };
        options.limits.max_memory_bytes = max_memory_bytes;
        DatasetSnapshotStorage::new(objects.clone(), options).unwrap()
    };
    let rows: Vec<Value> = (0..4000)
        .map(|n| json!({"k": n, "amount": n * 2}))
        .collect();
    let data = decode_dataset(
        &json!({"name": "fact", "columns": ["k", "amount"], "rows": rows}),
        "fact",
    )
    .unwrap();
    let kept = limited(64 << 20)
        .prepare("tenant", "fact", data, None)
        .await
        .unwrap();
    let store = limited(200_000);
    let loaded = store
        .load(
            "tenant",
            &kept.manifest,
            "fact",
            &kept.manifest_sha256,
            false,
        )
        .await;
    assert_eq!(loaded.unwrap_err().code, "QUERY_INPUT_TOO_LARGE");
    store
        .verify_contents("tenant", &kept.manifest, &kept.manifest_sha256)
        .await
        .unwrap();
    let mut changed = kept.manifest.clone();
    changed.logical_content_sha256 = "0".repeat(64);
    let digest = changed.sha256().unwrap();
    assert!(
        store
            .verify_contents("tenant", &changed, &digest)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn snapshot_roundtrip_tenant_integrity_and_fenced_collection() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let d = dataset();
    let s = store
        .prepare("tenant", "fact", d.clone(), None)
        .await
        .unwrap();
    let replay = store
        .prepare("tenant", "fact", d.clone(), None)
        .await
        .unwrap();
    assert_eq!(s.manifest_sha256, replay.manifest_sha256);
    assert_eq!(
        *store
            .load("tenant", &s.manifest, "fact", &s.manifest_sha256, true)
            .await
            .unwrap(),
        d
    );
    assert!(
        store
            .load("other", &s.manifest, "fact", &s.manifest_sha256, true)
            .await
            .is_err()
    );
    let mut tampered = s.manifest.clone();
    tampered.files[0].reference = "tenants/other/datasets/f".into();
    assert!(tampered.validate().is_err());
    let owner = store.begin_collection("tenant").await.unwrap();
    assert!(store.begin_collection("tenant").await.is_err());
    assert!(store.finish_collection("tenant", "wrong").await.is_err());
    assert!(store.assert_publication_unfenced("tenant").await.is_err());
    let empty = BTreeSet::new();
    let scan = store
        .scan_unreachable("tenant", &empty, Utc::now(), TimeDelta::zero())
        .await
        .unwrap();
    assert_eq!(scan.candidates().len(), 3);
    assert_eq!(
        store
            .collect_unreachable("tenant", &empty, &owner, scan, || async { Ok(()) })
            .await
            .unwrap(),
        3
    );
    store.finish_collection("tenant", &owner).await.unwrap();
    assert!(
        store
            .backend
            .list("tenants/tenant/")
            .await
            .unwrap()
            .is_empty()
    )
}
#[tokio::test]
async fn a_fence_left_by_a_dead_collector_is_reclaimed() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let dead = store.begin_collection("tenant").await.unwrap();
    let now = Utc::now();
    assert!(
        store
            .begin_collection_at("tenant", now + TimeDelta::minutes(59))
            .await
            .is_err()
    );
    let owner = store
        .begin_collection_at("tenant", now + TimeDelta::minutes(61))
        .await
        .unwrap();
    assert!(store.finish_collection("tenant", &dead).await.is_err());
    store.finish_collection("tenant", &owner).await.unwrap();
    store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
}
#[tokio::test]
async fn a_collector_stops_deleting_before_its_fence_can_be_reclaimed() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let keys = ["a".to_owned(), "b".to_owned()];
    for key in &keys {
        store.backend.put_if_absent(key, b"x").await.unwrap();
    }
    assert_eq!(store.delete_until(&keys, Utc::now()).await.unwrap(), 0);
    let later = Utc::now() + TimeDelta::minutes(1);
    assert_eq!(store.delete_until(&keys, later).await.unwrap(), 2);
    assert!(store.backend.list("").await.unwrap().is_empty());
}
fn version_state(revision: Option<&str>, readable: bool) -> VersionState {
    VersionState {
        revision: revision.map(str::to_owned),
        readable,
    }
}
pub(super) struct Reads {
    version: Arc<LoadedVersion>,
    identity: Value,
    sources: BTreeMap<String, PreparedSnapshot>,
    reads: AtomicUsize,
    grants: AtomicUsize,
    states: AtomicUsize,
    revisions: AtomicUsize,
    rows: AtomicUsize,
    first: VersionState,
    last: VersionState,
    revoke: bool,
    roles: BTreeSet<String>,
    batches: Mutex<Vec<Vec<String>>>,
    unbound: BTreeSet<String>,
    damaged: BTreeSet<String>,
}
impl Reads {
    fn binding(&self, source: &str) -> ServiceResult<Option<SnapshotBinding>> {
        if self.damaged.contains(source) {
            return Err(crate::errors::material("Invalid snapshot manifest."));
        }
        let snapshot = match self.sources.get(source) {
            Some(s) => Some(BoundSnapshot {
                manifest: json!(s.manifest),
                manifest_sha256: s.manifest_sha256.clone(),
                dataset_name: s.dataset_name.clone(),
            }),
            None if self.unbound.contains(source) => None,
            None => return Ok(None),
        };
        let text = |key: &str| self.version.row[key].as_str().map(str::to_owned);
        Ok(Some(SnapshotBinding {
            runtime_revision: "rev".into(),
            checksum: text("checksum"),
            dataset_binding_sha256: text("dataset_binding_sha256"),
            binding_identity: self.identity.clone(),
            snapshot,
        }))
    }
    pub(super) fn new(snapshots: Vec<PreparedSnapshot>, model: Value, revoke: bool) -> Self {
        let sources = snapshots
            .into_iter()
            .map(|s| (s.manifest.datasource.clone(), s))
            .collect::<BTreeMap<_, _>>();
        let identity = sources
            .iter()
            .map(|(name, s)| json!([name, s.manifest_sha256, s.dataset_name]))
            .collect::<Vec<_>>();
        let version = json!({"semantic_model":model,"runtime_revision":"rev","checksum":"content","dataset_binding_sha256":digest(&canonical_json(&identity).unwrap())});
        Self {
            version: Arc::new(LoadedVersion::new(version)),
            identity: Value::Array(identity),
            sources,
            reads: AtomicUsize::new(0),
            grants: AtomicUsize::new(0),
            states: AtomicUsize::new(0),
            revisions: AtomicUsize::new(0),
            rows: AtomicUsize::new(0),
            first: version_state(Some("rev"), true),
            last: version_state(Some("rev"), true),
            revoke,
            roles: BTreeSet::from(["owners".into()]),
            batches: Mutex::default(),
            unbound: BTreeSet::new(),
            damaged: BTreeSet::new(),
        }
    }
}
#[async_trait]
impl QueryReads for Reads {
    async fn lifecycle_lease(&self, _: &str) -> ServiceResult<Box<dyn Send + Sync>> {
        Ok(Box::new(()))
    }
    async fn version_state(&self, _: &str, _: &str, _: &str) -> ServiceResult<VersionState> {
        let earlier = self.states.fetch_add(1, Ordering::SeqCst);
        Ok(if earlier == 0 {
            self.first.clone()
        } else {
            self.last.clone()
        })
    }
    async fn query_version_row(
        &self,
        _: &str,
        _: &str,
        known: Option<&str>,
    ) -> ServiceResult<Arc<LoadedVersion>> {
        self.rows.fetch_add(1, Ordering::SeqCst);
        if known.is_none() {
            self.revisions.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Arc::clone(&self.version))
    }
    async fn snapshot_query_metadata(
        &self,
        _: &str,
        _: &str,
        source: &str,
        _: Option<&str>,
    ) -> ServiceResult<Option<SnapshotBinding>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.binding(source)
    }
    async fn snapshot_query_metadata_batch(
        &self,
        _: &str,
        _: &str,
        sources: &[String],
        _: Option<&str>,
    ) -> ServiceResult<Vec<ServiceResult<Option<SnapshotBinding>>>> {
        self.batches.lock().unwrap().push(sources.to_vec());
        Ok(sources.iter().map(|source| self.binding(source)).collect())
    }
    async fn query_dataset(&self, _: &str, _: &str, _: &str, _: usize) -> ServiceResult<Value> {
        Err(ServiceError::bad_request("unexpected fallback"))
    }
    async fn get_version(&self, _: &str, v: &str) -> ServiceResult<Version> {
        Ok(Version {
            id: v.into(),
            project_id: "p".into(),
            version_number: 1,
            checksum: "content".into(),
            is_active: true,
            created_at: Utc::now(),
        })
    }
    async fn authorization_grants(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> ServiceResult<BTreeSet<String>> {
        let n = self.grants.fetch_add(1, Ordering::SeqCst);
        Ok(if n > 0 && self.revoke {
            BTreeSet::new()
        } else {
            self.roles.clone()
        })
    }
    async fn runtime_revision(&self, _: &str, _: &str) -> ServiceResult<Option<String>> {
        self.revisions.fetch_add(1, Ordering::SeqCst);
        Ok(self.last.revision.clone())
    }
}
#[tokio::test]
async fn parquet_batch_preserves_ties_windows_complete_aggregate_input_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snap = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let duck = engine(&root, 1);
    let p = principal("u");
    let mut q = totals();
    q.limit = Some(1);
    let mut next = q.clone();
    next.offset = Some(1);
    for revoke in [false, true] {
        let reads = Arc::new(Reads::new(vec![snap.clone()], security(), revoke));
        let service =
            QueryService::new(reads.clone(), Some(store.clone()), duck.clone(), 1).unwrap();
        let result = service
            .execute_query_batch(
                "tenant",
                "v1",
                vec![q.clone(), next.clone(), totals()],
                Some(&p),
                None,
            )
            .await;
        assert_eq!(reads.reads.load(Ordering::SeqCst), 1);
        if revoke {
            assert_eq!(result.unwrap_err().code, "SEMANTIC_RLS_UNAVAILABLE");
            continue;
        }
        let batch = result.unwrap();
        let first = batch[0].as_ref().unwrap();
        assert_eq!(
            first.encode().unwrap()["rows"],
            json!([{"k":"b","total":5}])
        );
        assert_eq!(
            first.window,
            Some(Window {
                has_more: true,
                total: None
            })
        );
        let second = batch[1].as_ref().unwrap();
        assert_eq!(
            second.encode().unwrap()["rows"],
            json!([{"k":"a","total":5}])
        );
        assert_eq!(
            second.window,
            Some(Window {
                has_more: false,
                total: Some(2)
            })
        );
        assert_eq!(
            batch[2].as_ref().unwrap_err().code,
            "QUERY_RESULT_TOO_LARGE"
        );
    }
    duck.evict_tenant("tenant").await.unwrap();
    duck.close().await.unwrap()
}
fn star_model(names: &[&str]) -> Value {
    let mut entities = vec![json!({"name":"fact","fields":[{"name":"k"},{"name":"label"}]})];
    let mut relationships = Vec::new();
    for name in names {
        entities.push(json!({"name":name,"fields":[{"name":"k"},{"name":"label"}]}));
        relationships.push(
            json!({"from_entity":"fact","to_entity":name,"from_fields":["k"],"to_fields":["k"]}),
        );
    }
    json!({"entities":entities,"relationships":relationships})
}
fn star_query(names: &[&str]) -> QuerySpec {
    let mut select = vec![json!({"expression":{"kind":"field_ref","name":"k"},"alias":"k"})];
    select.extend(names.iter().map(
        |name| json!({"expression":{"kind":"field_ref","entity":name,"name":"label"},"alias":name}),
    ));
    query(json!({"from_datasource":"fact","select":select}))
}
#[tokio::test]
async fn related_tables_are_read_together_and_a_single_table_alone() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let duck = engine(&root, 10);
    let mut snapshots = Vec::new();
    for name in ["fact", "dim", "far"] {
        let data = decode_dataset(
            &json!({"name":name,"columns":["k","label"],"rows":[{"k":"a","label":"A"}]}),
            name,
        )
        .unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let one = || star_query(&[]);
    let two = || star_query(&["dim"]);
    let three = || star_query(&["dim", "far"]);
    for (queries, single, batches) in [
        (vec![one(), one()], 1, json!([])),
        (vec![two(), two()], 0, json!([["fact", "dim"]])),
        (vec![three()], 0, json!([["fact", "dim", "far"]])),
        (vec![one(), two()], 2, json!([])),
        (vec![one(), three()], 1, json!([["dim", "far"]])),
    ] {
        let reads = Arc::new(Reads::new(
            snapshots.clone(),
            star_model(&["dim", "far"]),
            false,
        ));
        let service =
            QueryService::new(reads.clone(), Some(store.clone()), duck.clone(), 10).unwrap();
        let results = service
            .execute_query_batch("tenant", "v1", queries, None, None)
            .await
            .unwrap();
        for result in results {
            assert_eq!(result.unwrap().rows.len(), 1);
        }
        assert_eq!(reads.reads.load(Ordering::SeqCst), single);
        assert_eq!(json!(*reads.batches.lock().unwrap()), batches);
    }
}
#[tokio::test]
async fn the_first_table_of_the_plan_decides_the_error() {
    let root = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..32).map(|n| format!("d{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut everything = vec!["fact"];
    everything.extend(&names);
    for (related, unbound, damaged, code) in [
        (
            &names[..1],
            vec!["fact"],
            vec!["d0"],
            "RUNTIME_NOT_MATERIALIZED",
        ),
        (
            &names[..1],
            vec!["d0"],
            vec!["fact"],
            "RUNTIME_MATERIALIZATION_ERROR",
        ),
        (
            &names[..],
            everything.clone(),
            Vec::new(),
            "RUNTIME_NOT_MATERIALIZED",
        ),
    ] {
        let owned = |names: Vec<&str>| names.into_iter().map(str::to_owned).collect();
        let mut reads = Reads::new(Vec::new(), star_model(related), false);
        reads.unbound = owned(unbound);
        reads.damaged = owned(damaged);
        let reads = Arc::new(reads);
        let service =
            QueryService::new(reads.clone(), Some(storage(&root)), engine(&root, 10), 10).unwrap();
        let failure = service
            .execute_query("tenant", "v1", star_query(related), None, None)
            .await
            .unwrap_err();
        assert_eq!(failure.code, code);
        assert_eq!(reads.reads.load(Ordering::SeqCst), 0);
        let batches = reads.batches.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), related.len() + 1);
        assert_eq!(batches[0][0], "fact");
    }
}
#[tokio::test]
async fn access_and_revision_share_one_read_at_each_end() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snap = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let duck = engine(&root, 10);
    let mut open = security();
    open["rls_intents"] = json!([]);
    let viewer = principal("u");
    let mut expired = viewer.clone();
    expired.expires_at = Utc::now() - TimeDelta::seconds(1);
    let denied = Some("ACCESS_DENIED");
    let moved = Some("RUNTIME_MATERIALIZATION_CHANGED");
    let secured = security();
    let current = (Some("rev"), true);
    for (model, p, first, last, revoke, code, counts) in [
        (
            &open,
            Some(&viewer),
            current,
            current,
            false,
            None,
            [2, 0, 1],
        ),
        (
            &secured,
            Some(&viewer),
            current,
            current,
            false,
            None,
            [2, 0, 1],
        ),
        (&open, None, current, current, false, None, [0, 2, 1]),
        (&open, None, current, (None, false), false, moved, [0, 2, 1]),
        (
            &open,
            Some(&expired),
            current,
            current,
            false,
            denied,
            [0, 0, 0],
        ),
        (
            &open,
            Some(&viewer),
            (None, false),
            current,
            false,
            denied,
            [1, 0, 0],
        ),
        (
            &open,
            Some(&viewer),
            (Some("rev"), false),
            current,
            false,
            denied,
            [1, 0, 0],
        ),
        (
            &open,
            Some(&viewer),
            current,
            (Some("rev"), false),
            false,
            denied,
            [2, 0, 1],
        ),
        (
            &open,
            Some(&viewer),
            current,
            (Some("new"), true),
            false,
            moved,
            [2, 0, 1],
        ),
        (
            &open,
            Some(&viewer),
            current,
            (Some("new"), false),
            false,
            moved,
            [2, 0, 1],
        ),
        (
            &open,
            Some(&viewer),
            current,
            (None, false),
            false,
            moved,
            [2, 0, 1],
        ),
        (
            &secured,
            Some(&viewer),
            current,
            (Some("new"), false),
            true,
            Some("SEMANTIC_RLS_UNAVAILABLE"),
            [1, 0, 1],
        ),
    ] {
        let mut reads = Reads::new(vec![snap.clone()], model.clone(), revoke);
        reads.first = version_state(first.0, first.1);
        reads.last = version_state(last.0, last.1);
        let reads = Arc::new(reads);
        let answer = QueryService::new(reads.clone(), Some(store.clone()), duck.clone(), 1)
            .unwrap()
            .execute_query("tenant", "v1", totals(), p, None)
            .await;
        assert_eq!(answer.err().map(|e| e.code).as_deref(), code);
        assert_eq!(
            [&reads.states, &reads.revisions, &reads.rows].map(|n| n.load(Ordering::SeqCst)),
            counts,
            "{first:?} {last:?}"
        );
    }
    for (first, allowed, counts) in [
        (current, true, [1, 0, 1]),
        ((Some("rev"), false), false, [1, 0, 0]),
    ] {
        let mut reads = Reads::new(Vec::new(), secured.clone(), false);
        reads.first = version_state(first.0, first.1);
        let reads = Arc::new(reads);
        let model = QueryService::new(reads.clone(), None, duck.clone(), 1)
            .unwrap()
            .get_query_semantic_model("tenant", "v1", &viewer)
            .await;
        assert_eq!(model.is_ok(), allowed);
        assert_eq!(
            [&reads.states, &reads.revisions, &reads.rows].map(|n| n.load(Ordering::SeqCst)),
            counts
        );
    }
    duck.close().await.unwrap()
}
#[tokio::test]
async fn an_unchanged_version_is_parsed_once_and_still_checks_the_viewer() {
    let root = tempfile::tempdir().unwrap();
    let reads = Arc::new(Reads::new(Vec::new(), security(), false));
    let service = QueryService::new(reads, None, engine(&root, 1), 1).unwrap();
    let viewer = principal("u");
    let model = async || {
        service
            .get_query_semantic_model("tenant", "v1", &viewer)
            .await
            .unwrap()
            .unwrap()
    };
    assert!(Arc::ptr_eq(&model().await, &model().await));
    let refused = service
        .execute_query("tenant", "v1", totals(), None, None)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "SEMANTIC_RLS_UNAVAILABLE");
}
fn member(role: &str) -> Value {
    json!({"kind":"principal","name":format!("data_role:{role}"),"data_type":"boolean"})
}
#[tokio::test]
async fn migrated_roles_filter_rows_and_reach_related_tables() {
    let allowed = json!({"rows":[{"label":"visible","total":605}]});
    let nothing = json!({"rows":[]});
    let own_rows = json!({"kind":"binary","op":"and","children":[member("Region"),
        {"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"who"},{"kind":"principal"}]}]});
    for (dim_policy, fact_policy, expected) in [
        (own_rows.clone(), member("Region"), &allowed),
        (own_rows.clone(), member("Other"), &nothing),
        (member("Other"), member("Region"), &nothing),
    ] {
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let dim = decode_dataset(&json!({"name":"dim","columns":["k","who","label"],"rows":[{"k":"a","who":"v","label":"hidden"},{"k":"b","who":"u","label":"visible"}]}),"dim").unwrap();
        let mut model = security();
        model["entities"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"dim","fields":[{"name":"k"},{"name":"who"},{"name":"label"}]}));
        model["relationships"] =
            json!([{"from_entity":"fact","to_entity":"dim","from_fields":["k"],"to_fields":["k"]}]);
        model["rls_intents"] = json!([
            {"entity":"dim","expression":dim_policy},
            {"entity":"fact","expression":fact_policy},
        ]);
        let f = store
            .prepare("tenant", "fact", dataset(), None)
            .await
            .unwrap();
        let d = store.prepare("tenant", "dim", dim, None).await.unwrap();
        let mut reads = Reads::new(vec![f, d], model, false);
        reads.roles = BTreeSet::from(["data_role:Region".into()]);
        let service =
            QueryService::new(Arc::new(reads), Some(store), engine(&root, 10), 1).unwrap();
        let mut q = totals();
        q.select[0].expression = Expression {
            entity: "dim".into(),
            ..Expression::field("label")
        };
        q.group_by[0] = q.select[0].expression.clone();
        let result = service
            .execute_query("tenant", "v1", q, Some(&principal("u")), None)
            .await
            .unwrap();
        assert_eq!(result.encode().unwrap()["rows"], expected["rows"]);
    }
}
#[tokio::test]
async fn a_viewer_without_a_role_is_refused_only_where_rows_are_hidden() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let duck = engine(&root, 10);
    let mut snapshots = Vec::new();
    let mut entities = Vec::new();
    for name in ["fact", "free", "shut"] {
        let mut data = dataset();
        data.name = name.into();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
        entities
            .push(json!({"name":name,"fields":[{"name":"owner"},{"name":"k"},{"name":"amount"}]}));
    }
    let own = json!({"kind":"binary","op":"and","children":[member("Región"),
        {"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"owner"},{"kind":"principal"}]}]});
    let model = json!({"entities":entities,"rls_intents":[
        {"entity":"fact","expression":own},
        {"entity":"shut","expression":{"kind":"literal","value":false,"data_type":"boolean"}}]});
    let count = |source: &str| {
        query(
            json!({"from_datasource":source,"select":[{"alias":"n","expression":
            {"kind":"agg","name":"count","children":[{"kind":"field_ref","name":"k"}]}}]}),
        )
    };
    let run = async |member: bool, viewer: &str, queries: Vec<QuerySpec>| {
        let mut reads = Reads::new(snapshots.clone(), model.clone(), false);
        reads.roles = BTreeSet::from(["data_role_assigned:Región".into()]);
        if member {
            reads.roles.insert("data_role:Región".into());
        }
        QueryService::new(Arc::new(reads), Some(store.clone()), duck.clone(), 100)
            .unwrap()
            .execute_query_batch("tenant", "v1", queries, Some(&principal(viewer)), None)
            .await
            .unwrap()
    };
    let rows = |result: &ServiceResult<Dataset>| {
        result.as_ref().unwrap().encode().unwrap()["rows"].clone()
    };
    for (member, viewer, counted, grouped) in [
        (false, "u", json!(null), json!(null)),
        (
            true,
            "u",
            json!([{"n":3}]),
            json!([{"k":"b","total":5},{"k":"a","total":5}]),
        ),
        (true, "z", json!([{"n":0}]), json!([])),
        (false, "u", json!(null), json!(null)),
    ] {
        let asked = vec![
            count("fact"),
            count("free"),
            totals(),
            count("shut"),
            count("fact"),
        ];
        let batch = run(member, viewer, asked).await;
        assert_eq!(rows(&batch[1]), json!([{"n":4}]));
        assert_eq!(rows(&batch[3]), json!([{"n":0}]));
        if member {
            assert_eq!(rows(&batch[0]), counted);
            assert_eq!(rows(&batch[2]), grouped);
            continue;
        }
        for at in [0, 2, 4] {
            let refused = batch[at].as_ref().unwrap_err();
            assert_eq!(
                (refused.status, refused.code.as_str()),
                (403, "DATA_ROLE_REQUIRED")
            );
            assert_eq!(
                refused.message,
                "The rows are hidden because the viewer has no data role."
            );
        }
    }
    let mut unknown = totals();
    unknown.select[0].expression = Expression::field("nope");
    unknown.group_by[0] = Expression::field("nope");
    let wrong = run(false, "u", vec![unknown]).await;
    assert_eq!(wrong[0].as_ref().unwrap_err().code, "BAD_REQUEST");
}
#[test]
fn a_viewer_without_limits_needs_no_related_rows() {
    let own = json!({"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"who"},{"kind":"principal"}]});
    let limited = json!({"kind":"binary","op":"or","children":[
        {"kind":"binary","op":"and","children":[member("Mine"),own]},member("All")]});
    let excluded = json!({"kind":"binary","op":"and","children":[
        {"kind":"principal","name":"data_role_assigned:Blocked","data_type":"boolean"},
        {"kind":"unary","op":"not","children":[member("Blocked")]}]});
    let model: SemanticModel = serde_json::from_value(json!({
        "entities":[{"name":"fact","fields":[]},{"name":"dim","fields":[]},{"name":"alone","fields":[]}],
        "relationships":[{"from_entity":"fact","to_entity":"dim","from_fields":["k"],"to_fields":["k"]}],
        "rls_intents":[{"entity":"dim","expression":limited},{"entity":"fact","expression":excluded}],
    }))
    .unwrap();
    assert!(rls::uses_roles(&model));
    let resolve = |roles: &[&str]| {
        rls::for_viewer(
            &model,
            &roles.iter().map(|role| (*role).to_owned()).collect(),
        )
        .rls_intents
        .into_iter()
        .map(|policy| {
            (
                policy.entity,
                policy.expression.kind,
                policy.expression.value,
            )
        })
        .collect::<Vec<_>>()
    };
    let literal =
        |entity: &str, value: bool| (entity.to_owned(), "literal".to_owned(), json!(value));
    assert_eq!(
        resolve(&["data_role:All", "data_role_assigned:Blocked"]),
        [literal("dim", true), literal("fact", true)]
    );
    assert_eq!(
        resolve(&["data_role:Mine", "data_role_assigned:Blocked"]),
        [
            ("dim".into(), "binary".into(), Value::Null),
            literal("fact", true)
        ]
    );
    assert_eq!(
        resolve(&["data_role:All"]),
        [
            literal("dim", true),
            literal("fact", false),
            literal("dim", false)
        ]
    );
}
#[tokio::test]
async fn unrestricted_roles_keep_unmatched_rows_and_every_engine_denies_the_rest() {
    let own = json!({"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"who"},{"kind":"principal"}]});
    let limited = json!({"kind":"binary","op":"or","children":[
        {"kind":"binary","op":"and","children":[member("Mine"),own]},member("All")]});
    let absolute =
        json!({"kind":"func","name":"abs","children":[{"kind":"field_ref","name":"amount"}]});
    let amount = json!({"kind":"field_ref","name":"amount"});
    let label = json!({"kind":"field_ref","entity":"dim","name":"label"});
    for (operand, role, open, expected) in [
        (
            &amount,
            "All",
            true,
            json!([[null, 1], ["hidden", 5], ["visible", 605]]),
        ),
        (
            &absolute,
            "All",
            true,
            json!([[null, 1], ["hidden", 5], ["visible", 605]]),
        ),
        (&amount, "Mine", true, json!([["visible", 605]])),
        (&absolute, "Mine", true, json!([["visible", 605]])),
        (&amount, "All", false, json!([])),
        (&absolute, "All", false, json!([])),
    ] {
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let dim = decode_dataset(&json!({"name":"dim","columns":["k","who","label"],"rows":[{"k":"a","who":"v","label":"hidden"},{"k":"b","who":"u","label":"visible"}]}),"dim").unwrap();
        let mut model = security();
        let entities = model["entities"].as_array_mut().unwrap();
        entities
            .push(json!({"name":"dim","fields":[{"name":"k"},{"name":"who"},{"name":"label"}]}));
        entities.push(json!({"name":"far","fields":[{"name":"k"}]}));
        model["relationships"] = json!([
            {"from_entity":"fact","to_entity":"dim","from_fields":["k"],"to_fields":["k"]},
            {"from_entity":"fact","to_entity":"far","from_fields":["k"],"to_fields":["k"]},
        ]);
        model["rls_intents"] = json!([{"entity":"dim","expression":limited}]);
        if !open {
            model["rls_intents"]
                .as_array_mut()
                .unwrap()
                .push(json!({"entity":"far","expression":member("Nobody")}));
        }
        let snapshots = vec![
            store
                .prepare("tenant", "fact", dataset(), None)
                .await
                .unwrap(),
            store.prepare("tenant", "dim", dim, None).await.unwrap(),
        ];
        let mut reads = Reads::new(snapshots, model, false);
        reads.roles = BTreeSet::from([format!("data_role:{role}")]);
        let service =
            QueryService::new(Arc::new(reads), Some(store), engine(&root, 10), 100).unwrap();
        let q = query(
            json!({"from_datasource":"fact","select":[{"expression":label,"alias":"label"},{"expression":{"kind":"agg","name":"sum","children":[operand]},"alias":"total"}],"group_by":[label]}),
        );
        let result = service
            .execute_query("tenant", "v1", q, Some(&principal("u")), None)
            .await
            .unwrap()
            .encode()
            .unwrap();
        let mut rows = result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| json!([row["label"], row["total"]]))
            .collect::<Vec<_>>();
        rows.sort_by_key(Value::to_string);
        let mut expected = expected.as_array().unwrap().clone();
        expected.sort_by_key(Value::to_string);
        assert_eq!(rows, expected, "{role} {operand}");
    }
}
#[tokio::test]
async fn unrelated_security_cannot_be_removed_by_a_lookup_filter() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let dim=decode_dataset(&json!({"name":"dim","columns":["k","who","label"],"rows":[{"k":"a","who":"v","label":"hidden"},{"k":"b","who":"u","label":"visible"}]}),"dim").unwrap();
    let mut model = security();
    model["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"dim","fields":[{"name":"k"},{"name":"who"},{"name":"label"}]}));
    model["relationships"] =
        json!([{"from_entity":"fact","to_entity":"dim","from_fields":["k"],"to_fields":["k"]}]);
    model["rls_intents"][0]["entity"] = json!("dim");
    model["rls_intents"][0]["expression"]["children"][0]["name"] = json!("who");
    let f = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let d = store.prepare("tenant", "dim", dim, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![f, d], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let mut q = totals();
    q.select[0].expression = Expression {
        entity: "dim".into(),
        ..Expression::field("label")
    };
    q.group_by[0] = q.select[0].expression.clone();
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap()["rows"],
        json!([{"label":"visible","total":605}])
    );
}
#[tokio::test]
async fn a_many_to_many_table_filters_without_fanning_out_or_sharing_its_columns() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "fact",
            json!({"name":"fact","columns":["k","amount"],"rows":[
                {"k":1,"amount":10},{"k":1,"amount":20},{"k":2,"amount":30},{"k":null,"amount":40}]}),
        ),
        (
            "tags",
            json!({"name":"tags","columns":["k","label"],"rows":[
                {"k":1,"label":"a"},{"k":1,"label":"a"},{"k":2,"label":"b"},{"k":null,"label":"a"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let total = json!({"kind":"agg","name":"sum","children":[field("", "amount")]});
    let count = json!({"kind":"agg","name":"count","children":[field("", "amount")]});
    let sorted = |name: &str| json!([{"expression":field("", name),"direction":"asc"}]);
    let model = json!({"entities":[
        {"name":"fact","fields":[{"name":"k"},{"name":"amount"}]},
        {"name":"tags","fields":[{"name":"k"},{"name":"label"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"tags","from_fields":["k"],"to_fields":["k"],
            "cardinality":"many_to_many","cross_filter":"both"}]});
    let grouped = |label: Option<&str>| {
        let mut raw = json!({"from_datasource":"fact","group_by":[field("", "k")],
            "select":[{"alias":"k","expression":field("", "k")},{"alias":"total","expression":total},
                {"alias":"n","expression":count}],"sort_by":sorted("k")});
        if let Some(label) = label {
            raw["filters"] =
                json!([{"op":"eq","expression":field("tags", "label"),"values":[label]}]);
        }
        query(raw)
    };
    let service = |model: Value| {
        let reads = Arc::new(Reads::new(snapshots.clone(), model, false));
        QueryService::new(reads, Some(store.clone()), engine(&root, 50), 1).unwrap()
    };
    let rows = |result: ServiceResult<Dataset>| result.unwrap().encode().unwrap()["rows"].clone();
    let plain = service(model.clone());
    let listed = json!({"from_datasource":"fact","select":[{"alias":"k","expression":field("", "k")},
        {"alias":"amount","expression":field("", "amount")}],"sort_by":sorted("amount"),
        "filters":[{"op":"eq","expression":field("tags", "label"),"values":["a"]}]});
    assert_eq!(
        rows(
            plain
                .execute_query("tenant", "v1", query(listed), None, None)
                .await
        ),
        json!([{"k":1,"amount":10},{"k":1,"amount":20}])
    );
    for (label, expected) in [
        (Some("a"), json!([{"k":1,"total":30,"n":2}])),
        (Some("b"), json!([{"k":2,"total":30,"n":1}])),
        (Some("z"), json!([])),
        (
            None,
            json!([{"k":1,"total":30,"n":2},{"k":2,"total":30,"n":1},{"k":null,"total":40,"n":1}]),
        ),
    ] {
        let result = plain
            .execute_query("tenant", "v1", grouped(label), None, None)
            .await;
        assert_eq!(rows(result), expected, "{label:?}");
    }
    let shared = json!({"from_datasource":"fact","select":[{"alias":"k","expression":field("", "k")},
        {"alias":"label","expression":field("tags", "label")}]});
    let refused = plain
        .execute_query("tenant", "v1", query(shared), None, None)
        .await
        .unwrap_err();
    assert_eq!(
        (refused.status, refused.code.as_str()),
        (422, "UNSUPPORTED_QUERY")
    );
    let mut policy = model.clone();
    policy["rls_intents"] = json!([{"entity":"tags","roles":["owners"],"expression":
        {"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"label"},{"kind":"literal","value":"a"}]}}]);
    let guarded = service(policy)
        .execute_query("tenant", "v1", grouped(None), Some(&principal("u")), None)
        .await;
    assert_eq!(rows(guarded), json!([{"k":1,"total":30,"n":2}]));
    let tagged = json!({"from_datasource":"tags","select":[{"alias":"label","expression":field("", "label")}],
        "sort_by":sorted("label"),
        "filters":[{"op":"gte","expression":field("fact", "amount"),"values":[10]}]});
    assert_eq!(
        rows(
            plain
                .execute_query("tenant", "v1", query(tagged.clone()), None, None)
                .await
        ),
        json!([{"label":"a"},{"label":"a"},{"label":"b"}])
    );
    let mut unique = model.clone();
    unique["relationships"][0]["cardinality"] = json!("many_to_one");
    let refused = service(unique)
        .execute_query("tenant", "v1", query(tagged), None, None)
        .await
        .unwrap_err();
    assert_eq!(
        refused.message,
        "Duplicate key violates one-side relationship uniqueness."
    );
}
#[tokio::test]
async fn a_single_many_to_many_table_filters_one_way_and_keeps_its_policies() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    let mut held = BTreeMap::new();
    for (name, raw) in [
        (
            "fact",
            json!({"name":"fact","columns":["k","amount"],"rows":[
                {"k":1,"amount":10},{"k":1,"amount":20},{"k":2,"amount":30},{"k":null,"amount":40}]}),
        ),
        (
            "tags",
            json!({"name":"tags","columns":["k","label"],"rows":[
                {"k":1,"label":"a"},{"k":1,"label":"a"},{"k":2,"label":"b"},{"k":null,"label":"c"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        held.insert(name.to_owned(), Arc::new(data.clone()));
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let held = Arc::new(held);
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let model = |direction: Option<&str>, policy: Option<Value>| {
        let mut link = json!({"from_entity":"fact","to_entity":"tags","from_fields":["k"],"to_fields":["k"],
            "cardinality":"many_to_many"});
        if let Some(direction) = direction {
            link["cross_filter"] = json!(direction);
        }
        json!({"entities":[
            {"name":"fact","fields":[{"name":"k"},{"name":"amount"}]},
            {"name":"tags","fields":[{"name":"k"},{"name":"label"}]}],
            "relationships":[link],"rls_intents":policy.into_iter().collect::<Vec<_>>()})
    };
    let own = |entity: &str, name: &str, value: Value| {
        json!({"entity":entity,"roles":["owners"],"expression":{"kind":"binary","op":"eq","children":[
            {"kind":"field_ref","name":name},{"kind":"literal","value":value}]}})
    };
    let amounts = query(json!({"from_datasource":"fact",
        "select":[{"alias":"amount","expression":field("", "amount")}],
        "sort_by":[{"expression":field("", "amount"),"direction":"asc"}],
        "filters":[{"op":"eq","expression":field("tags", "label"),"values":["a"]}]}));
    let labels = |clause: &str, least: i64| {
        let mut raw = json!({"from_datasource":"tags",
            "select":[{"alias":"label","expression":field("", "label")}],
            "sort_by":[{"expression":field("", "label"),"direction":"asc"}]});
        raw[clause] = json!([{"op":"gte","expression":field("fact", "amount"),"values":[least]}]);
        query(raw)
    };
    let service = |model: Value| {
        let reads = Arc::new(Reads::new(snapshots.clone(), model, false));
        QueryService::new(reads, Some(store.clone()), engine(&root, 50), 1).unwrap()
    };
    let every = json!([{"label":"a"},{"label":"a"},{"label":"b"},{"label":"c"}]);
    let second = json!([{"label":"b"}]);
    for (direction, expected) in [
        (Some("single"), &every),
        (Some("both"), &second),
        (None, &second),
    ] {
        let model = model(direction, None);
        let runner = MemoryVisualRunner {
            model: Arc::new(serde_json::from_value(model.clone()).unwrap()),
            datasets: held.clone(),
            parameters: Default::default(),
            limits: Default::default(),
            forecasts: None,
        };
        let service = service(model);
        for (q, expected) in [
            (amounts.clone(), &json!([{"amount":10},{"amount":20}])),
            (labels("filters", 30), expected),
            (labels("selections", 30), expected),
        ] {
            for result in [
                runner.execute_query(q.clone()).await,
                service
                    .execute_query("tenant", "v1", q.clone(), None, None)
                    .await,
            ] {
                assert_eq!(
                    &result.unwrap().encode().unwrap()["rows"],
                    expected,
                    "{direction:?}"
                );
            }
        }
    }
    for (direction, policy, q, expected) in [
        (
            "single",
            own("fact", "amount", json!(30)),
            labels("filters", 10),
            &second,
        ),
        (
            "single",
            own("fact", "amount", json!(30)),
            labels("filters", 99),
            &second,
        ),
        (
            "both",
            own("fact", "amount", json!(30)),
            labels("filters", 10),
            &second,
        ),
        (
            "both",
            own("fact", "amount", json!(30)),
            labels("filters", 99),
            &json!([]),
        ),
        (
            "single",
            own("tags", "label", json!("b")),
            amounts.clone(),
            &json!([]),
        ),
    ] {
        let guarded = service(model(Some(direction), Some(policy)))
            .execute_query("tenant", "v1", q, Some(&principal("u")), None)
            .await;
        assert_eq!(
            &guarded.unwrap().encode().unwrap()["rows"],
            expected,
            "{direction}"
        );
    }
    let mut unknown = labels("filters", 30);
    unknown.filters[0].expression.name = "missing".into();
    let error = service(model(Some("single"), None))
        .execute_query("tenant", "v1", unknown, None, None)
        .await
        .unwrap_err();
    assert_eq!(error.status, 400);
}
#[tokio::test]
async fn a_two_hop_chain_keeps_rows_that_stop_at_either_hop() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "orders",
            json!({"name":"orders","columns":["id","region_id","amount"],"rows":[
                {"id":1,"region_id":10,"amount":10},{"id":2,"region_id":10,"amount":20},
                {"id":3,"region_id":20,"amount":30},{"id":4,"region_id":30,"amount":40},
                {"id":5,"region_id":null,"amount":50}]}),
        ),
        (
            "regions",
            json!({"name":"regions","columns":["id","name","country_id"],"rows":[
                {"id":10,"name":"North","country_id":100},{"id":20,"name":"South","country_id":999}]}),
        ),
        (
            "countries",
            json!({"name":"countries","columns":["id","name"],"rows":[{"id":100,"name":"West"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let country = field("countries", "name");
    let region = field("regions", "name");
    let model = json!({"entities":[
        {"name":"orders","fields":[{"name":"id"},{"name":"region_id"},{"name":"amount"}]},
        {"name":"regions","fields":[{"name":"id"},{"name":"name"},{"name":"country_id"}]},
        {"name":"countries","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[
            {"from_entity":"orders","to_entity":"regions","from_fields":["region_id"],"to_fields":["id"]},
            {"from_entity":"regions","to_entity":"countries","from_fields":["country_id"],"to_fields":["id"]}]});
    let mut policy = model.clone();
    policy["rls_intents"] = json!([{"entity":"countries","roles":["owners"],"expression":
        {"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"name"},{"kind":"literal","value":"West"}]}}]);
    let grouped = json!({"from_datasource":"orders","group_by":[country.clone(), region.clone()],
        "select":[{"alias":"country","expression":country},{"alias":"region","expression":region},
            {"alias":"total","expression":{"kind":"agg","name":"sum","children":[field("orders", "amount")]}}],
        "sort_by":[{"expression":{"kind":"field_ref","name":"country"},"direction":"asc"},
            {"expression":{"kind":"field_ref","name":"region"},"direction":"asc"}]});
    let west = json!([{"id":1,"region":"North","country":"West"},{"id":2,"region":"North","country":"West"}]);
    let rows = |result: ServiceResult<Dataset>| result.unwrap().encode().unwrap()["rows"].clone();
    for (guarded, grouped_rows, detail_rows) in [
        (
            false,
            json!([{"country":"West","region":"North","total":30},{"country":null,"region":"South","total":30},
                {"country":null,"region":null,"total":90}]),
            json!([{"id":1,"region":"North","country":"West"},{"id":2,"region":"North","country":"West"},
                {"id":3,"region":"South","country":null},{"id":4,"region":null,"country":null},
                {"id":5,"region":null,"country":null}]),
        ),
        (
            true,
            json!([{"country":"West","region":"North","total":30}]),
            west.clone(),
        ),
    ] {
        let reads = Arc::new(Reads::new(
            snapshots.clone(),
            if guarded {
                policy.clone()
            } else {
                model.clone()
            },
            false,
        ));
        let service = QueryService::new(reads, Some(store.clone()), engine(&root, 50), 1).unwrap();
        let detail = json!({"from_datasource":"orders","select":[
            {"alias":"id","expression":field("orders", "id")},{"alias":"region","expression":region},
            {"alias":"country","expression":country}],
            "sort_by":[{"expression":{"kind":"field_ref","name":"id"},"direction":"asc"}]});
        let mut filtered = detail.clone();
        filtered["filters"] = json!([{"op":"eq","expression":country,"values":["West"]}]);
        for (q, expected) in [
            (grouped.clone(), grouped_rows),
            (detail, detail_rows),
            (filtered, west.clone()),
        ] {
            let result = service
                .execute_query("tenant", "v1", query(q), Some(&principal("u")), None)
                .await;
            assert_eq!(rows(result), expected, "policy {guarded}");
        }
    }
}
#[tokio::test]
async fn lookup_keys_cover_every_column_the_one_side_and_the_physical_type() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let sorted = |name: &str| json!([{"expression":field("", name),"direction":"asc"}]);
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "sales",
            json!({"name":"sales","columns":["country","channel","amount"],"rows":[
                {"country":"PE","channel":"web","amount":10},{"country":"PE","channel":null,"amount":20},
                {"country":null,"channel":"web","amount":30},{"country":"CL","channel":"web","amount":40}]}),
        ),
        (
            "plans",
            json!({"name":"plans","columns":["country","channel","goal"],"rows":[
                {"country":"PE","channel":"web","goal":1},{"country":"PE","channel":null,"goal":2},
                {"country":null,"channel":"web","goal":3},{"country":"CL","channel":"web","goal":4}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let model = json!({"entities":[
        {"name":"sales","fields":[{"name":"country"},{"name":"channel"},{"name":"amount"}]},
        {"name":"plans","fields":[{"name":"country"},{"name":"channel"},{"name":"goal"}]}],
        "relationships":[{"from_entity":"sales","to_entity":"plans","from_fields":["country","channel"],
            "to_fields":["country","channel"]}]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store.clone()), engine(&root, 50), 1).unwrap();
    let paired = query(json!({"from_datasource":"sales","select":[
        {"alias":"country","expression":field("", "country")},{"alias":"channel","expression":field("", "channel")},
        {"alias":"amount","expression":field("", "amount")},{"alias":"goal","expression":field("plans", "goal")}],
        "sort_by":sorted("amount")}));
    assert_eq!(
        service
            .execute_query("tenant", "v1", paired, None, None)
            .await
            .unwrap()
            .encode()
            .unwrap()["rows"],
        json!([{"country":"PE","channel":"web","amount":10,"goal":1},
            {"country":"PE","channel":null,"amount":20,"goal":null},
            {"country":null,"channel":"web","amount":30,"goal":null},
            {"country":"CL","channel":"web","amount":40,"goal":4}])
    );
    let extra = decode_dataset(
        &json!({"name":"extra","columns":["id","label"],"rows":[{"id":1,"label":"A"},{"id":2,"label":"B"}]}),
        "extra",
    )
    .unwrap();
    let extra = store.prepare("tenant", "extra", extra, None).await.unwrap();
    let one_to_one = json!({"entities":[
        {"name":"fact","fields":[{"name":"id"},{"name":"amount"}]},
        {"name":"extra","fields":[{"name":"id"},{"name":"label"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"extra","from_fields":["id"],"to_fields":["id"],
            "cardinality":"one_to_one"}]});
    let paired = json!({"from_datasource":"fact","select":[
        {"alias":"id","expression":field("", "id")},{"alias":"amount","expression":field("", "amount")},
        {"alias":"label","expression":field("extra", "label")}],"sort_by":sorted("amount")});
    for (ids, expected) in [
        (
            json!([1, null, null]),
            json!([{"id":1,"amount":10,"label":"A"},{"id":null,"amount":20,"label":null},
                {"id":null,"amount":30,"label":null}]),
        ),
        (json!([1, 1, null]), json!(null)),
    ] {
        let rows: Vec<_> = ids
            .as_array()
            .unwrap()
            .iter()
            .zip([10, 20, 30])
            .map(|(id, amount)| json!({"id":id,"amount":amount}))
            .collect();
        let fact = decode_dataset(
            &json!({"name":"fact","columns":["id","amount"],"rows":rows}),
            "fact",
        )
        .unwrap();
        let fact = store.prepare("tenant", "fact", fact, None).await.unwrap();
        let reads = Arc::new(Reads::new(
            vec![fact, extra.clone()],
            one_to_one.clone(),
            false,
        ));
        let service = QueryService::new(reads, Some(store.clone()), engine(&root, 50), 1).unwrap();
        let result = service
            .execute_query("tenant", "v1", query(paired.clone()), None, None)
            .await;
        if expected.is_null() {
            assert_eq!(
                result.unwrap_err().message,
                "Duplicate fact key violates one-to-one relationship."
            );
        } else {
            assert_eq!(result.unwrap().encode().unwrap()["rows"], expected);
        }
    }
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "fact",
            json!({"name":"fact","columns":["id","amount"],"rows":[{"id":1,"amount":10}]}),
        ),
        (
            "dim",
            json!({"name":"dim","columns":["id","label"],"rows":[{"id":"1","label":"A"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let typed = json!({"entities":[
        {"name":"fact","fields":[{"name":"id"},{"name":"amount"}]},
        {"name":"dim","fields":[{"name":"id"},{"name":"label"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"dim","from_fields":["id"],"to_fields":["id"]}]});
    let reads = Arc::new(Reads::new(snapshots, typed, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 1).unwrap();
    let mixed = query(json!({"from_datasource":"fact","select":[
        {"alias":"amount","expression":field("", "amount")},
        {"alias":"label","expression":field("dim", "label")}]}));
    let refused = service
        .execute_query("tenant", "v1", mixed, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        refused.message,
        "Relationship keys require identical physical types."
    );
}
#[tokio::test]
async fn a_name_missing_from_the_model_is_reported_as_the_callers_mistake() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let fact = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let mut model = security();
    model["rls_intents"] = json!([]);
    let reads = Arc::new(Reads::new(vec![fact], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let mut field = totals();
    field.select[0].expression = Expression::field("nope");
    field.group_by[0] = field.select[0].expression.clone();
    let mut source = totals();
    source.from_datasource = "elsewhere".into();
    for (query, expected) in [
        (field, "Field 'nope' is not defined in 'fact'."),
        (
            source,
            "Data source 'elsewhere' is not defined in the model.",
        ),
    ] {
        let failure = service
            .execute_query("tenant", "v1", query, Some(&principal("u")), None)
            .await
            .unwrap_err();
        assert_eq!((failure.status, failure.message.as_str()), (400, expected));
    }
}
#[test]
fn queried_tables_follow_metric_owners_and_calculated_fields() {
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let total =
        |entity: &str| json!({"kind":"agg","name":"sum","children":[field(entity, "amount")]});
    let entities: Vec<Value> = ["fact", "sales", "price", "stock", "spare"]
        .iter()
        .map(|name| {
            json!({"name":name,"fields":[{"name":"amount"},
                {"name":"priced","expression":field("price", "amount")},
                {"name":"nested","expression":field("", "priced")},
                {"name":"listed","expression":{"kind":"set_membership","entity":"nested","name":"s"}},
                {"name":"named","expression":{"kind":"lookup_map","name":"priced","value":{"a":"b"}}},
                {"name":"again","expression":field("", "again")}]})
        })
        .collect();
    let model: SemanticModel = serde_json::from_value(json!({"entities":entities,"metrics":[
        {"name":"owned","entity":"sales","expression":total("")},
        {"name":"free","expression":total("")},
        {"name":"through","entity":"sales","expression":{"kind":"measure_ref","name":"free"}},
        {"name":"elsewhere","entity":"spare","expression":total("stock")}]}))
    .unwrap();
    let measure = |name: &str| json!({"kind":"measure_ref","name":name});
    for (expressions, expected) in [
        (vec![field("", "amount")], vec!["fact"]),
        (vec![measure("owned")], vec!["fact", "sales"]),
        (vec![measure("free")], vec!["fact"]),
        (
            vec![measure("free"), measure("through")],
            vec!["fact", "sales"],
        ),
        (vec![measure("elsewhere")], vec!["fact", "stock"]),
        (vec![field("", "nested")], vec!["fact", "price"]),
        (vec![field("", "listed")], vec!["fact", "price"]),
        (vec![field("", "named")], vec!["fact", "price"]),
        (vec![field("stock", "again")], vec!["fact", "stock"]),
    ] {
        let select: Vec<Value> = expressions
            .iter()
            .map(|expression| json!({"expression":expression}))
            .collect();
        let q = query(json!({"from_datasource":"fact","select":select}));
        let found: Vec<String> = queried_entities(&model, &q).into_iter().collect();
        assert_eq!(found, expected);
    }
}
#[tokio::test]
async fn hidden_or_filtered_text_does_not_break_a_visible_conversion() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let raw = json!({"name":"fact","columns":["k","amount","owner"],"rows":[
        {"k":"2","amount":1,"owner":"u"},{"k":"3","amount":1,"owner":"u"},
        {"k":"2.5","amount":1,"owner":"v"}]});
    let data = decode_dataset(&raw, "fact").unwrap();
    let snap = store.prepare("tenant", "fact", data, None).await.unwrap();
    let mut whole = json!({"kind":"func","name":"to_integer","op":"exact",
        "children":[{"kind":"field_ref","name":"k"}]});
    for _ in 0..12 {
        whole = json!({"kind":"binary","op":"add",
            "children":[whole, {"kind":"literal","value":1}]});
    }
    let q = query(json!({"from_datasource":"fact","select":[{"alias":"total",
        "expression":{"kind":"agg","name":"sum","children":[whole]}}]}));
    let reads = Arc::new(Reads::new(vec![snap], security(), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    for _ in 0..2 {
        let seen = service
            .execute_query("tenant", "v1", q.clone(), Some(&principal("u")), None)
            .await
            .unwrap();
        assert_eq!(seen.encode().unwrap()["rows"], json!([{"total":29}]));
    }
    let refused = service
        .execute_query("tenant", "v1", q, Some(&principal("v")), None)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "SEMANTIC_RLS_UNAVAILABLE");
}
