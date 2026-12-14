use pbir_importer::compiler::compile;
use serde_json::{Value, json};

fn model() -> Value {
    json!({
        "schema_version":"2.0.0","name":"Synthetic opaque consumers",
        "entities":[{"name":"Facts","fields":[
            {"name":"Units","data_type":"integer"},
            {"name":"Opaque","data_type":"integer","source_column":"Opaque",
             "expression":{"kind":"opaque","name":"dax","value":"  UNSUPPORTEDCOLUMN('Facts'[Units], 0)  "}},
            {"name":"Derived","data_type":"integer","expression":{"kind":"binary","op":"add","children":[
                {"kind":"field_ref","entity":"Facts","name":"Opaque"},{"kind":"field_ref","entity":"Facts","name":"Units"}]}}
        ]}],
        "metrics":[
            {"name":"Unavailable","entity":"Facts","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Facts","name":"Derived"}]}},
            {"name":"Total","entity":"Facts","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Facts","name":"Units"}]}}
        ]
    })
}

fn visual(name: &str) -> Value {
    json!({"visual_id":name,"intent":"bar","title":format!("Chart {name}"),
        "geometry":{"x":11,"y":12,"width":300,"height":150,"z_index":0,"layout_mode":"tiled"},
        "bindings":[{"binding_id":name,"field_name":name,"role":"value"}]})
}

fn presentation(visuals: Value) -> Value {
    json!({"schema_version":"1.0.0","doc_id":"synthetic","pages":[{"page_id":"page","name":"Synthetic page","visuals":visuals}]})
}

#[test]
fn typed_field_dependencies_cannot_be_reinterpreted_as_same_named_metrics() {
    let mut semantic = model();
    semantic["metrics"].as_array_mut().unwrap().push(json!({
        "name":"Facts.Opaque", "entity":"Facts", "expression":{"kind":"literal", "value":7}
    }));
    let plan = compile(
        &semantic,
        Some(&presentation(json!([visual("Unavailable")]))),
        None,
        "power_bi",
    )
    .unwrap();
    assert!(plan["body"]["visuals"][0]["query"].is_null());
    assert!(
        plan["body"]["metadata"]["diagnostics"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("expression kind outside experimental compiler scope")
    );
}

#[test]
fn opaque_field_dependencies_block_queries_without_dropping_visuals() {
    let semantic = model();
    let authored = presentation(json!([
        visual("Opaque"),
        visual("Derived"),
        visual("Unavailable"),
        visual("Total")
    ]));
    let plan = compile(&semantic, Some(&authored), None, "power_bi").unwrap();
    let visuals = plan["body"]["visuals"].as_array().unwrap();
    assert_eq!(visuals.len(), 4);
    for (index, name) in ["Opaque", "Derived", "Unavailable", "Total"]
        .iter()
        .enumerate()
    {
        assert_eq!(visuals[index]["name"], *name);
        assert_eq!(visuals[index]["kind"], "bar");
        assert_eq!(visuals[index]["title"], format!("Chart {name}"));
        assert_eq!(visuals[index]["geometry"]["width"], 300);
        assert_eq!(visuals[index]["query"].is_null(), index != 3);
        assert_eq!(
            visuals[index]["data_roles"]["value"],
            format!("{}:{name}", if index < 2 { "field" } else { "measure" })
        );
    }
    let diagnostics = plan["body"]["metadata"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 3);
    assert!(diagnostics.iter().all(|diagnostic| {
        diagnostic["reason"]
            .as_str()
            .unwrap()
            .contains("expression kind outside experimental compiler scope")
    }));
}

#[test]
fn opaque_semantic_interaction_filter_and_sort_dependencies_fail_closed() {
    for context in ["semantic_filter", "interaction_filter", "sort"] {
        let mut semantic = model();
        let mut total = visual("Total");
        let mut interaction = None;
        match context {
            "semantic_filter" => {
                semantic["filters"] = json!([{"name":"F","target":{"kind":"field_ref","entity":"Facts","name":"Derived"},"operator":"gt","values":[0]}]);
            }
            "interaction_filter" => {
                interaction = Some(
                    json!({"schema_version":"1.0.0","doc_id":"synthetic","global_filters":[{"filter_id":"F","target_field":"Derived","operator":"greater_than","values":[0],"scope":"workbook"}]}),
                );
            }
            "sort" => {
                total["bindings"].as_array_mut().unwrap().push(json!({"binding_id":"sort","field_name":"Derived","role":"tooltip","sort_order":"asc"}));
            }
            _ => unreachable!(),
        }
        let authored = presentation(json!([total]));
        let plan = compile(&semantic, Some(&authored), interaction.as_ref(), "power_bi").unwrap();
        assert!(plan["body"]["visuals"][0]["query"].is_null(), "{context}");
        assert!(
            plan["body"]["metadata"]["diagnostics"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("expression kind outside experimental compiler scope"),
            "{context}"
        );
    }
}
