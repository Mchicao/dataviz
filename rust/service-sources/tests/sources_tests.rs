use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::array::{
    BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array, StringArray,
};
use arrow_array::{Array, RecordBatch};
use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult, Version};
use dataviz_service_sources::{
    AlwaysAuthorized, AuthorizeGuard, Authorizer, CancelGuard, Clock, CredentialRef, Expression,
    InsertRunOutcome, JsonLimits, LocalJsonConnector, MAX_IMPORT_BYTES, MissedRunPolicy,
    NeverCancelled, PgFiniteDate, PgFiniteTimestamp, PgFiniteTimestamptz, PgNumeric, PhysicalField,
    PhysicalType, PostgresColumnInfo, PostgresConfig, PostgresConnectionFactory,
    PostgresExtractSession, PostgresSourceDirectory, PostgresSourceProfile, PostgresTableInfo,
    Predicate, PredicateValue, PreparationAction, PreparationRequest, PreparationResponse,
    PrincipalResolver, QuerySpec, ResourceRef, RunFailure, SaveScheduleParams, SecretResolver,
    SelectItem, SortDirection, SortKey, SourceDirectory, SourceKind, SyncAuthorizeGuard,
    TabularImportExecutor, TabularRefreshPoller, TabularRefreshRepository, TabularRefreshRun,
    TabularRefreshRunStatus, TabularRefreshSchedule, TabularRefreshService, TimestampUnit,
    TypedTable, VerifiedTlsPostgresFactory, arrow_schema, backoff_delay, binding_digest,
    canonical_frames_digest, check_schema_drift, compile_query, draft_version_id,
    failure_transition, import_idempotency_key, is_pgsrc_id, lease_valid, like_value_escape,
    neutral_type, plan_refresh_tick, prepare, preview_csv, read_csv_batches, refresh_run_id,
    sanitize_postgres_error, uuid_v5_url, validate_profile_admission, validate_schema,
};
use serde_json::json;

use dataviz_service_sources::ingest::json::read_json_bytes_batches;
use dataviz_service_sources::managed::traits::{RefreshImportCall, RefreshImportOutcome};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap()
}

fn sample_schema() -> Vec<PhysicalField> {
    vec![
        PhysicalField::new("id", PhysicalType::Int64, false),
        PhysicalField::new("text", PhysicalType::String, true),
        PhysicalField::decimal("amount", true, 20, 4),
    ]
}

#[test]
fn reference_digests_and_uuids_match_python() {
    let schema = sample_schema();
    let (empty_digest, empty_len) = canonical_frames_digest(&schema, &[]).unwrap();
    assert_eq!(empty_len, 384);
    assert_eq!(
        empty_digest,
        "da317f7cec8becad1010752364d0765f98842071ff9d32c199cc02b967aed773"
    );

    let table = read_csv_batches(
        b"id,text,amount\n9007199254740993,\"\",1234567890123456.1234\n2,,\n",
        "test",
        &schema,
        10,
    )
    .unwrap();
    let (rows_digest, _) = canonical_frames_digest(&schema, &table.batches).unwrap();
    assert_eq!(
        rows_digest,
        "bcba49538ab4e3fc2c8623047089be4c22f049a74114c60e120a490004a47019"
    );

    assert_eq!(
        refresh_run_id("tenant-a", "sched-1", t0()),
        "e5a679fa-92e4-53fb-b241-dc1bdc1126dc"
    );
    assert_eq!(
        uuid_v5_url("tenant-a:project-a:sales"),
        "ac8627aa-b10f-5d9a-9aa9-8d1758ad88d5"
    );
    assert_eq!(
        draft_version_id("project-a", "import-1"),
        "import-99502fd014890f3fbc8737c7684ecaef"
    );
    assert_eq!(
        binding_digest(&[
            ("lookup".into(), "a".repeat(64), "Lookup".into()),
            ("orders".into(), "b".repeat(64), "Orders".into()),
        ])
        .unwrap(),
        "b934700511dd246f60d29e6729b0a1c23761ece19163f5f5200e16f57bb89f14"
    );

    let profile = sample_profile();
    let source_id = profile.source_id().unwrap();
    assert_eq!(
        source_id,
        "pgsrc_a49d444392f727addf290d89bf84bf79d2b68eee89a922b47d42a555787d55bf"
    );
    assert!(is_pgsrc_id(&source_id));
    assert!(!is_pgsrc_id("orders"));
    assert_eq!(SourceKind::Csv.as_str(), "csv");
    assert_eq!(SourceKind::Json.as_str(), "json");
    assert_eq!(SourceKind::Postgres.as_str(), "postgres");
}

#[test]
fn direct_csv_exceeds_the_old_limits_in_bounded_batches() {
    let limits = dataviz_service_sources::TabularLimits::default();
    assert_eq!(
        (limits.max_bytes, limits.max_rows),
        (64 * 1024 * 1024, 1_000_000)
    );
    let input = format!("label\n{}", format!("{}\n", "x".repeat(85)).repeat(100_001));
    let schema = [PhysicalField::new("label", PhysicalType::String, true)];
    let table = read_csv_batches(input.as_bytes(), "labels", &schema, limits.max_rows).unwrap();
    assert_eq!(table.row_count, 100_001);
    assert!(
        table
            .batches
            .iter()
            .all(|b| b.num_rows() <= limits.batch_rows)
    );
}

