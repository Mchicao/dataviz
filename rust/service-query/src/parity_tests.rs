use super::*;
use crate::tests::{Reads, dataset, engine, principal, query, security, storage, totals};
use arrow_array::{ArrayRef, Int64Array, RecordBatch};
use parquet::arrow::ArrowWriter;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn selecting_all_columns_keeps_filter_bindings_and_rls() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let s = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let reads = Arc::new(Reads::new(vec![s], security(), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let q = query(
        json!({"from_datasource":"fact","filters":[{"expression":{"kind":"field_ref","name":"k"},"op":"eq","values":["b"]}]}),
    );
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap(),
        json!({"name":"fact__result","columns":["k","amount","owner"],"rows":[{"k":"b","amount":2,"owner":"u"},{"k":"b","amount":3,"owner":"u"}]})
    );
}

#[tokio::test]
async fn mixed_lookup_keys_match_only_canonical_integer_text() {
    let q = query(json!({"from_datasource":"fact","select":[
        {"expression":{"kind":"field_ref","name":"pos"}},
        {"expression":{"kind":"field_ref","entity":"dim","name":"label"}}]}));
    for text_fact in [false, true] {
        let (left, right) = if text_fact {
            ("string", "integer")
        } else {
            ("integer", "string")
        };
        let model = json!({"entities":[{"name":"fact","fields":[{"name":"id","data_type":left},{"name":"pos"}]},
            {"name":"dim","fields":[{"name":"id","data_type":right},{"name":"label"}]}],
            "relationships":[{"from_entity":"fact","to_entity":"dim","from_fields":["id"],"to_fields":["id"]}]});
        let keys = |text: bool, extra: i32| {
            if text {
                json!([
                    "7",
                    "-2",
                    "0",
                    extra.to_string(),
                    null,
                    "07",
                    " 7",
                    "7 ",
                    "+7",
                    "-0",
                    "7.0",
                    "7e0",
                    "bad",
                    "9223372036854775808"
                ])
            } else {
                json!([7, -2, 0, extra, null])
            }
        };
        let data = |name: &str, value: &str, keys: serde_json::Value| {
            let rows: Vec<_> = keys
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(i, key)| json!({"id":key,(value):i}))
                .collect();
            decode_dataset(&json!({"columns":["id",value],"rows":rows}), name).unwrap()
        };
        let fact = data("fact", "pos", keys(text_fact, 8));
        let mut dim = data("dim", "label", keys(!text_fact, 9));
        let expected: Vec<_> = (0..fact.rows.len())
            .map(|i| json!({"pos":i,"label":(i < 3).then_some(i)}))
            .collect();
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let fact_snapshot = store
            .prepare("tenant", "fact", fact.clone(), None)
            .await
            .unwrap();
        for duplicate in [false, true] {
            if duplicate {
                dim.rows.push(dim.rows[0].clone());
            }
            let runner = MemoryVisualRunner {
                model: Arc::new(serde_json::from_value(model.clone()).unwrap()),
                datasets: Arc::new(std::collections::BTreeMap::from([
                    ("fact".into(), Arc::new(fact.clone())),
                    ("dim".into(), Arc::new(dim.clone())),
                ])),
                parameters: Default::default(),
                limits: Default::default(),
                forecasts: None,
            };
            let lookup = store
                .prepare("tenant", "dim", dim.clone(), None)
                .await
                .unwrap();
            let reads = Arc::new(Reads::new(
                vec![fact_snapshot.clone(), lookup],
                model.clone(),
                false,
            ));
            let service =
                QueryService::new(reads, Some(store.clone()), engine(&root, 20), 1).unwrap();
            for result in [
                runner.execute_query(q.clone()).await,
                service
                    .execute_query("tenant", "v1", q.clone(), None, None)
                    .await,
            ] {
                if duplicate {
                    assert_eq!(
                        result.unwrap_err().message,
                        "Duplicate lookup key would cause aggregate fanout."
                    );
                } else {
                    assert_eq!(result.unwrap().encode().unwrap()["rows"], json!(expected));
                }
            }
        }
    }
}

