use super::*;

fn options(healthcare: bool) -> Options {
    Options {
        healthcare,
        seed: 42,
        days: 1,
        clinic: None,
        audit: None,
        profiles: profiles::Profiles::default(),
    }
}

async fn call(adapter: &Adapter, name: &str, args: Value) -> Result<Value, String> {
    let mut args = args.as_object().unwrap().clone();
    args.insert("project_id".into(), json!(adapter.store.project));
    adapter.invoke(name, args).await
}

fn capacity() -> Value {
    json!({"from_datasource":"capacity_slots","select":[{"alias":"capacity","expression":{"kind":"measure_ref","name":"capacity"}}]})
}

#[test]
fn cli_accepts_legacy_launch_and_refuses_invalid_scope() {
    let args = [
        "healthcare".into(),
        std::env::current_exe().unwrap().into_os_string(),
        "--seed=0".into(),
        "--days".into(),
        "366".into(),
    ];
    let parsed = Options::parse(args.into_iter()).unwrap();
    assert_eq!((parsed.seed, parsed.days), (0, 366));
    for args in [
        vec!["intelligence"],
        vec!["healthcare", "--days", "0"],
        vec!["healthcare", "--days", "367"],
        vec!["healthcare", "--seed", "4294967296"],
        vec!["healthcare", "--clinic", "synthetic-network"],
        vec!["healthcare", "--relationships-profile", "unused"],
    ] {
        assert!(Options::parse(args.into_iter().map(OsString::from)).is_none());
    }
}

#[test]
fn profile_fingerprints_match_independent_python_generators() {
    let dir = tempfile::tempdir().unwrap();
    let fields = json!([
        {"field":"amount","role":"financial_amount","magnitude_shares":{"abs_1e9_plus":0.5,"abs_below_1e1":0.5},"sign_shares":{"negative":0.25,"positive":0.75}},
        {"field":"clinic","role":"category","categories_at_least_20":3},
        {"field":"episode","role":"episode_identifier","distinct_rounded_20":20},
        {"field":"date","role":"date_candidate","supported_month_span":["2025-01","2025-06"]}
    ]);
    let revenue = json!({"source_sha256":"a".repeat(64),"minimum_group_size":20,"shares_rounded_to":0.1,
        "extracts":[{"extract_index":2,"extract_sha256":"b".repeat(64),"tables":[{"columns":[{"name":"amount"},{"name":"clinic"},{"name":"episode"},{"name":"date"}],"profiles":fields,"row_count":100}]}]});
    let structure = |template: &str| {
        let template: Value = serde_json::from_str(template).unwrap();
        json!({"kind":"structure_only_profile","source_hashes":["a".repeat(64)],"views":template["views"]})
    };
    for (flag, input, digest) in [
        (
            "--source-profile",
            revenue,
            "7e89ebdeb0c8ee4726699a7ef4c80881ff8d9dd29ea0544782b7f3e9955ff23a",
        ),
        (
            "--supply-chain-profile",
            structure(include_str!("../../../fixtures/supply.json")),
            "2bea23f5d3895499a94fbccfef7c23bbeffac95b8376ca9f875727b81cae9fb2",
        ),
        (
            "--camadas-profile",
            structure(include_str!("../../../fixtures/camadas.json")),
            "faa7871a14bad20e277f74c06e0fdada1c07be9c938f24d5ca5aad47dfd81423",
        ),
    ] {
        let path = dir.path().join(flag);
        fs::write(&path, input.to_string()).unwrap();
        let args = [
            "healthcare".into(),
            flag.into(),
            path.into_os_string(),
            "--rows".into(),
            "41".into(),
        ];
        let fixture = healthcare(&Options::parse(args.into_iter()).unwrap()).unwrap();
        assert_eq!(fixture.fingerprint.unwrap()["sha256"], digest, "{flag}");
        assert_eq!(
            fixture
                .datasets
                .values()
                .map(|d| d.rows.len())
                .sum::<usize>(),
            41
        );
    }
}

