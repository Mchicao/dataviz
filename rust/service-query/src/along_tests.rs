use super::*;
use crate::tests::{Reads, engine, principal, query, storage};
use serde_json::{Value, json};
use std::sync::Arc;

fn field(name: &str) -> Value {
    json!({"kind":"field_ref","entity":"Sales","name":name})
}
fn number(value: i64) -> Value {
    json!({"kind":"literal","value":value})
}
fn empty() -> Value {
    json!({"kind":"literal","value":null})
}
fn sales() -> Value {
    json!({"kind":"agg","name":"sum","children":[field("amount")]})
}
fn binary(op: &str, left: Value, right: Value) -> Value {
    json!({"kind":"binary","op":op,"children":[left, right]})
}
fn call(op: &str, children: Vec<Value>) -> Value {
    json!({"kind":"window","name":"lookup","op":op,"children":children})
}
fn along(count: usize, body: Value, dimensions: &[&str]) -> Value {
    let mut children = vec![body];
    children.extend(dimensions.iter().map(|name| field(name)));
    call(&format!("along:{count}"), children)
}
fn step(body: Value) -> Value {
    along(1, body, &["step"])
}
fn limit(op: &str, expression: Value, value: Value) -> Value {
    json!({"op":op,"expression":expression,"values":[value]})
}

fn steps() -> Value {
    json!([
        ["North", 1, 10],
        ["North", 2, 20],
        ["North", 3, null],
        ["North", 4, 5],
        ["South", 1, 7],
        ["South", 2, 3],
        ["South", 4, 6]
    ])
}
fn years() -> Value {
    json!([
        ["Q1", 2023, 10],
        ["Q2", 2023, 20],
        ["Q1", 2024, 15],
        ["Q2", 2024, 10]
    ])
}

fn counted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(counted).collect(),
        Value::Number(number) => json!((number.as_f64().unwrap() * 1e9).round() / 1e9),
        other => other.clone(),
    }
}

async fn shown(
    rows: Value,
    measure: Value,
    rest: Value,
) -> dataviz_service_core::ServiceResult<Value> {
    let mut model = json!({
        "entities":[{"name":"Sales","fields":[{"name":"region"},{"name":"step"},{"name":"amount"}]}],
        "metrics":[{"name":"Running","entity":"Sales","expression":step(call("sum:*:0", vec![sales()]))}],
    });
    let mut raw = json!({
        "from_datasource":"Sales",
        "group_by":[field("region"), field("step")],
        "select":[{"alias":"region","expression":field("region")},
            {"alias":"step","expression":field("step")},
            {"alias":"shown","expression":measure}],
        "sort_by":[{"expression":{"kind":"field_ref","name":"region"},"direction":"asc"},
            {"expression":{"kind":"field_ref","name":"step"},"direction":"asc"}],
    });
    for (name, value) in rest.as_object().unwrap() {
        let target = if name == "rls_intents" {
            &mut model
        } else {
            &mut raw
        };
        target[name.as_str()] = value.clone();
    }
    let rows: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!({"region":row[0],"step":row[1],"amount":row[2]}))
        .collect();
    let data = json!({"name":"Sales","columns":["region","step","amount"],"rows":rows});
    let data = decode_dataset(&data, "Sales").unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let snapshot = store.prepare("tenant", "Sales", data, None).await.unwrap();
    let reads = Arc::new(Reads::new(vec![snapshot], model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 50), 100).unwrap();
    let result = service
        .execute_query("tenant", "v1", query(raw), Some(&principal("u")), None)
        .await?;
    let rows = result.encode().unwrap()["rows"].clone();
    Ok(rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| counted(&row["shown"]))
        .collect())
}

