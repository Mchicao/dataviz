use super::*;
use crate::ir::materialize_authoring_candidate;
use dataviz_semantic_authoring::PresentationOperation;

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

fn copy_visual(documents: &mut Value, from: &str, to: &str) {
    let visuals = documents["presentation"]["pages"][0]["visuals"]
        .as_array_mut()
        .unwrap();
    let mut copy = visuals
        .iter()
        .find(|visual| visual["visual_id"] == from)
        .unwrap()
        .clone();
    copy["visual_id"] = json!(to);
    copy["title"] = json!("Copia");
    copy["properties"]["copied_from"] = json!(from);
    visuals.push(copy);
    for path in [
        "/interaction/pages/0/filters/0/target_visual_ids",
        "/interaction/pages/0/cross_filters/0/target_visual_ids",
        "/interaction/global_filters/0/target_visual_ids",
    ] {
        let targets = documents.pointer_mut(path).unwrap();
        targets.as_array_mut().unwrap().push(json!(to));
    }
}

fn copied(documents: &Value, stored: &Value, from: &str, to: &str) -> (Value, Value) {
    let mut edited = documents.clone();
    copy_visual(&mut edited, from, to);
    let plan = recompile_render_plan(&parse(documents), Some(stored), &parse(&edited)).unwrap();
    (edited, plan)
}

fn renamed(visual: &Value, name: &str, title: &str) -> Value {
    let mut visual = visual.clone();
    visual["name"] = json!(name);
    visual["title"] = json!(title);
    visual
}

fn rule_names(plan: &Value) -> Vec<&str> {
    items(plan, "interactions")
        .iter()
        .map(|rule| text(rule, "name"))
        .collect()
}

#[test]
fn a_copied_visual_keeps_the_saved_plan_of_its_source() {
    let project = Project::migrated();
    let (documents, plan) = copied(&project.documents, &project.stored, "bar", "bar-2");
    let bar = &project.stored["visuals"][0];
    assert_eq!(visual(&plan, "bar"), bar);
    assert_eq!(visual(&plan, "bar-2"), &renamed(bar, "bar-2", "Copia"));
    assert_eq!(
        rule_names(&plan),
        [
            "slicer->bar",
            "highlight",
            "slicer->bar-2",
            "highlight::bar-2->notes"
        ]
    );
    let slicer = by_name(items(&plan, "interactions"))["slicer->bar-2"];
    assert_eq!(slicer["target"], "bar-2");
    assert_eq!(slicer["values"], json!(["Norte"]));

    let (_, again) = copied(&documents, &plan, "bar-2", "bar-3");
    assert_eq!(visual(&again, "bar-3"), &renamed(bar, "bar-3", "Copia"));
    assert_eq!(visual(&again, "bar-2"), visual(&plan, "bar-2"));
}

#[test]
fn a_copied_page_keeps_saved_plans_and_its_rules_to_itself() {
    let project = Project::migrated();
    let plan = project.edited(|documents| {
        let mut page = documents["presentation"]["pages"][0].clone();
        page["page_id"] = json!("page-3");
        page["name"] = json!("page-3");
        page["display_name"] = json!("Copia");
        for visual in page["visuals"].as_array_mut().unwrap() {
            let source = text(visual, "visual_id").to_owned();
            visual["visual_id"] = json!(format!("c-{source}"));
            visual["properties"]["copied_from"] = json!(source);
        }
        documents["presentation"]["pages"]
            .as_array_mut()
            .unwrap()
            .push(page);
        let mut rules = documents["interaction"]["pages"][0].to_string();
        for id in ["bar", "slicer", "notes", "x", "dr", "t", "n"] {
            rules = rules.replace(&format!("\"{id}\""), &format!("\"c-{id}\""));
        }
        let mut rules: Value = serde_json::from_str(&rules).unwrap();
        rules["page_id"] = json!("page-3");
        documents["interaction"]["pages"]
            .as_array_mut()
            .unwrap()
            .push(rules);
        documents["interaction"]["global_filters"][0]["target_visual_ids"] =
            json!(["bar", "c-bar"]);
    });
    let mut expected = project.stored["visuals"][0].clone();
    expected["name"] = json!("c-bar");
    expected["page"] = json!("page-3");
    assert_eq!(visual(&plan, "c-bar"), &expected);
    assert_eq!(
        rule_names(&plan),
        [
            "slicer->bar",
            "highlight",
            "c-slicer->c-bar",
            "highlight::c-bar->c-notes"
        ]
    );
}

