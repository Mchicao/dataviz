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
            {"name":"Every Product","entity":"Online","expression":{"kind":"modify","name":"remove_filter",
                "children":[measure("Online Sales"), field("Product", "name")]}},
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
    answer(model(policies), sources(), raw).await
}

async fn answer(
    model: Value,
    sources: Vec<Dataset>,
    raw: Value,
) -> dataviz_service_core::ServiceResult<Value> {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for data in sources {
        let name = data.name.clone();
        snapshots.push(store.prepare("tenant", &name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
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
async fn a_fact_without_the_group_table_repeats_its_measure() {
    let product = || Some(field("Product", "name"));
    let required = |expression: Value| json!({"filters":[{"op":"is_not_null","expression":expression,"values":[]}]});
    let online = required(measure("Online Sales"));
    assert_eq!(
        run(json!([]), product(), both(), online.clone())
            .await
            .unwrap(),
        json!([{"key":"A","online":22,"stores":211}, {"key":"B","online":5,"stores":211}])
    );
    let policy = json!([{"entity":"Region","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"area"}), text("EU"))}]);
    assert_eq!(
        run(policy, product(), both(), online).await.unwrap(),
        json!([{"key":"A","online":17,"stores":150}, {"key":"B","online":5,"stores":150}])
    );
    let counted = json!({"kind":"agg","name":"count","children":[field("Stores", "amount")]});
    for rest in [
        json!({}),
        required(measure("Store Sales")),
        required(counted),
        required(measure("Every Product")),
    ] {
        let refused = run(json!([]), product(), both(), rest).await.unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("needs one active many-to-one path from 'Stores'")
        );
    }
}

#[tokio::test]
async fn a_table_without_relationships_groups_a_measure() {
    let pick = field("Pick", "id");
    let near = json!({"kind":"modify","name":"among_values","children":[
        field("Online", "region_id"), pick]});
    let ask = |policies: Value, groups: Vec<Value>, omit: bool| {
        let mut model = model(policies);
        let entities = model["entities"].as_array_mut().unwrap();
        entities.push(json!({"name":"Pick","fields":[{"name":"id"}]}));
        let mut tables = sources();
        let rows = json!([{"id":1}, {"id":2}, {"id":3}, {"id":9}]);
        let picks = json!({"name":"Pick","columns":["id"],"rows":rows});
        tables.push(decode_dataset(&picks, "Pick").unwrap());
        let amount = json!({"kind":"modify","name":"replace_filter","children":[measure("Online Sales"), near]});
        let mut select: Vec<Value> = groups
            .iter()
            .map(|key| json!({"alias":key["entity"],"expression":key}))
            .collect();
        select.push(json!({"alias":"online","expression":amount}));
        let filters = json!([{"op":"in","expression":pick,"values":[1, 2, 9]}]);
        answer(
            model,
            tables,
            json!({"from_datasource":"Online","select":select,"group_by":groups,
                "filters":filters,"omit_blank_rows":omit}),
        )
    };
    let picked = json!([{"Pick":1,"online":15}, {"Pick":2,"online":7}]);
    assert_eq!(
        ask(json!([]), vec![pick.clone()], true).await.unwrap(),
        picked
    );
    let policy = json!([{"entity":"Region","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"name"}), text("North"))}]);
    assert_eq!(
        ask(policy, vec![pick.clone()], true).await.unwrap(),
        json!([{"Pick":1,"online":15}])
    );
    let both = vec![field("Product", "name"), pick.clone()];
    assert_eq!(
        ask(json!([]), both, true).await.unwrap(),
        json!([{"Product":"A","Pick":1,"online":10}, {"Product":"A","Pick":2,"online":7},
            {"Product":"B","Pick":1,"online":5}])
    );
    assert_eq!(
        ask(json!([]), vec![pick.clone()], false).await.unwrap(),
        json!([{"Pick":1,"online":15}, {"Pick":2,"online":7}, {"Pick":9,"online":null}])
    );
}

async fn by_district(
    policies: Value,
    measures: Vec<(&str, Value)>,
    filters: Value,
) -> dataviz_service_core::ServiceResult<Value> {
    let link = |from: &str, key: &str, to: &str| json!({"from_entity":from,"to_entity":to,"from_fields":[key],"to_fields":["id"],"cardinality":"many_to_one","cross_filter":"single"});
    let sales = json!({"name":"Sales","entity":"Sales","expression":aggregate("sum", field("Sales", "amount"))});
    let density = json!({"name":"Per Area","entity":"Sales","expression":
        binary("div", measure("Sales"), aggregate("sum", field("Store", "size")))});
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"store_id"},{"name":"month"},{"name":"amount"}]},
            {"name":"Store","fields":[{"name":"id"},{"name":"district_id"},{"name":"type"},{"name":"size"}]},
            {"name":"District","fields":[{"name":"id"},{"name":"name"}]}],
        "relationships":[link("Sales", "store_id", "Store"), link("Store", "district_id", "District")],
        "metrics":[sales, density],
        "rls_intents":policies
    });
    let tables = [
        (
            "Sales",
            json!(["store_id", "month", "amount"]),
            json!([{"store_id":1,"month":1,"amount":60}, {"store_id":1,"month":2,"amount":40},
                {"store_id":2,"month":1,"amount":50}, {"store_id":4,"month":1,"amount":30}]),
        ),
        (
            "Store",
            json!(["id", "district_id", "type", "size"]),
            json!([{"id":1,"district_id":1,"type":"Same","size":10}, {"id":2,"district_id":1,"type":"New","size":5},
                {"id":3,"district_id":1,"type":"Same","size":10}, {"id":4,"district_id":2,"type":"Same","size":6}]),
        ),
        (
            "District",
            json!(["id", "name"]),
            json!([{"id":1,"name":"North"}, {"id":2,"name":"South"}, {"id":3,"name":"Empty"}]),
        ),
    ]
    .map(|(name, columns, rows)| {
        decode_dataset(&json!({"name":name,"columns":columns,"rows":rows}), name).unwrap()
    });
    let key = field("District", "name");
    let select: Vec<Value> = [("key", key.clone())]
        .into_iter()
        .chain(measures)
        .map(|(alias, expression)| json!({"alias":alias,"expression":expression}))
        .collect();
    let raw = json!({"from_datasource":"Sales","select":select,"group_by":[key],"filters":filters});
    answer(model, tables.into(), raw).await
}

#[tokio::test]
async fn a_measure_sums_a_lookup_that_has_its_own_lookup() {
    let measures = || {
        vec![
            ("sales", measure("Sales")),
            ("density", measure("Per Area")),
        ]
    };
    assert_eq!(
        by_district(json!([]), measures(), json!([])).await.unwrap(),
        json!([{"key":"North","sales":150,"density":6.0}, {"key":"South","sales":30,"density":5.0}])
    );
    let same = json!([filter("eq", field("Store", "type"), json!("Same"))]);
    assert_eq!(
        by_district(json!([]), measures(), same).await.unwrap(),
        json!([{"key":"North","sales":100,"density":5.0}, {"key":"South","sales":30,"density":5.0}])
    );
    let month = json!([filter("eq", field("Sales", "month"), json!(2))]);
    assert_eq!(
        by_district(json!([]), measures(), month).await.unwrap(),
        json!([{"key":"North","sales":40,"density":1.6}])
    );
    let policy = json!([{"entity":"Store","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"type"}), text("New"))}]);
    assert_eq!(
        by_district(policy, measures(), json!([])).await.unwrap(),
        json!([{"key":"North","sales":50,"density":10.0}])
    );
}

#[tokio::test]
async fn a_filter_by_a_measure_counts_every_lookup_row_once() {
    let sales = || vec![("sales", measure("Sales"))];
    for limit in [24, 25] {
        let area = aggregate("sum", field("Store", "size"));
        let filters = json!([filter("gt", area, json!(limit))]);
        let expected = if limit == 24 {
            json!([{"key":"North","sales":150}])
        } else {
            json!([])
        };
        assert_eq!(
            by_district(json!([]), sales(), filters).await.unwrap(),
            expected
        );
    }
}

fn axis_metric(name: &str, table: &str) -> Value {
    let reached = binary(
        "le",
        field(table, "region_id"),
        aggregate("max", field("Axis", "level")),
    );
    json!({"kind":"modify","name":"replace_filter","children":[measure(name), reached]})
}

async fn by_axis(policies: Value, rest: Value) -> dataviz_service_core::ServiceResult<Value> {
    let mut model = model(policies);
    let entities = model["entities"].as_array_mut().unwrap();
    entities.push(json!({"name":"Axis","fields":[{"name":"name"},{"name":"level"}]}));
    let mut tables = sources();
    let rows =
        json!([{"name":"one","level":1}, {"name":"two","level":2}, {"name":"none","level":0}]);
    let axis = json!({"name":"Axis","columns":["name","level"],"rows":rows});
    tables.push(decode_dataset(&axis, "Axis").unwrap());
    let key = field("Axis", "name");
    let mut raw = json!({"from_datasource":"Online","group_by":[key],
        "select":[{"alias":"key","expression":key}]});
    for (name, value) in rest.as_object().unwrap() {
        raw[name.as_str()] = value.clone();
    }
    let measures = raw["measures"].take();
    raw.as_object_mut().unwrap().remove("measures");
    let select = raw["select"].as_array_mut().unwrap();
    for (alias, expression) in measures.as_object().into_iter().flatten() {
        select.push(json!({"alias":alias,"expression":expression}));
    }
    answer(model, tables, raw).await
}

#[tokio::test]
async fn a_measure_reads_the_value_of_a_disconnected_axis() {
    let online = || axis_metric("Online Sales", "Online");
    let one = json!({"measures":{"level":aggregate("max", field("Axis", "level")),
        "online":online(),"whole":measure("Online Sales")}});
    assert_eq!(
        by_axis(json!([]), one.clone()).await.unwrap(),
        json!([{"key":"none","level":0,"online":null,"whole":27},
            {"key":"one","level":1,"online":15,"whole":27},
            {"key":"two","level":2,"online":22,"whole":27}])
    );
    let only = |entity: &str, name: &str, value: &str| {
        json!([{"entity":entity,"roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":name}), text(value))}])
    };
    assert_eq!(
        by_axis(only("Axis", "name", "two"), one.clone())
            .await
            .unwrap(),
        json!([{"key":"two","level":2,"online":22,"whole":27}])
    );
    assert_eq!(
        by_axis(only("Region", "name", "South"), one).await.unwrap(),
        json!([{"key":"none","level":0,"online":null,"whole":7},
            {"key":"one","level":1,"online":null,"whole":7},
            {"key":"two","level":2,"online":7,"whole":7}])
    );
    let refused = by_axis(json!([]), json!({})).await.unwrap_err();
    assert!(refused.message.contains("needs a measure"));
}

#[tokio::test]
async fn a_disconnected_axis_chooses_between_measures_of_several_facts() {
    let chosen = json!({"kind":"modify","name":"selected_value","children":[
        field("Axis", "name"), {"kind":"literal","value":null}]});
    let choice = json!({"kind":"conditional","children":[
        binary("eq", chosen, text("one")), measure("Online Sales"), measure("Store Sales")]});
    let rest = |filters: Value| {
        json!({"facts":["Online","Stores"],"filters":filters,
            "measures":{"chosen":choice,"stores":axis_metric("Store Sales", "Stores")}})
    };
    assert_eq!(
        by_axis(json!([]), rest(json!([]))).await.unwrap(),
        json!([{"key":"none","chosen":211,"stores":null},{"key":"one","chosen":27,"stores":100},
            {"key":"two","chosen":211,"stores":150}])
    );
    let one = filter("eq", field("Axis", "name"), json!("one"));
    assert_eq!(
        by_axis(json!([]), rest(json!([one]))).await.unwrap(),
        json!([{"key":"one","chosen":27,"stores":100}])
    );
}

#[tokio::test]
async fn two_independent_axes_keep_replacement_filters_local_to_the_measure() {
    let axis = field("Axis", "label");
    let product = field("Sales", "item");
    let year = field("Sales", "year");
    let prior = json!({"kind":"modify","name":"replace_filter","children":[
        aggregate("sum",field("Sales","amount")),binary("eq",year.clone(),text("Prior"))
    ]});
    let value = binary("add", prior, aggregate("max", field("Axis", "bonus")));
    let model = json!({"entities":[
        {"name":"Axis","fields":[{"name":"label"},{"name":"bonus"}]},
        {"name":"Sales","fields":[{"name":"item"},{"name":"year"},{"name":"amount"}]}
    ],"metrics":[{"name":"Adjusted","entity":"Sales","expression":value}]});
    let tables=vec![
        decode_dataset(&json!({"columns":["label","bonus"],"rows":[{"label":"A","bonus":1},{"label":"B","bonus":2}]}),"Axis").unwrap(),
        decode_dataset(&json!({"columns":["item","year","amount"],"rows":[
            {"item":"X","year":"Prior","amount":3},{"item":"X","year":"Prior","amount":7},
            {"item":"X","year":"Now","amount":99},{"item":"Y","year":"Prior","amount":20},{"item":"Y","year":"Now","amount":90}
        ]}),"Sales").unwrap()
    ];
    for source in ["Axis", "Sales"] {
        let raw = json!({"from_datasource":source,"group_by":[axis,product],
            "filters":[filter("eq",year.clone(),json!("Now"))],
            "sort_by":[{"expression":axis},{"expression":product}],
            "select":[{"alias":"label","expression":axis},{"alias":"item","expression":product},
                {"alias":"adjusted","expression":measure("Adjusted")}]});
        assert_eq!(
            answer(model.clone(), tables.clone(), raw).await.unwrap(),
            json!([
                {"label":"A","item":"X","adjusted":11},{"label":"A","item":"Y","adjusted":21},
                {"label":"B","item":"X","adjusted":12},{"label":"B","item":"Y","adjusted":22}
            ]),
            "{source}"
        );
    }
}

#[tokio::test]
async fn the_combinations_of_disconnected_tables_are_bounded() {
    let names = ["Fact", "Left", "Right"];
    let entities: Vec<_> = names
        .iter()
        .map(|name| json!({"name":name,"fields":[{"name":"id"}]}))
        .collect();
    let tables = names
        .iter()
        .map(|name| {
            let count = if *name == "Fact" { 1 } else { 400 };
            let rows: Vec<_> = (0..count).map(|id| json!({"id":id})).collect();
            decode_dataset(&json!({"name":name,"columns":["id"],"rows":rows}), name).unwrap()
        })
        .collect();
    let groups = [field("Left", "id"), field("Right", "id")];
    let raw = json!({"from_datasource":"Fact","group_by":groups,"limit":5,"select":[
        {"alias":"left","expression":groups[0]},{"alias":"right","expression":groups[1]},
        {"alias":"rows","expression":aggregate("sum", field("Fact", "id"))}]});
    let refused = answer(json!({"entities":entities}), tables, raw)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "QUERY_INPUT_TOO_LARGE");
    assert!(refused.message.contains("combinations of groups"));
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

async fn bridged(
    policies: Value,
    group: &str,
    plan: Value,
    filters: Value,
    extra: [Value; 2],
) -> dataviz_service_core::ServiceResult<Value> {
    let link = |from: &str, key: &str, to: &str, cross_filter: &str| {
        json!({"from_entity":from,"to_entity":to,
        "from_fields":[key],"to_fields":["id"],"cardinality":"many_to_one","cross_filter":cross_filter})
    };
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"date_id"},{"name":"amount"}]},
            {"name":"Budget","fields":[{"name":"month_id"},{"name":"goal"}]},
            {"name":"Date","fields":[{"name":"id"},{"name":"month_id"},{"name":"year"},{"name":"day"}]},
            {"name":"Month","fields":[{"name":"id"}]}],
        "relationships":[
            link("Sales", "date_id", "Date", "single"),
            link("Budget", "month_id", "Month", "single"),
            link("Date", "month_id", "Month", "both")],
        "rls_intents":policies
    });
    let [month, date] = extra;
    let mut budget =
        json!([{"month_id":1,"goal":100}, {"month_id":2,"goal":50}, {"month_id":3,"goal":40}]);
    budget
        .as_array_mut()
        .unwrap()
        .extend(month.as_array().unwrap().clone());
    let mut dates = json!([
        {"id":1,"month_id":1,"year":2024,"day":"Mon"}, {"id":2,"month_id":1,"year":2024,"day":"Tue"},
        {"id":3,"month_id":2,"year":2024,"day":"Mon"}, {"id":4,"month_id":3,"year":2025,"day":"Mon"}]);
    dates
        .as_array_mut()
        .unwrap()
        .extend(date.as_array().unwrap().clone());
    let sources = [
        (
            "Sales",
            json!(["date_id", "amount"]),
            json!([{"date_id":1,"amount":10}, {"date_id":2,"amount":5}, {"date_id":3,"amount":7}]),
        ),
        ("Budget", json!(["month_id", "goal"]), budget),
        ("Date", json!(["id", "month_id", "year", "day"]), dates),
        (
            "Month",
            json!(["id"]),
            json!([{"id":1}, {"id":2}, {"id":3}]),
        ),
    ]
    .into_iter()
    .map(|(name, columns, rows)| {
        decode_dataset(&json!({"name":name,"columns":columns,"rows":rows}), name).unwrap()
    })
    .collect();
    let key = field("Date", group);
    answer(
        model,
        sources,
        json!({"from_datasource":"Sales","facts":["Sales","Budget"],"group_by":[key],"filters":filters,
            "select":[{"alias":"key","expression":key},{"alias":"plan","expression":plan},
                {"alias":"sales","expression":aggregate("sum", field("Sales", "amount"))}]}),
    )
    .await
}

