use super::*;
use crate::tests::{Reads, engine, query, storage};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

fn field(name: &str) -> Value {
    json!({"kind":"field_ref","name":name})
}
fn sum(name: &str) -> Value {
    json!({"kind":"agg","name":"sum","children":[field(name)]})
}
fn total(inner: Value) -> Value {
    json!({"kind":"modify","name":"total","children":[inner]})
}
fn model() -> Value {
    json!({"entities":[{"name":"fact","fields":[
        {"name":"k"},{"name":"amount"},{"name":"other"},{"name":"note"}]}]})
}
fn fact() -> Dataset {
    let rows = json!([
        {"k":"pos","amount":5,"other":1,"note":"b"},
        {"k":"neg","amount":-3,"other":null,"note":"a"},
        {"k":"zero","amount":0,"other":null,"note":null},
        {"k":"void","amount":null,"other":null,"note":"c"},
        {"k":"half","amount":null,"other":2,"note":null}]);
    let raw = json!({"name":"fact","columns":["k","amount","other","note"],"rows":rows});
    decode_dataset(&raw, "fact").unwrap()
}
fn grouped(measures: Vec<(&str, Value)>, sort: Value, rest: Value) -> QuerySpec {
    let select: Vec<_> = std::iter::once(("k", field("k")))
        .chain(measures)
        .map(|(alias, expression)| json!({"alias":alias,"expression":expression}))
        .collect();
    let mut raw = json!({"from_datasource":"fact","select":select,
        "group_by":[field("k")],"sort_by":sort});
    for (name, value) in rest.as_object().unwrap() {
        raw[name.as_str()] = value.clone();
    }
    query(raw)
}
fn by(expression: Value, direction: &str) -> Value {
    json!([{"expression":expression,"direction":direction}])
}
fn names(data: &Dataset) -> Vec<String> {
    let rows = data.encode().unwrap()["rows"].clone();
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row["k"].as_str().unwrap().to_owned())
        .collect()
}
async fn service(root: &tempfile::TempDir) -> QueryService {
    let store = storage(root);
    let snapshot = store.prepare("tenant", "fact", fact(), None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model(), false));
    QueryService::new(reads, Some(store), engine(root, 50), 100).unwrap()
}
fn in_memory(q: &QuerySpec) -> Dataset {
    let model: SemanticModel = serde_json::from_value(model()).unwrap();
    let roles = BTreeSet::new();
    let access = rls::Access {
        tenant: "tenant",
        principal: None,
        roles: &roles,
    };
    let end = Instant::now() + Duration::from_secs(5);
    executor::execute(q, &model, &fact(), &access, 50, end).unwrap()
}

#[test]
fn a_formatting_measure_cannot_keep_blank_groups_alive() {
    let q = grouped(
        vec![
            ("value", sum("amount")),
            (
                "__format_color",
                json!({"kind":"measure_ref","name":"Other"}),
            ),
        ],
        json!([]),
        json!({"omit_blank_rows":true}),
    );
    assert_eq!(q.omitted_when_blank(), vec![1]);
}

#[tokio::test]
async fn blank_rows_and_blank_order_follow_the_flags_of_each_query() {
    let zero = json!({"blanks_as_zero":true});
    let omit = json!({"omit_blank_rows":true});
    let both = |limit: usize| json!({"blanks_as_zero":true,"omit_blank_rows":true,"limit":limit});
    let cases: Vec<(&str, bool, Value, &[&str])> = vec![
        (
            "desc",
            false,
            json!({}),
            &["void", "half", "pos", "zero", "neg"],
        ),
        (
            "asc",
            false,
            json!({}),
            &["neg", "zero", "pos", "void", "half"],
        ),
        (
            "desc",
            false,
            zero.clone(),
            &["pos", "zero", "void", "half", "neg"],
        ),
        ("asc", false, zero, &["neg", "void", "half", "zero", "pos"]),
        ("desc", false, omit.clone(), &["pos", "zero", "neg"]),
        ("desc", true, omit, &["half", "pos", "zero", "neg"]),
        ("desc", false, json!({"limit":2}), &["void", "half"]),
        ("desc", false, both(2), &["pos", "zero"]),
        ("desc", true, both(3), &["pos", "zero", "half"]),
        ("asc", false, both(5), &["neg", "zero", "pos"]),
    ];
    let root = tempfile::tempdir().unwrap();
    let service = service(&root).await;
    for in_context in [false, true] {
        let mut queries = Vec::new();
        for (direction, has_other, rest, _) in &cases {
            let shaped = |name: &str| {
                if in_context {
                    total(sum(name))
                } else {
                    sum(name)
                }
            };
            let mut measures = vec![("total", shaped("amount"))];
            if *has_other {
                measures.push(("other", shaped("other")));
            }
            queries.push(grouped(
                measures,
                by(field("total"), direction),
                rest.clone(),
            ));
        }
        let results = service
            .execute_query_batch("tenant", "v1", queries.clone(), None, None)
            .await
            .unwrap();
        for ((case, q), result) in cases.iter().zip(&queries).zip(results) {
            assert_eq!(names(&result.unwrap()), case.3, "{case:?} {in_context}");
            if !in_context {
                assert_eq!(names(&in_memory(q)), case.3, "{case:?} in memory");
            }
        }
    }
}