fn pasted(documents: &Value, from: &str, to: &str) -> Value {
    let mut documents = documents.clone();
    let pages = documents["presentation"]["pages"].as_array_mut().unwrap();
    let mut copy = pages
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .find(|visual| visual["visual_id"] == from)
        .unwrap()
        .clone();
    copy["visual_id"] = json!(to);
    copy["properties"]["copied_from"] = json!(from);
    pages[1]["visuals"].as_array_mut().unwrap().push(copy);
    let targets = &mut documents["interaction"]["global_filters"][0]["target_visual_ids"];
    targets.as_array_mut().unwrap().push(json!(to));
    documents
}

#[test]
fn a_visual_pasted_on_another_page_keeps_its_saved_query_there() {
    let mut project = Project::migrated();
    let first = pasted(&project.documents, "bar", "bar-2");
    let plan = project.edited(|documents| *documents = first);
    let copy = visual(&plan, "bar-2");
    assert_eq!(copy["data_roles"]["detail"], "field:City");
    let filters = items(&copy["query"], "filters");
    let values: Vec<_> = filters.iter().map(|filter| &filter["values"]).collect();
    assert_eq!(values, [&json!([1, 2.5]), &json!(["Norte", "Sur"])]);

    project.documents["semantic"]["filters"] = json!([]);
    project.documents["interaction"]["pages"][0]["filters"] = json!([]);
    let bar = compile_render_plan(&parse(&project.documents)).unwrap()["visuals"][0].clone();
    project.stored["visuals"][0]["query"]["filters"] = bar["query"]["filters"].clone();
    let rule = |source: &str, target: &str| {
        json!({"name": format!("{source}-{target}"), "source": source, "target": target,
            "kind": "highlight", "data_role": "", "values": []})
    };
    project.stored["interactions"] = json!([
        rule("bar", "notes"),
        rule("slicer", "bar"),
        rule("detail", "bar")
    ]);
    let first = pasted(&project.documents, "bar", "bar-2");
    let base = parse(&project.documents);
    let plan = recompile_render_plan(&base, Some(&project.stored), &parse(&first)).unwrap();
    let mut expected = project.stored["visuals"][0].clone();
    expected["name"] = json!("bar-2");
    expected["page"] = json!("page-2");
    assert_eq!(visual(&plan, "bar-2"), &expected);
    let added: Vec<_> = ends(&plan)
        .into_iter()
        .filter(|(source, target, _)| *source == "bar-2" || *target == "bar-2")
        .collect();
    assert_eq!(added, [("detail", "bar-2", "")]);

    let second = pasted(&first, "bar-2", "bar-3");
    let plan = recompile_render_plan(&parse(&first), Some(&plan), &parse(&second)).unwrap();
    let mut left = second.clone();
    for part in ["presentation", "interaction"] {
        left[part]["pages"].as_array_mut().unwrap().remove(0);
    }
    left["interaction"]["global_filters"][0]["target_visual_ids"] = json!(["bar-2", "bar-3"]);
    let plan = recompile_render_plan(&parse(&second), Some(&plan), &parse(&left)).unwrap();
    assert_eq!(visual(&plan, "bar-2"), &expected);
    expected["name"] = json!("bar-3");
    assert_eq!(visual(&plan, "bar-3"), &expected);
}

fn imported() -> Project {
    let mut project = Project::migrated();
    project.documents["interaction"]["pages"][0]["filters"] = json!([]);
    project.documents["interaction"]["pages"][0]["cross_filters"] = json!([
        {"rule_id": "slicer::cross", "source_visual_id": "slicer", "behavior": "filter",
         "target_visual_ids": ["bar"]},
        {"rule_id": "bar::cross", "source_visual_id": "bar", "behavior": "filter",
         "target_visual_ids": ["notes", "slicer"]},
    ]);
    let rule = |name: &str, source: &str, target: &str, role: &str| {
        json!({"name": name, "source": source, "target": target, "kind": "filter",
            "data_role": role, "values": []})
    };
    project.stored["interactions"] = json!([
        rule("slicer->bar", "slicer", "bar", "field:Country"),
        rule("bar->notes", "bar", "notes", ""),
        rule("bar->slicer", "bar", "slicer", ""),
        rule("control", "bar", "notes", "parameter:Metric"),
        rule("notes->bar", "notes", "bar", ""),
    ]);
    project
}

