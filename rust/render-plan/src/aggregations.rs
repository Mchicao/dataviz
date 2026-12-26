use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_REFERENCES: usize = 16;

type Metrics<'a> = BTreeMap<&'a str, &'a Value>;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn reads_only(expression: &Value, owner: &str, source: &str) -> bool {
    let entity = match text(expression, "entity") {
        "" => owner,
        entity => entity,
    };
    (text(expression, "kind") != "field_ref" || entity.is_empty() || entity == source)
        && list(expression, "children")
            .iter()
            .all(|child| reads_only(child, owner, source))
}

fn aggregation(
    expression: &Value,
    owner: &str,
    source: &str,
    metrics: &Metrics<'_>,
    depth: usize,
) -> Option<&'static str> {
    if depth > MAX_REFERENCES {
        return None;
    }
    let children = list(expression, "children");
    let inner = |child: &Value| aggregation(child, owner, source, metrics, depth + 1);
    match text(expression, "kind") {
        "measure_ref" => {
            let metric = metrics.get(text(expression, "name"))?;
            let entity = text(metric, "entity");
            aggregation(&metric["expression"], entity, source, metrics, depth + 1)
        }
        "agg" => match text(expression, "name") {
            "count_distinct" => Some("count_distinct"),
            "count" if expression["distinct"] == true => Some("count_distinct"),
            "sum" if expression["distinct"] == true => None,
            "min" => Some("min"),
            "max" => Some("max"),
            "avg" => Some("avg"),
            name @ ("sum" | "count") => reads_only(expression, owner, source)
                .then_some(if name == "sum" { "sum" } else { "count" }),
            _ => None,
        },
        "binary" if children.len() == 2 => {
            let is_number = children[1]["value"].is_number() && children[1]["kind"] == "literal";
            match text(expression, "op") {
                "mul" | "div" if is_number => {
                    inner(&children[0]).filter(|name| matches!(*name, "sum" | "count"))?;
                    Some("sum")
                }
                "div" => {
                    inner(&children[0])?;
                    inner(&children[1])?;
                    Some("ratio")
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn add_role_aggregations(plan: &mut Value, model: &Value) {
    let metrics: Metrics<'_> = list(model, "metrics")
        .iter()
        .map(|metric| (text(metric, "name"), metric))
        .collect();
    for visual in plan["visuals"].as_array_mut().into_iter().flatten() {
        let query = &visual["query"];
        let source = text(query, "from_datasource");
        let mut known = Map::new();
        for reference in visual["data_roles"]
            .as_object()
            .into_iter()
            .flat_map(Map::values)
            .filter_map(Value::as_str)
        {
            let Some((_, alias)) = reference.split_once(':') else {
                continue;
            };
            let name = list(query, "select")
                .iter()
                .find(|item| text(item, "alias") == alias)
                .and_then(|item| aggregation(&item["expression"], "", source, &metrics, 0));
            if let Some(name) = name {
                known.insert(reference.to_owned(), json!(name));
            }
        }
        if !known.is_empty() {
            visual["role_aggregations"] = Value::Object(known);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_say_how_they_were_added_up() {
        let field = |entity: &str| json!({"kind": "field_ref", "name": "x", "entity": entity});
        let agg = |name: &str, entity: &str| json!({"kind": "agg", "name": name, "children": [field(entity)]});
        let binary = |op: &str, left: Value, right: Value| json!({"kind": "binary", "op": op, "children": [left, right]});
        let hundred = json!({"kind": "literal", "value": 100});
        let cases = [
            ("Sales", agg("sum", ""), "sum"),
            ("Orders", agg("count", "ds"), "count"),
            ("Clients", agg("count_distinct", ""), "count_distinct"),
            ("Mean", agg("avg", ""), "avg"),
            ("Goal", agg("sum", "other"), ""),
            ("Best", agg("max", "other"), "max"),
            ("Middle", agg("median", ""), ""),
            (
                "Cents",
                binary("mul", agg("sum", ""), hundred.clone()),
                "sum",
            ),
            ("Points", binary("mul", agg("avg", ""), hundred), ""),
            (
                "Share",
                binary("div", agg("sum", ""), agg("sum", "")),
                "ratio",
            ),
            ("Net", binary("sub", agg("sum", ""), agg("sum", "")), ""),
            (
                "Blend",
                json!({"kind": "modify", "name": "blend", "children": [agg("sum", "")]}),
                "",
            ),
        ];
        let mut metrics: Vec<Value> = cases
            .iter()
            .map(|(name, expression, _)| json!({"name": name, "entity": "ds", "expression": expression}))
            .collect();
        metrics.push(json!({"name": "Away", "entity": "other", "expression": agg("sum", "")}));
        metrics.push(json!({"name": "Loop", "entity": "", "expression": {"kind": "measure_ref", "name": "Loop"}}));
        let model = json!({"metrics": metrics});
        let named = |name: &str| json!({"alias": name, "expression": {"kind": "measure_ref", "name": name}});
        for (name, expected) in cases
            .iter()
            .map(|(name, _, expected)| (*name, *expected))
            .chain([("Away", ""), ("Loop", "")])
        {
            let mut plan = json!({"visuals": [{
                "data_roles": {"x_axis": "field:x", "y_axis": format!("measure:{name}"), "size": "field:x__min"},
                "query": {"from_datasource": "ds", "select": [
                    {"alias": "x", "expression": field("")},
                    {"alias": "x__min", "expression": agg("min", "")},
                    named(name),
                ]},
            }, {"data_roles": {"value": "parameter:p"}, "query": null}]});
            add_role_aggregations(&mut plan, &model);
            let mut wanted = json!({"field:x__min": "min"});
            if !expected.is_empty() {
                wanted[format!("measure:{name}")] = json!(expected);
            }
            assert_eq!(plan["visuals"][0]["role_aggregations"], wanted, "{name}");
            assert!(plan["visuals"][1].get("role_aggregations").is_none());
        }
    }
}