#[test]
fn csv_precision_nulls_blank_lines_budgets_and_preview() {
    let schema = sample_schema();
    let table = read_csv_batches(
        b"id,text,amount\n9007199254740993,\"\",1234567890123456.1234\n2,,\n",
        "test",
        &schema,
        10,
    )
    .unwrap();
    assert_eq!(table.row_count, 2);
    let batch = &table.batches[0];
    let ids = batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    let texts = batch
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    let amounts = batch
        .column(2)
        .as_any()
        .downcast_ref::<Decimal128Array>()
        .unwrap();
    assert_eq!(ids.value(0), 9_007_199_254_740_993_i64);
    assert!(!texts.is_null(0));
    assert_eq!(texts.value(0), "");
    assert_eq!(amounts.value(0), 12_345_678_901_234_561_234_i128);
    assert_eq!(ids.value(1), 2);
    assert!(texts.is_null(1));
    assert!(amounts.is_null(1));

    assert!(read_csv_batches(b"", "test", &schema, 10).is_err());
    let oversized = vec![b'a'; MAX_IMPORT_BYTES + 1];
    assert_eq!(
        read_csv_batches(&oversized, "test", &schema, 10)
            .unwrap_err()
            .status,
        413
    );
    assert!(read_csv_batches(b"id,text,amount\n\"unterminated", "test", &schema, 10).is_err());
    assert!(read_csv_batches(b"id,text,amount\n1,a,NaN\n", "test", &schema, 10).is_err());
    assert_eq!(
        read_csv_batches(b"id,text,amount\n1,a,1\n2,b,2\n", "test", &schema, 1)
            .unwrap_err()
            .status,
        413
    );

    let preview_body = b"id,amount,label\n9007199254740993,1234567890123456.1234,\"\"\n";
    let preview = preview_csv(preview_body).unwrap();
    assert_eq!(preview.row_count, 1);
    let raw_schema = json!(
        preview
            .schema
            .iter()
            .map(PhysicalField::to_compact_json)
            .collect::<Vec<_>>()
    );
    let validated = validate_schema(&raw_schema).unwrap();
    let preview_table = read_csv_batches(preview_body, "new", &validated, 10).unwrap();
    assert_eq!(preview_table.row_count, 1);

    for bad in [
        b"a,a\n1,2\n".as_slice(),
        b"A,a\n1,2\n".as_slice(),
        b",b\n1,2\n".as_slice(),
        b"a\n1,2\n".as_slice(),
        b"\xff\n1\n".as_slice(),
    ] {
        assert!(preview_csv(bad).is_err());
    }

    let blank_body = b"label\r\nx\r\n\r\ny\r\n";
    let label_schema = vec![PhysicalField::new("label", PhysicalType::String, true)];
    let blank_table = read_csv_batches(blank_body, "labels", &label_schema, 10).unwrap();
    assert_eq!(blank_table.row_count, 3);
    assert_eq!(preview_csv(blank_body).unwrap().row_count, 3);
    let labels = blank_table.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(labels.value(0), "x");
    assert!(labels.is_null(1));
    assert_eq!(labels.value(2), "y");

    let non_null_dec = vec![PhysicalField::decimal("amount", false, 20, 4)];
    assert!(read_csv_batches(b"amount\n1\n\n3\n", "bad", &non_null_dec, 10).is_err());
    assert!(read_csv_batches(b"amount\n\"\"\n", "bad", &non_null_dec, 10).is_err());
    assert!(read_csv_batches(b"wrong\n1\n", "bad", &non_null_dec, 10).is_err());
    assert!(read_csv_batches(b"amount\n2.55555\n", "bad", &non_null_dec, 10).is_err());

    let date_schema = vec![
        PhysicalField::new("d", PhysicalType::Date, false),
        PhysicalField::new("flag", PhysicalType::Boolean, false),
    ];
    let dated = read_csv_batches(
        b"d,flag\n2026-11-10,true\n1970-01-01,false\n",
        "dt",
        &date_schema,
        10,
    )
    .unwrap();
    let dates = dated.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Date32Array>()
        .unwrap();
    let flags = dated.batches[0]
        .column(1)
        .as_any()
        .downcast_ref::<BooleanArray>()
        .unwrap();
    assert_eq!(dates.value(1), 0);
    assert!(flags.value(0));
    assert!(!flags.value(1));
}

#[test]
fn json_keys_may_follow_whitespace_after_a_comma() {
    let compact = br#"[{"a":1,"b":{"c":2,"d":3}}]"#;
    let spaced = b"[ { \"a\" : 1 ,\r\n\t \"b\" : { \"c\" : 2 , \"d\" : 3 } } ]";
    let expected = read_json_bytes_batches("t", compact, None, &JsonLimits::default()).unwrap();
    let table = read_json_bytes_batches("t", spaced, None, &JsonLimits::default()).unwrap();
    assert_eq!(table.schema, expected.schema);
    assert_eq!(table.batches, expected.batches);

    for trailing in [
        b"[{\"a\":1, }]".as_slice(),
        b"[{\"a\":{\"b\":1, }}]".as_slice(),
    ] {
        assert!(read_json_bytes_batches("t", trailing, None, &JsonLimits::default()).is_err());
    }
}

#[test]
fn json_ingest_types_canonicalization_and_sandbox() {
    let body = br#"[
        {"b":true,"n":1,"f":1.5,"s":"hi","nested":{"z":1,"a":[true,2.0]}},
        {"b":false,"n":2,"f":2,"nested":{"a":[false,3],"z":9}}
    ]"#;
    let table = read_json_bytes_batches("items", body, None, &JsonLimits::default()).unwrap();
    assert_eq!(table.row_count, 2);
    assert_eq!(table.column_names(), vec!["b", "n", "f", "s", "nested"]);
    assert_eq!(table.schema[0].physical_type, PhysicalType::Boolean);
    assert_eq!(table.schema[1].physical_type, PhysicalType::Int64);
    assert_eq!(table.schema[2].physical_type, PhysicalType::Float64);
    assert_eq!(table.schema[3].physical_type, PhysicalType::String);
    assert_eq!(table.schema[4].physical_type, PhysicalType::String);

    let batch = &table.batches[0];
    let floats = batch
        .column(2)
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap();
    assert!((floats.value(0) - 1.5).abs() < f64::EPSILON);
    assert!((floats.value(1) - 2.0).abs() < f64::EPSILON);
    let nested = batch
        .column(4)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(nested.value(0), "{\"a\":[true,2.0],\"z\":1}");
    assert_eq!(nested.value(1), "{\"a\":[false,3],\"z\":9}");

    let subset =
        read_json_bytes_batches("items", body, Some(&["n", "b"]), &JsonLimits::default()).unwrap();
    assert_eq!(subset.column_names(), vec!["n", "b"]);

    let mixed_bool_int = br#"[{"x":true},{"x":5}]"#;
    let promoted =
        read_json_bytes_batches("p", mixed_bool_int, None, &JsonLimits::default()).unwrap();
    assert_eq!(promoted.schema[0].physical_type, PhysicalType::Int64);
    let ints = promoted.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(ints.value(0), 1);
    assert_eq!(ints.value(1), 5);

    let bigint = br#"[{"x":99999999999999999999999999}]"#;
    let big = read_json_bytes_batches("b", bigint, None, &JsonLimits::default()).unwrap();
    assert_eq!(big.schema[0].physical_type, PhysicalType::String);

    for bad in [
        b"\xef\xbb\xbf[]".as_slice(),
        b"{}".as_slice(),
        b"[1]".as_slice(),
        b"[{\"a\":1,\"a\":2}]".as_slice(),
        b"[{\"a\":NaN}]".as_slice(),
        br#"[{"a":"\uD800"}]"#.as_slice(),
    ] {
        assert!(read_json_bytes_batches("bad", bad, None, &JsonLimits::default()).is_err());
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.json");
    std::fs::write(&path, body).unwrap();
    let connector = LocalJsonConnector::new(dir.path(), "data.json", 1024, 1).unwrap();
    let info = connector.payload_info().unwrap();
    assert_eq!(info.row_count, 2);
    assert_eq!(
        connector.read_batches("items", None).unwrap().batches.len(),
        2
    );
    assert!(LocalJsonConnector::new(dir.path(), "../escape.json", 1024, 1).is_err());
    assert!(LocalJsonConnector::new(dir.path(), "data.txt", 1024, 1).is_err());
}

