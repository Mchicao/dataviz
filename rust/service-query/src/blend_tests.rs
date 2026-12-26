use super::*;
use crate::tests::{Reads, engine, principal, query, storage};
use serde_json::{Value, json};
use std::sync::Arc;

fn field(entity: &str, name: &str) -> Value {
    json!({"kind":"field_ref","entity":entity,"name":name})
}
fn sum(entity: &str, name: &str) -> Value {
    json!({"kind":"agg","name":"sum","children":[field(entity, name)]})
}
fn binary(op: &str, left: Value, right: Value) -> Value {
    json!({"kind":"binary","op":op,"children":[left, right]})
}
fn blend(body: Value, links: &[&str]) -> Value {
    let mut children = vec![body];
    children.extend(
        links
            .iter()
            .map(|name| binary("eq", field("Sales", name), field("Targets", name))),
    );
    json!({"kind":"modify","name":"blend","entity":"Targets","children":children})
}
fn goal() -> Value {
    blend(sum("Targets", "goal"), &["region", "month"])
}
fn predicate(entity: &str, name: &str, value: &str) -> Value {
    json!({"op":"eq","expression":field(entity, name),"values":[value]})
}

fn model(secured: &[&str]) -> Value {
    let month = |entity: &str| {
        json!({"name":"month","expression":{"kind":"func","name":"date_trunc","children":[
            field(entity, "day"), {"kind":"literal","value":"month","data_type":"string"}]}})
    };
    let policies: Vec<Value> = secured
        .iter()
        .map(|entity| {
            json!({"entity":entity,"roles":["owners"],
                "expression":binary("eq", json!({"kind":"field_ref","name":"owner"}), json!({"kind":"principal"}))})
        })
        .collect();
    json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"region"},{"name":"product"},{"name":"day"},
                {"name":"code"},{"name":"amount"},{"name":"owner"},month("Sales")]},
            {"name":"Targets","fields":[{"name":"region"},{"name":"type"},{"name":"day"},
                {"name":"code"},{"name":"goal"},{"name":"owner"},month("Targets")]}],
        "metrics":[{"name":"Goal in Sales","entity":"Sales","expression":goal()}],
        "rls_intents":policies
    })
}

fn typed(rows: Value, columns: &[&str], name: &str) -> Dataset {
    let types: serde_json::Map<String, Value> = (0..rows.as_array().unwrap().len())
        .map(|row| (row.to_string(), json!({"day":"date"})))
        .collect();
    decode_dataset(
        &json!({"name":name,"columns":columns,"rows":rows,
            "scalar_encoding_version":1,"scalar_types":types}),
        name,
    )
    .unwrap()
}

fn sources() -> [Dataset; 2] {
    [
        typed(
            json!([
                {"region":"North","product":"A","day":"2026-01-10","code":1,"amount":10,"owner":"u"},
                {"region":"North","product":"B","day":"2026-02-11","code":1,"amount":5,"owner":"u"},
                {"region":"South","product":"A","day":"2026-01-12","code":2,"amount":7,"owner":"u"},
                {"region":"West","product":"A","day":"2026-02-13","code":3,"amount":3,"owner":"u"},
                {"region":null,"product":"A","day":"2026-02-14","code":4,"amount":2,"owner":"u"},
                {"region":"North","product":"A","day":"2026-01-15","code":1,"amount":100,"owner":"v"}
            ]),
            &["region", "product", "day", "code", "amount", "owner"],
            "Sales",
        ),
        typed(
            json!([
                {"region":"North","type":"x","day":"2026-01-01","code":"1","goal":20,"owner":"u"},
                {"region":"North","type":"y","day":"2026-02-01","code":"1","goal":30,"owner":"u"},
                {"region":"South","type":"x","day":"2026-01-01","code":"2","goal":8,"owner":"u"},
                {"region":"East","type":"x","day":"2026-01-01","code":"5","goal":99,"owner":"u"},
                {"region":null,"type":"x","day":"2026-01-01","code":"4","goal":50,"owner":"u"},
                {"region":"South","type":"x","day":"2026-01-01","code":"2","goal":1000,"owner":"v"}
            ]),
            &["region", "type", "day", "code", "goal", "owner"],
            "Targets",
        ),
    ]
}