#[tokio::test]
async fn each_function_runs_along_its_dimension_and_restarts_for_the_others() {
    let before = || call("lookup:-1", vec![sales()]);
    let change = binary(
        "div",
        binary("sub", sales(), before()),
        json!({"kind":"func","name":"abs","children":[before()]}),
    );
    let filled = || json!({"kind":"func","name":"coalesce","children":[sales(), number(0)]});
    let difference = binary("sub", filled(), call("lookup:-1", vec![filled()]));
    let share = binary("div", sales(), call("total", vec![sales()]));
    let accumulated = |op: &str, start: i64, function: &str, value: Value| {
        let placed = binary(
            "eq",
            call("count:*:0", vec![value.clone()]),
            call("index", Vec::new()),
        );
        let total = binary(op, number(start), call(function, vec![value]));
        json!({"kind":"conditional","children":[placed, total, empty()]})
    };
    let one = |op: &str| call(op, vec![sales()]);
    let none = |op: &str| call(op, Vec::new());
    for (body, expected) in [
        (one("sum:*:0"), json!([10, 30, 30, 35, 7, 10, 16])),
        (one("max:*:0"), json!([10, 20, 20, 20, 7, 7, 7])),
        (
            accumulated("add", 5, "sum:*:0", sales()),
            json!([15, 35, null, null, 12, 15, 21]),
        ),
        (
            accumulated("mul", 2, "product:*:0", sales()),
            json!([20, 400, null, null, 14, 42, 252]),
        ),
        (
            accumulated("add", 0, "sum:*:0", number(1)),
            json!([1, 2, 3, 4, 1, 2, 3]),
        ),
        (one("count:*:0"), json!([1, 2, 2, 3, 1, 2, 3])),
        (one("avg:-1:0"), json!([10, 15, 20, 5, 7, 5, 4.5])),
        (one("sum:*:*"), json!([35, 35, 35, 35, 16, 16, 16])),
        (one("median:*:*"), json!([10, 10, 10, 10, 6, 6, 6])),
        (one("total"), json!([35, 35, 35, 35, 16, 16, 16])),
        (none("index"), json!([1, 2, 3, 4, 1, 2, 3])),
        (none("first"), json!([0, -1, -2, -3, 0, -1, -2])),
        (none("last"), json!([3, 2, 1, 0, 2, 1, 0])),
        (none("size"), json!([4, 4, 4, 4, 3, 3, 3])),
        (before(), json!([null, 10, 20, null, null, 7, 3])),
        (one("lookup:first"), json!([10, 10, 10, 10, 7, 7, 7])),
        (one("lookup:last"), json!([5, 5, 5, 5, 6, 6, 6])),
        (
            one("rank:competition:desc"),
            json!([2, 1, null, 3, 1, 3, 2]),
        ),
        (difference, json!([null, 10, -20, 5, null, -4, 3])),
        (change, json!([null, 1, null, null, null, -4.0 / 7.0, 1])),
        (
            share,
            json!([
                10.0 / 35.0,
                20.0 / 35.0,
                null,
                5.0 / 35.0,
                7.0 / 16.0,
                3.0 / 16.0,
                6.0 / 16.0
            ]),
        ),
    ] {
        let found = shown(steps(), step(body.clone()), json!({})).await.unwrap();
        assert_eq!(found, counted(&expected), "{body}");
    }
}

#[tokio::test]
async fn equal_values_share_a_rank_by_each_method() {
    let rows = json!([["a", 1, 5], ["b", 1, 5], ["c", 1, 3], ["d", 1, null]]);
    for (op, expected) in [
        ("rank:competition:desc", json!([1, 1, 3, null])),
        ("rank:competition:asc", json!([2, 2, 1, null])),
        ("rank:dense:desc", json!([1, 1, 2, null])),
        ("rank:modified:desc", json!([2, 2, 3, null])),
        ("rank:unique:desc", json!([1, 2, 3, null])),
        ("rank:percentile:asc", json!([1, 1, 0, null])),
    ] {
        let measure = along(1, call(op, vec![sales()]), &["region"]);
        let found = shown(rows.clone(), measure, json!({})).await.unwrap();
        assert_eq!(found, counted(&expected), "{op}");
    }
}

#[tokio::test]
async fn the_order_is_the_order_of_the_sheet() {
    let running =
        |dimensions: &[&str]| along(dimensions.len(), call("sum:*:0", vec![sales()]), dimensions);
    let alone = |sort: Value| {
        json!({
            "group_by":[field("region")],
            "select":[{"alias":"region","expression":field("region")},
                {"alias":"sales","expression":sales()},
                {"alias":"shown","expression":running(&["region"])}],
            "sort_by":[{"expression":{"kind":"field_ref","name":sort[0]},"direction":sort[1]}],
        })
    };
    let rows = json!([["x", 1, 1], ["y", 1, 5], ["z", 1, 3]]);
    for (sort, expected) in [
        (json!(["region", "asc"]), json!([1, 6, 9])),
        (json!(["region", "desc"]), json!([3, 8, 9])),
        (json!(["sales", "desc"]), json!([5, 8, 9])),
        (json!(["sales", "asc"]), json!([1, 4, 9])),
    ] {
        let found = shown(rows.clone(), sales(), alone(sort.clone()));
        assert_eq!(found.await.unwrap(), counted(&expected), "{sort}");
    }
    let empty = json!([["a", 1, 5], [null, 1, 1]]);
    let found = shown(empty, sales(), alone(json!(["region", "asc"])));
    assert_eq!(found.await.unwrap(), counted(&json!([6, 1])));
    let both = shown(years(), running(&["step", "region"]), json!({}));
    assert_eq!(both.await.unwrap(), counted(&json!([10, 45, 30, 55])));
    let previous = along(1, call("lookup:-1", vec![sales()]), &["step", "region"]);
    let found = shown(years(), previous, json!({})).await.unwrap();
    assert_eq!(found, counted(&json!([null, 10, null, 20])));
}

