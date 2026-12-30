use serde_json::{Map, Value, json};

const COMPUTED: [&str; 5] = [
    "FillRule",
    "Conditional",
    "Measure",
    "Aggregation",
    "Column",
];
const LINES: [&str; 9] = [
    "referenceLine",
    "xAxisReferenceLine",
    "y1AxisReferenceLine",
    "y2AxisReferenceLine",
    "trend",
    "ratioLine",
    "forecast",
    "error",
    "columnFormatting",
];

fn is_computed(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| COMPUTED.contains(&key.as_str()) || is_computed(value)),
        Value::Array(items) => items.iter().any(is_computed),
        _ => false,
    }
}

fn with_entities(value: &Value, query: &Value) -> Value {
    match value {
        Value::Object(map) => {
            if let Some(alias) = map.get("SourceRef").and_then(|source| source.get("Source"))
                && let Some(entity) = query["From"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|source| source["Name"] == *alias)
                    .and_then(|source| source["Entity"].as_str())
            {
                return json!({"SourceRef": {"Entity": entity}});
            }
            map.iter()
                .map(|(key, value)| (key.clone(), with_entities(value, query)))
                .collect()
        }
        Value::Array(items) => items
            .iter()
            .map(|item| with_entities(item, query))
            .collect(),
        scalar => scalar.clone(),
    }
}

pub(crate) fn native_format(single: &Value) -> Option<Value> {
    let objects: Map<String, Value> = single["objects"]
        .as_object()?
        .iter()
        .filter(|(name, card)| {
            LINES.contains(&name.as_str()) || (*name != "general" && is_computed(card))
        })
        .map(|(name, card)| (name.clone(), card.clone()))
        .collect();
    if objects.is_empty() {
        return None;
    }
    let query = &single["prototypeQuery"];
    let fields: Map<String, Value> = query["Select"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let name = item["Name"].as_str()?;
            let (kind, field) = item
                .as_object()?
                .iter()
                .find(|(_, field)| field.is_object())?;
            let field = json!({kind.as_str(): with_entities(field, query)});
            Some((name.to_owned(), field))
        })
        .collect();
    Some(json!({"objects": objects, "fields": fields}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computed_formatting_keeps_the_fields_it_names() {
        let measure =
            json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Tint"}});
        let fill = json!([{"properties":{"backColor":{"solid":{"color":{"expr":measure}}}},
            "selector":{"metadata":"Sum(Sales.Amount)"}}]);
        let single = json!({
            "objects":{
                "values":fill,
                "general":[{"properties":{"filter":measure}}],
                "trend":[{"properties":{}}],
                "legend":[{"properties":{"show":{"expr":{"Literal":{"Value":"true"}}}}}]
            },
            "prototypeQuery":{"From":[{"Name":"s","Entity":"Sales","Type":0}],"Select":[
                {"Aggregation":{"Expression":{"Column":{"Expression":{"SourceRef":{"Source":"s"}},
                    "Property":"Amount"}},"Function":0},"Name":"Sum(Sales.Amount)"}]}
        });
        assert_eq!(
            native_format(&single),
            Some(json!({
                "objects":{"trend":[{"properties":{}}],"values":fill},
                "fields":{"Sum(Sales.Amount)":{"Aggregation":{"Expression":{"Column":{
                    "Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Amount"}},"Function":0}}}
            }))
        );
        assert_eq!(native_format(&json!({"objects":{"legend":[]}})), None);
    }
}