async fn run(
    secured: &[&str],
    dimension: &str,
    values: Vec<(&str, Value)>,
    filters: Vec<Value>,
) -> dataviz_service_core::ServiceResult<Value> {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for data in sources() {
        let name = data.name.clone();
        snapshots.push(store.prepare("tenant", &name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model(secured), false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let mut select = vec![json!({"alias":"key","expression":field("Sales", dimension)})];
    select.extend(
        values
            .into_iter()
            .map(|(alias, expression)| json!({"alias":alias,"expression":expression})),
    );
    let q = query(json!({"from_datasource":"Sales","select":select,
        "group_by":[field("Sales", dimension)],"filters":filters}));
    let result = service
        .execute_query("tenant", "v1", q, Some(&principal("u")), None)
        .await?;
    Ok(result.encode().unwrap()["rows"].clone())
}

fn both() -> Vec<(&'static str, Value)> {
    vec![
        ("amount", sum("Sales", "amount")),
        ("goal", json!({"kind":"measure_ref","name":"Goal in Sales"})),
    ]
}

#[tokio::test]
async fn blended_values_join_on_the_linked_fields_of_the_view() {
    assert_eq!(
        run(&["Sales", "Targets"], "region", both(), vec![])
            .await
            .unwrap(),
        json!([
            {"key":"North","amount":15,"goal":50},
            {"key":"South","amount":7,"goal":8},
            {"key":"West","amount":3,"goal":null},
            {"key":null,"amount":2,"goal":null}
        ])
    );
}

#[tokio::test]
async fn blended_dates_link_at_the_date_part_of_the_view() {
    assert_eq!(
        run(&["Sales", "Targets"], "month", both(), vec![])
            .await
            .unwrap(),
        json!([
            {"key":"2026-01-01","amount":17,"goal":177},
            {"key":"2026-02-01","amount":10,"goal":30}
        ])
    );
}

#[tokio::test]
async fn blended_values_without_a_link_in_the_view_cover_the_whole_source() {
    assert_eq!(
        run(&["Sales", "Targets"], "product", both(), vec![])
            .await
            .unwrap(),
        json!([
            {"key":"A","amount":22,"goal":207},
            {"key":"B","amount":5,"goal":207}
        ])
    );
}

#[tokio::test]
async fn each_blended_source_keeps_its_own_row_level_security() {
    for (secured, north, south) in [
        (&["Sales", "Targets"][..], 15, 8),
        (&["Sales"][..], 15, 1008),
        (&["Targets"][..], 115, 8),
        (&[][..], 115, 1008),
    ] {
        let rows = run(secured, "region", both(), vec![]).await.unwrap();
        assert_eq!(rows[0]["amount"], north, "{secured:?}");
        assert_eq!(rows[1]["goal"], south, "{secured:?}");
    }
}

#[tokio::test]
async fn filters_stay_on_the_blended_source_they_name() {
    let secured = ["Sales", "Targets"];
    assert_eq!(
        run(
            &secured,
            "region",
            both(),
            vec![predicate("Sales", "product", "B")]
        )
        .await
        .unwrap(),
        json!([{"key":"North","amount":5,"goal":50}])
    );
    assert_eq!(
        run(
            &secured,
            "region",
            both(),
            vec![predicate("Targets", "type", "y")]
        )
        .await
        .unwrap(),
        json!([
            {"key":"North","amount":15,"goal":30},
            {"key":"South","amount":7,"goal":null},
            {"key":"West","amount":3,"goal":null},
            {"key":null,"amount":2,"goal":null}
        ])
    );
}

#[tokio::test]
async fn calculations_can_mix_aggregates_of_blended_sources() {
    let zero = json!({"kind":"literal","value":0,"data_type":"integer"});
    let values = vec![
        ("ratio", binary("div", sum("Sales", "amount"), goal())),
        (
            "filled",
            json!({"kind":"func","name":"coalesce","children":[goal(), zero]}),
        ),
    ];
    assert_eq!(
        run(&["Sales", "Targets"], "region", values, vec![])
            .await
            .unwrap(),
        json!([
            {"key":"North","ratio":0.3,"filled":50},
            {"key":"South","ratio":0.875,"filled":8},
            {"key":"West","ratio":null,"filled":0},
            {"key":null,"ratio":null,"filled":0}
        ])
    );
}

#[tokio::test]
async fn blends_that_cannot_be_exact_say_why() {
    let having = json!({"op":"gt","expression":sum("Sales", "amount"),"values":[5]});
    let row_level = blend(field("Targets", "goal"), &["region"]);
    let foreign = blend(sum("Sales", "amount"), &["region"]);
    let mismatched = blend(sum("Targets", "goal"), &["code"]);
    let mut first_day = sum("Targets", "day");
    first_day["name"] = json!("min");
    let first_day = blend(first_day, &["region"]);
    for (dimension, values, filters, reason) in [
        ("region", both(), vec![having], "aggregate filters"),
        (
            "region",
            vec![("goal", row_level)],
            vec![],
            "plain aggregate",
        ),
        ("region", vec![("goal", foreign)], vec![], "plain aggregate"),
        ("code", vec![("goal", mismatched)], vec![], "same type"),
        (
            "region",
            vec![("goal", first_day)],
            vec![],
            "must be a number",
        ),
    ] {
        let error = run(&[], dimension, values, filters).await.unwrap_err();
        assert_eq!(error.code, "UNSUPPORTED_QUERY");
        assert!(error.message.contains(reason), "{}", error.message);
    }
}
