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
        {"name":"refused","expression":integer("exact", "decimals")}]}]})
}

fn fact() -> Dataset {
    let rows = json!([
        {"n":1,"decimals":"2.7","whole":"42","amount":2.7},
        {"n":2,"decimals":"-2.7","whole":"07","amount":-4.3},
        {"n":3,"decimals":"","whole":"","amount":0.5}]);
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

async fn service(root: &tempfile::TempDir, max_rows: usize) -> QueryService {
    let store = storage(root);
    let snapshot = store.prepare("tenant", "fact", fact(), None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model(), false));
    QueryService::new(reads, Some(store), engine(root, 50), max_rows).unwrap()
}

fn in_memory(q: &QuerySpec) -> dataviz_service_core::ServiceResult<Dataset> {
    let model: SemanticModel = serde_json::from_value(model()).unwrap();
    let roles = BTreeSet::new();
    let access = rls::Access {
        tenant: "tenant",
        principal: None,
        roles: &roles,
    };
    let end = Instant::now() + Duration::from_secs(5);
    executor::execute(q, &model, &fact(), &access, 50, end)
}

#[tokio::test]
async fn text_rounds_numbers_truncate_and_floors_go_down_in_both_engines() {
    let wanted = json!([
        {"n":1,"rounded":3,"cut":2,"floor":2,"value":42},
        {"n":2,"rounded":-3,"cut":-4,"floor":-5,"value":7},
        {"n":3,"rounded":null,"cut":0,"floor":0,"value":null}]);
    let q = selected(&["n", "rounded", "cut", "floor", "value"]);
    assert_eq!(in_memory(&q).unwrap().encode().unwrap()["rows"], wanted);
    let root = tempfile::tempdir().unwrap();
    let only_duckdb = service(&root, 1).await;
    let result = only_duckdb
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap();
    assert_eq!(result.encode().unwrap()["rows"], wanted);
}

#[tokio::test]
async fn exact_text_with_decimals_is_refused_by_both_engines() {
    let q = selected(&["refused"]);
    assert_eq!(in_memory(&q).unwrap_err().code, "UNSUPPORTED_QUERY");
    let root = tempfile::tempdir().unwrap();
    let with_fallback = service(&root, 100).await;
    let error = with_fallback
        .execute_query("tenant", "v1", q, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        (error.status, error.code.as_str()),
        (422, "UNSUPPORTED_QUERY")
    );
}