#[tokio::test]
async fn typed_lookup_keys_reject_duplicate_date_parts_and_keep_unmatched_rows() {
    let model = json!({
        "entities":[{"name":"fact","fields":[{"name":"day"},{"name":"amount"}]},{"name":"days","fields":[{"name":"day"},{"name":"label"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"days","from_fields":["day"],"to_fields":["day"],"join_key_mode":"date_part"}]
    });
    let q = query(
        json!({"from_datasource":"fact","sort_by":[{"expression":{"kind":"field_ref","name":"amount"},"direction":"asc"}],
            "select":[{"expression":{"kind":"field_ref","entity":"days","name":"label"}},{"expression":{"kind":"field_ref","name":"amount"}}]}),
    );
    let fact=decode_dataset(&json!({"columns":["day","amount"],"rows":[{"day":"2024-03-01T00:30:00.123456789","amount":3},{"day":null,"amount":9}]}),"fact").unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let fact_snapshot = store
        .prepare("tenant", "fact", fact.clone(), None)
        .await
        .unwrap();
    for duplicate in [false, true] {
        let mut days = decode_dataset(
            &json!({"columns":["day","label"],"rows":[{"day":"2024-03-01","label":"Friday"}]}),
            "days",
        )
        .unwrap();
        if duplicate {
            days.rows.push(vec![
                Cell::Scalar(Scalar::String("2024-03-01T10:40:00".into())),
                Cell::Scalar(Scalar::String("Duplicate".into())),
            ]);
        }
        let runner = MemoryVisualRunner {
            model: Arc::new(serde_json::from_value(model.clone()).unwrap()),
            datasets: Arc::new(std::collections::BTreeMap::from([
                ("fact".into(), Arc::new(fact.clone())),
                ("days".into(), Arc::new(days.clone())),
            ])),
            parameters: Default::default(),
            limits: Default::default(),
            forecasts: None,
        };
        let lookup = store.prepare("tenant", "days", days, None).await.unwrap();
        let reads = Arc::new(Reads::new(
            vec![fact_snapshot.clone(), lookup],
            model.clone(),
            false,
        ));
        let service = QueryService::new(reads, Some(store.clone()), engine(&root, 20), 1).unwrap();
        for result in [
            runner.execute_query(q.clone()).await,
            service
                .execute_query("tenant", "v1", q.clone(), None, None)
                .await,
        ] {
            if duplicate {
                assert_eq!(
                    result.unwrap_err().message,
                    "Duplicate lookup key would cause aggregate fanout."
                )
            } else {
                assert_eq!(
                    result.unwrap().encode().unwrap()["rows"],
                    json!([{"label":"Friday","amount":3},{"label":null,"amount":9}])
                )
            }
        }
    }
    let mut policy = model.clone();
    policy["rls_intents"] = json!([{"entity":"days","roles":["owners"],
        "expression":{"kind":"literal","value":true,"data_type":"boolean"}}]);
    let days = decode_dataset(
        &json!({"columns":["day","label"],"rows":[{"day":"2024-03-01","label":"Friday"}]}),
        "days",
    )
    .unwrap();
    let lookup = store.prepare("tenant", "days", days, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![fact_snapshot, lookup], policy, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 20), 1).unwrap();
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await;
    assert_eq!(
        result.unwrap().encode().unwrap()["rows"],
        json!([{"label":"Friday","amount":3}])
    );
}
#[tokio::test]
async fn a_distinct_count_reads_each_value_once_in_both_engines() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let fact = decode_dataset(
        &json!({"name":"fact","columns":["k"],"rows":[{"k":"a"},{"k":"b"},{"k":"b"},{"k":null}]}),
        "fact",
    )
    .unwrap();
    let snapshot = store
        .prepare("tenant", "fact", fact.clone(), None)
        .await
        .unwrap();
    let count = |distinct: bool| json!({"kind":"agg","name":"count","distinct":distinct,"children":[{"kind":"field_ref","name":"k"}]});
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"k"}]}],
        "metrics":[{"name":"Kinds","entity":"fact","expression":count(true)}]});
    let q = query(json!({"from_datasource":"fact","select":[
        {"alias":"rows","expression":count(false)},
        {"alias":"kinds","expression":count(true)},
        {"alias":"measure","expression":{"kind":"measure_ref","name":"Kinds"}}]}));
    let runner = MemoryVisualRunner {
        model: Arc::new(serde_json::from_value(model.clone()).unwrap()),
        datasets: Arc::new(std::collections::BTreeMap::from([(
            "fact".into(),
            Arc::new(fact),
        )])),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 20), 1).unwrap();
    for result in [
        runner.execute_query(q.clone()).await,
        service.execute_query("tenant", "v1", q, None, None).await,
    ] {
        assert_eq!(
            result.unwrap().encode().unwrap()["rows"],
            json!([{"rows":3,"kinds":2,"measure":2}])
        );
    }
}
#[tokio::test]
async fn distinct_is_refused_on_every_aggregate_but_count() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let fact = decode_dataset(
        &json!({"name":"fact","columns":["n"],"rows":[{"n":1},{"n":2},{"n":2}]}),
        "fact",
    )
    .unwrap();
    let snapshot = store
        .prepare("tenant", "fact", fact.clone(), None)
        .await
        .unwrap();
    let fact = Arc::new(fact);
    for name in ["sum", "avg", "min", "max", "median"] {
        let once = json!({"kind":"agg","name":name,"distinct":true,"children":[{"kind":"field_ref","name":"n"}]});
        let model = json!({"entities":[{"name":"fact","fields":[{"name":"n"}]}],
            "metrics":[{"name":"Once","entity":"fact","expression":once.clone()}]});
        for expression in [once, json!({"kind":"measure_ref","name":"Once"})] {
            let q = query(json!({"from_datasource":"fact",
                "select":[{"alias":"value","expression":expression}]}));
            let runner = MemoryVisualRunner {
                model: Arc::new(serde_json::from_value(model.clone()).unwrap()),
                datasets: Arc::new(std::collections::BTreeMap::from([(
                    "fact".into(),
                    fact.clone(),
                )])),
                parameters: Default::default(),
                limits: Default::default(),
                forecasts: None,
            };
            let reads = Arc::new(Reads::new(vec![snapshot.clone()], model.clone(), false));
            let service =
                QueryService::new(reads, Some(store.clone()), engine(&root, 20), 1).unwrap();
            for result in [
                runner.execute_query(q.clone()).await,
                service.execute_query("tenant", "v1", q, None, None).await,
            ] {
                let error = result.unwrap_err();
                assert_eq!(
                    (error.status, error.code.as_str()),
                    (422, "UNSUPPORTED_QUERY")
                );
                assert!(
                    error.message.contains(&format!("'{name}' cannot skip")),
                    "{}",
                    error.message
                );
            }
        }
    }
}
#[tokio::test]
async fn slicer_bounds_and_list_windows_keep_page_filters() {
    let field = json!({"kind":"field_ref","name":"amount"});
    let spec = json!({"from_datasource":"fact","select":[{"expression":field}],
        "group_by":[field],"sort_by":[{"expression":field}],"limit":2,"offset":0,
        "filters":[{"expression":{"kind":"field_ref","name":"owner"},"op":"eq","values":["u"]}]});
    let roles = json!({"filter_target":"field:amount"});
    let plan = serde_json::from_value(json!({"visuals":[
        {"name":"bounds","kind":"slicer","slicer_style":"range","data_roles":roles,"query":spec},
        {"name":"choices","kind":"slicer","data_roles":roles,"query":spec}
    ]}))
    .unwrap();
    let runner = MemoryVisualRunner {
        model: Default::default(),
        datasets: Arc::new(std::collections::BTreeMap::from([(
            "fact".into(),
            Arc::new(dataset()),
        )])),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    let out = materialize_runtime_results(
        &plan,
        &SemanticModel::default(),
        None,
        Arc::new(runner),
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(out["visuals"]["bounds"]["field:amount"], json!([2, 5]));
    assert_eq!(out["visuals"]["choices"]["field:amount"], json!([2, 3]));
    assert_eq!(out["row_limited"], json!(["choices"]));
}

#[tokio::test]
async fn memory_visuals_return_scalar_parameters_and_reject_unauthorized_rls() {
    let runner = MemoryVisualRunner {
        model: Arc::new(SemanticModel::default()),
        datasets: Arc::new(std::collections::BTreeMap::from([(
            "fact".into(),
            Arc::new(dataset()),
        )])),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    let plan:RenderPlan=serde_json::from_value(json!({"visuals":[{"name":"total","kind":"card","data_roles":{"value":"measure:total","title":"parameter:label"},"query":{"from_datasource":"fact","select":[{"alias":"total","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]}}]}}]})).unwrap();
    let options = MaterializationOptions {
        parameters: std::collections::BTreeMap::from([("label".into(), json!("Orders"))]),
        ..Default::default()
    };
    let out = materialize_runtime_results(
        &plan,
        &SemanticModel::default(),
        None,
        Arc::new(runner),
        options,
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        json!({"schema_version":"2.0.0","visuals":{"total":{"measure:total":611,"parameter:label":"Orders"}},"forecast_models":{}})
    );
    let broken: RenderPlan = serde_json::from_value(json!({"visuals":[{"name":"bar","kind":"bar","data_roles":{"x_axis":"field:k"},"query":null}]})).unwrap();
    let empty = || MemoryVisualRunner {
        model: Default::default(),
        datasets: Default::default(),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    let out = materialize_runtime_results(
        &broken,
        &SemanticModel::default(),
        None,
        Arc::new(empty()),
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        out["visuals"]["bar"],
        json!({"status":"data_unavailable","reason":"query_unavailable"})
    );
    let denied = MemoryVisualRunner {
        model: Arc::new(serde_json::from_value(security()).unwrap()),
        datasets: Default::default(),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    assert_eq!(
        denied.execute_query(totals()).await.unwrap_err().code,
        "SEMANTIC_RLS_UNAVAILABLE"
    );
}

#[tokio::test]
async fn parquet_aggregate_reads_all_9994_rows_when_legacy_budget_is_one() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage(&root);
    let rows = (0..9994i64)
        .map(|n| {
            vec![
                Cell::Scalar(Scalar::Int((n % 2).into())),
                Cell::Scalar(Scalar::Int(n.into())),
            ]
        })
        .collect();
    let d = Dataset {
        name: "fact".into(),
        columns: vec!["k".into(), "amount".into()],
        rows,
        window: None,
    };
    let snap = storage.prepare("tenant", "fact", d, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snap], json!(null), false));
    let duck = engine(&root, 2);
    let service = QueryService::new(reads, Some(storage), duck.clone(), 1).unwrap();
    let mut q = totals();
    q.sort_by.clear();
    let mut grouped = q.clone();
    grouped.select.push(SelectItem {
        expression: Expression {
            kind: "window".into(),
            name: "sum".into(),
            children: vec![q.select[1].expression.clone()],
            ..Default::default()
        },
        alias: "all".into(),
    });
    let result = service
        .execute_query_batch("tenant", "v1", vec![q, grouped], None, None)
        .await
        .unwrap();
    assert_eq!(
        result[0].as_ref().unwrap().encode().unwrap()["rows"],
        json!([{"k":0,"total":24965012},{"k":1,"total":24970009}])
    );
    assert_eq!(
        result[1].as_ref().unwrap().encode().unwrap()["rows"],
        json!([{"k":0,"total":24965012,"all":49935021},{"k":1,"total":24970009,"all":49935021}])
    );
    duck.close().await.unwrap()
}
#[tokio::test]
async fn adjacent_utc_nanoseconds_remain_distinct_and_decimals_keep_scale() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage(&root);
    let first = "2026-01-02T03:04:05.123456789+00:00";
    let second = "2026-01-02T03:04:05.123456790+00:00";
    let d=decode_dataset(&json!({"name":"fact","columns":["ts","amount"],"rows":[{"ts":first,"amount":"10.125"},{"ts":second,"amount":"20.250"}],"scalar_encoding_version":1,"scalar_types":{"0":{"ts":"timestamp","amount":"decimal"},"1":{"ts":"timestamp","amount":"decimal"}}}),"fact").unwrap();
    let snap = storage
        .prepare("tenant", "fact", d.clone(), None)
        .await
        .unwrap();
    assert_eq!(
        *storage
            .load(
                "tenant",
                &snap.manifest,
                "fact",
                &snap.manifest_sha256,
                false
            )
            .await
            .unwrap(),
        d
    );
    let reads = Arc::new(Reads::new(vec![snap], json!(null), false));
    let service = QueryService::new(reads, Some(storage), engine(&root, 10), 1).unwrap();
    let q = query(
        json!({"from_datasource":"fact","select":[{"expression":{"kind":"field_ref","name":"ts"}},{"expression":{"kind":"field_ref","name":"amount"}}, {"alias":"parsed","expression":{"kind":"func","name":"parse_datetime","children":[{"kind":"field_ref","name":"ts"},{"kind":"literal","value":"auto"}]}}],"filters":[{"op":"eq","expression":{"kind":"field_ref","name":"ts"},"values":[second]}]}),
    );
    let r = service
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    assert_eq!(
        r.encode().unwrap()["rows"],
        json!([{"ts":second,"amount":"20.250","parsed":second}])
    )
}
#[tokio::test]
async fn an_exclusive_end_keeps_the_whole_last_day() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage(&root);
    let data = decode_dataset(
        &json!({"name":"fact","columns":["ts","n"],"rows":[
            {"ts":"2024-03-31T23:59:59","n":1},{"ts":"2024-04-01T00:00:00","n":2},
            {"ts":"2024-04-30T18:00:00","n":4},{"ts":"2024-05-01T00:00:00","n":8}],
            "scalar_encoding_version":1,"scalar_types":{"0":{"ts":"datetime"},
            "1":{"ts":"datetime"},"2":{"ts":"datetime"},"3":{"ts":"datetime"}}}),
        "fact",
    )
    .unwrap();
    let snap = storage.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snap], json!(null), false));
    let service = QueryService::new(reads, Some(storage), engine(&root, 10), 1).unwrap();
    for (low, end, total) in [
        ("2024-04-01", "2024-05-01", 6),
        ("2024-04-30", "2024-05-01", 4),
    ] {
        let day = json!({"kind":"field_ref","name":"ts"});
        let q = query(json!({"from_datasource":"fact",
            "select":[{"alias":"total","expression":{"kind":"agg","name":"sum",
                "children":[{"kind":"field_ref","name":"n"}]}}],
            "filters":[{"op":"gte","expression":day,"values":[low]},
                {"op":"lt","expression":day,"values":[end]}]}));
        let result = service
            .execute_query("tenant", "v1", q, None, None)
            .await
            .unwrap();
        assert_eq!(result.encode().unwrap()["rows"], json!([{"total":total}]));
    }
}
#[tokio::test]
async fn a_date_bound_on_a_zoned_column_is_the_utc_day_it_groups_into() {
    for (kind, fraction) in [("datetime", ""), ("timestamp", ".000000001")] {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(&root);
        let mut rows = Vec::new();
        let mut types = serde_json::Map::new();
        for (i, moment) in [
            "2024-04-29T23:30:00",
            "2024-04-30T00:30:00",
            "2024-04-30T23:30:00",
            "2024-05-01T00:00:00",
        ]
        .iter()
        .enumerate()
        {
            rows.push(json!({"ts":format!("{moment}{fraction}+00:00"),"n":1 << i}));
            types.insert(i.to_string(), json!({"ts":kind}));
        }
        let data = decode_dataset(
            &json!({"name":"fact","columns":["ts","n"],"rows":rows,
                "scalar_encoding_version":1,"scalar_types":types}),
            "fact",
        )
        .unwrap();
        let snap = storage.prepare("tenant", "fact", data, None).await.unwrap();
        let reads = Arc::new(Reads::new(vec![snap], json!(null), false));
        let service = QueryService::new(reads, Some(storage), engine(&root, 10), 10).unwrap();
        let ts = json!({"kind":"field_ref","name":"ts"});
        let total = json!({"alias":"total","expression":{"kind":"agg","name":"sum",
            "children":[{"kind":"field_ref","name":"n"}]}});
        let bounded = query(json!({"from_datasource":"fact","select":[total],
            "filters":[{"op":"gte","expression":ts,"values":["2024-04-30"]},
                {"op":"lt","expression":ts,"values":["2024-05-01"]}]}));
        let result = service
            .execute_query("tenant", "v1", bounded, None, None)
            .await
            .unwrap();
        assert_eq!(result.encode().unwrap()["rows"], json!([{"total":6}]));
        if kind == "timestamp" {
            continue;
        }
        let day = json!({"kind":"func","name":"date_trunc","children":[
            ts,{"kind":"literal","value":"day"}]});
        let grouped = query(json!({"from_datasource":"fact","group_by":[day],
            "select":[{"alias":"day","expression":day},total],
            "sort_by":[{"expression":{"kind":"field_ref","name":"day"},"direction":"asc"}]}));
        let result = service
            .execute_query("tenant", "v1", grouped, None, None)
            .await
            .unwrap();
        assert_eq!(
            result.encode().unwrap()["rows"],
            json!([{"day":"2024-04-29","total":1},{"day":"2024-04-30","total":6},
                {"day":"2024-05-01","total":8}])
        );
    }
}
#[test]
fn a_zoned_column_takes_a_date_only_where_midnight_splits_whole_days() {
    use crate::sql::{Bindings, Sql};
    let field = PhysicalField {
        name: "ts".into(),
        physical_type: PhysicalType::Timestamp,
        nullable: true,
        precision: None,
        scale: None,
        time_unit: Some(TimestampUnit::Us),
        timezone: Some("UTC".into()),
    };
    let fields = std::collections::BTreeMap::from([("ts".to_owned(), field)]);
    let accepts = |op: &str, values: serde_json::Value| {
        let q = query(json!({"from_datasource":"fact","filters":[
            {"op":op,"expression":{"kind":"field_ref","name":"ts"},"values":values}]}));
        let mut params = Bindings::default();
        let mut sql = Sql {
            fields: &fields,
            params: &mut params,
            query: &q,
        };
        sql.filter(&q.filters[0]).is_ok()
    };
    for (op, whole) in [
        ("gte", true),
        ("lt", true),
        ("gt", false),
        ("lte", false),
        ("eq", false),
        ("ne", false),
        ("in", false),
    ] {
        assert_eq!(accepts(op, json!(["2024-04-30"])), whole, "{op}");
        assert!(accepts(op, json!(["2024-04-30T00:00:00+00:00"])), "{op}");
        assert!(!accepts(op, json!(["2024-04-30T00:00:00"])), "{op}");
    }
    assert!(!accepts("between", json!(["2024-04-29", "2024-04-30"])));
}
#[tokio::test]
async fn removing_visual_context_keeps_identity_and_inactive_policy_checks() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage(&root);
    let snap = storage
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let p = principal("u");
    let mut m = security();
    let q = query(
        json!({"from_datasource":"fact","select":[{"alias":"first","expression":{"kind":"modify","name":"all_selected","entity":"fact","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]}]}}]}),
    );
    for broken in [false, true] {
        if broken {
            m["rls_intents"].as_array_mut().unwrap().push(json!({"entity":"fact","roles":["other"],"expression":{"kind":"literal","value":"yes"}}))
        }
        let reads = Arc::new(Reads::new(vec![snap.clone()], m.clone(), false));
        let service =
            QueryService::new(reads, Some(storage.clone()), engine(&root, 10), 1).unwrap();
        let r = service
            .execute_query("tenant", "v1", q.clone(), Some(&p), None)
            .await;
        if broken {
            assert_eq!(r.unwrap_err().code, "SEMANTIC_RLS_UNAVAILABLE")
        } else {
            assert_eq!(r.unwrap().encode().unwrap()["rows"], json!([{"first":10}]))
        }
    }
}
#[test]
fn invalid_concurrency_and_spill_settings_are_not_accepted() {
    let mut l = DuckDBLimits {
        max_concurrent_queries: 4,
        max_tenant_queries: 4,
        ..Default::default()
    };
    assert!(l.validate().is_err());
    l.max_tenant_queries = 2;
    l.memory_limit = "0MiB".into();
    assert!(l.validate().is_err());
    l.memory_limit = "256MiB".into();
    l.deadline = std::time::Duration::ZERO;
    assert!(l.validate().is_err())
}

#[tokio::test]
async fn unicode_rls_and_text_filters_keep_python_semantics() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let manager = json!({"kind":"field_ref","name":"owner"});
    let text = |name: &str, child: serde_json::Value| json!({"kind":"func","name":name,"children":[child]});
    let eq = json!({"kind":"binary","op":"eq","children":[text("upper",text("trim",manager.clone())),{"kind":"principal"}]});
    let contains = json!({"kind":"func","name":"contains","children":[text("lower",manager.clone()),{"kind":"literal","value":"straße"}]});
    let mut m = security();
    m["rls_intents"][0]["expression"] = json!({"kind":"binary","op":"or","children":[{"kind":"binary","op":"and","children":[eq,contains]},text("is_blank",manager.clone())]});
    let rows = [
        Some(" Straße "),
        Some("STRASSE"),
        Some("other"),
        None,
        Some(""),
    ]
    .iter()
    .enumerate()
    .map(|(i, s)| json!({"amount":i,"owner":s}))
    .collect::<Vec<_>>();
    let data = decode_dataset(
        &json!({"name":"fact","columns":["amount","owner"],"rows":rows}),
        "fact",
    )
    .unwrap();
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], m, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let mut q = query(
        json!({"from_datasource":"fact","select":[{"expression":{"kind":"field_ref","name":"amount"}}]}),
    );
    let all = q.clone();
    q.filters.push(Predicate {
        context: false,
        expression: Expression::field("owner"),
        op: "contains".into(),
        values: vec![json!("STRASSE")],
    });
    let results = service
        .execute_query_batch(
            "tenant",
            "v1",
            vec![all, q],
            Some(&principal("STRASSE")),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        results[0].as_ref().unwrap().encode().unwrap()["rows"],
        json!([{"amount":0},{"amount":3},{"amount":4}])
    );
    assert_eq!(
        results[1].as_ref().unwrap().encode().unwrap()["rows"],
        json!([{"amount":0}])
    );
}

#[test]
fn unicode_sensitive_mappings_do_not_silently_widen_access() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    for (op, input, expected) in [
        ("lower", "İ", "i̇"),
        ("upper", "straße", "STRASSE"),
        ("casefold", "µςſ", "μσs"),
    ] {
        let expr = crate::sql::mapped_text("$1", op).unwrap();
        let value: String = conn
            .query_row(&format!("SELECT {expr}"), [input], |r| r.get(0))
            .unwrap();
        assert_eq!(value, expected)
    }
    let expr = crate::sql::mapped_text("$1", "lower").unwrap();
    let value: duckdb::Result<String> =
        conn.query_row(&format!("SELECT {expr}"), ["ΟΣ"], |r| r.get(0));
    assert!(value.is_err())
}

#[test]
fn long_relabels_keep_the_meaning_of_short_ones() {
    use crate::sql::{Bindings, Sql, arguments};
    let literal = |text: &str| Expression {
        kind: "literal".into(),
        value: json!(text),
        ..Default::default()
    };
    let relabel = |last: &str| {
        let mut children = vec![Expression::field("k")];
        for n in 0..40 {
            children.push(literal(&format!("key {n}")));
            children.push(literal(&format!("label {}", n % 7)));
        }
        for (key, label) in [
            ("key 3", "late"),
            ("", "empty"),
            ("ñ, 'x'", ""),
            ("last", last),
        ] {
            children.push(literal(key));
            children.push(literal(label));
        }
        Expression {
            kind: "func".into(),
            name: "relabel".into(),
            children,
            ..Default::default()
        }
    };
    let field = PhysicalField {
        name: "k".into(),
        physical_type: PhysicalType::String,
        nullable: true,
        precision: None,
        scale: None,
        time_unit: None,
        timezone: None,
    };
    let fields = std::collections::BTreeMap::from([("k".to_owned(), field)]);
    let query = QuerySpec::default();
    let conn = duckdb::Connection::open_in_memory().unwrap();
    let rows = "(1,'key 3'),(2,'key 39'),(3,''),(4,'ñ, ''x'''),(5,'last'),(6,'KEY 3'),(7,NULL)";
    let evaluate = |e: &Expression, chained: bool| {
        let mut params = Bindings::default();
        let mut sql = Sql {
            fields: &fields,
            params: &mut params,
            query: &query,
        };
        let text = if chained {
            let args = arguments(e, |child| sql.expr(child)).unwrap();
            sql.combine(e, &args).unwrap()
        } else {
            sql.expr(e).unwrap()
        };
        let found: Vec<Option<String>> = conn
            .prepare(&format!(
                "SELECT {text} FROM (VALUES {rows}) t(n,k) ORDER BY n"
            ))
            .unwrap()
            .query_map(duckdb::params_from_iter(params.0.iter()), |row| row.get(0))
            .unwrap()
            .collect::<duckdb::Result<_>>()
            .unwrap();
        (text.contains("CASE"), found)
    };
    for (last, listed) in [("end", true), ("a\u{1f}b", false)] {
        let e = relabel(last);
        let (chained, found) = evaluate(&e, false);
        assert_eq!(chained, !listed);
        assert_eq!((true, found.clone()), evaluate(&e, true));
        let expected = [
            Some("label 3"),
            Some("label 4"),
            Some("empty"),
            Some(""),
            Some(last),
            Some("KEY 3"),
            None,
        ];
        assert_eq!(
            found.iter().map(Option::as_deref).collect::<Vec<_>>(),
            expected
        );
    }
}

#[tokio::test]
async fn parquet_source_uses_v1_frames_and_validates_counts_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let initial = storage(&root);
    let schema = [
        ("id", PhysicalType::Int64, false),
        ("v", PhysicalType::Float64, true),
    ]
    .into_iter()
    .map(|(name, physical_type, nullable)| PhysicalField {
        name: name.to_owned(),
        physical_type,
        nullable,
        precision: None,
        scale: None,
        time_unit: None,
        timezone: None,
    })
    .collect::<Vec<_>>();
    let data = decode_dataset(
        &json!({"name":"fact","columns":["id","v"],"rows":[{"id":1,"v":-0.0},{"id":-2,"v":null}]}),
        "fact",
    )
    .unwrap();
    let snapshot = initial
        .prepare("tenant", "fact", data, Some(schema.clone()))
        .await
        .unwrap();
    let expected = "418decea0af403e58adf11c4465a170d2e68333d08e189aaf687bd35d118e739";
    assert_eq!(snapshot.manifest.logical_content_sha256, expected);
    let file = &snapshot.manifest.files[0];
    let path = root.path().join("input.parquet");
    initial
        .backend
        .download_to(&file.reference, &path, file.bytes)
        .await
        .unwrap();
    let to = storage(&root);
    let source = |row_count| ParquetDataset {
        name: "fact".into(),
        schema: schema.clone(),
        row_count,
        parquet_path: path.clone(),
    };
    assert!(
        to.prepare_parquet("tenant", "fact", source(3))
            .await
            .is_err()
    );
    assert!(to.backend.list("tenants/tenant/").await.unwrap().is_empty());
    let imported = to
        .prepare_parquet("tenant", "fact", source(2))
        .await
        .unwrap();
    assert_eq!(imported.manifest.logical_content_sha256, expected);
    assert_eq!(imported.manifest_sha256, snapshot.manifest_sha256)
}

#[tokio::test]
async fn parquet_source_above_the_worker_row_default_publishes_and_queries() {
    let root = tempfile::tempdir().unwrap();
    let rows = dataviz_dataset_snapshot::DEFAULT_MAX_ROWS + 1;
    let path = root.path().join("large.parquet");
    let columns = [("k", 2), ("amount", i64::MAX)].map(|(name, modulus)| {
        let values = (0..rows as i64).map(|n| n % modulus);
        (
            name,
            Arc::new(Int64Array::from_iter_values(values)) as ArrayRef,
        )
    });
    let batch = RecordBatch::try_from_iter(columns).unwrap();
    let mut writer =
        ArrowWriter::try_new(std::fs::File::create(&path).unwrap(), batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
    let storage = storage(&root);
    let snapshot = storage
        .prepare_parquet(
            "tenant",
            "fact",
            ParquetDataset {
                name: "fact".into(),
                parquet_path: path,
                schema: ["k", "amount"]
                    .map(|name| PhysicalField {
                        name: name.into(),
                        physical_type: PhysicalType::Int64,
                        nullable: false,
                        precision: None,
                        scale: None,
                        time_unit: None,
                        timezone: None,
                    })
                    .to_vec(),
                row_count: rows,
            },
        )
        .await
        .unwrap();
    assert_eq!(snapshot.manifest.total_rows, rows);
    let reads = Arc::new(Reads::new(vec![snapshot], json!(null), false));
    let service = QueryService::new(reads, Some(storage), engine(&root, 10), 10).unwrap();
    let mut q = totals();
    q.sort_by.clear();
    let result = service
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 2);
}

#[tokio::test]
async fn lod_dimensions_match_qualified_group_keys() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snapshot = store
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], json!(null), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    for name in ["exclude", "include"] {
        let mut results = Vec::new();
        for entity in ["", "fact"] {
            let key = json!({"kind":"field_ref","entity":entity,"name":"k"});
            let total = json!({"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]});
            let q = query(json!({
                "from_datasource":"fact",
                "select":[
                    {"alias":"k","expression":key},
                    {"alias":"group","expression":total},
                    {"alias":"lod","expression":{"kind":"lod","name":name,"children":[
                        total, {"kind":"field_ref","name":"k","data_type":"string"}]}}
                ],
                "group_by":[key],
                "sort_by":[{"expression":{"kind":"field_ref","name":"k"},"direction":"asc"}]
            }));
            let rows = service
                .execute_query("tenant", "v1", q, None, None)
                .await
                .unwrap()
                .encode()
                .unwrap()["rows"]
                .clone();
            results.push(rows);
        }
        assert_eq!(results[0], results[1], "{name}");
        let rows = results[0].as_array().unwrap();
        assert!(rows.len() > 1);
        let sum: f64 = rows.iter().filter_map(|row| row["group"].as_f64()).sum();
        for row in rows {
            let expected = if name == "exclude" {
                sum
            } else {
                row["group"].as_f64().unwrap()
            };
            assert_eq!(row["lod"].as_f64().unwrap(), expected, "{name}");
        }
    }
}

#[tokio::test]
async fn rows_can_be_sorted_by_the_total_of_one_of_their_dimensions() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let data = decode_dataset(
        &json!({"name":"fact","columns":["k","part","amount"],"rows":[
            {"k":"a","part":"x","amount":9},{"k":"a","part":"y","amount":1},
            {"k":"b","part":"x","amount":4},{"k":"b","part":"y","amount":8},
            {"k":"c","part":"x","amount":1}]}),
        "fact",
    )
    .unwrap();
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let total = json!({"kind":"agg","name":"sum","children":[field("amount")]});
    let model = json!({
        "entities":[{"name":"fact","fields":[{"name":"k"},{"name":"part"},{"name":"amount"}]}],
        "metrics":[{"name":"Total","entity":"fact","expression":total}]
    });
    let q = query(json!({
        "from_datasource":"fact",
        "select":[
            {"alias":"k","expression":field("k")},
            {"alias":"part","expression":field("part")},
            {"alias":"amount","expression":total}
        ],
        "group_by":[field("k"), field("part")],
        "sort_by":[
            {"expression":{"kind":"lod","name":"exclude","children":[
                {"kind":"measure_ref","name":"Total"}, field("part")]},"direction":"desc"},
            {"expression":field("k"),"direction":"asc"},
            {"expression":field("part"),"direction":"asc"}
        ]
    }));
    let snapshot = store
        .prepare("tenant", "fact", data.clone(), None)
        .await
        .unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model.clone(), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    let stored = service
        .execute_query("tenant", "v1", q.clone(), None, None)
        .await
        .unwrap();
    let runner = MemoryVisualRunner {
        model: Arc::new(serde_json::from_value(model).unwrap()),
        datasets: Arc::new(std::collections::BTreeMap::from([(
            "fact".into(),
            Arc::new(data),
        )])),
        parameters: Default::default(),
        limits: Default::default(),
        forecasts: None,
    };
    let memory = runner.execute_query(q).await.unwrap();
    for result in [stored, memory] {
        let rows = result.encode().unwrap()["rows"].clone();
        let order: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                format!(
                    "{}{}",
                    row["k"].as_str().unwrap(),
                    row["part"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(order, ["bx", "by", "ax", "ay", "cx"]);
        assert_eq!(rows[0].as_object().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn disk_lease_survives_external_eviction_and_new_readers_revalidate() {
    let root = tempfile::tempdir().unwrap();
    let first = storage(&root);
    let other = storage(&root);
    let s = first
        .prepare("tenant", "fact", dataset(), None)
        .await
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let files = first
        .query_files("tenant", &s.manifest, &s.manifest_sha256, end)
        .await
        .unwrap();
    let reused = other
        .query_files("tenant", &s.manifest, &s.manifest_sha256, end)
        .await
        .unwrap();
    assert_eq!(reused.paths, files.paths);
    drop(reused);
    other.evict_tenant("tenant").await.unwrap();
    assert!(files.paths[0].exists());
    assert!(
        other
            .query_files("tenant", &s.manifest, &s.manifest_sha256, end)
            .await
            .is_err()
    );
    let fresh = first
        .query_files("tenant", &s.manifest, &s.manifest_sha256, end)
        .await
        .unwrap();
    assert_ne!(files.paths, fresh.paths);
    drop(files);
    let path = fresh.paths[0].clone();
    drop(fresh);
    let mut bytes = tokio::fs::read(&path).await.unwrap();
    bytes[0] ^= 1;
    tokio::fs::write(path, bytes).await.unwrap();
    assert!(
        first
            .query_files("tenant", &s.manifest, &s.manifest_sha256, end)
            .await
            .is_err()
    )
}

#[test]
fn omitted_expression_fields_serialize_canonically() {
    let omitted: Expression =
        serde_json::from_value(json!({"kind":"field_ref","name":"k"})).unwrap();
    let explicit: Expression = serde_json::from_value(
        json!({"kind":"field_ref","name":"k","data_type":"unknown","entity":"","op":"",
            "value":null,"distinct":false,"children":[]}),
    )
    .unwrap();
    assert_eq!(omitted, explicit);
    assert_eq!(
        serde_json::to_value(omitted).unwrap()["data_type"],
        "unknown"
    );
}

#[tokio::test]
async fn calculated_filters_follow_the_visual_and_its_tables() {
    let model = json!({
        "entities":[{"name":"fact","fields":[{"name":"day"},{"name":"kind"},{"name":"amount"},
            {"name":"chosen","expression":{"kind":"set_membership","name":"picked","entity":"kind"}}]},
            {"name":"days","fields":[{"name":"day"},{"name":"month"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"days","from_fields":["day"],"to_fields":["day"],
            "cardinality":"many_to_one","cross_filter":"single"}],
        "parameters":[{"name":"picked","data_type":"string","default_value":["b", null]}]
    });
    let fact = json!({"columns":["day","kind","amount"],"rows":[
        {"day":1,"kind":"a","amount":10},{"day":1,"kind":"b","amount":1},
        {"day":2,"kind":"a","amount":20},{"day":3,"kind":null,"amount":4}]});
    let days = json!({"columns":["day","month"],"rows":[
        {"day":1,"month":"jan"},{"day":2,"month":"jan"},{"day":3,"month":"feb"},{"day":4,"month":"feb"}]});
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, data) in [("fact", &fact), ("days", &days)] {
        let data = decode_dataset(data, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 100).unwrap();
    let person = principal("u");
    let run = |q| service.execute_query("tenant", "v1", q, Some(&person), None);
    let field = |entity: &str, name: &str| json!({"kind":"field_ref","entity":entity,"name":name});
    let agg =
        |name: &str, field: serde_json::Value| json!({"kind":"agg","name":name,"children":[field]});
    let test = |op: &str, left: serde_json::Value, right: serde_json::Value| json!({"kind":"binary","op":op,"children":[left,right]});
    let total = agg("sum", field("fact", "amount"));
    let modify = |name: &str, entity: &str, predicate: Option<serde_json::Value>| {
        let mut children = vec![total.clone()];
        children.extend(predicate);
        json!({"kind":"modify","name":name,"entity":entity,"children":children})
    };
    let is_a = test(
        "eq",
        field("fact", "kind"),
        json!({"kind":"literal","value":"a"}),
    );
    let last = agg("max", field("days", "day"));
    let q = query(
        json!({"from_datasource":"fact","group_by":[field("days","month")],"select":[
        {"alias":"month","expression":field("days","month")},
        {"alias":"kept","expression":modify("add_filter","fact",Some(is_a.clone()))},
        {"alias":"other","expression":modify("add_filter","fact",Some(json!({"kind":"unary","op":"not","children":[is_a]})))},
        {"alias":"running","expression":modify("reset_filter","days",Some(test("le",field("days","day"),last.clone())))},
        {"alias":"all","expression":modify("remove_filter","fact",None)},
        {"alias":"newest","expression":modify("add_filter","fact",Some(test("eq",field("fact","day"),agg("max",field("fact","day")))))},
        {"alias":"mean","expression":{"kind":"modify","name":"avg_values","children":[total,field("fact","kind")]}},
        {"alias":"blank","expression":modify("replace_filter","",Some(json!({"kind":"func","name":"is_blank","children":[field("fact","kind")]})))},
        {"alias":"last","expression":last}]}),
    );
    let result = run(q).await.unwrap().encode().unwrap();
    assert_eq!(
        result["rows"],
        json!([
            {"month":"jan","kept":30,"other":1,"running":31,"all":35,"newest":20,"mean":15.5,"blank":null,"last":2},
            {"month":"feb","kept":null,"other":4,"running":35,"all":35,"newest":4,"mean":4.0,"blank":4,"last":4}
        ])
    );
    let above = |op: &str, value: i64| {
        query(
            json!({"from_datasource":"fact","group_by":[field("fact","kind")],
            "select":[{"alias":"kind","expression":field("fact","kind")},{"alias":"total","expression":total}],
            "filters":[{"op":op,"expression":total,"values":[value]}]}),
        )
    };
    for (op, value, expected) in [
        (
            "gte",
            4,
            json!([{"kind":"a","total":30},{"kind":null,"total":4}]),
        ),
        ("lte", 1, json!([{"kind":"b","total":1}])),
        (
            "ne",
            30,
            json!([{"kind":"b","total":1},{"kind":null,"total":4}]),
        ),
    ] {
        let result = run(above(op, value)).await.unwrap();
        assert_eq!(result.encode().unwrap()["rows"], expected);
    }
    for (chosen, expected) in [
        (
            true,
            json!([{"kind":"b","total":1},{"kind":null,"total":4}]),
        ),
        (false, json!([{"kind":"a","total":30}])),
    ] {
        let mut filtered = above("gte", 1);
        filtered.filters.push(
            serde_json::from_value(
                json!({"op":"eq","expression":field("fact","chosen"),"values":[chosen]}),
            )
            .unwrap(),
        );
        let result = run(filtered).await.unwrap();
        assert_eq!(result.encode().unwrap()["rows"], expected);
    }
}

#[tokio::test]
async fn fixed_totals_ignore_filters_and_count_each_member_once() {
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let agg =
        |name: &str, of: &serde_json::Value| json!({"kind":"agg","name":name,"children":[of]});
    let window = |of: &serde_json::Value| json!({"kind":"window","name":"sum","children":[of]});
    let lod = |name: &str, keys: &[serde_json::Value]| {
        let mut children = vec![agg("sum", &field("n"))];
        children.extend_from_slice(keys);
        json!({"kind":"lod","name":name,"children":children})
    };
    let days = [
        "2024-01-05",
        "2024-01-20",
        "2023-01-09",
        "2024-02-01",
        "2024-03-01",
    ];
    let rows: Vec<_> = [("N", "a"), ("N", "a"), ("N", "b"), ("S", "a"), ("S", "c")]
        .iter()
        .zip(days)
        .enumerate()
        .map(|(row, ((region, customer), day))| {
            json!({"region":region,"customer":customer,"day":day,"n":1 << row})
        })
        .collect();
    let types: serde_json::Map<_, _> = (0..rows.len())
        .map(|row| (row.to_string(), json!({"day":"date"})))
        .collect();
    let raw = json!({"columns":["region","customer","day","n"],"rows":rows,
        "scalar_encoding_version":1,"scalar_types":types});
    let total = json!({"kind":"binary","op":"add","children":[agg("sum", &field("n")),{"kind":"literal","value":1}]});
    let label = json!({"kind":"binary","op":"concat","children":[{"kind":"literal","value":"total="},
        {"kind":"func","name":"to_string","children":[{"kind":"measure_ref","name":"total"}]}]});
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"region"},{"name":"customer"},
        {"name":"day","data_type":"date"},{"name":"n"}]}],"metrics":[{"name":"total","expression":total},
        {"name":"label","expression":agg("sum", &label)}]});
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let data = decode_dataset(&raw, "fact").unwrap();
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let customer = lod("fixed", &[field("customer")]);
    let q = query(
        json!({"from_datasource":"fact","select":[{"alias":"label","expression":{"kind":"measure_ref","name":"label"}}]}),
    );
    let rows = service
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(rows["rows"], json!([{"label":"total=32"}]));
    let everyone = lod("fixed", &[]);
    let north = |context: bool| json!([{"op":"eq","expression":field("region"),"values":["N"],"context":context}]);
    let large_customers = json!({"op":"eq","expression":{"kind":"binary","op":"gt","children":[customer,{"kind":"literal","value":4}]},"values":[true],"context":true});
    let mixed = query(
        json!({"from_datasource":"fact","select":[{"alias":"v","expression":everyone}],
        "filters":[large_customers,{"op":"eq","expression":field("region"),"values":["N"],"context":true}]}),
    );
    let refused = service
        .execute_query("tenant", "v1", mixed, None, None)
        .await;
    assert!(refused.is_err());
    let large = json!([{"op":"gte","expression":customer,"values":[10]}]);
    let binary = |op: &str, left: serde_json::Value, right: serde_json::Value| json!({"kind":"binary","op":op,"children":[left, right]});
    let filled =
        json!({"kind":"func","name":"coalesce","children":[customer,{"kind":"literal","value":0}]});
    let month = json!({"kind":"func","name":"month","children":[field("day")]});
    let share = agg("sum", &binary("div", field("n"), customer.clone()));
    for (name, value, by_region, filters, expected) in [
        ("sum", agg("sum", &customer), false, json!([]), vec![31.0]),
        (
            "each region",
            agg("sum", &customer),
            true,
            json!([]),
            vec![15.0, 27.0],
        ),
        (
            "average",
            agg("avg", &customer),
            true,
            json!([]),
            vec![7.5, 13.5],
        ),
        (
            "filled",
            agg("sum", &filled),
            true,
            json!([]),
            vec![15.0, 27.0],
        ),
        (
            "month",
            agg("sum", &lod("fixed", &[month])),
            false,
            json!([]),
            vec![31.0],
        ),
        (
            "month average",
            agg(
                "avg",
                &lod(
                    "fixed",
                    &[json!({"kind":"func","name":"month","children":[field("day")]})],
                ),
            ),
            false,
            json!([]),
            vec![31.0 / 3.0],
        ),
        (
            "everyone",
            agg("sum", &everyone),
            true,
            json!([]),
            vec![31.0, 31.0],
        ),
        ("bare", everyone.clone(), true, json!([]), vec![31.0, 31.0]),
        (
            "ratio",
            binary("div", agg("sum", &field("n")), agg("max", &everyone)),
            true,
            json!([]),
            vec![7.0 / 31.0, 24.0 / 31.0],
        ),
        (
            "share of everything",
            binary(
                "div",
                agg("sum", &everyone),
                window(&agg("sum", &field("n"))),
            ),
            false,
            json!([]),
            vec![1.0],
        ),
        (
            "share of the table",
            binary("div", agg("sum", &customer), window(&agg("sum", &customer))),
            true,
            json!([]),
            vec![15.0 / 42.0, 27.0 / 42.0],
        ),
        (
            "each row",
            share,
            true,
            json!([]),
            vec![3.0 / 11.0 + 1.0, 8.0 / 11.0 + 1.0],
        ),
        (
            "without region",
            agg("sum", &lod("exclude", &[field("region")])),
            true,
            json!([]),
            vec![31.0, 31.0],
        ),
        (
            "filtered",
            agg("sum", &customer),
            false,
            north(false),
            vec![15.0],
        ),
        (
            "filtered everyone",
            everyone.clone(),
            true,
            north(false),
            vec![31.0],
        ),
        (
            "context",
            agg("sum", &customer),
            false,
            north(true),
            vec![7.0],
        ),
        (
            "context membership before other fixed totals",
            agg("sum", &everyone),
            false,
            json!([large_customers]),
            vec![27.0],
        ),
        (
            "filter by total",
            agg("sum", &field("n")),
            false,
            large,
            vec![27.0],
        ),
    ] {
        let mut select = vec![
            json!({"alias":"value","expression":value}),
            json!({"alias":"empty","expression":{"kind":"literal","value":null}}),
        ];
        let mut group = Vec::new();
        if by_region {
            select.push(json!({"alias":"region","expression":field("region")}));
            group.push(field("region"));
        }
        let sort = json!(
            group
                .iter()
                .map(|key| json!({"expression":key}))
                .collect::<Vec<_>>()
        );
        let q = query(
            json!({"from_datasource":"fact","group_by":group,"select":select,
            "filters":filters,"sort_by":sort}),
        );
        let result = service.execute_query("tenant", "v1", q, None, None).await;
        let rows = result
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            .encode()
            .unwrap()["rows"]
            .clone();
        let values: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                assert!(row["empty"].is_null(), "{name}");
                row["value"].as_f64().unwrap()
            })
            .collect();
        assert_eq!(values.len(), expected.len(), "{name}");
        for (value, expected) in values.iter().zip(&expected) {
            assert!((value - expected).abs() < 1e-9, "{name}: {values:?}");
        }
    }
}

#[tokio::test]
async fn dates_compare_with_literals_and_today_without_the_row_engine() {
    let today = chrono::Utc::now().date_naive();
    let day = |back: i64| (today - chrono::TimeDelta::days(back)).to_string();
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let func = |name: &str, children: serde_json::Value| json!({"kind":"func","name":name,"children":children});
    let literal = |value: serde_json::Value| json!({"kind":"literal","value":value});
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"day","data_type":"date"},{"name":"n"},
        {"name":"age","expression":func("date_diff", json!([
            func("date_trunc", json!([field("day"),literal(json!("day"))])),
            func("date_trunc", json!([func("today", json!([])),literal(json!("day"))]))]))},
        {"name":"recent","expression":{"kind":"binary","op":"ge","children":[field("day"),
            {"kind":"literal","data_type":"date","value":day(5)}]}},
        {"name":"later","expression":func("date_diff", json!([field("day"),
            func("date_add", json!([field("day"),literal(json!("weeks")),field("n")]))]))},
        {"name":"tail","expression":func("substring", json!([func("to_string", json!([field("n")])),
            {"kind":"binary","op":"sub","children":[func("length", json!([func("to_string", json!([field("n")]))])),literal(json!(2))]},
            literal(json!(2))]))},
        {"name":"band","expression":{"kind":"conditional","children":[
            {"kind":"binary","op":"le","children":[{"kind":"measure_ref","name":"days"},literal(json!(5))]},
            literal(json!("new")),{"kind":"conditional","children":[
                {"kind":"binary","op":"and","children":[
                    {"kind":"binary","op":"gt","children":[{"kind":"measure_ref","name":"days"},literal(json!(5))]},
                    {"kind":"binary","op":"le","children":[{"kind":"measure_ref","name":"days"},literal(json!(90))]}]},
                literal(json!("old")),literal(json!(null))]}]}}]}],
        "metrics":[{"name":"days","entity":"fact","expression":{"kind":"agg","name":"sum","children":[
            func("date_diff", json!([func("date_trunc", json!([field("day"),literal(json!("day"))])),
                func("date_trunc", json!([func("today", json!([])),literal(json!("day"))]))]))]}},
            {"name":"units","entity":"fact","expression":{"kind":"agg","name":"sum","children":[field("n")]}}]});
    let raw = json!({"columns":["day","n"],"rows":[{"day":day(1),"n":3},{"day":day(40),"n":1234}],
        "scalar_encoding_version":1,"scalar_types":{"0":{"day":"date"},"1":{"day":"date"}}});
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let data = decode_dataset(&raw, "fact").unwrap();
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let names = ["age", "recent", "later", "tail"];
    let q = query(json!({"from_datasource":"fact","group_by":names.map(field),
        "select":names.map(|name| json!({"alias":name,"expression":field(name)})),
        "sort_by":[{"expression":field("age")}]}));
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap()["rows"],
        json!([{"age":1,"recent":true,"later":21,"tail":"3"},
            {"age":40,"recent":false,"later":8638,"tail":"34"}])
    );
    let q = query(
        json!({"from_datasource":"fact","group_by":[field("band"),field("tail")],
        "select":[{"alias":"band","expression":field("band")},{"alias":"tail","expression":field("tail")},
            {"alias":"units","expression":{"kind":"measure_ref","name":"units"}}],
        "sort_by":[{"expression":field("band")}]}),
    );
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap()["rows"],
        json!([{"band":"new","tail":"3","units":3},{"band":"old","tail":"34","units":1234}])
    );
}