#[test]
fn data_preparation_preview_commit_and_closed_validation() {
    let body = json!({
        "action": "preview",
        "csv_text": "region,units\n Sur,3\nNorte,10\nSur,7\n",
        "steps": [
            {"op": "trim", "column": "region"},
            {"op": "filter", "column": "region", "operator": "eq", "value": "Sur"},
            {"op": "change_type", "column": "units", "physical_type": "int64"}
        ],
        "limit": 1
    });
    let req = PreparationRequest::from_json_object(body.as_object().unwrap()).unwrap();
    let PreparationResponse::Preview(page) = prepare(&req, "").unwrap() else {
        panic!("expected preview");
    };
    assert_eq!(page.row_count, 2);
    assert_eq!(page.next_offset, Some(1));
    assert_eq!(page.schema[1]["suggested_type"]["physical_type"], "int64");
    assert_eq!(page.rows[0]["region"], "Sur");
    assert_eq!(page.rows[0]["units"], "3");

    let bad_step_body = json!({
        "action": "preview",
        "csv_text": "region,units\nSur,bad\n",
        "steps": [
            {"op": "trim", "column": "region"},
            {"op": "filter", "column": "region", "operator": "eq", "value": "Sur"},
            {"op": "change_type", "column": "units", "physical_type": "int64"}
        ]
    });
    let bad_req = PreparationRequest::from_json_object(bad_step_body.as_object().unwrap()).unwrap();
    let err = prepare(&bad_req, "").unwrap_err();
    assert_eq!(err.code, "INVALID_STEP");
    assert!(err.message.contains("step_index=2"));
    assert!(err.message.contains("cannot be represented"));
    assert!(!err.message.contains("bad"));

    let create_body = json!({
        "action": "create",
        "source_id": "sales",
        "base_version": 1,
        "base_checksum": "a".repeat(64),
        "csv_text": "region,units\n Sur,3\nNorte,10\nSur,7\n",
        "steps": [
            {"op": "trim", "column": "region"},
            {"op": "filter", "column": "region", "operator": "eq", "value": "Sur"},
            {"op": "change_type", "column": "units", "physical_type": "int64"}
        ]
    });
    let create_req =
        PreparationRequest::from_json_object(create_body.as_object().unwrap()).unwrap();
    let PreparationResponse::Commit(commit) = prepare(&create_req, "idem-1").unwrap() else {
        panic!("expected commit payload");
    };
    assert_eq!(commit.source_id, "sales");
    assert!(commit.create_schema.is_some());
    assert_eq!(commit.preparation.steps.len(), 3);
    assert_eq!(commit.input_sha256.len(), 64);

    let extra = json!({"action": "preview", "csv_text": "x\n1\n", "sql": "SELECT 1"});
    assert!(PreparationRequest::from_json_object(extra.as_object().unwrap()).is_err());

    let pgsrc_create = json!({
        "action": "create",
        "source_id": format!("pgsrc_{}", "a".repeat(64)),
        "base_version": 1,
        "base_checksum": "a".repeat(64),
        "csv_text": "x\n1\n"
    });
    assert!(PreparationRequest::from_json_object(pgsrc_create.as_object().unwrap()).is_err());

    let recipe = json!({"action": "recipe", "source_id": "sales"});
    let recipe_req = PreparationRequest::from_json_object(recipe.as_object().unwrap()).unwrap();
    assert_eq!(recipe_req.action, PreparationAction::Recipe);
}

fn sample_profile() -> PostgresSourceProfile {
    let mut allowed = BTreeSet::new();
    allowed.insert("user-a".to_owned());
    PostgresSourceProfile {
        tenant_id: "tenant-a".into(),
        project_id: "project-a".into(),
        profile_id: "sales".into(),
        label: "PostgreSQL sales".into(),
        allowed_principals: allowed,
        config: PostgresConfig::new(
            "synthetic.invalid",
            5432,
            "synthetic",
            "reader",
            CredentialRef::new("test/password").unwrap(),
            10.0,
            "verify-full",
        )
        .unwrap(),
        schema_name: "public".into(),
        table_name: "sales".into(),
        projection: vec![
            PhysicalField::decimal("amount", false, 24, 4),
            PhysicalField::timestamp("at", false, TimestampUnit::Us, Some("UTC".into())),
        ],
        max_rows: 100_000,
        max_bytes: dataviz_tabular_ingest::MAX_IMPORT_BYTES,
        max_seconds: 10.0,
    }
}

#[test]
fn postgres_compiler_admission_drift_and_wire_decoders() {
    assert_eq!(neutral_type(Some("numeric"), None), "decimal");
    assert_eq!(
        neutral_type(Some("timestamp with time zone"), None),
        "datetime"
    );
    assert_eq!(neutral_type(Some("bigint"), None), "integer");
    assert_eq!(neutral_type(Some("unknown_custom"), None), "string");
    assert_eq!(like_value_escape("a_b%c\\d"), "a\\_b\\%c\\\\d");

    let spec = QuerySpec {
        from_datasource: "public.sales".into(),
        select: vec![
            SelectItem {
                expression: Expression::field_ref("amount"),
                alias: "total%amt".into(),
                as_text: false,
            },
            SelectItem {
                expression: Expression::field_ref("at"),
                alias: String::new(),
                as_text: false,
            },
        ],
        filters: vec![
            Predicate {
                op: "gte".into(),
                expression: Expression::field_ref("amount"),
                values: vec![PredicateValue::Int64(10)],
            },
            Predicate {
                op: "contains".into(),
                expression: Expression::field_ref("region"),
                values: vec![PredicateValue::String("a_b".into())],
            },
        ],
        selections: vec![Predicate {
            op: "is_not_null".into(),
            expression: Expression::field_ref("at"),
            values: Vec::new(),
        }],
        group_by: false,
        sort_by: vec![SortKey {
            expression: Expression::field_ref("at"),
            direction: SortDirection::Desc,
        }],
        limit: Some(500),
    };
    let compiled = compile_query(&spec, Some(100)).unwrap();
    assert_eq!(
        compiled.sql,
        "SELECT \"amount\" AS \"total%amt\", \"at\" FROM \"public\".\"sales\" WHERE \"amount\" >= $1 AND \"region\" LIKE $2 ESCAPE '\\' AND \"at\" IS NOT NULL ORDER BY \"at\" DESC LIMIT $3"
    );
    assert_eq!(
        compiled.sql_percent,
        "SELECT \"amount\" AS \"total%%amt\", \"at\" FROM \"public\".\"sales\" WHERE \"amount\" >= %s AND \"region\" LIKE %s ESCAPE '\\' AND \"at\" IS NOT NULL ORDER BY \"at\" DESC LIMIT %s"
    );
    assert_eq!(compiled.params.len(), 3);
    assert_eq!(compiled.params[1], PredicateValue::String("%a\\_b%".into()));
    assert_eq!(compiled.params[2], PredicateValue::Int64(100));

    let mut bad_group = spec.clone();
    bad_group.group_by = true;
    assert!(compile_query(&bad_group, None).is_err());

    let mut bad_table = spec;
    bad_table.from_datasource = "public.sales; DROP TABLE users".into();
    assert!(compile_query(&bad_table, None).is_err());

    let profile = sample_profile();
    let mut excessive = profile.clone();
    excessive.max_bytes += 1;
    assert!(excessive.validate().is_err());
    assert!(validate_profile_admission(&profile, 100_000, MAX_IMPORT_BYTES, 10.0).is_ok());

    for mode in ["disable", "require", "verify-ca"] {
        let mut insecure = profile.clone();
        insecure.config.sslmode = mode.into();
        let err =
            validate_profile_admission(&insecure, 100_000, MAX_IMPORT_BYTES, 10.0).unwrap_err();
        assert!(err.message.contains("verified TLS"));
    }

    let mut bad_proj = profile.clone();
    bad_proj.projection = vec![PhysicalField::new("x", PhysicalType::Float64, true)];
    assert!(validate_profile_admission(&bad_proj, 100_000, MAX_IMPORT_BYTES, 10.0).is_err());

    let mut bad_ts = profile.clone();
    bad_ts.projection = vec![PhysicalField::timestamp(
        "at",
        false,
        TimestampUnit::Ns,
        None,
    )];
    assert!(validate_profile_admission(&bad_ts, 100_000, MAX_IMPORT_BYTES, 10.0).is_err());

    let ok_cols = vec![
        PostgresColumnInfo {
            name: "amount".into(),
            neutral_type: "decimal".into(),
            source_type: "numeric".into(),
            nullable: Some(false),
            precision: Some(24),
            scale: Some(4),
        },
        PostgresColumnInfo {
            name: "at".into(),
            neutral_type: "datetime".into(),
            source_type: "timestamp with time zone".into(),
            nullable: Some(false),
            precision: None,
            scale: None,
        },
    ];
    assert!(check_schema_drift(&profile.projection, &ok_cols).is_ok());

    let mut drifted = ok_cols;
    drifted[0].precision = Some(25);
    assert!(check_schema_drift(&profile.projection, &drifted).is_err());

    let mut raw_num = Vec::new();
    raw_num.extend_from_slice(&2_i16.to_be_bytes());
    raw_num.extend_from_slice(&0_i16.to_be_bytes());
    raw_num.extend_from_slice(&0x4000_u16.to_be_bytes());
    raw_num.extend_from_slice(&4_u16.to_be_bytes());
    raw_num.extend_from_slice(&123_i16.to_be_bytes());
    raw_num.extend_from_slice(&4500_i16.to_be_bytes());
    let num = PgNumeric::from_binary(&raw_num).unwrap();
    assert_eq!(num.to_i128(24, 4).unwrap(), -1_234_500_i128);
    assert!(num.to_i128(24, 1).is_err());

    let mut nan_num = Vec::new();
    nan_num.extend_from_slice(&0_i16.to_be_bytes());
    nan_num.extend_from_slice(&0_i16.to_be_bytes());
    nan_num.extend_from_slice(&0xC000_u16.to_be_bytes());
    nan_num.extend_from_slice(&0_u16.to_be_bytes());
    assert!(PgNumeric::from_binary(&nan_num).is_err());

    use tokio_postgres::types::{FromSql, Type};
    assert!(PgFiniteDate::from_sql(&Type::DATE, &i32::MAX.to_be_bytes()).is_err());
    assert!(PgFiniteDate::from_sql(&Type::DATE, &i32::MIN.to_be_bytes()).is_err());
    assert_eq!(
        PgFiniteDate::from_sql(&Type::DATE, &0_i32.to_be_bytes())
            .unwrap()
            .0,
        10_957
    );
    assert!(PgFiniteTimestamp::from_sql(&Type::TIMESTAMP, &i64::MAX.to_be_bytes()).is_err());
    assert!(PgFiniteTimestamptz::from_sql(&Type::TIMESTAMPTZ, &i64::MIN.to_be_bytes()).is_err());

    assert_eq!(
        sanitize_postgres_error("connect failed postgresql://user:secret@host/db"),
        "Configured PostgreSQL source could not be read."
    );
}

