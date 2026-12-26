use serde_json::{Map, Value, json};

fn payload_rule() -> Value {
    json!([
        {"properties": {"kind": {"const": "remove"}, "payload": {"type": "null"}}},
        {
            "required": ["payload"],
            "properties": {"kind": {"enum": ["add", "update"]}, "payload": {"type": "object"}}
        }
    ])
}

fn page_rule() -> Value {
    json!([
        {"properties": {"target": {"const": "page"}, "page_id": {"type": "null"}}},
        {
            "required": ["page_id"],
            "properties": {
                "target": {"const": "visual"},
                "page_id": {"type": "string", "minLength": 1}
            }
        }
    ])
}

fn operations(targets: &[&str], description: &str, page_rule: Option<Value>) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "kind".into(),
        json!({"type": "string", "enum": ["add", "update", "remove"]}),
    );
    properties.insert("target".into(), json!({"type": "string", "enum": targets}));
    properties.insert("name".into(), json!({"type": "string", "minLength": 1}));
    if page_rule.is_some() {
        properties.insert("page_id".into(), json!({"type": ["string", "null"]}));
    }
    properties.insert("payload".into(), json!({"type": ["object", "null"]}));
    let mut item = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "target", "name"],
        "properties": properties
    });
    match page_rule {
        Some(rule) => item["allOf"] = json!([{"oneOf": payload_rule()}, {"oneOf": rule}]),
        None => item["oneOf"] = payload_rule(),
    }
    json!({
        "anyOf": [{"type": "array", "items": item}, {"type": "null"}],
        "default": null,
        "description": description
    })
}