#[tokio::test]
async fn dates_kept_as_text_work_next_to_real_dates() {
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let func = |name: &str, children: serde_json::Value| json!({"kind":"func","name":name,"children":children});
    let literal = |value: serde_json::Value| json!({"kind":"literal","value":value});
    let date = |value: &str| json!({"kind":"literal","data_type":"date","value":value});
    let known = func("coalesce", json!([field("day"), date("1899-12-30")]));
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"day","data_type":"date"},{"name":"n"},
        {"name":"month","expression":func("date_trunc", json!([field("day"),literal(json!("month"))]))},
        {"name":"year","expression":func("year", json!([known]))},
        {"name":"late","expression":{"kind":"binary","op":"ge","children":[known,date("2024-01-31")]}},
        {"name":"early","expression":{"kind":"binary","op":"lt","children":[field("day"),date("2024-01-31")]}},
        {"name":"same","expression":{"kind":"binary","op":"eq","children":[field("day"),literal(json!("2024-01-31T00:00:00"))]}}
    ]}]});
    let raw = json!({"columns":["day","n"],"rows":[{"day":"2024-01-31T00:00:00","n":1},
        {"day":"2023-12-31T10:30:00","n":2},{"day":null,"n":3}]});
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let data = decode_dataset(&raw, "fact").unwrap();
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let names = ["n", "month", "year", "late", "early", "same"];
    let q = query(json!({"from_datasource":"fact","group_by":names.map(field),
        "select":names.map(|name| json!({"alias":name,"expression":field(name)})),
        "sort_by":[{"expression":field("n")}]}));
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap()["rows"],
        json!([{"n":1,"month":"2024-01-01","year":2024,"late":true,"early":false,"same":true},
            {"n":2,"month":"2023-12-01","year":2023,"late":false,"early":true,"same":false},
            {"n":3,"month":null,"year":1899,"late":false,"early":null,"same":false}])
    );
}