#[test]
fn postgres_text_casts_keep_the_output_name() {
    let item = |alias: &str| SelectItem {
        expression: Expression::field_ref("id"),
        alias: alias.into(),
        as_text: true,
    };
    let spec = QuerySpec {
        from_datasource: "public.sales".into(),
        select: vec![item(""), item("a%b")],
        filters: Vec::new(),
        selections: Vec::new(),
        group_by: false,
        sort_by: Vec::new(),
        limit: None,
    };
    let compiled = compile_query(&spec, None).unwrap();
    assert_eq!(
        compiled.sql,
        "SELECT \"id\"::text AS \"id\", \"id\"::text AS \"a%b\" FROM \"public\".\"sales\""
    );
    assert_eq!(
        compiled.sql_percent,
        "SELECT \"id\"::text AS \"id\", \"id\"::text AS \"a%%b\" FROM \"public\".\"sales\""
    );
    assert_eq!(compiled.output_names, vec!["id", "a%b"]);
}

#[test]
fn postgres_comparisons_require_exactly_one_value() {
    let spec = |op: &str, values: Vec<PredicateValue>| QuerySpec {
        from_datasource: "public.sales".into(),
        select: vec![SelectItem {
            expression: Expression::field_ref("amount"),
            alias: String::new(),
            as_text: false,
        }],
        filters: vec![Predicate {
            op: op.into(),
            expression: Expression::field_ref("amount"),
            values,
        }],
        selections: Vec::new(),
        group_by: false,
        sort_by: Vec::new(),
        limit: Some(5),
    };
    for op in ["eq", "ne", "gt", "gte", "lt", "lte"] {
        for values in [
            Vec::new(),
            vec![PredicateValue::Int64(1), PredicateValue::Int64(2)],
        ] {
            let refused = compile_query(&spec(op, values), None).unwrap_err();
            assert_eq!(refused.code, "POSTGRES_UNSUPPORTED_QUERY");
            assert_eq!(refused.message, format!("{op} requires exactly one value"));
        }
        let compiled = compile_query(&spec(op, vec![PredicateValue::Int64(1)]), None).unwrap();
        assert_eq!(
            compiled.params,
            vec![PredicateValue::Int64(1), PredicateValue::Int64(5)]
        );
        assert!(compiled.sql.ends_with(" LIMIT $2"));
    }
}

struct StaticSecret;

#[async_trait]
impl SecretResolver for StaticSecret {
    async fn resolve(&self, _credential_ref: &CredentialRef) -> ServiceResult<String> {
        Ok("synthetic-only".into())
    }
}

struct FakeSession {
    columns: Vec<PostgresColumnInfo>,
    batches: Vec<RecordBatch>,
    cursor: usize,
    fail_open: bool,
    timeouts: Arc<Mutex<Vec<u64>>>,
    reads: Arc<AtomicUsize>,
    closes: Arc<AtomicUsize>,
}

#[async_trait]
impl PostgresExtractSession for FakeSession {
    async fn begin_read_only(&mut self, timeout_ms: u64) -> ServiceResult<()> {
        self.timeouts.lock().unwrap().push(timeout_ms);
        Ok(())
    }

    async fn refresh_timeout(&mut self, timeout_ms: u64) -> ServiceResult<()> {
        self.timeouts.lock().unwrap().push(timeout_ms);
        Ok(())
    }

    async fn discover_relation(
        &mut self,
        schema_name: &str,
        table_name: &str,
        _column_limit: usize,
    ) -> ServiceResult<PostgresTableInfo> {
        Ok(PostgresTableInfo {
            schema_name: schema_name.into(),
            name: table_name.into(),
            columns: self.columns.clone(),
        })
    }

    async fn open_stream(
        &mut self,
        sql: &str,
        params: &[PredicateValue],
        _schema: &[PhysicalField],
    ) -> ServiceResult<()> {
        assert!(sql.starts_with("SELECT \"amount\", \"at\" FROM \"public\".\"sales\""));
        assert_eq!(params.len(), 1);
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail_open {
            return Err(ServiceError::bad_request("driver host/opaque-ref leak"));
        }
        Ok(())
    }