#[tokio::test]
async fn text_keys_hidden_keys_and_queries_without_measures_keep_their_rows() {
    let root = tempfile::tempdir().unwrap();
    let service = service(&root).await;
    let noted = |direction: &str, rest: Value| {
        let measures = vec![("note", field("note"))];
        let mut q = grouped(measures, by(field("note"), direction), rest);
        q.group_by.push(Expression::field("note"));
        q
    };
    let flags = json!({"blanks_as_zero":true,"omit_blank_rows":true});
    let hidden = grouped(
        vec![("other", sum("other"))],
        by(sum("amount"), "desc"),
        flags.clone(),
    );
    let keys_only = grouped(Vec::new(), json!([]), flags.clone());
    let cases: Vec<(QuerySpec, &[&str])> = vec![
        (
            noted("asc", flags.clone()),
            &["zero", "half", "neg", "pos", "void"],
        ),
        (
            noted("desc", flags),
            &["void", "pos", "neg", "zero", "half"],
        ),
        (
            noted("asc", json!({})),
            &["neg", "pos", "void", "zero", "half"],
        ),
        (hidden, &["pos", "half"]),
        (keys_only, &["pos", "neg", "zero", "void", "half"]),
    ];
    for (q, expected) in cases {
        let result = service.execute_query("tenant", "v1", q, None, None).await;
        assert_eq!(names(&result.unwrap()), expected);
    }
    let card = query(json!({"from_datasource":"fact","omit_blank_rows":true,
        "select":[{"alias":"total","expression":sum("amount")}],
        "filters":[{"op":"eq","expression":field("k"),"values":["void"]}]}));
    let result = service
        .execute_query("tenant", "v1", card, None, None)
        .await
        .unwrap();
    assert_eq!(result.encode().unwrap()["rows"], json!([{"total":null}]));
    let listed = query(json!({"from_datasource":"fact","omit_blank_rows":true,
        "select":[{"alias":"amount","expression":field("amount")}]}));
    let result = service
        .execute_query("tenant", "v1", listed, None, None)
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 5);
}

#[test]
fn flags_are_written_only_when_set_and_separate_cached_results() {
    let plain = grouped(vec![("total", sum("amount"))], json!([]), json!({}));
    let written = serde_json::to_value(&plain).unwrap();
    let mut keys = BTreeSet::from([canonical_json(&plain).unwrap()]);
    for flag in ["omit_blank_rows", "blanks_as_zero"] {
        assert!(written.get(flag).is_none());
        let mut rest = json!({});
        rest[flag] = json!(true);
        let q = grouped(vec![("total", sum("amount"))], json!([]), rest);
        assert_eq!(serde_json::to_value(&q).unwrap()[flag], true);
        assert!(keys.insert(canonical_json(&q).unwrap()));
    }
}