#[tokio::test]
async fn calculated_columns_group_and_filter_without_the_row_engine() {
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let text = |value: &str| json!({"kind":"literal","value":value});
    let func = |name: &str, children: serde_json::Value| json!({"kind":"func","name":name,"children":children});
    let has = |needle: &str| {
        func(
            "contains",
            json!([func("upper", json!([field("name")])), text(needle)]),
        )
    };
    let mut nested = text("Other");
    for index in (0..120).rev() {
        nested = json!({"kind":"conditional","children":[has(&format!("K{index:03}")),text(&format!("Group {index}")),nested]});
    }
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"name"},{"name":"amount"},
        {"name":"family","expression":nested},
        {"name":"label","expression":{"kind":"lookup_map","name":"name","value":{"k001 b":"Second"}}},
        {"name":"chosen","expression":{"kind":"set_membership","name":"picked","entity":"name"}},
        {"name":"first","expression":func("split", json!([field("name"),text(" "),{"kind":"literal","value":2}]))},
        {"name":"within","expression":func("contains", json!([field("name"),field("first")]))},
        {"name":"unlike","expression":{"kind":"unary","op":"not","children":[has("K")]}},
        {"name":"size","expression":{"kind":"conditional","children":[
            {"kind":"binary","op":"gt","children":[{"kind":"measure_ref","name":"double"},{"kind":"literal","value":4}]},
            text("large"),text("small")]}},
        {"name":"clean","expression":func("regexp_replace", json!([func("trim", json!([field("name")])),text("k0"),text("-")]))}]}],
        "metrics":[{"name":"total","entity":"fact","expression":{"kind":"agg","name":"sum","children":[field("amount")]}},
            {"name":"double","entity":"fact","expression":{"kind":"agg","name":"sum","children":[
                {"kind":"binary","op":"mul","children":[{"kind":"measure_ref","name":"total"},{"kind":"literal","value":2}]}]}}],
        "parameters":[{"name":"picked","data_type":"string","default_value":["k001 b", null]}]});
    let data = decode_dataset(
        &json!({"columns":["name","amount"],"rows":[
            {"name":"k001 a ","amount":1},{"name":"k001 b","amount":2},
            {"name":"k119 c","amount":4},{"name":null,"amount":8}]}),
        "fact",
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let person = principal("u");
    let run = |name: &'static str, filters: serde_json::Value| {
        let query = query(
            json!({"from_datasource":"fact","group_by":[field(name)],"filters":filters,
            "select":[{"alias":"key","expression":field(name)},
                {"alias":"total","expression":{"kind":"agg","name":"sum","children":[field("amount")]}}],
            "sort_by":[{"expression":field("key")}]}),
        );
        let (service, person) = (&service, &person);
        async move {
            let result = service
                .execute_query("tenant", "v1", query, Some(person), None)
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"))
                .encode()
                .unwrap();
            result["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| json!([row["key"], row["total"]]))
                .collect::<serde_json::Value>()
        }
    };
    for (name, expected) in [
        (
            "family",
            json!([["Group 1", 3], ["Group 119", 4], ["Other", 8]]),
        ),
        (
            "label",
            json!([["Second", 2], ["k001 a ", 1], ["k119 c", 4], [null, 8]]),
        ),
        ("chosen", json!([[false, 5], [true, 10]])),
        ("first", json!([["a", 1], ["b", 2], ["c", 4], [null, 8]])),
        ("unlike", json!([[false, 7], [true, 8]])),
        ("within", json!([[false, 8], [true, 7]])),
        (
            "clean",
            json!([["-01 a", 1], ["-01 b", 2], ["k119 c", 4], [null, 8]]),
        ),
    ] {
        assert_eq!(run(name, json!([])).await, expected, "{name}");
    }
    assert_eq!(
        run("size", json!([])).await,
        json!([["large", 12], ["small", 3]])
    );
    let only = |op: &str, name: &str, values: serde_json::Value| json!([{"op":op,"expression":field(name),"values":values}]);
    assert_eq!(
        run("family", only("in", "family", json!(["Group 1"]))).await,
        json!([["Group 1", 3]])
    );
    assert_eq!(
        run("family", only("contains", "clean", json!(["-01"]))).await,
        json!([["Group 1", 3]])
    );
}