    async fn fetch_batch(
        &mut self,
        _schema: &[PhysicalField],
    ) -> ServiceResult<Option<RecordBatch>> {
        if self.cursor >= self.batches.len() {
            return Ok(None);
        }
        let batch = self.batches[self.cursor].clone();
        self.cursor += 1;
        Ok(Some(batch))
    }

    async fn close(self: Box<Self>) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

struct FakeFactory {
    columns: Vec<PostgresColumnInfo>,
    batches: Vec<RecordBatch>,
    fail_open: bool,
    connections: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    closes: Arc<AtomicUsize>,
    timeouts: Arc<Mutex<Vec<u64>>>,
}

#[async_trait]
impl PostgresConnectionFactory for FakeFactory {
    async fn connect(
        &self,
        config: &PostgresConfig,
        password: &str,
    ) -> ServiceResult<Box<dyn PostgresExtractSession>> {
        assert_eq!(config.host, "synthetic.invalid");
        assert_eq!(password, "synthetic-only");
        self.connections.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeSession {
            columns: self.columns.clone(),
            batches: self.batches.clone(),
            cursor: 0,
            fail_open: self.fail_open,
            timeouts: Arc::clone(&self.timeouts),
            reads: Arc::clone(&self.reads),
            closes: Arc::clone(&self.closes),
        }))
    }
}

fn pg_sample_batch(schema: &[PhysicalField], count: usize) -> RecordBatch {
    let arrow = Arc::new(arrow_schema(schema).unwrap());
    let mut amt = arrow_array::builder::Decimal128Builder::with_capacity(count)
        .with_precision_and_scale(24, 4)
        .unwrap();
    let mut ts = arrow_array::builder::TimestampMicrosecondBuilder::with_capacity(count)
        .with_timezone("UTC");
    for idx in 0..count {
        amt.append_value(10_000_i128 + idx as i128);
        ts.append_value(1_794_312_794_123_456_i64 + idx as i64);
    }
    RecordBatch::try_new(arrow, vec![Arc::new(amt.finish()), Arc::new(ts.finish())]).unwrap()
}