#[tokio::test]
async fn a_shared_table_carries_the_groups_of_a_two_way_table() {
    let goal = || aggregate("sum", field("Budget", "goal"));
    let none = || [json!([]), json!([])];
    let years = json!([{"key":2024,"plan":150,"sales":22},{"key":2025,"plan":40,"sales":null}]);
    let ask =
        |group: &'static str, filters: Value| bridged(json!([]), group, goal(), filters, none());
    assert_eq!(ask("year", json!([])).await.unwrap(), years);
    assert_eq!(
        ask("day", json!([])).await.unwrap(),
        json!([{"key":"Mon","plan":190,"sales":17},{"key":"Tue","plan":100,"sales":5}])
    );
    let january = json!([{"op":"in","expression":field("Date", "id"),"values":[1, 2]}]);
    assert_eq!(
        ask("year", january).await.unwrap(),
        json!([{"key":2024,"plan":100,"sales":15}])
    );
    let policies = json!([{"entity":"Date","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"day"}), text("Tue"))}]);
    assert_eq!(
        bridged(policies, "year", goal(), json!([]), none())
            .await
            .unwrap(),
        json!([{"key":2024,"plan":100,"sales":5}])
    );
    let month = json!([{"month_id":9,"goal":1000}]);
    let date = json!([{"id":5,"month_id":8,"year":2026,"day":"Wed"}]);
    let ask = |extra: [Value; 2]| bridged(json!([]), "year", goal(), json!([]), extra);
    assert_eq!(ask([month.clone(), json!([])]).await.unwrap(), years);
    assert_eq!(ask([json!([]), date.clone()]).await.unwrap(), years);
    let error = ask([month, date]).await.unwrap_err();
    assert_eq!(error.code, "RUNTIME_MATERIALIZATION_ERROR");
    assert!(
        error
            .message
            .contains("Rows without a key in the shared table")
    );
    let every = json!({"kind":"modify","name":"remove_filter",
        "children":[goal(), field("Month", "id")]});
    let error = bridged(json!([]), "year", every, json!([]), none())
        .await
        .unwrap_err();
    assert_eq!(error.code, "UNSUPPORTED_QUERY");
    assert!(
        error.message.contains("changes filters"),
        "{}",
        error.message
    );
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

#[tokio::test]
async fn disconnected_combinations_are_bounded_across_facts() {
    let mut model = model(json!([]));
    model["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Axis","fields":[{"name":"id"}]}));
    let mut tables = sources();
    let rows: Vec<_> = (0..20001).map(|id| json!({"id":id})).collect();
    tables.push(
        decode_dataset(&json!({"name":"Axis","columns":["id"],"rows":rows}), "Axis").unwrap(),
    );
    let groups = [field("Region", "id"), field("Axis", "id")];
    let raw = json!({"from_datasource":"Online","facts":["Online","Stores"],"group_by":groups,"limit":5,"select":[
        {"alias":"region","expression":groups[0]},{"alias":"axis","expression":groups[1]},
        {"alias":"online","expression":measure("Online Sales")},{"alias":"stores","expression":measure("Store Sales")}]});
    let refused = answer(model, tables, raw).await.unwrap_err();
    assert_eq!(refused.code, "QUERY_INPUT_TOO_LARGE");
    assert!(refused.message.contains("combinations of groups"));
}

#[tokio::test]
async fn a_table_with_repeated_keys_groups_each_row_once_per_value() {
    let link = |from: &str, to: &str, key: &str, cardinality: &str| {
        json!({"from_entity":from,"to_entity":to,"from_fields":[key],"to_fields":[key],
            "cardinality":cardinality,"cross_filter":"both"})
    };
    let named = |name: &str, fields: &[&str]| {
        let fields: Vec<Value> = fields.iter().map(|field| json!({"name":field})).collect();
        json!({"name":name,"fields":fields})
    };
    let model = json!({
        "entities":[named("Orders", &["customer", "product", "amount"]),
            named("Customers", &["customer", "region"]), named("Products", &["product", "code"]),
            named("Category", &["code", "category"]), named("Notes", &["note"])],
        "relationships":[link("Orders", "Customers", "customer", "many_to_many"),
            link("Products", "Orders", "product", "many_to_many"),
            link("Products", "Category", "code", "many_to_one")],
        "metrics":[{"name":"Sales","entity":"Orders",
            "expression":aggregate("sum", field("Orders", "amount"))},
            {"name":"Everywhere","entity":"Orders","expression":{"kind":"modify",
                "name":"remove_filter","children":[measure("Sales"), field("Customers", "region")]}}]
    });
    let rows = || {
        [
            (
                "Orders",
                json!(["customer", "product", "amount"]),
                json!([{"customer":"a","product":1,"amount":10}, {"customer":"a","product":2,"amount":5},
                    {"customer":"b","product":1,"amount":7}, {"customer":"z","product":3,"amount":100}]),
            ),
            (
                "Customers",
                json!(["customer", "region"]),
                json!([{"customer":"a","region":"North"}, {"customer":"a","region":"North"},
                    {"customer":"a","region":"South"}, {"customer":"b","region":"South"}]),
            ),
            (
                "Products",
                json!(["product", "code"]),
                json!([{"product":1,"code":1}, {"product":1,"code":2}, {"product":2,"code":3},
                    {"product":3,"code":9}]),
            ),
            (
                "Category",
                json!(["code", "category"]),
                json!([{"code":1,"category":"X"}, {"code":2,"category":"X"}, {"code":3,"category":"Y"}]),
            ),
            ("Notes", json!(["note"]), json!([{"note":"n"}, {"note":"m"}])),
        ]
        .into_iter()
        .map(|(name, columns, rows)| {
            decode_dataset(&json!({"name":name,"columns":columns,"rows":rows}), name).unwrap()
        })
        .collect::<Vec<_>>()
    };
    let ask = |keys: Vec<Value>, name: &str, filters: Value| {
        let select: Vec<Value> = keys
            .iter()
            .map(|key| json!({"alias":key["name"],"expression":key}))
            .chain([json!({"alias":"sales","expression":measure(name)})])
            .collect();
        let raw = json!({"from_datasource":"Orders","select":select,"group_by":keys,"filters":filters,
            "sort_by":keys.iter().map(|key| json!({"expression":key})).collect::<Vec<_>>()});
        answer(model.clone(), rows(), raw)
    };
    let region = || field("Customers", "region");
    let category = || field("Category", "category");
    assert_eq!(
        ask(vec![region()], "Sales", json!([])).await.unwrap(),
        json!([{"region":"North","sales":15}, {"region":"South","sales":22}])
    );
    assert_eq!(
        ask(vec![category()], "Sales", json!([])).await.unwrap(),
        json!([{"category":"X","sales":17}, {"category":"Y","sales":5}, {"category":null,"sales":100}])
    );
    assert_eq!(
        ask(vec![region(), category()], "Sales", json!([]))
            .await
            .unwrap(),
        json!([{"region":"North","category":"X","sales":10}, {"region":"North","category":"Y","sales":5},
            {"region":"South","category":"X","sales":17}, {"region":"South","category":"Y","sales":5}])
    );
    let south = json!([filter("eq", region(), json!("South"))]);
    assert_eq!(
        ask(vec![region()], "Sales", south.clone()).await.unwrap(),
        json!([{"region":"South","sales":22}])
    );
    assert_eq!(
        ask(vec![category()], "Sales", south).await.unwrap(),
        json!([{"category":"X","sales":17}, {"category":"Y","sales":5}])
    );
    assert_eq!(
        ask(vec![field("Notes", "note")], "Sales", json!([]))
            .await
            .unwrap(),
        json!([{"note":"m","sales":122}, {"note":"n","sales":122}])
    );
    assert_eq!(
        ask(vec![], "Sales", json!([])).await.unwrap(),
        json!([{"sales":122}])
    );
    assert!(ask(vec![region()], "Everywhere", json!([])).await.is_err());
}