#[tokio::test]
async fn an_always_true_filter_keeps_a_measure_that_compares_text() {
    let fact = decode_dataset(
        &json!({"columns":["left","right","amount"],"rows":[
            {"left":"a","right":"a","amount":7}, {"left":"A","right":"a","amount":5},
            {"left":"b","right":"a","amount":3}]}),
        "fact",
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snapshot = store.prepare("tenant", "fact", fact, None).await.unwrap();
    let model = json!({"entities":[{"name":"fact","fields":[
        {"name":"left"},{"name":"right"},{"name":"amount"}]}]});
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 1).unwrap();
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let always = json!([{"op":"is_not_null","expression":field("amount"),"values":[]}]);
    for (data_type, expected) in [("string", 12), ("unknown", 7)] {
        for filters in [json!([]), always.clone()] {
            let same = json!({"kind":"binary","op":"eq","data_type":data_type,
                "children":[field("left"),field("right")]});
            let total = json!({"kind":"agg","name":"sum","children":[field("amount"),same]});
            let q = query(json!({"from_datasource":"fact","filters":filters,
                "select":[{"alias":"total","expression":total}]}));
            let result = service.execute_query("tenant", "v1", q, None, None).await;
            assert_eq!(
                result.unwrap().encode().unwrap()["rows"],
                json!([{"total":expected}])
            );
        }
    }
}