fn ends(plan: &Value) -> Vec<(&str, &str, &str)> {
    items(plan, "interactions")
        .iter()
        .map(|rule| {
            (
                text(rule, "source"),
                text(rule, "target"),
                text(rule, "data_role"),
            )
        })
        .collect()
}

#[test]
fn turning_off_a_default_filter_of_an_import_removes_the_saved_one() {
    let project = imported();
    let all = [
        ("slicer", "bar", "field:Country"),
        ("bar", "notes", ""),
        ("bar", "slicer", ""),
        ("bar", "notes", "parameter:Metric"),
        ("notes", "bar", ""),
    ];
    assert_eq!(ends(&project.edited(|_| {})), all);
    let plan = project.edited(|documents| {
        let rules = &mut documents["interaction"]["pages"][0]["cross_filters"];
        rules[0]["behavior"] = json!("none");
        rules[1]["target_visual_ids"] = json!(["slicer"]);
    });
    assert_eq!(ends(&plan), all[2..]);
}

#[test]
fn a_copy_of_an_imported_visual_has_its_own_default_filters() {
    let project = imported();
    let mut documents = project.documents.clone();
    let mut copy = documents["presentation"]["pages"][0]["visuals"][0].clone();
    copy["visual_id"] = json!("bar-2");
    copy["properties"]["copied_from"] = json!("bar");
    documents["presentation"]["pages"][0]["visuals"]
        .as_array_mut()
        .unwrap()
        .push(copy);
    let rules = &mut documents["interaction"]["pages"][0]["cross_filters"];
    rules[0]["target_visual_ids"] = json!(["bar", "bar-2"]);
    let mut own = rules[1].clone();
    own["rule_id"] = json!("bar-2::cross");
    own["source_visual_id"] = json!("bar-2");
    rules.as_array_mut().unwrap().push(own);
    let ir = parse(&documents);
    let plan =
        recompile_render_plan(&parse(&project.documents), Some(&project.stored), &ir).unwrap();
    let kept = ends(&plan);
    assert!(kept.contains(&("slicer", "bar-2", "field:Country")));
    assert!(kept.contains(&("bar-2", "notes", "")));

    let mut earlier = plan.clone();
    for rule in earlier["interactions"].as_array_mut().unwrap() {
        if rule["name"] == "bar-2::cross->notes" {
            rule["name"] = json!("bar->notes::bar-2->notes");
        }
    }
    documents["interaction"]["pages"][0]["cross_filters"][2]["behavior"] = json!("none");
    for stored in [plan, earlier] {
        let edited = recompile_render_plan(&ir, Some(&stored), &parse(&documents)).unwrap();
        let left = ends(&edited);
        assert!(!left.contains(&("bar-2", "notes", "")), "{left:?}");
        assert!(left.contains(&("bar", "notes", "")), "{left:?}");
        assert!(left.contains(&("slicer", "bar-2", "field:Country")));
    }
}

#[test]
fn a_copied_filter_in_another_position_keeps_the_saved_plan() {
    let mut project = Project::migrated();
    let filter = project.documents["semantic"]["filters"][0].clone();
    let scoped = |name: &str, field: &str, scope: &str| {
        let mut filter = filter.clone();
        filter["name"] = json!(name);
        filter["target"]["name"] = json!(field);
        filter["applies_to"] = json!([scope]);
        filter
    };
    project.documents["semantic"]["filters"] = json!([
        scoped("own", "Región", "visual:bar"),
        scoped("page", "StoreId", "page:page-1"),
    ]);
    let mut stored = compile_render_plan(&parse(&project.documents)).unwrap();
    stored["visuals"][0]["forecast"] = json!({"periods": 3});
    let mut edited = project.documents.clone();
    copy_visual(&mut edited, "bar", "bar-2");
    edited["semantic"]["filters"]
        .as_array_mut()
        .unwrap()
        .push(scoped("own_2", "Región", "visual:bar-2"));
    let plan =
        recompile_render_plan(&parse(&project.documents), Some(&stored), &parse(&edited)).unwrap();
    let bar = &stored["visuals"][0];
    assert!(items(&bar["query"], "filters").len() > 1);
    assert_eq!(visual(&plan, "bar-2"), &renamed(bar, "bar-2", "Copia"));
}

