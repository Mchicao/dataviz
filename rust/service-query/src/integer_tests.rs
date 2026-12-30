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

fn integer(op: &str, name: &str) -> Value {
    json!({"kind":"func","name":"to_integer","op":op,"children":[field(name)]})
}

fn round(digits: i64) -> Value {
    json!({"kind":"func","name":"round","children":[field("amount"),{"kind":"literal","value":digits}]})
}

fn model() -> Value {
    let cut = integer("", "amount");
    let below = json!({"kind":"binary","op":"lt","children":[field("amount"), cut]});
    let under = json!({"kind":"binary","op":"sub","children":[cut, {"kind":"literal","value":1}]});
    let floor = json!({"kind":"conditional","children":[below, under, cut]});
    json!({"entities":[{"name":"fact","fields":[
        {"name":"n"},{"name":"decimals"},{"name":"whole"},{"name":"amount"},
        {"name":"rounded","expression":integer("", "decimals")},
        {"name":"cut","expression":cut},
        {"name":"floor","expression":floor},
        {"name":"value","expression":integer("exact", "whole")},
        {"name":"refused","expression":integer("exact", "decimals")},
        {"name":"cents","expression":round(2)},
        {"name":"tenths","expression":round(1)},
        {"name":"units","expression":round(0)},
        {"name":"tens","expression":round(-1)}]}]})
}

fn fact() -> Dataset {
    stored(json!([
        {"n":1,"decimals":"2.7","whole":"42","amount":2.7},
        {"n":2,"decimals":"-2.7","whole":"07","amount":-4.3},
        {"n":3,"decimals":"","whole":"","amount":0.5}]))
}

fn stored(rows: Value) -> Dataset {
    let raw = json!({"name":"fact","columns":["n","decimals","whole","amount"],"rows":rows});
    decode_dataset(&raw, "fact").unwrap()
}

fn selected(names: &[&str]) -> QuerySpec {
    let select: Vec<_> = names
        .iter()
        .map(|name| json!({"alias":name,"expression":field(name)}))
        .collect();
    let groups: Vec<_> = names.iter().map(|name| field(name)).collect();
    query(
        json!({"from_datasource":"fact","select":select,"group_by":groups,
        "sort_by":[{"expression":field(names[0]),"direction":"asc"}]}),
    )
}

async fn service(root: &tempfile::TempDir, max_rows: usize, data: Dataset) -> QueryService {
    let store = storage(root);
    let snapshot = store.prepare("tenant", "fact", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model(), false));
    QueryService::new(reads, Some(store), engine(root, 50), max_rows).unwrap()
}

fn in_memory(q: &QuerySpec, data: &Dataset) -> dataviz_service_core::ServiceResult<Dataset> {
    let model: SemanticModel = serde_json::from_value(model()).unwrap();
    let roles = BTreeSet::new();
    let access = rls::Access {
        tenant: "tenant",
        principal: None,
        roles: &roles,
    };
    let end = Instant::now() + Duration::from_secs(5);
    executor::execute(q, &model, data, &access, 50, end)
}

#[tokio::test]
async fn text_rounds_numbers_truncate_and_floors_go_down_in_both_engines() {
    let wanted = json!([
        {"n":1,"rounded":3,"cut":2,"floor":2,"value":42},
        {"n":2,"rounded":-3,"cut":-4,"floor":-5,"value":7},
        {"n":3,"rounded":null,"cut":0,"floor":0,"value":null}]);
    let q = selected(&["n", "rounded", "cut", "floor", "value"]);
    assert_eq!(
        in_memory(&q, &fact()).unwrap().encode().unwrap()["rows"],
        wanted
    );
    let root = tempfile::tempdir().unwrap();
    let only_duckdb = service(&root, 1, fact()).await;
    let result = only_duckdb
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    assert_eq!(result.encode().unwrap()["rows"], wanted);
}

#[tokio::test]
async fn text_halves_and_long_integers_are_the_same_in_both_engines() {
    let long = "9007199254740993";
    let data = stored(json!([
        {"n":1,"decimals":"2.5","whole":long,"amount":1.0},
        {"n":2,"decimals":"-2.5","whole":"-9007199254740993","amount":1.0},
        {"n":3,"decimals":"0.5","whole":"9223372036854775807","amount":1.0},
        {"n":4,"decimals":"1e2","whole":"9223372036854775808","amount":1.0}]));
    let wanted = json!([
        {"n":1,"rounded":3,"value":9007199254740993_i64},
        {"n":2,"rounded":-3,"value":-9007199254740993_i64},
        {"n":3,"rounded":1,"value":i64::MAX},
        {"n":4,"rounded":100,"value":null}]);
    let q = selected(&["n", "rounded", "value"]);
    let held = in_memory(&q, &data).unwrap();
    assert_eq!(held.encode().unwrap()["rows"], wanted);
    let root = tempfile::tempdir().unwrap();
    let only_duckdb = service(&root, 1, data).await;
    let result = only_duckdb
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    assert_eq!(result.encode().unwrap()["rows"], wanted);
}

#[tokio::test]
async fn numbers_round_on_the_same_decimal_digits_in_both_engines() {
    let cases = [
        (2.675, [2.68, 2.7, 3.0, 0.0]),
        (-2.675, [-2.68, -2.7, -3.0, 0.0]),
        (1.15, [1.15, 1.2, 1.0, 0.0]),
        (-1.15, [-1.15, -1.2, -1.0, 0.0]),
        (1.005, [1.0, 1.0, 1.0, 0.0]),
        (2.5, [2.5, 2.5, 2.0, 0.0]),
        (15.0, [15.0, 15.0, 15.0, 20.0]),
        (-25.0, [-25.0, -25.0, -25.0, -20.0]),
        (1234.5678, [1234.57, 1234.6, 1235.0, 1230.0]),
    ];
    let rows: Vec<Value> = (1..)
        .zip(&cases)
        .map(|(n, (amount, _))| json!({"n":n,"decimals":"","whole":"","amount":amount}))
        .collect();
    let q = selected(&["n", "cents", "tenths", "units", "tens"]);
    let check = |rows: &Value| {
        for (row, (amount, wanted)) in rows.as_array().unwrap().iter().zip(&cases) {
            let shown = ["cents", "tenths", "units", "tens"].map(|name| row[name].as_f64());
            assert_eq!(shown, wanted.map(Some), "{amount}");
        }
        assert_eq!(rows.as_array().unwrap().len(), cases.len());
    };
    let data = stored(rows.into());
    check(&in_memory(&q, &data).unwrap().encode().unwrap()["rows"]);
    let root = tempfile::tempdir().unwrap();
    let only_duckdb = service(&root, 1, data).await;
    let result = only_duckdb
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    check(&result.encode().unwrap()["rows"]);
}

#[tokio::test]
async fn exact_text_with_decimals_is_refused_by_both_engines() {
    let q = selected(&["refused"]);
    assert_eq!(
        in_memory(&q, &fact()).unwrap_err().code,
        "UNSUPPORTED_QUERY"
    );
    let root = tempfile::tempdir().unwrap();
    let with_fallback = service(&root, 100, fact()).await;
    let error = with_fallback
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        (error.status, error.code.as_str()),
        (422, "UNSUPPORTED_QUERY")
    );
}