#[tokio::test]
async fn intelligence_filters_before_aggregation_and_only_audits_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calls.jsonl");
    let make = || Options {
        audit: Some(path.clone()),
        ..options(false)
    };
    let demo = Adapter::start(make()).await.unwrap();
    let query = json!({"from_datasource":"orders","select":[{"alias":"private_alias","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"orders","name":"amount"}]}}]});
    let snapshot = call(&demo, "analysis_query", json!({"query":query}))
        .await
        .unwrap();
    assert_eq!(snapshot["rows"], json!([{"private_alias":12+8}]));
    let args = json!({"snapshot_id":snapshot["snapshot_id"]});
    assert_eq!(
        snapshot,
        call(&demo, "analysis_get_snapshot", args.clone())
            .await
            .unwrap()
    );
    let replay = call(&demo, "analysis_replay", args).await.unwrap();
    assert_eq!(snapshot["rows"], replay["rows"]);
    assert_ne!(snapshot["snapshot_id"], replay["snapshot_id"]);
    let hits = call(&demo, "knowledge_search", json!({"search":"CPU"}))
        .await
        .unwrap();
    assert_eq!(hits["items"].as_array().unwrap().len(), 2);
    let rejected = call(
        &demo,
        "analysis_query",
        json!({"query":{"from_datasource":"orders","raw_sql":"do_not_log"}}),
    )
    .await;
    assert_eq!(rejected.unwrap_err(), "MCP_INVALID_ARGUMENT");
    assert!(Adapter::start(make()).await.is_err());
    let log = fs::read_to_string(path).unwrap();
    assert_eq!(log.lines().count(), 5);
    for line in log.lines() {
        let entry: Value = serde_json::from_str(line).unwrap();
        assert!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .all(|k| matches!(k.as_str(), "tool" | "timestamp_utc" | "error_code"))
        );
    }
    assert!(!log.contains("private_alias") && !log.contains("do_not_log"));
}

#[tokio::test]
async fn generated_content_matches_python_and_governs_queries() {
    for (seed, days, digest, total) in [
        (
            42,
            1,
            "3501e76f8f79c879458f677abbf4e9845b5a3d3fe857abd8e378c0a88b356cd3",
            3001000,
        ),
        (
            0,
            2,
            "0421953db008c6e4fb2b6ef68c37e9f3ec4cb9b9bad7c307cbd3d89888beb4a9",
            5500000,
        ),
        (
            42,
            90,
            "fd6e798a4012bc5b5a24a18c6f5b841760a5586f61a89fc2ab085a4eae511053",
            236617000,
        ),
        (
            1847,
            90,
            "6071ee8b294d9aa3364ce8adac05c978d3f15b7dd0d63d5fbeeef2ac89d2f730",
            238812000,
        ),
        (
            u32::MAX,
            366,
            "67ad53164c38460f273ef76fabd0f37c810df6e1cfd1dace1d22d9e4022a13a1",
            949585000,
        ),
    ] {
        let demo = Adapter::start(Options {
            seed,
            days,
            ..options(true)
        })
        .await
        .unwrap();
        let context = call(&demo, "analysis_context", json!({})).await.unwrap();
        assert_eq!(context["demo_content_fingerprint"]["sha256"], digest);
        let result=call(&demo,"analysis_query",json!({"query":{"from_datasource":"capacity_slots","select":[{"alias":"revenue","expression":{"kind":"measure_ref","name":"revenue_clp"}}]}})).await.unwrap();
        assert_eq!(result["rows"], json!([{"revenue":total}]));
        let mut query = capacity();
        query["from_datasource"] = json!("forbidden");
        assert_eq!(
            call(&demo, "analysis_query", json!({"query":query}))
                .await
                .unwrap_err(),
            "MCP_INTERNAL_ERROR"
        );
        assert_eq!(
            call(
                &demo,
                "analysis_query",
                json!({"query":{"from_datasource":"capacity_slots"}})
            )
            .await
            .unwrap_err(),
            "MCP_INTERNAL_ERROR"
        );
    }
}

#[tokio::test]
async fn pending_proposal_round_trips_without_changing_the_head() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let demo = Adapter::start(Options {
        clinic: Some("CLINIC-B".into()),
        audit: Some(path.clone()),
        ..options(true)
    })
    .await
    .unwrap();
    let before = call(&demo, "inspect_project", json!({})).await.unwrap();
    let proposal = call(
        &demo,
        "analysis_propose_dashboard",
        json!({"title":"Clinic capacity","query":capacity()}),
    )
    .await
    .unwrap();
    assert_eq!(proposal["proposal"]["status"], "pending");
    assert_eq!(proposal["proposal"]["persisted"], true);
    assert_eq!(
        proposal["preview"]["base_checksum"],
        before["head"]["checksum"]
    );
    assert_eq!(proposal["snapshot"]["rows"], json!([{"capacity":4*8}]));
    let saved = demo.store.proposals.lock().await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].status, "pending");
    assert_eq!(
        saved[0].base_checksum,
        before["head"]["checksum"].as_str().unwrap()
    );
    drop(saved);
    assert_eq!(
        before,
        call(&demo, "inspect_project", json!({})).await.unwrap()
    );
    let doc = call(
        &demo,
        "knowledge_get_document",
        json!({"source_id":HEALTHCARE,"document_id":"definitions"}),
    )
    .await
    .unwrap();
    let definitions: Value = serde_json::from_str(doc["text"].as_str().unwrap()).unwrap();
    assert!(
        definitions["scheduled"]
            .as_str()
            .unwrap()
            .contains("scheduled_flag")
    );
    let log = fs::read_to_string(path).unwrap();
    assert!(!log.contains("Clinic capacity"));
    for line in log.lines() {
        let entry: Value = serde_json::from_str(line).unwrap();
        assert_eq!(entry.as_object().unwrap().len(), 4);
        assert_eq!(entry["kind"], "synthetic");
        assert_eq!(entry["outcome"], "ok");
    }
}