#[test]
fn only_a_new_visual_inherits_and_only_from_the_base_version() {
    let project = Project::migrated();
    let unknown = project.edited(|documents| {
        copy_visual(documents, "bar", "bar-2");
        documents["presentation"]["pages"][0]["visuals"][4]["properties"]["copied_from"] =
            json!("elsewhere");
    });
    assert!(
        visual(&unknown, "bar-2")["data_roles"]
            .get("detail")
            .is_none()
    );
    let existing = project.edited(|documents| {
        documents["presentation"]["pages"][1]["visuals"][0]["properties"] =
            json!({"copied_from": "bar"});
    });
    assert_eq!(existing, project.stored);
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
fn a_page_sent_to_the_end_keeps_its_saved_plan() {
    let project = Project::migrated();
    let base = parse(&project.documents);
    let page = &project.documents["presentation"]["pages"][0];
    let operations = [
        json!({"kind": "remove", "target": "page", "name": "page-1", "payload": null}),
        json!({"kind": "add", "target": "page", "name": "page-1", "payload": page}),
    ]
    .map(|operation| PresentationOperation::parse(&operation).unwrap());
    let edited = materialize_authoring_candidate(&base, &[], &operations, &[]).unwrap();
    let plan = recompile_render_plan(&base, Some(&project.stored), &edited).unwrap();
    let names: Vec<&str> = items(&plan, "visuals")
        .iter()
        .map(|visual| text(visual, "name"))
        .collect();
    assert_eq!(names.first(), Some(&"detail"));
    assert_eq!(names.len(), items(&project.stored, "visuals").len());
    for name in names {
        assert_eq!(visual(&plan, name), visual(&project.stored, name));
    }
    assert_eq!(plan["interactions"], project.stored["interactions"]);
}

#[test]
fn tab_order_survives_editing_and_recompiling_the_saved_plan() {
    let mut project = Project::migrated();
    for (index, order) in [2, -1, 1].into_iter().enumerate() {
        project.documents["presentation"]["pages"][0]["visuals"][index]["accessibility"]["tab_index"] =
            json!(order);
    }
    project.stored = compile_render_plan(&parse(&project.documents)).unwrap();
    let plan = project.edited(|documents| {
        documents["presentation"]["pages"][0]["visuals"][0]["title"] = json!("Updated");
    });
    assert_eq!(visual(&plan, "bar")["tab_order"], 2);
    assert_eq!(visual(&plan, "slicer")["tab_order"], -1);
    assert_eq!(visual(&plan, "notes")["tab_order"], 1);
}

#[test]
fn a_chosen_look_reaches_the_saved_plan() {
    let project = Project::migrated();
    let look =
        json!({"show_data_labels": false, "show_title": false, "background_color": "#FFF2CC"});
    let plan = project.edited(|documents| {
        documents["presentation"]["pages"][0]["visuals"][0]["properties"]["display_style"] =
            look.clone();
    });
    let mut expected = project.stored.clone();
    expected["visuals"][0]["properties"] = look.clone();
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

fn change_binding(documents: &mut Value, index: usize, key: &str, value: &str) {
    documents["presentation"]["pages"][0]["visuals"][0]["bindings"][index][key] = json!(value);
}

#[test]
fn a_new_calculation_shows_its_caption_and_the_saved_labels_stay() {
    let mut project = Project::migrated();
    let metrics = project.documents["semantic"]["metrics"]
        .as_array_mut()
        .unwrap();
    let mut metric = metrics[0].clone();
    metric["name"] = json!("Calculation_695243206596276224");
    metric["description"] = json!("Profit Ratio");
    metrics.push(metric);
    let fields = &mut project.documents["semantic"]["entities"][0]["fields"];
    fields.as_array_mut().unwrap().push(json!({
        "name": "Calculation_102907", "data_type": "string", "description": "Segment"
    }));
    let saved = json!({"field:City": "City name", "field:Stores.Región": "Area"});
    project.stored["visuals"][0]["role_labels"] = saved.clone();
    assert_eq!(project.edited(|_| {}), project.stored);

    let assign = |documents: &mut Value| {
        change_binding(documents, 1, "field_name", "Calculation_695243206596276224");
        change_binding(documents, 0, "field_name", "Sales.Calculation_102907");
    };
    let plan = project.edited(assign);
    let mut expected = saved;
    expected["measure:Calculation_695243206596276224"] = json!("Profit Ratio");
    expected["field:Sales.Calculation_102907"] = json!("Segment");
    assert_eq!(visual(&plan, "bar")["role_labels"], expected);

    assign(&mut project.documents);
    let compiled = compile_render_plan(&parse(&project.documents)).unwrap();
    assert_eq!(
        visual(&compiled, "bar")["role_labels"],
        json!({"field:Sales.Calculation_102907": "Segment",
            "measure:Calculation_695243206596276224": "Profit Ratio"})
    );
    project.stored = plan;
    let renamed = project.edited(|documents| {
        documents["semantic"]["metrics"][1]["description"] = json!("Margin");
    });
    expected["measure:Calculation_695243206596276224"] = json!("Margin");
    assert_eq!(visual(&renamed, "bar")["role_labels"], expected);
}

#[test]
fn a_new_number_format_replaces_only_the_saved_format_of_its_measure() {
    let mut project = Project::migrated();
    let bar = &mut project.stored["visuals"][0];
    bar["data_roles"]["value"] = json!("field:Revenue");
    bar["role_formats"] = json!({"field:City": "@", "field:Revenue": "0"});
    let plan = project.edited(|documents| change_binding(documents, 1, "format_string", "0.0%"));
    let mut expected = project.stored.clone();
    expected["visuals"][0]["format_string"] = json!("0.0%");
    expected["visuals"][0]["role_formats"] = json!({"field:City": "@"});
    assert_eq!(plan, expected);
}

#[test]
fn a_new_number_format_keeps_the_formats_of_the_other_measures() {
    let mut project = Project::migrated();
    project.documents["presentation"]["pages"][0]["visuals"][0]["bindings"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"binding_id": "b9", "field_name": "Sales.Amount", "role": "value",
            "aggregation": "avg", "format_string": "0.00"}),
        );
    project.stored["visuals"][0] =
        compile_render_plan(&parse(&project.documents)).unwrap()["visuals"][0].clone();
    let bar = &mut project.stored["visuals"][0];
    bar["data_roles"]["value"] = json!("field:Revenue");
    bar["role_formats"] =
        json!({"field:City": "@", "field:Revenue": "0", "field:Sales.Amount": "0.000"});
    let plan = project.edited(|documents| change_binding(documents, 1, "format_string", "0.0%"));
    let mut expected = project.stored.clone();
    expected["visuals"][0]["role_formats"]["field:Revenue"] = json!("0.0%");
    assert_eq!(plan, expected);
}