#[tokio::test]
async fn sorting_by_a_name_two_tables_share_needs_an_alias() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, labels) in [("fact", ["a", "b", "c"]), ("dim", ["y", "z", "x"])] {
        let rows: Vec<_> = (1..)
            .zip(labels)
            .map(|(id, label)| json!({"id":id,"name":label}))
            .collect();
        let data = decode_dataset(&json!({"columns":["id","name"],"rows":rows}), name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let model = json!({"entities":[
        {"name":"fact","fields":[{"name":"id"},{"name":"name"}]},
        {"name":"dim","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"dim","from_fields":["id"],"to_fields":["id"]}]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    let field = |entity: &str| json!({"kind":"field_ref","entity":entity,"name":"name"});
    let ask = |select: serde_json::Value, key: serde_json::Value| {
        let q = query(json!({"from_datasource":"fact","select":select,"limit":2,
            "sort_by":[{"expression":key,"direction":"asc"}]}));
        service.execute_query("tenant", "v1", q, None, None)
    };
    let plain = json!([{"expression":field("fact")},{"expression":field("dim")}]);
    let error = ask(plain, field("dim")).await.unwrap_err();
    assert_eq!(
        (error.status, error.code.as_str()),
        (422, "UNSUPPORTED_QUERY")
    );
    assert!(error.message.contains("alias"), "{}", error.message);
    let named = json!([{"alias":"own","expression":field("fact")},
        {"alias":"other","expression":field("dim")}]);
    let sorted = ask(named, field("dim")).await.unwrap();
    assert_eq!(
        sorted.encode().unwrap()["rows"],
        json!([{"own":"c","other":"x"},{"own":"a","other":"y"}])
    );
    let twice = json!([{"expression":field("")},{"expression":field("fact")}]);
    let sorted = ask(twice, field("fact")).await.unwrap();
    assert_eq!(
        sorted.encode().unwrap()["rows"],
        json!([{"name":"a","name_1":"a"},{"name":"b","name_1":"b"}])
    );
}

#[tokio::test]
async fn sorting_by_another_tables_column_does_not_use_the_shown_one() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, labels) in [("fact", ["a", "b", "c"]), ("dim", ["y", "z", "x"])] {
        let rows: Vec<_> = (1..)
            .zip(labels)
            .map(|(id, label)| json!({"id":id,"name":label}))
            .collect();
        let data = decode_dataset(&json!({"columns":["id","name"],"rows":rows}), name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let model = json!({"entities":[
        {"name":"fact","fields":[{"name":"id"},{"name":"name"}]},
        {"name":"dim","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"dim","from_fields":["id"],"to_fields":["id"]}]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    let field = |entity: &str| json!({"kind":"field_ref","entity":entity,"name":"name"});
    let ask = |shown: serde_json::Value| {
        let q = query(json!({"from_datasource":"fact","select":[shown],"limit":2,
            "sort_by":[{"expression":field("dim"),"direction":"asc"}]}));
        service.execute_query("tenant", "v1", q, None, None)
    };
    let error = ask(json!({"expression":field("fact")})).await.unwrap_err();
    assert_eq!(
        (error.status, error.code.as_str()),
        (422, "UNSUPPORTED_QUERY")
    );
    assert!(error.message.contains("dim.name"), "{}", error.message);
    let upper = json!({"kind":"func","name":"upper","children":[field("dim")]});
    let sorted = ask(json!({"alias":"name","expression":upper}))
        .await
        .unwrap();
    assert_eq!(
        sorted.encode().unwrap()["rows"],
        json!([{"name":"X"},{"name":"Y"}])
    );
}

#[tokio::test]
async fn a_measure_sorts_by_its_own_value_when_another_output_has_its_name() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let rows = json!([{"k":"a","sales":1,"cost":7},{"k":"b","sales":2,"cost":9},{"k":"c","sales":3,"cost":8}]);
    let raw = json!({"columns":["k","sales","cost"],"rows":rows});
    let data = decode_dataset(&raw, "fact").unwrap();
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let sum = |name: &str| json!({"kind":"agg","name":"sum","children":[field(name)]});
    let model = json!({"entities":[{"name":"fact","fields":[{"name":"k"},{"name":"sales"},{"name":"cost"}]}],
        "metrics":[{"name":"Total","entity":"fact","expression":sum("sales")}]});
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
    for (name, wanted) in [
        ("Total", json!([{"k":"c","Total":8},{"k":"b","Total":9}])),
        ("Other", json!([{"k":"b","Other":9},{"k":"c","Other":8}])),
    ] {
        let q = query(
            json!({"from_datasource":"fact","limit":2,"group_by":[field("k")],
            "select":[{"alias":"k","expression":field("k")},{"alias":name,"expression":sum("cost")}],
            "sort_by":[{"expression":{"kind":"measure_ref","name":name},"direction":"desc"}]}),
        );
        let sorted = service
            .execute_query("tenant", "v1", q, None, None)
            .await
            .unwrap();
        assert_eq!(sorted.encode().unwrap()["rows"], wanted);
    }
}
