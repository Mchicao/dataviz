use serde_json::{Value, json};

fn native(name: &str, kind: &str, field: &str, title: &str) -> Value {
    let content = json!({
        "name": name,
        "position": {"x": 0, "y": 0, "width": 300, "height": 200},
        "visual": {
            "visualType": kind,
            "query": {"queryState": {"Y": {"projections": [
                {"field": {"Measure": {"Property": field}}},
            ]}}},
            "visualContainerObjects": {"title": [
                {"properties": {"text": {"expr": {"Literal": {"Value": format!("'{title}'")}}}}},
            ]},
        },
    });
    json!({
        "relative_path": format!("r/pages/pg1/visuals/{name}/visual.json"),
        "kind": "pbir_json",
        "content": content.to_string(),
    })
}

fn source(id: &str, intent: &str, field: &str, title: &str) -> Value {
    json!({
        "visual_id": id,
        "intent": intent,
        "title": title,
        "geometry": {"x": 0, "y": 0, "width": 300, "height": 200},
        "bindings": [{"field_name": field}],
    })
}

fn request(sources: &[Value], natives: &[Value]) -> Value {
    let tmdl = |path: &str, content: &str| json!({"relative_path": path, "kind": "tmdl", "content": content});
    let mut files = vec![
        tmdl("m/model.tmdl", "model Model\n"),
        tmdl(
            "m/tables/Orders.tmdl",
            "table Orders\n\tcolumn 'Id'\n\tmeasure 'Total' = 1\n",
        ),
        tmdl(
            "m/tables/Sales.tmdl",
            "table Sales\n\tcolumn 'Id'\n\tmeasure 'Margin' = 2\n",
        ),
        json!({
            "relative_path": "r/pages/pg1/page.json",
            "kind": "pbir_json",
            "content": json!({"name": "pg1", "displayName": "Overview", "width": 1280, "height": 720}).to_string(),
        }),
    ];
    files.extend_from_slice(natives);
    json!({
        "protocol": dataviz_fidelity_oracle::PROTOCOL,
        "destination": "power_bi_pbip",
        "origin": "tableau",
        "tolerances": {
            "value_abs": 0.01,
            "value_rel": 0.001,
            "geometry_abs": 1.0,
            "confidence_native": 0.95,
            "confidence_extended": 0.8,
            "confidence_approximate": 0.6,
        },
        "model": {
            "name": "M",
            "entities": [{"name": "Orders", "fields": [{"name": "Id"}, {"name": "Lost"}]}],
            "metrics": [{"name": "Total"}, {"name": "Margin"}, {"name": "Lost"}],
            "relationships": [],
            "parameters": [],
            "filters": [],
        },
        "project": {"files": files},
        "presentation": {"pages": [{
            "page_id": "p1",
            "name": "Main",
            "display_name": "Overview",
            "width": 1280,
            "height": 720,
            "visuals": sources,
        }]},
        "interaction": {"global_filters": [], "pages": []},
        "value_checks": [],
        "forecasts": [],
        "accepted": false,
        "evidence": [],
        "reviewed_by": "",
        "notes": "",
        "repr_escapes": {},
    })
}

fn answer(request: &Value) -> Value {
    let response = dataviz_fidelity_oracle::execute_bytes(request.to_string().as_bytes());
    serde_json::from_slice(&response).unwrap()
}

fn find_verdict<'a>(value: &'a Value, source_id: &str) -> Option<&'a Value> {
    if value["element"]["source_id"] == source_id {
        return Some(value);
    }
    match value {
        Value::Array(items) => items.iter().find_map(|item| find_verdict(item, source_id)),
        Value::Object(fields) => fields
            .values()
            .find_map(|item| find_verdict(item, source_id)),
        _ => None,
    }
}

fn verdict(response: &Value, source_id: &str) -> Value {
    find_verdict(response, source_id)
        .unwrap_or_else(|| panic!("no verdict for {source_id}: {response}"))
        .clone()
}