#[test]
fn a_new_order_comes_first_and_keeps_the_rest_of_the_saved_query() {
    let mut project = Project::migrated();
    let query = &mut project.stored["visuals"][0]["query"];
    let city = json!({"expression": field("City"), "direction": "asc"});
    query["sort_by"] = json!([city]);
    let revenue = items(query, "select")
        .iter()
        .find(|item| item["alias"] == "Revenue")
        .unwrap()["expression"]
        .clone();
    let plan = project.edited(|documents| change_binding(documents, 1, "sort_order", "desc"));
    let mut expected = project.stored.clone();
    expected["visuals"][0]["query"]["sort_by"] =
        json!([{"expression": revenue, "direction": "desc"}, city]);
    assert_eq!(plan, expected);

    change_binding(&mut project.documents, 1, "sort_order", "desc");
    project.stored = plan;
    let plan = project.edited(|documents| change_binding(documents, 1, "sort_order", "asc"));
    expected["visuals"][0]["query"]["sort_by"][0]["direction"] = json!("asc");
    assert_eq!(plan, expected);
}

#[test]
fn a_saved_order_follows_the_measure_that_replaces_its_own() {
    let mut project = Project::migrated();
    let query = &mut project.stored["visuals"][0]["query"];
    let expression_of = |query: &Value, alias: &str| {
        items(query, "select")
            .iter()
            .find(|item| item["alias"] == alias)
            .unwrap()["expression"]
            .clone()
    };
    let city = json!({"expression": field("City"), "direction": "asc"});
    let revenue = expression_of(query, "Revenue");
    query["sort_by"] = json!([{"expression": revenue, "direction": "desc"}, city]);
    let plan = project.edited(|documents| {
        change_binding(documents, 1, "field_name", "Sales.Amount");
        change_binding(documents, 1, "aggregation", "sum");
    });
    let query = &visual(&plan, "bar")["query"];
    let amount = expression_of(query, "Sales.Amount");
    assert_eq!(
        query["sort_by"],
        json!([{"expression": amount, "direction": "desc"}, city])
    );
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
