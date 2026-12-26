use super::*;
use crate::tests::{Reads, engine, principal, query, storage};
use serde_json::{Value, json};
use std::sync::Arc;

fn field(entity: &str, name: &str) -> Value {
    json!({"kind":"field_ref","entity":entity,"name":name})
}
fn aggregate(name: &str, inner: Value) -> Value {
    json!({"kind":"agg","name":name,"children":[inner]})
}
fn binary(op: &str, left: Value, right: Value) -> Value {
    json!({"kind":"binary","op":op,"children":[left, right]})
}
fn text(value: &str) -> Value {
    json!({"kind":"literal","value":value,"data_type":"string"})
}
fn measure(name: &str) -> Value {
    json!({"kind":"measure_ref","name":name})
}
fn filter(op: &str, expression: Value, value: Value) -> Value {
    json!({"op":op,"expression":expression,"values":[value]})
}

fn model(policies: Value) -> Value {
    let metric = |name: &str, entity: &str| json!({"name":name,"entity":entity,"expression":aggregate("sum", field(entity, "amount"))});
    let link = |from: &str, key: &str, to: &str| json!({"from_entity":from,"to_entity":to,"from_fields":[key],"to_fields":["id"]});
    json!({
        "entities":[
            {"name":"Online","fields":[{"name":"region_id"},{"name":"product_id"},{"name":"amount"}]},
            {"name":"Stores","fields":[{"name":"region_id"},{"name":"amount"}]},
            {"name":"Region","fields":[{"name":"id"},{"name":"name"},{"name":"area"}]},
            {"name":"Product","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[
            link("Online", "region_id", "Region"),
            link("Stores", "region_id", "Region"),
            link("Online", "product_id", "Product")],
        "metrics":[metric("Online Sales", "Online"), metric("Store Sales", "Stores"),
            {"name":"Total Sales","entity":"Online","expression":{"kind":"modify","name":"total",
                "children":[measure("Online Sales"), measure("Store Sales")]}}],
        "rls_intents":policies
    })
}

fn sources() -> Vec<Dataset> {
    [
        (
            "Online",
            json!(["region_id", "product_id", "amount"]),
            json!([
                {"region_id":1,"product_id":1,"amount":10}, {"region_id":1,"product_id":2,"amount":5},
                {"region_id":2,"product_id":1,"amount":7}, {"region_id":3,"product_id":1,"amount":3},
                {"region_id":5,"product_id":1,"amount":2}]),
        ),
        (
            "Stores",
            json!(["region_id", "amount"]),
            json!([
                {"region_id":1,"amount":100}, {"region_id":2,"amount":50}, {"region_id":4,"amount":40},
                {"region_id":5,"amount":20}, {"region_id":5,"amount":1}]),
        ),
        (
            "Region",
            json!(["id", "name", "area"]),
            json!([
                {"id":1,"name":"North","area":"EU"}, {"id":2,"name":"South","area":"EU"},
                {"id":3,"name":"West","area":"US"}, {"id":4,"name":"East","area":"US"},
                {"id":5,"name":null,"area":"US"}, {"id":6,"name":"Nowhere","area":"EU"}]),
        ),
        (
            "Product",
            json!(["id", "name"]),
            json!([{"id":1,"name":"A"}, {"id":2,"name":"B"}]),
        ),
    ]
    .into_iter()
    .map(|(name, columns, rows)| {
        decode_dataset(&json!({"name":name,"columns":columns,"rows":rows}), name).unwrap()
    })
    .collect()
}

async fn run(
    policies: Value,
    group: Option<Value>,
    measures: Vec<(&str, Value)>,
    rest: Value,
) -> dataviz_service_core::ServiceResult<Value> {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for data in sources() {
        let name = data.name.clone();
        snapshots.push(store.prepare("tenant", &name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model(policies), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let select: Vec<Value> = group
        .iter()
        .map(|key| ("key", key.clone()))
        .chain(measures)
        .map(|(alias, expression)| json!({"alias":alias,"expression":expression}))
        .collect();
    let mut raw = json!({"from_datasource":"Online","facts":["Online","Stores"],
        "select":select,"group_by":group.into_iter().collect::<Vec<_>>()});
    for (name, value) in rest.as_object().unwrap() {
        raw[name.as_str()] = value.clone();
    }
    let result = service
        .execute_query("tenant", "v1", query(raw), Some(&principal("u")), None)
        .await?;
    Ok(result.encode().unwrap()["rows"].clone())
}

fn both() -> Vec<(&'static str, Value)> {
    vec![
        ("online", measure("Online Sales")),
        ("stores", measure("Store Sales")),
    ]
}
fn combined() -> Vec<(&'static str, Value)> {
    vec![("total", measure("Total Sales"))]
}
fn region() -> Option<Value> {
    Some(field("Region", "name"))
}
fn europe() -> Value {
    json!([{"key":"North","online":15,"stores":100},{"key":"South","online":7,"stores":50}])
}

#[tokio::test]
async fn facts_merge_on_the_groups_of_a_shared_dimension() {
    assert_eq!(
        run(json!([]), region(), both(), json!({})).await.unwrap(),
        json!([
            {"key":"East","online":null,"stores":40}, {"key":"North","online":15,"stores":100},
            {"key":"South","online":7,"stores":50}, {"key":"West","online":3,"stores":null},
            {"key":null,"online":2,"stores":21}])
    );
}

#[tokio::test]
async fn filters_apply_to_the_facts_they_reach() {
    let area = json!({"filters":[filter("eq", field("Region", "area"), json!("EU"))]});
    assert_eq!(
        run(json!([]), region(), both(), area).await.unwrap(),
        europe()
    );
    let product = json!({"filters":[filter("eq", field("Product", "name"), json!("B"))]});
    assert_eq!(
        run(json!([]), region(), both(), product).await.unwrap(),
        json!([
            {"key":"East","online":null,"stores":40}, {"key":"North","online":5,"stores":100},
            {"key":"South","online":null,"stores":50}, {"key":null,"online":null,"stores":21}])
    );
}

#[tokio::test]
async fn order_limit_and_measure_filters_use_the_merged_result() {
    let ordered =
        json!({"sort_by":[{"expression":measure("Total Sales"),"direction":"desc"}],"limit":3});
    assert_eq!(
        run(json!([]), region(), combined(), ordered).await.unwrap(),
        json!([{"key":"North","total":115},{"key":"South","total":57},{"key":"East","total":40}])
    );
    let large = json!({"filters":[filter("gt", measure("Total Sales"), json!(50))]});
    assert_eq!(
        run(json!([]), region(), both(), large).await.unwrap(),
        europe()
    );
}

#[tokio::test]
async fn blank_flags_apply_to_the_merged_result() {
    let sorted = |rest: Value| {
        let mut out = json!({"limit":2,
            "sort_by":[{"expression":measure("Online Sales"),"direction":"desc"}]});
        for (name, value) in rest.as_object().unwrap() {
            out[name.as_str()] = value.clone();
        }
        out
    };
    let blank = json!({"key":"East","online":null,"stores":40});
    let north = json!({"key":"North","online":15,"stores":100});
    let south = json!({"key":"South","online":7,"stores":50});
    let plain = run(json!([]), region(), both(), sorted(json!({}))).await;
    assert_eq!(plain.unwrap(), json!([blank, north]));
    let flags = json!({"blanks_as_zero":true,"omit_blank_rows":true});
    let flagged = run(json!([]), region(), both(), sorted(flags)).await;
    assert_eq!(flagged.unwrap(), json!([north, south]));
    let share = binary("div", measure("Online Sales"), measure("Store Sales"));
    let measures = || {
        vec![
            ("online", measure("Online Sales")),
            ("share", share.clone()),
        ]
    };
    let shown = run(json!([]), region(), measures(), json!({}))
        .await
        .unwrap();
    assert_eq!(shown.as_array().unwrap().len(), 4);
    let omitted = json!({"omit_blank_rows":true});
    let again = run(json!([]), region(), measures(), omitted).await;
    assert_eq!(again.unwrap(), shown);
}

#[tokio::test]
async fn measures_of_several_facts_combine_per_group() {
    assert_eq!(
        run(json!([]), region(), combined(), json!({}))
            .await
            .unwrap(),
        json!([
            {"key":"East","total":40}, {"key":"North","total":115}, {"key":"South","total":57},
            {"key":"West","total":3}, {"key":null,"total":23}])
    );
    let area = filter("eq", field("Region", "area"), json!("EU"));
    let american = json!({"kind":"modify","name":"reset_filter","children":[
        measure("Total Sales"), binary("eq", field("Region", "area"), text("US"))]});
    assert_eq!(
        run(
            json!([]),
            None,
            vec![("total", measure("Total Sales")), ("american", american)],
            json!({"filters":[area]})
        )
        .await
        .unwrap(),
        json!([{"total":172,"american":66}])
    );
}

#[tokio::test]
async fn cards_show_one_value_per_measure() {
    let values = vec![
        ("online", measure("Online Sales")),
        ("total", measure("Total Sales")),
    ];
    assert_eq!(
        run(json!([]), None, values, json!({})).await.unwrap(),
        json!([{"online":27,"total":238}])
    );
    let area = json!({"filters":[filter("eq", field("Region", "area"), json!("EU"))]});
    assert_eq!(
        run(json!([]), None, combined(), area).await.unwrap(),
        json!([{"total":172}])
    );
}

#[tokio::test]
async fn policies_of_a_shared_dimension_limit_every_fact() {
    let policies = json!([{"entity":"Region","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"area"}), text("EU"))}]);
    assert_eq!(
        run(policies, region(), both(), json!({})).await.unwrap(),
        europe()
    );
}

#[tokio::test]
async fn counts_of_a_missing_group_are_blank() {
    let counts = vec![
        ("online", aggregate("count", field("Online", "region_id"))),
        ("stores", aggregate("count", field("Stores", "region_id"))),
    ];
    assert_eq!(
        run(json!([]), region(), counts, json!({})).await.unwrap(),
        json!([
            {"key":"East","online":null,"stores":1}, {"key":"North","online":2,"stores":1},
            {"key":"South","online":1,"stores":1}, {"key":"West","online":1,"stores":null},
            {"key":null,"online":1,"stores":2}])
    );
}

#[tokio::test]
async fn facts_that_cannot_be_merged_say_why() {
    let mixed = aggregate(
        "sum",
        binary("mul", field("Online", "amount"), field("Stores", "amount")),
    );
    for (group, measures, rest, reason) in [
        (
            Some(field("Product", "name")),
            both(),
            json!({}),
            "needs one active many-to-one path from 'Stores'",
        ),
        (
            region(),
            vec![("mixed", mixed)],
            json!({}),
            "each fact table must be aggregated on its own",
        ),
        (
            region(),
            both(),
            json!({"facts":["Online"]}),
            "query.facts must list 2 to 8 different tables",
        ),
        (
            region(),
            vec![
                ("amount", measure("Online Sales")),
                ("amount", measure("Store Sales")),
            ],
            json!({"sort_by":[{"expression":field("", "amount"),"direction":"desc"}]}),
            "Several selected values are named 'amount'",
        ),
    ] {
        let error = run(json!([]), group, measures, rest).await.unwrap_err();
        assert_eq!(error.code, "UNSUPPORTED_QUERY");
        assert!(error.message.contains(reason), "{}", error.message);
    }
}

#[tokio::test]
async fn decimal_keys_meet_whole_keys() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, raw) in [
        (
            "Plan",
            json!({"name":"Plan","columns":["region_id","goal"],"rows":[
                {"region_id":1.0,"goal":10}, {"region_id":2.0,"goal":20}, {"region_id":2.5,"goal":40}]}),
        ),
        (
            "Region",
            json!({"name":"Region","columns":["id","name"],"rows":[
                {"id":1,"name":"North"}, {"id":2,"name":"South"}]}),
        ),
    ] {
        let data = decode_dataset(&raw, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let model = json!({"entities":[
        {"name":"Plan","fields":[{"name":"region_id"},{"name":"goal"}]},
        {"name":"Region","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[{"from_entity":"Plan","to_entity":"Region","from_fields":["region_id"],"to_fields":["id"]}]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let name = field("Region", "name");
    let grouped = query(json!({"from_datasource":"Plan","group_by":[name],"select":[
        {"alias":"key","expression":name},
        {"alias":"goal","expression":aggregate("sum", field("Plan", "goal"))}]}));
    let result = service
        .execute_query("tenant", "v1", grouped, None, None)
        .await
        .unwrap();
    assert_eq!(
        result.encode().unwrap()["rows"],
        json!([{"key":"North","goal":10},{"key":"South","goal":20},{"key":null,"goal":40}])
    );
}