pub(super) fn operation_properties(extra: &[(&str, Value)]) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "project_id".into(),
        json!({"type": "string", "description": "Project ID."}),
    );
    for (key, value) in [
        (
            "semantic_ops",
            operations(
                &[
                    "entity",
                    "filter",
                    "metric",
                    "parameter",
                    "relationship",
                    "rls_intent",
                ],
                r#"payload.name must equal name. Example: {"kind":"add","target":"metric","name":"Profit Ratio","payload":{"name":"Profit Ratio","entity":"Orders","data_type":"decimal","format_string":"0.0%","expression":{"kind":"binary","op":"div","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Profit"}]},{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Sales"}]}]}}}"#,
                None,
            ),
        ),
        (
            "presentation_ops",
            operations(
                &["page", "visual"],
                r#"Call search_visual_capabilities(intent=...) first and copy its example_operation. payload.page_id or payload.visual_id must equal name. To order a binding by another column, set its sort_order to asc or desc and put payload.properties.sort_by_columns = {"<that binding_id>": "Table.column"}. Example: {"kind":"add","target":"visual","page_id":"page-1","name":"sales-by-month","payload":{"visual_id":"sales-by-month","intent":"column","bindings":[{"binding_id":"b1","role":"x_axis","field_name":"Orders.Month Name","sort_order":"asc"},{"binding_id":"b2","role":"y_axis","field_name":"Total Sales"}],"properties":{"sort_by_columns":{"b1":"Orders.Month Number"}}}}"#,
                Some(page_rule()),
            ),
        ),
        (
            "interaction_ops",
            operations(
                &["page", "global_filter"],
                r#"payload.page_id or payload.filter_id must equal name. Example: {"kind":"add","target":"global_filter","name":"region","payload":{"filter_id":"region","target_field":"Region","operator":"in","values":["North"],"scope":"page","target_visual_ids":["sales-by-month"]}}"#,
                None,
            ),
        ),
    ] {
        properties.insert(key.into(), value);
    }
    for (key, value) in extra {
        properties.insert((*key).into(), value.clone());
    }
    Value::Object(properties)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_properties_match_the_authoring_parsers() {
        let message = json!({"type": "string", "default": "", "description": "Proposal message."});
        let properties = operation_properties(&[("message", message.clone())]);
        assert_eq!(properties["project_id"]["type"], "string");
        assert_eq!(properties["message"], message);
        for (key, targets) in [
            (
                "semantic_ops",
                &[
                    "entity",
                    "filter",
                    "metric",
                    "parameter",
                    "relationship",
                    "rls_intent",
                ][..],
            ),
            ("presentation_ops", &["page", "visual"][..]),
            ("interaction_ops", &["page", "global_filter"][..]),
        ] {
            let property = &properties[key];
            assert_eq!(property["default"], Value::Null);
            assert_eq!(property["anyOf"][1], json!({"type": "null"}));
            let items = &property["anyOf"][0];
            assert_eq!(items["type"], "array");
            let item = &items["items"];
            assert_eq!(item["type"], "object");
            assert_eq!(item["additionalProperties"], false);
            assert_eq!(item["required"], json!(["kind", "target", "name"]));
            let fields = item["properties"].as_object().unwrap();
            assert_eq!(fields["kind"]["enum"], json!(["add", "update", "remove"]));
            assert_eq!(fields["target"]["enum"], json!(targets));
            assert_eq!(fields["name"], json!({"type": "string", "minLength": 1}));
            assert_eq!(fields["payload"], json!({"type": ["object", "null"]}));
            assert_eq!(fields.contains_key("page_id"), key == "presentation_ops");
        }
        let description = properties["presentation_ops"]["description"]
            .as_str()
            .unwrap();
        assert!(description.contains("search_visual_capabilities(intent=...)"));
    }

    #[test]
    fn documented_examples_are_accepted_by_the_parsers() {
        use dataviz_semantic_authoring::{InteractionOperation, Operation, PresentationOperation};
        let example = |text: &str| -> Value {
            serde_json::from_str(text.split_once("Example: ").unwrap().1).unwrap()
        };
        let properties = operation_properties(&[]);
        let metric = example(properties["semantic_ops"]["description"].as_str().unwrap());
        Operation::parse(&metric).unwrap();
        let filter = example(
            properties["interaction_ops"]["description"]
                .as_str()
                .unwrap(),
        );
        let interaction = dataviz_semantic_authoring::materialize_interactions(
            &json!({"doc_id":"d","pages":[],"global_filters":[]}),
            &[InteractionOperation::parse(&filter).unwrap()],
            &dataviz_semantic_authoring::DEFAULT_BUDGET,
        )
        .unwrap();
        assert_eq!(interaction["global_filters"][0]["operator"], "in");
        let sorted = example(
            properties["presentation_ops"]["description"]
                .as_str()
                .unwrap(),
        );
        PresentationOperation::parse(&sorted).unwrap();
        let bindings = sorted["payload"]["bindings"].as_array().unwrap();
        let sorts = sorted["payload"]["properties"]["sort_by_columns"]
            .as_object()
            .unwrap();
        assert!(sorts.keys().all(|id| {
            bindings
                .iter()
                .any(|binding| binding["binding_id"] == *id && binding["sort_order"] == "asc")
        }));
        let query: Value = serde_json::from_str(crate::tasks::batch::QUERY_EXAMPLE).unwrap();
        assert!(crate::tasks::batch::typed_query(&query));
        for clause in ["select", "filters", "sort_by"] {
            for item in query[clause].as_array().unwrap() {
                dataviz_semantic_authoring::model::parse_expression(&item["expression"]).unwrap();
            }
        }
        let catalog =
            dataviz_custom_visual::search_visual_capabilities(None, None, None, 50).unwrap();
        let mut shown = 0;
        for item in catalog["items"].as_array().unwrap() {
            let detail = dataviz_custom_visual::search_visual_capabilities(
                None,
                None,
                item["intent"].as_str(),
                1,
            )
            .unwrap();
            let operation = &detail["example_operation"];
            if !operation.is_null() {
                PresentationOperation::parse(operation).unwrap();
                shown += 1;
            }
        }
        assert!(shown > 10);
    }
}