#[tokio::test]
async fn postgres_directory_enforces_scoping_budgets_drift_and_cancel() {
    let profile = sample_profile();
    let columns = vec![
        PostgresColumnInfo {
            name: "amount".into(),
            neutral_type: "decimal".into(),
            source_type: "numeric".into(),
            nullable: Some(false),
            precision: Some(24),
            scale: Some(4),
        },
        PostgresColumnInfo {
            name: "at".into(),
            neutral_type: "datetime".into(),
            source_type: "timestamp with time zone".into(),
            nullable: Some(false),
            precision: None,
            scale: None,
        },
    ];
    let connections = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let closes = Arc::new(AtomicUsize::new(0));
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(FakeFactory {
        columns: columns.clone(),
        batches: vec![pg_sample_batch(&profile.projection, 2)],
        fail_open: false,
        connections: Arc::clone(&connections),
        reads: Arc::clone(&reads),
        closes: Arc::clone(&closes),
        timeouts: Arc::clone(&timeouts),
    });
    let dir = PostgresSourceDirectory::new(vec![profile.clone()], Arc::new(StaticSecret), factory)
        .unwrap();
    assert_eq!(
        dir.available("tenant-a", "project-a", "user-a")
            .unwrap()
            .len(),
        1
    );
    assert!(
        dir.available("tenant-b", "project-a", "user-a")
            .unwrap()
            .is_empty()
    );
    assert!(
        dir.resolve("tenant-a", "project-a", "other", "sales")
            .is_err()
    );
    assert_eq!(connections.load(Ordering::SeqCst), 0);

    let ok_auth: Arc<dyn AuthorizeGuard> = Arc::new(AlwaysAuthorized);
    let no_cancel: Arc<dyn CancelGuard> = Arc::new(NeverCancelled);
    let table = dir
        .read(
            &profile,
            &profile.projection,
            10,
            Arc::clone(&ok_auth),
            Arc::clone(&no_cancel),
        )
        .await
        .unwrap();
    assert_eq!(table.row_count, 2);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    assert!(timeouts.lock().unwrap().len() >= 2);

    let tls_factory = VerifiedTlsPostgresFactory::new().unwrap();
    let mut insecure_cfg = profile.config.clone();
    for mode in ["disable", "require", "verify-ca"] {
        insecure_cfg.sslmode = mode.into();
        assert!(
            tls_factory
                .connect(&insecure_cfg, "synthetic-only")
                .await
                .is_err()
        );
    }

    let mut tiny_bytes = profile.clone();
    tiny_bytes.max_bytes = 1;
    let conn2 = Arc::new(AtomicUsize::new(0));
    let dir_tiny = PostgresSourceDirectory::new(
        vec![tiny_bytes.clone()],
        Arc::new(StaticSecret),
        Arc::new(FakeFactory {
            columns: columns.clone(),
            batches: Vec::new(),
            fail_open: false,
            connections: Arc::clone(&conn2),
            reads: Arc::new(AtomicUsize::new(0)),
            closes: Arc::new(AtomicUsize::new(0)),
            timeouts: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .unwrap();
    assert_eq!(
        dir_tiny
            .read(
                &tiny_bytes,
                &tiny_bytes.projection,
                10,
                Arc::clone(&ok_auth),
                Arc::clone(&no_cancel),
            )
            .await
            .unwrap_err()
            .status,
        413
    );
    assert_eq!(conn2.load(Ordering::SeqCst), 0);

    let cancelled: Arc<dyn CancelGuard> =
        Arc::new(dataviz_service_sources::SyncCancelGuard(|| true));
    assert_eq!(
        dir.read(
            &profile,
            &profile.projection,
            10,
            Arc::clone(&ok_auth),
            cancelled,
        )
        .await
        .unwrap_err()
        .status,
        413
    );

    let mut drifted_cols = columns.clone();
    drifted_cols[0].scale = Some(2);
    let dir_drift = PostgresSourceDirectory::new(
        vec![profile.clone()],
        Arc::new(StaticSecret),
        Arc::new(FakeFactory {
            columns: drifted_cols,
            batches: vec![pg_sample_batch(&profile.projection, 1)],
            fail_open: false,
            connections: Arc::new(AtomicUsize::new(0)),
            reads: Arc::clone(&reads),
            closes: Arc::new(AtomicUsize::new(0)),
            timeouts: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .unwrap();
    let reads_before = reads.load(Ordering::SeqCst);
    assert!(
        dir_drift
            .read(
                &profile,
                &profile.projection,
                10,
                Arc::clone(&ok_auth),
                Arc::clone(&no_cancel),
            )
            .await
            .is_err()
    );
    assert_eq!(reads.load(Ordering::SeqCst), reads_before);

    let auth_checks = Arc::new(AtomicUsize::new(0));
    let auth_checks_clone = Arc::clone(&auth_checks);
    let mid_stream_closes = Arc::new(AtomicUsize::new(0));
    let mid_stream_auth: Arc<dyn AuthorizeGuard> = Arc::new(SyncAuthorizeGuard(move || {
        let count = auth_checks_clone.fetch_add(1, Ordering::SeqCst) + 1;
        if count >= 6 {
            Err(ServiceError::access_denied())
        } else {
            Ok(())
        }
    }));
    let dir_multi = PostgresSourceDirectory::new(
        vec![profile.clone()],
        Arc::new(StaticSecret),
        Arc::new(FakeFactory {
            columns,
            batches: vec![
                pg_sample_batch(&profile.projection, 2),
                pg_sample_batch(&profile.projection, 2),
                pg_sample_batch(&profile.projection, 2),
            ],
            fail_open: false,
            connections: Arc::new(AtomicUsize::new(0)),
            reads: Arc::new(AtomicUsize::new(0)),
            closes: Arc::clone(&mid_stream_closes),
            timeouts: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .unwrap();
    let denied = dir_multi
        .read(
            &profile,
            &profile.projection,
            10,
            mid_stream_auth,
            Arc::clone(&no_cancel),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, "ACCESS_DENIED");
    assert_eq!(mid_stream_closes.load(Ordering::SeqCst), 1);
    assert!(auth_checks.load(Ordering::SeqCst) >= 6);
}

struct FixedClock(Mutex<DateTime<Utc>>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

type LeasedRun = (TabularRefreshRun, Option<String>, Option<DateTime<Utc>>);

#[derive(Default)]
struct InMemoryRefreshRepo {
    schedules: Mutex<BTreeMap<(String, String), TabularRefreshSchedule>>,
    runs: Mutex<BTreeMap<(String, String), LeasedRun>>,
    heads: Mutex<BTreeMap<(String, String), (i64, String)>>,
    refused_schedules: Mutex<BTreeSet<String>>,
}

#[async_trait]
impl TabularRefreshRepository for InMemoryRefreshRepo {
    async fn upsert_schedule(&self, schedule: &TabularRefreshSchedule) -> ServiceResult<()> {
        self.schedules.lock().unwrap().insert(
            (schedule.tenant_id.clone(), schedule.id.clone()),
            schedule.clone(),
        );
        Ok(())
    }

    async fn get_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<TabularRefreshSchedule>> {
        Ok(self
            .schedules
            .lock()
            .unwrap()
            .get(&(tenant_id.to_owned(), schedule_id.to_owned()))
            .cloned())
    }

    async fn list_schedules(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        let mut items: Vec<_> = self
            .schedules
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.tenant_id == tenant_id && project_id.is_none_or(|p| s.project_id == p))
            .cloned()
            .collect();
        items.sort_by(|a, b| (a.next_due_at, &a.id).cmp(&(b.next_due_at, &b.id)));
        items.truncate(limit);
        Ok(items)
    }

    async fn disable_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        expected_generation: &str,
        new_generation: &str,
    ) -> ServiceResult<bool> {
        let mut map = self.schedules.lock().unwrap();
        let Some(sched) = map.get_mut(&(tenant_id.to_owned(), schedule_id.to_owned())) else {
            return Ok(false);
        };
        if !sched.enabled || sched.generation != expected_generation {
            return Ok(false);
        }
        sched.enabled = false;
        sched.generation = new_generation.to_owned();
        Ok(true)
    }

    async fn due_schedules(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        let items = self.list_schedules(tenant_id, None, 200).await?;
        Ok(items
            .into_iter()
            .filter(|s| s.enabled && s.next_due_at <= now)
            .take(limit)
            .collect())
    }

    async fn advance_next_due(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        next_due_at: DateTime<Utc>,
        expected_generation: &str,
        expected_due_at: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let mut map = self.schedules.lock().unwrap();
        if let Some(sched) = map.get_mut(&(tenant_id.to_owned(), schedule_id.to_owned()))
            && sched.enabled
            && sched.generation == expected_generation
            && sched.next_due_at == expected_due_at
        {
            sched.next_due_at = next_due_at;
        }
        Ok(())
    }

    async fn insert_run(&self, run: &TabularRefreshRun) -> ServiceResult<InsertRunOutcome> {
        if self
            .refused_schedules
            .lock()
            .unwrap()
            .contains(&run.schedule_id)
        {
            return Err(ServiceError::database_busy());
        }
        let mut map = self.runs.lock().unwrap();
        if map.values().any(|(r, _, _)| {
            r.tenant_id == run.tenant_id
                && r.schedule_id == run.schedule_id
                && r.scheduled_for == run.scheduled_for
        }) {
            return Ok(InsertRunOutcome::Exists);
        }
        if map.values().any(|(r, _, _)| {
            r.tenant_id == run.tenant_id
                && r.schedule_id == run.schedule_id
                && matches!(
                    r.status,
                    TabularRefreshRunStatus::Pending | TabularRefreshRunStatus::Running
                )
        }) {
            return Ok(InsertRunOutcome::Coalesced);
        }
        map.insert(
            (run.tenant_id.clone(), run.id.clone()),
            (run.clone(), None, None),
        );
        Ok(InsertRunOutcome::Inserted)
    }

    async fn get_run(
        &self,
        tenant_id: &str,
        run_id: &str,
    ) -> ServiceResult<Option<TabularRefreshRun>> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .get(&(tenant_id.to_owned(), run_id.to_owned()))
            .map(|(r, _, _)| r.clone()))
    }

    async fn list_runs(
        &self,
        tenant_id: &str,
        schedule_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshRun>> {
        let mut items: Vec<_> = self
            .runs
            .lock()
            .unwrap()
            .values()
            .filter(|(r, _, _)| {
                r.tenant_id == tenant_id && schedule_id.is_none_or(|s| r.schedule_id == s)
            })
            .map(|(r, _, _)| r.clone())
            .collect();
        items.sort_by(|a, b| (b.scheduled_for, &b.id).cmp(&(a.scheduled_for, &a.id)));
        items.truncate(limit);
        Ok(items)
    }

    async fn sweep_stale_runs(
        &self,
        _tenant_id: &str,
        _now: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        Ok(0)
    }

    async fn claim_run(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<Option<(TabularRefreshRun, String)>> {
        let mut map = self.runs.lock().unwrap();
        let candidate = map
            .iter_mut()
            .filter(|(_, (r, _, exp))| {
                r.tenant_id == tenant_id
                    && ((r.status == TabularRefreshRunStatus::Pending && r.next_attempt_at <= now)
                        || (r.status == TabularRefreshRunStatus::Running
                            && exp.is_some_and(|e| e <= now)
                            && r.attempt < r.max_attempts))
            })
            .min_by(|a, b| {
                (a.1.0.next_attempt_at, &a.1.0.id).cmp(&(b.1.0.next_attempt_at, &b.1.0.id))
            });
        let Some((_, (run, token_slot, exp_slot))) = candidate else {
            return Ok(None);
        };
        let token = uuid::Uuid::new_v4().simple().to_string();
        run.status = TabularRefreshRunStatus::Running;
        run.attempt += 1;
        run.started_at = run.started_at.or(Some(now));
        *token_slot = Some(token.clone());
        *exp_slot = Some(now + Duration::seconds(lease_seconds));
        Ok(Some((run.clone(), token)))
    }

    async fn lease_state(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        _lock: bool,
    ) -> ServiceResult<(bool, Option<DateTime<Utc>>)> {
        let map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = map.get(&(tenant_id.to_owned(), run_id.to_owned())) else {
            return Ok((true, None));
        };
        if token.as_deref() != Some(lease_token)
            || !lease_valid(run.status.as_str(), run.cancel_requested, *exp, now)
        {
            return Ok((true, None));
        }
        Ok((false, *exp))
    }

    async fn heartbeat_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<bool> {
        let mut map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = map.get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
        else {
            return Ok(false);
        };
        if token.as_deref() != Some(lease_token)
            || !lease_valid(run.status.as_str(), run.cancel_requested, *exp, now)
        {
            return Ok(false);
        }
        *exp = Some(now + Duration::seconds(lease_seconds));
        Ok(true)
    }

    async fn complete_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        draft_version_id: &str,
        source_rows: Option<i64>,
    ) -> ServiceResult<bool> {
        let mut map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = map.get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
        else {
            return Ok(false);
        };
        if token.as_deref() != Some(lease_token)
            || !lease_valid(run.status.as_str(), run.cancel_requested, *exp, now)
        {
            return Ok(false);
        }
        run.status = TabularRefreshRunStatus::Succeeded;
        run.draft_version_id = Some(draft_version_id.to_owned());
        run.source_rows = source_rows;
        run.finished_at = Some(now);
        run.error_code = None;
        run.error_message = None;
        run.cancel_requested = false;
        *token = None;
        *exp = None;
        let sched_id = run.schedule_id.clone();
        drop(map);
        if let Some(sched) = self
            .schedules
            .lock()
            .unwrap()
            .get_mut(&(tenant_id.to_owned(), sched_id))
        {
            sched.last_success_at = Some(now);
            sched.last_success_run_id = Some(run_id.to_owned());
            sched.last_success_version_id = Some(draft_version_id.to_owned());
            sched.last_success_rows = source_rows;
        }
        Ok(true)
    }

    async fn fail_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        failure: RunFailure<'_>,
    ) -> ServiceResult<bool> {
        let mut map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = map.get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
        else {
            return Ok(false);
        };
        if token.as_deref() != Some(lease_token)
            || !lease_valid(run.status.as_str(), run.cancel_requested, *exp, failure.now)
        {
            return Ok(false);
        }
        if failure_transition(
            run.status.as_str(),
            failure.retryable,
            run.attempt,
            run.max_attempts,
        ) == "pending"
        {
            run.status = TabularRefreshRunStatus::Pending;
            run.next_attempt_at = failure.now + backoff_delay(run.attempt)?;
            run.error_code = Some(failure.code.to_owned());
            run.error_message = Some(failure.message.to_owned());
            *token = None;
            *exp = None;
            return Ok(true);
        }
        run.status = TabularRefreshRunStatus::Failed;
        run.finished_at = Some(failure.now);
        run.error_code = Some(failure.code.to_owned());
        run.error_message = Some(failure.message.to_owned());
        *token = None;
        *exp = None;
        let sched_id = run.schedule_id.clone();
        drop(map);
        if let Some(sched) = self
            .schedules
            .lock()
            .unwrap()
            .get_mut(&(tenant_id.to_owned(), sched_id))
        {
            sched.last_failure_at = Some(failure.now);
            sched.last_failure_code = Some(failure.code.to_owned());
            sched.last_failure_message = Some(failure.message.to_owned());
        }
        Ok(true)
    }

    async fn cancel_claimed_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        let sched_map = self.schedules.lock().unwrap();
        let mut run_map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = run_map.get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
        else {
            return Ok(false);
        };
        if token.as_deref() != Some(lease_token)
            || !lease_valid(run.status.as_str(), false, *exp, now)
        {
            return Ok(false);
        }
        let fenced = sched_map
            .get(&(tenant_id.to_owned(), run.schedule_id.clone()))
            .is_none_or(|s| !s.enabled || s.generation != run.generation);
        if !run.cancel_requested && !fenced {
            return Ok(false);
        }
        run.status = TabularRefreshRunStatus::Cancelled;
        run.finished_at = Some(now);
        run.error_code = Some("TABULAR_REFRESH_CANCELLED".into());
        run.error_message = Some("Run was cancelled before completion.".into());
        *token = None;
        *exp = None;
        Ok(true)
    }

    async fn cancel_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        let mut map = self.runs.lock().unwrap();
        let Some((run, token, exp)) = map.get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
        else {
            return Ok(false);
        };
        match run.status {
            TabularRefreshRunStatus::Pending => {
                run.status = TabularRefreshRunStatus::Cancelled;
                run.finished_at = Some(now);
                run.error_code = Some("CANCELLED".into());
                *token = None;
                *exp = None;
                Ok(true)
            }
            TabularRefreshRunStatus::Running => {
                run.cancel_requested = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn project_head(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        Ok(self
            .heads
            .lock()
            .unwrap()
            .get(&(tenant_id.to_owned(), project_id.to_owned()))
            .cloned())
    }

    async fn import_base(
        &self,
        tenant_id: &str,
        project_id: &str,
        _idempotency_key: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        self.project_head(tenant_id, project_id).await
    }
}

struct FakeDir {
    profile: Mutex<PostgresSourceProfile>,
}

#[async_trait]
impl SourceDirectory for FakeDir {
    fn available(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<serde_json::Value>> {
        let p = self.profile.lock().unwrap();
        if p.tenant_id == tenant_id
            && p.project_id == project_id
            && p.allowed_principals.contains(principal_id)
        {
            Ok(vec![p.available_entry()?])
        } else {
            Ok(Vec::new())
        }
    }

    fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        profile_id: &str,
    ) -> ServiceResult<PostgresSourceProfile> {
        let p = self.profile.lock().unwrap();
        if p.tenant_id == tenant_id
            && p.project_id == project_id
            && p.profile_id == profile_id
            && p.allowed_principals.contains(principal_id)
        {
            Ok(p.clone())
        } else {
            Err(ServiceError::access_denied())
        }
    }

    async fn read(
        &self,
        profile: &PostgresSourceProfile,
        schema: &[PhysicalField],
        _max_rows: usize,
        _authorize: Arc<dyn AuthorizeGuard>,
        _cancel: Arc<dyn CancelGuard>,
    ) -> ServiceResult<TypedTable> {
        TypedTable::from_batches(profile.source_id()?, schema.to_vec(), Vec::new())
    }
}

struct ToggleAuthorizer(AtomicBool);

#[async_trait]
impl Authorizer for ToggleAuthorizer {
    async fn authorize(
        &self,
        _principal: &Principal,
        _permission: Permission,
        _resource: &ResourceRef,
    ) -> ServiceResult<()> {
        if self.0.load(Ordering::SeqCst) {
            Err(ServiceError::access_denied())
        } else {
            Ok(())
        }
    }
}

struct StaticPrincipal(Principal);

#[async_trait]
impl PrincipalResolver for StaticPrincipal {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal> {
        if self.0.tenant_id == tenant_id && self.0.id == principal_id {
            Ok(self.0.clone())
        } else {
            Err(ServiceError::new(
                "The refresh identity no longer exists.",
                403,
                "REFRESH_IDENTITY_REVOKED",
            ))
        }
    }
}

struct FakeImporter {
    fail_internal: AtomicBool,
    calls: AtomicUsize,
}

#[async_trait]
impl TabularImportExecutor for FakeImporter {
    async fn execute_import(&self, call: RefreshImportCall) -> ServiceResult<RefreshImportOutcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        call.authorize.authorize().await?;
        if self.fail_internal.load(Ordering::SeqCst) {
            return Err(ServiceError::internal("synthetic source outage"));
        }
        Ok(RefreshImportOutcome {
            version: Version {
                id: format!(
                    "draft-{}",
                    &call.idempotency_key[call.idempotency_key.len() - 8..]
                ),
                project_id: call.project_id,
                version_number: call.base_version + 1,
                checksum: call.base_checksum,
                is_active: true,
                created_at: t0(),
            },
            replayed: false,
            source_rows: Some(7),
        })
    }
}

#[tokio::test]
async fn refresh_scheduler_runner_and_poller_contracts() {
    assert_eq!(backoff_delay(1).unwrap(), Duration::seconds(30));
    assert_eq!(backoff_delay(2).unwrap(), Duration::seconds(60));
    assert_eq!(backoff_delay(6).unwrap(), Duration::seconds(900));
    assert!(backoff_delay(0).is_err());

    let plan = plan_refresh_tick(
        t0(),
        60,
        MissedRunPolicy::Skip,
        t0() + Duration::seconds(180),
    )
    .unwrap();
    assert_eq!(plan.missed_slots, 4);
    assert!(plan.skip);
    assert_eq!(plan.slot, t0() + Duration::seconds(180));
    assert_eq!(plan.next_due_at, t0() + Duration::seconds(240));
    assert!(
        import_idempotency_key("abc")
            .unwrap()
            .starts_with("tabular-refresh:")
    );

    let repo = Arc::new(InMemoryRefreshRepo::default());
    repo.heads
        .lock()
        .unwrap()
        .insert(("tenant-a".into(), "project-a".into()), (1, "a".repeat(64)));
    let dir = Arc::new(FakeDir {
        profile: Mutex::new(sample_profile()),
    });
    let auth = Arc::new(ToggleAuthorizer(AtomicBool::new(false)));
    let principal = Principal {
        id: "user-a".into(),
        tenant_id: "tenant-a".into(),
        issuer: "issuer".into(),
        audiences: BTreeSet::new(),
        scopes: [Scope::Read, Scope::Write].into_iter().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc::now() + Duration::hours(1),
    };
    let resolver = Arc::new(StaticPrincipal(principal.clone()));
    let importer = Arc::new(FakeImporter {
        fail_internal: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let clock = Arc::new(FixedClock(Mutex::new(t0())));
    let mut service_inner = TabularRefreshService::new(
        repo.clone(),
        dir.clone(),
        auth,
        resolver,
        importer.clone(),
        false,
    );
    service_inner.scheduler = service_inner.scheduler.with_clock(clock.clone());
    service_inner.runner = service_inner.runner.with_clock(clock.clone());
    let service = Arc::new(service_inner);
    let sched = service
        .scheduler
        .save(
            &principal,
            SaveScheduleParams {
                project_id: "project-a",
                profile_id: "sales",
                interval_seconds: 60,
                next_due_at: Some(t0()),
                enabled: true,
                missed_run_policy: MissedRunPolicy::Coalesce,
                max_attempts: 2,
            },
        )
        .await
        .unwrap();
    let enqueued = service
        .scheduler
        .enqueue_due("tenant-a", Some(t0()), 20)
        .await
        .unwrap();
    assert_eq!(enqueued.len(), 1);
    let run = service.runner.run_once("tenant-a").await.unwrap().unwrap();
    assert_eq!(run.status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(run.source_rows, Some(7));
    assert_eq!(importer.calls.load(Ordering::SeqCst), 1);

    assert!(TabularRefreshPoller::new(Arc::clone(&service), 0, 20).is_err());
    assert!(TabularRefreshPoller::new(Arc::clone(&service), 1, 0).is_err());
    let poller = TabularRefreshPoller::new(service.clone(), 1, 20).unwrap();
    let (polled_enq, polled_exec) = poller.poll("tenant-a").await;
    assert_eq!((polled_enq, polled_exec), (0, 0));

    *clock.0.lock().unwrap() = t0() + Duration::seconds(120);
    importer.fail_internal.store(true, Ordering::SeqCst);
    dir.profile.lock().unwrap().table_name = "different".into();
    let enqueued2 = service
        .scheduler
        .enqueue_due("tenant-a", Some(t0() + Duration::seconds(120)), 20)
        .await
        .unwrap();
    assert_eq!(enqueued2.len(), 1);
    let drifted = service.runner.run_once("tenant-a").await.unwrap().unwrap();
    assert_eq!(drifted.status, TabularRefreshRunStatus::Failed);
    assert_eq!(
        drifted.error_code.as_deref(),
        Some("TABULAR_REFRESH_PROFILE_CHANGED")
    );
    assert!(
        service
            .scheduler
            .cancel("tenant-a", &sched.id, Some(t0()))
            .await
            .unwrap()
            .is_some_and(|s| !s.enabled)
    );
}

struct ErrorEvents(Arc<AtomicUsize>);

impl tracing::Subscriber for ErrorEvents {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::ERROR
            && metadata.target() == "dataviz_service_sources::managed::refresh"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_refused_run_is_logged_and_the_next_schedule_still_runs() {
    let repo = Arc::new(InMemoryRefreshRepo::default());
    for id in ["sched_a", "sched_b"] {
        repo.upsert_schedule(&TabularRefreshSchedule {
            tenant_id: "tenant-a".into(),
            id: id.into(),
            project_id: "project-a".into(),
            profile_id: "sales".into(),
            expected_source_id: format!("pgsrc_{}", "a".repeat(64)),
            principal_id: "user-a".into(),
            generation: "first".into(),
            interval_seconds: 60,
            missed_run_policy: MissedRunPolicy::Coalesce,
            max_attempts: 2,
            next_due_at: t0(),
            enabled: true,
            last_success_at: None,
            last_success_run_id: None,
            last_success_version_id: None,
            last_success_rows: None,
            last_failure_at: None,
            last_failure_code: None,
            last_failure_message: None,
            created_at: t0(),
        })
        .await
        .unwrap();
    }
    repo.refused_schedules
        .lock()
        .unwrap()
        .insert("sched_a".into());
    let principal = Principal {
        id: "user-a".into(),
        tenant_id: "tenant-a".into(),
        issuer: "issuer".into(),
        audiences: BTreeSet::new(),
        scopes: BTreeSet::new(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: t0(),
    };
    let service = TabularRefreshService::new(
        repo.clone(),
        Arc::new(FakeDir {
            profile: Mutex::new(sample_profile()),
        }),
        Arc::new(ToggleAuthorizer(AtomicBool::new(false))),
        Arc::new(StaticPrincipal(principal)),
        Arc::new(FakeImporter {
            fail_internal: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        }),
        false,
    );
    let logged = Arc::new(AtomicUsize::new(0));
    let guard = tracing::subscriber::set_default(ErrorEvents(logged.clone()));
    let created = service
        .scheduler
        .enqueue_due("tenant-a", Some(t0()), 20)
        .await
        .unwrap();
    drop(guard);
    assert_eq!(created, vec![refresh_run_id("tenant-a", "sched_b", t0())]);
    assert_eq!(logged.load(Ordering::SeqCst), 1);
    let refused = repo
        .get_schedule("tenant-a", "sched_a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refused.next_due_at, t0());
}
