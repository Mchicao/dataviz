use super::*;

struct Project {
    documents: Value,
    stored: Value,
}

fn parse(documents: &Value) -> CanonicalIr {
    CanonicalIr::parse(
        &documents["semantic"],
        &documents["presentation"],
        &documents["interaction"],
    )
    .unwrap()
}

fn visual<'a>(plan: &'a Value, name: &str) -> &'a Value {
    by_name(items(plan, "visuals"))[name]
}

fn field(name: &str) -> Value {
    json!({"kind": "field_ref", "value": null, "data_type": "unknown", "name": name,
        "entity": "", "op": "", "distinct": false, "children": []})
}

impl Project {
    fn migrated() -> Self {
        let mut documents: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/three_ir.json")).unwrap();
        documents["interaction"]["pages"][0]["filters"] = json!([{
            "filter_id": "slicer", "name": "Region", "target_field": "Stores.Región",
            "operator": "equals", "values": ["Norte"], "scope": "page",
            "target_visual_ids": ["bar"], "is_interactive_slicer": true,
        }]);
        let mut stored = compile_render_plan(&parse(&documents)).unwrap();
        stored["metadata"]["navigation_contracts"] = json!([{"kind": "tree"}]);
        stored["interactions"] = json!([
            {"name": "slicer->bar", "source": "slicer", "target": "bar", "kind": "filter",
             "data_role": "field:Stores.Región", "values": ["Norte"]},
            {"name": "highlight", "source": "bar", "target": "notes", "kind": "highlight",
             "data_role": "", "values": []},
        ]);
        let bar = stored["visuals"][0].as_object_mut().unwrap();
        bar["data_roles"]["detail"] = json!("field:City");
        bar["query"]["group_by"]
            .as_array_mut()
            .unwrap()
            .push(field("City"));
        bar["query"]["select"]
            .as_array_mut()
            .unwrap()
            .push(json!({"alias": "City", "expression": field("City")}));
        bar.insert("format_string".to_owned(), json!("\"$\"#,##0"));
        bar.insert("liveness_policy".to_owned(), json!("requires_marks"));
        bar.insert("role_formats".to_owned(), json!({"measure:Margin": "0.0%"}));
        Self { documents, stored }
    }

    fn edited(&self, change: impl FnOnce(&mut Value)) -> Value {
        let mut documents = self.documents.clone();
        change(&mut documents);
        recompile_render_plan(
            &parse(&self.documents),
            Some(&self.stored),
            &parse(&documents),
        )
        .unwrap()
    }
}

#[test]
fn renaming_a_visual_changes_only_its_title() {
    let project = Project::migrated();
    let plan = project.edited(|documents| {
        documents["presentation"]["pages"][0]["visuals"][0]["title"] = json!("Ventas");
    });
    let mut expected = project.stored.clone();
    expected["visuals"][0]["title"] = json!("Ventas");
    assert_eq!(plan, expected);
}

#[test]
fn a_new_binding_joins_what_the_visual_already_had() {
    let project = Project::migrated();
    let plan = project.edited(|documents| {
        let bindings = documents["presentation"]["pages"][0]["visuals"][0]["bindings"]
            .as_array_mut()
            .unwrap();
        let mut color = bindings[0].clone();
        color["binding_id"] = json!("color");
        color["role"] = json!("color");
        color["field_name"] = json!("Sales.StoreId");
        bindings.push(color);
    });
    let bar = visual(&plan, "bar");
    assert_eq!(bar["data_roles"]["detail"], "field:City");
    assert_eq!(bar["data_roles"]["color"], "field:Sales.StoreId");
    assert_eq!(bar["role_formats"]["measure:Margin"], "0.0%");
    let groups: Vec<&str> = items(&bar["query"], "group_by")
        .iter()
        .map(|value| text(value, "name"))
        .collect();
    assert_eq!(groups, ["Región", "City", "StoreId"]);
}

#[test]
fn a_new_slicer_default_replaces_the_saved_one() {
    let project = Project::migrated();
    let plan = project.edited(|documents| {
        documents["interaction"]["pages"][0]["filters"][0]["values"] = json!(["Sur"]);
    });
    let rule = by_name(items(&plan, "interactions"))["slicer->bar"];
    assert_eq!(rule["values"], json!(["Sur"]));
    assert_eq!(rule["data_role"], "field:Stores.Región");
    let values: Vec<&Value> = items(&visual(&plan, "bar")["query"], "filters")
        .iter()
        .filter(|filter| filter["expression"]["name"] == "Región")
        .map(|filter| &filter["values"])
        .collect();
    assert_eq!(values, [&json!(["Sur"])]);
}

#[test]
fn removed_visuals_take_their_rules_with_them() {
    let plan = Project::migrated().edited(|documents| {
        documents["presentation"]["pages"][0]["visuals"]
            .as_array_mut()
            .unwrap()
            .retain(|visual| visual["visual_id"] != "notes");
    });
    let left = items(&plan, "interactions");
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(
        plan["metadata"]["navigation_contracts"],
        json!([{"kind": "tree"}])
    );
}

#[test]
fn a_version_without_a_saved_plan_is_compiled_from_its_documents() {
    let ir = parse(&Project::migrated().documents);
    assert_eq!(
        recompile_render_plan(&ir, None, &ir).unwrap(),
        compile_render_plan(&ir).unwrap()
    );
}

#[test]
fn visuals_declare_the_parameters_their_measures_use() {
    let parameter = json!({"kind": "parameter_ref", "name": "Metric"});
    let model = json!({
        "entities": [{"name": "Sales", "fields": [{"name": "Kind", "expression": parameter}]}],
        "metrics": [
            {"name": "Chosen", "expression": {"kind": "agg", "children": [{"kind": "measure_ref", "name": "Inner"}]}},
            {"name": "Inner", "expression": {"kind": "agg", "children": [parameter]}},
            {"name": "Plain", "expression": {"kind": "agg", "children": []}},
        ],
        "parameters": [
            {"name": "Metric", "default_value": 1, "is_set": false},
            {"name": "Unused", "default_value": 2, "is_set": false},
        ],
    });
    let query = |kind: &str, name: &str| json!({"query": {"select": [{"expression": {"kind": kind, "name": name}}]}});
    let mut plan = json!({"visuals": [
        query("measure_ref", "Chosen"),
        query("field_ref", "Kind"),
        query("measure_ref", "Plain"),
        {"query": null},
    ]});
    declare_parameters(&mut plan, &model);
    let declared: Vec<&Value> = items(&plan, "visuals")
        .iter()
        .map(|visual| &visual["query"]["parameters"])
        .collect();
    assert_eq!(
        declared,
        [
            &json!({"Metric": 1}),
            &json!({"Metric": 1}),
            &json!({}),
            &Value::Null
        ]
    );
}