#[tokio::test]
async fn a_one_to_one_lookup_column_keeps_the_total() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "fact",
            json!({"name":"fact","columns":["id","amount"],"rows":[
                {"id":1,"amount":0.1},{"id":2,"amount":0.2},{"id":3,"amount":0.7}]}),
        ),
        (
            "extra",
            json!({"name":"extra","columns":["id","label"],"rows":[
                {"id":1,"label":"A"},{"id":2,"label":"B"},{"id":9,"label":"C"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let model = json!({"entities":[
        {"name":"fact","fields":[{"name":"id"},{"name":"amount"}]},
        {"name":"extra","fields":[{"name":"id"},{"name":"label"}]}],
        "relationships":[{"from_entity":"fact","to_entity":"extra","from_fields":["id"],
            "to_fields":["id"],"cardinality":"one_to_one"}]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let label = json!({"kind":"field_ref","entity":"extra","name":"label"});
    let amount = json!({"alias":"total","expression":sum("amount")});
    let count = json!({"alias":"labels",
        "expression":{"kind":"agg","name":"count","children":[label]}});
    let alone = query(json!({"from_datasource":"fact","select":[amount]}));
    let joined = query(json!({"from_datasource":"fact","select":[amount, count]}));
    let grouped = query(json!({"from_datasource":"fact","group_by":[label],
        "select":[{"alias":"label","expression":label}, amount]}));
    let filtered = query(json!({"from_datasource":"fact","select":[amount],
        "filters":[{"op":"not_in","expression":label,"values":["Z"]}]}));
    let mut rows = Vec::new();
    for q in [alone, joined, grouped, filtered] {
        let result = service.execute_query("tenant", "v1", q, None, None).await;
        rows.push(result.unwrap().encode().unwrap()["rows"].clone());
    }
    assert_eq!(rows[0], json!([{"total":1.0}]));
    assert_eq!(rows[3], rows[0]);
    assert_eq!(rows[1], json!([{"total":1.0,"labels":3}]));
    assert_eq!(
        rows[2],
        json!([{"label":"A","total":0.1},{"label":"B","total":0.2},{"label":null,"total":0.7}])
    );
}

#[tokio::test]
async fn tableau_text_dates_preserve_order_and_null_invalid_rows() {
    let root = tempfile::tempdir().unwrap();
    let rows = json!([{"k":"a","note":"09-Dec, 2020"},{"k":"b","note":"December 10, 2020"},{"k":"c","note":"2020-12-11"},{"k":"d","note":""},{"k":"e","note":"2021-02-29"},{"k":"f","note":"03/04/2020"},{"k":"g","note":"2020-12-11 14:23:59"}, {"k":"h","note":" 9-Dec, 2020 "},{"k":"i","note":"1900-03-01"},{"k":"j","note":"1900-02-28"},{"k":"k","note":" 03/4/2020 "}]);
    let raw = json!({"name":"fact","columns":["k","note"],"rows":rows});
    let store = storage(&root);
    let snapshot = store
        .prepare(
            "tenant",
            "fact",
            decode_dataset(&raw, "fact").unwrap(),
            None,
        )
        .await
        .unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model(), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let parsed = |mode: &str| json!({"kind":"func","name":"parse_date","children":[field("note"),{"kind":"literal","value":mode}]});
    let q = query(
        json!({"from_datasource":"fact","sort_by":by(field("k"),"asc"),"select":[{"alias":"k","expression":field("k")},{"alias":"day","expression":parsed("auto_mdy")},{"alias":"uk","expression":parsed("dd/MM/yyyy")},{"alias":"unknown","expression":parsed("auto")}]}),
    );
    let result = service
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap()
        .encode()
        .unwrap();
    let rows = result["rows"].as_array().unwrap();
    let days: Vec<_> = rows.iter().map(|r| &r["day"]).collect();
    assert_eq!(
        json!(days),
        json!([
            "2020-12-09",
            "2020-12-10",
            "2020-12-11",
            null,
            null,
            "2020-03-04",
            "2020-12-11",
            "2020-12-09",
            "1900-03-01",
            null,
            "2020-03-04"
        ])
    );
    assert_eq!(rows[5]["uk"], "2020-04-03");
    assert!(rows[5]["unknown"].is_null());
    assert!(rows[10]["uk"].is_null());
}

#[tokio::test]
async fn written_dates_are_read_only_when_they_are_unambiguous() {
    let day = json!({"kind":"func","name":"date_trunc","children":[
        field("note"),{"kind":"literal","value":"day"}]});
    for (last, expected) in [("2020-12-11", Some("2020-12-11")), ("03/04/2020", None)] {
        let root = tempfile::tempdir().unwrap();
        let rows = json!([{"k":"a","note":"9-Dec, 2020"},{"k":"b","note":"December 10, 2020"},
            {"k":"c","note":last},{"k":"d","note":" "}]);
        let raw = json!({"name":"fact","columns":["k","note"],"rows":rows});
        let store = storage(&root);
        let data = decode_dataset(&raw, "fact").unwrap();
        let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
        let reads = Arc::new(Reads::new(vec![snapshot], model(), false));
        let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
        let q = query(
            json!({"from_datasource":"fact","sort_by":by(field("k"), "asc"),
            "select":[{"alias":"k","expression":field("k")},{"alias":"day","expression":day}]}),
        );
        let result = service.execute_query("tenant", "v1", q, None, None).await;
        let Some(expected) = expected else {
            assert!(result.is_err());
            continue;
        };
        let rows = result.unwrap().encode().unwrap()["rows"].clone();
        let days: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["day"])
            .collect();
        assert_eq!(
            json!(days),
            json!(["2020-12-09", "2020-12-10", expected, null])
        );
    }
}