#[test]
fn native_bindings_require_matching_roles_and_entities() {
    let mut visual = source("v1", "bar", "Total", "Sales");
    visual["bindings"] = json!([
        {"field_name":"Id", "role":"x_axis"},
        {"field_name":"Total", "role":"value", "entity":"Orders"}
    ]);
    let level = |visual: &Value, owner: &str, swapped: bool| {
        let mut file = native("n1", "clusteredBarChart", "Total", "Sales");
        let mut data: Value = serde_json::from_str(file["content"].as_str().unwrap()).unwrap();
        let category = json!({"projections":[{"field":{"Column":{"Property":"Id","Expression":{"SourceRef":{"Entity":owner}}}}}]});
        let value = json!({"projections":[{"field":{"Measure":{"Property":"Total","Expression":{"SourceRef":{"Entity":"Orders"}}}}}]});
        data["visual"]["query"]["queryState"] = if swapped {
            json!({"Y":category,"Category":value})
        } else {
            json!({"Category":category,"Y":value})
        };
        file["content"] = json!(data.to_string());
        let result = answer(&request(std::slice::from_ref(visual), &[file]));
        verdict(&result, "visual:p1:v1")["support_level"].clone()
    };
    assert_eq!(level(&visual, "Orders", false), "native");
    assert_eq!(level(&visual, "Orders", true), "unsupported");
    assert_eq!(level(&visual, "Sales", false), "unsupported");
    visual["bindings"][0] = json!({"field_name":"Orders.Id", "role":"category"});
    visual["bindings"][1]["role"] = json!("y_axis_2");
    assert_eq!(level(&visual, "Orders", false), "native");
    assert_eq!(level(&visual, "Sales", false), "unsupported");
    visual["bindings"][1]["entity"] = json!("Sales");
    assert_eq!(level(&visual, "Orders", false), "unsupported");
}

#[test]
fn one_native_visual_proves_only_one_source_visual() {
    let sources = [
        source("v1", "bar", "Total", "Sales"),
        source("v2", "bar", "Total", "Sales"),
    ];
    let one = answer(&request(
        &sources,
        &[native("n1", "clusteredBarChart", "Total", "Sales")],
    ));
    assert_eq!(verdict(&one, "visual:p1:v1")["support_level"], "native");
    assert_eq!(
        verdict(&one, "visual:p1:v2")["support_level"],
        "unsupported"
    );
    let two = answer(&request(
        &sources,
        &[
            native("n1", "clusteredBarChart", "Total", "Sales"),
            native("n2", "clusteredBarChart", "Total", "Sales"),
        ],
    ));
    assert_eq!(verdict(&two, "visual:p1:v2")["support_level"], "native");
}

#[test]
fn visuals_sharing_a_title_pair_with_their_own_shape() {
    let response = answer(&request(
        &[
            source("v1", "bar", "Total", "Sales"),
            source("v2", "line", "Margin", "Sales"),
        ],
        &[
            native("n1", "lineChart", "Margin", "Sales"),
            native("n2", "clusteredBarChart", "Total", "Sales"),
        ],
    ));
    for id in ["visual:p1:v1", "visual:p1:v2"] {
        assert_eq!(verdict(&response, id)["support_level"], "native", "{id}");
    }
}

#[test]
fn evidence_names_the_real_state_and_file() {
    let response = answer(&request(&[], &[]));
    let described = |id: &str| verdict(&response, id)["evidence"][0]["description"].clone();
    let located = |id: &str| verdict(&response, id)["evidence"][0]["locator"].clone();
    assert_eq!(described("field:Orders:Id"), "column 'Orders.Id' present");
    assert_eq!(
        described("field:Orders:Lost"),
        "column 'Orders.Lost' absent"
    );
    assert_eq!(located("measure:Total"), "m/tables/Orders.tmdl");
    assert_eq!(located("measure:Margin"), "m/tables/Sales.tmdl");
    assert_eq!(located("measure:Lost"), "m/model.tmdl");
}

#[test]
fn an_escape_longer_than_any_python_escape_is_refused() {
    let mut request = request(&[], &[]);
    request["repr_escapes"] = json!({"\u{10ffff}": "\\U0010ffff"});
    assert_eq!(answer(&request)["status"], "ok");
    request["repr_escapes"] = json!({"\u{10ffff}": "\\U0010ffff0"});
    assert_eq!(answer(&request)["code"], "bounds");
}