#[tokio::test]
async fn sparse_quarters_keep_extremes_and_the_last_existing_mark() {
    let rows = json!([["A", 1, 5], ["A", 4, 2], ["B", 1, 3], ["B", 2, 7]]);
    let end = binary("eq", call("last", vec![]), number(0));
    let last = json!({"kind":"conditional","children":[end, sales(), empty()]});
    for (body, expected) in [
        (call("min:*:*", vec![sales()]), json!([2, 2, 3, 3])),
        (call("max:*:*", vec![sales()]), json!([5, 5, 7, 7])),
        (last, json!([null, 2, null, 7])),
    ] {
        let actual = shown(rows.clone(), step(body), json!({})).await.unwrap();
        assert_eq!(actual, counted(&expected));
    }
}

#[tokio::test]
async fn a_missing_cell_is_an_error_only_where_it_moves_a_position() {
    let across = |op: &str, children: Vec<Value>| along(1, call(op, children), &["region", "step"]);
    let found = shown(steps(), across("index", Vec::new()), json!({}));
    assert_eq!(found.await.unwrap(), counted(&json!([1, 1, 1, 1, 2, 2, 2])));
    let found = shown(steps(), across("sum:*:0", vec![sales()]), json!({}));
    assert_eq!(
        found.await.unwrap(),
        counted(&json!([10, 20, null, 5, 17, 23, 11]))
    );
    for (op, children) in [("last", Vec::new()), ("lookup:1", vec![sales()])] {
        assert!(
            shown(steps(), across(op, children), json!({}))
                .await
                .is_err(),
            "{op}"
        );
    }
}

#[tokio::test]
async fn row_filters_and_security_run_before_and_table_filters_after() {
    let running = || json!({"kind":"measure_ref","name":"Running"});
    let early = json!({"filters":[limit("gte", field("step"), json!(2))]});
    let found = shown(steps(), running(), early).await.unwrap();
    assert_eq!(found, counted(&json!([20, 20, 25, 3, 9])));
    let index = step(call("index", Vec::new()));
    let late = json!({"filters":[limit("lte", index, json!(2))]});
    let found = shown(steps(), running(), late).await.unwrap();
    assert_eq!(found, counted(&json!([10, 30, 7, 10])));
    let both = json!({"filters":[
        limit("gte", field("step"), json!(2)), limit("gte", running(), json!(20))]});
    let found = shown(steps(), running(), both).await.unwrap();
    assert_eq!(found, counted(&json!([20, 20, 25])));
    let chosen = |op: &str, values: Value| {
        let filter =
            json!({"op":op,"expression":{"kind":"measure_ref","name":"Running"},"values":values});
        json!({"filters":[filter]})
    };
    for (op, kept) in [
        ("in", json!([10, 7, 10])),
        ("not_in", json!([30, 30, 35, 16])),
    ] {
        let found = shown(steps(), running(), chosen(op, json!([7, 10])));
        assert_eq!(found.await.unwrap(), counted(&kept), "{op}");
    }
    let whole = json!({"kind":"lod","name":"exclude","children":[sales(), field("step")]});
    for total in [step(call("total", vec![sales()])), whole] {
        let share = binary("div", sales(), total);
        let found = shown(steps(), share, chosen("gte", json!([16])))
            .await
            .unwrap();
        let kept = json!([20.0 / 35.0, null, 5.0 / 35.0, 6.0 / 16.0]);
        assert_eq!(found, counted(&kept));
    }
    let large = json!({"filters":[limit("gte", sales(), json!(6))]});
    let found = shown(steps(), running(), large).await.unwrap();
    assert_eq!(found, counted(&json!([10, 30, 7, 13])));
    let first = json!({"kind":"modify","name":"rank_desc","children":[field("region"), sales()]});
    let top = json!({"filters":[limit("lte", first, json!(1))]});
    let found = shown(steps(), running(), top).await.unwrap();
    assert_eq!(found, counted(&json!([10, 30, 30, 35])));
    let policies = json!({"rls_intents":[{"entity":"Sales","roles":["owners"],
        "expression":binary("eq", json!({"kind":"field_ref","name":"region"}),
            json!({"kind":"literal","value":"South","data_type":"string"}))}]});
    let found = shown(steps(), running(), policies).await.unwrap();
    assert_eq!(found, counted(&json!([7, 10, 16])));
}

#[tokio::test]
async fn remainder_keeps_whole_operands_and_the_dividend_sign() {
    for (x, y, expected) in [
        (9007199254740995_i64, -2, json!(1)),
        (-7, 5, json!(-2)),
        (7, 0, Value::Null),
    ] {
        let result = shown(
            json!([["A", 1, x]]),
            binary("mod", sales(), number(y)),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(result, counted(&json!([expected])));
    }
}
