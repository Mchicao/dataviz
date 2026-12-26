mod canonical;
mod golden;
mod runtime;

use pbir_importer::compiler::{compile, compile_imported};
use pbir_importer::import_source_ast;
use serde_json::{Value, json};
use std::{fs, path::Path};

type Case<'a> = (&'a str, Value, Vec<(&'a str, &'a str)>);

const REPRESENTABLE: &str = r#"SWITCH(TRUE(), ISBLANK(Sales[Category]), "Missing", "Present")"#;

fn group(entity: &str, target: &str, grouped: &[&str]) -> Value {
    let columns: Vec<Value> = grouped
        .iter()
        .map(
            |name| json!({"Column":{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}}),
        )
        .collect();
    json!({"GroupRef":{"Expression":{"SourceRef":{"Entity":entity}},"Property":target,"GroupedColumns":columns}})
}

fn total() -> Value {
    json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Total"}})
}

fn visual_payload(field: &Value) -> Value {
    json!({"name":"grouped","visual":{"visualType":"clusteredColumnChart","query":{
        "queryState":{
            "Category":{"projections":[{"field":field,"queryRef":"Sales.Segment","nativeQueryRef":"Segment"}]},
            "Y":{"projections":[{"field":total(),"queryRef":"Sales.Total","nativeQueryRef":"Total"}]}
        },
        "sortDefinition":{"sort":[{"field":field,"direction":"Ascending"}]}
    }}})
}

fn project(root: &Path, field: &Value, extra: &[(&str, &str)]) -> Value {
    let tables = root.join("Retail.SemanticModel/definition/tables");
    fs::create_dir_all(&tables).unwrap();
    fs::write(root.join("Retail.pbip"), r#"{"version":"1.0"}"#).unwrap();
    fs::write(
        tables.join("Sales.tmdl"),
        format!(
            "table Sales\n\tcolumn Category\n\t\tdataType: string\n\tcolumn Amount\n\t\tdataType: decimal\n\tcolumn Segment = {REPRESENTABLE}\n\t\tdataType: string\n\t\tsummarizeBy: none\n\tmeasure Total = SUM(Sales[Amount])\n"
        ),
    )
    .unwrap();
    for (name, text) in extra {
        let path = if *name == "model" {
            root.join("Retail.SemanticModel/definition/model.tmdl")
        } else {
            tables.join(format!("{name}.tmdl"))
        };
        fs::write(path, text).unwrap();
    }
    let visual = root.join("Retail.Report/definition/pages/overview/visuals/grouped");
    fs::create_dir_all(&visual).unwrap();
    let payload = visual_payload(field);
    fs::write(visual.join("visual.json"), payload.to_string()).unwrap();
    payload
}

fn find_visual(node: &Value) -> Option<&Value> {
    if node["kind"] == "visual" {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(find_visual)
}

#[test]
fn group_ref_import_preserves_payload_and_synthesizes_grouping_identity() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("retail");
    let payload = project(&root, &group("Sales", "Segment", &["Category"]), &[]);
    let ast = import_source_ast(&root, scratch.path()).unwrap();
    let visual = find_visual(&ast["root"]).unwrap();
    assert_eq!(visual["raw_payload"]["visual"], payload["visual"]);
    assert_eq!(
        visual["raw_payload"]["config"],
        json!({"singleVisual":{"visualType":"clusteredColumnChart","projections":{
            "Category":[{"queryRef":"'Sales'[Segment]"}],
            "Y":[{"queryRef":"'Sales'[Total]"}]
        }}})
    );
    let blocked = compile_imported(&ast).unwrap_err().to_string();
    assert!(blocked.contains("unsupported semantic node"), "{blocked}");
}

#[test]
fn group_ref_import_resolves_owner_scoped_identity_beside_namesake_columns() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("namesakes");
    let namesakes = "table Other\n\tcolumn Category\n\t\tdataType: string\n\tcolumn Segment\n\t\tdataType: string\n\t\tsummarizeBy: none\n";
    let payload = project(
        &root,
        &group("Sales", "Segment", &["Category"]),
        &[("Other", namesakes)],
    );
    let ast = import_source_ast(&root, scratch.path()).unwrap();
    let visual = find_visual(&ast["root"]).unwrap();
    assert_eq!(visual["raw_payload"]["visual"], payload["visual"]);
    assert_eq!(
        visual["raw_payload"]["config"]["singleVisual"]["projections"]["Category"],
        json!([{"queryRef":"'Sales'[Segment]"}])
    );
}

#[test]
fn group_ref_malformed_and_undeclared_identities_fail_closed() {
    let scratch = tempfile::tempdir().unwrap();
    let valid = group("Sales", "Segment", &["Category"]);
    let mutate = |path: &[&str], value: Option<Value>| {
        let mut field = valid.clone();
        let mut target = &mut field["GroupRef"];
        for key in &path[..path.len() - 1] {
            target = match key.parse::<usize>() {
                Ok(index) => &mut target[index],
                Err(_) => &mut target[*key],
            };
        }
        let last = path[path.len() - 1];
        match (value, last.parse::<usize>()) {
            (Some(value), Ok(index)) => target[index] = value,
            (Some(value), Err(_)) => target[last] = value,
            (None, _) => {
                target.as_object_mut().unwrap().remove(last);
            }
        }
        field
    };
    let other_category = "table Other\n\tcolumn Category\n\t\tdataType: string\n";
    let other_summarized =
        "table Other\n\tcolumn Category\n\t\tdataType: decimal\n\t\tsummarizeBy: sum\n";
    let cases: Vec<Case<'_>> = vec![
        ("missing_grouped", mutate(&["GroupedColumns"], None), vec![]),
        (
            "extra_key",
            mutate(&["Hierarchy"], Some(json!("Segment"))),
            vec![],
        ),
        (
            "empty_grouped",
            mutate(&["GroupedColumns"], Some(json!([]))),
            vec![],
        ),
        (
            "object_grouped",
            mutate(&["GroupedColumns"], Some(json!({}))),
            vec![],
        ),
        (
            "transform_source",
            mutate(
                &["Expression"],
                Some(json!({"TransformTableRef":{"Source":"t"}})),
            ),
            vec![],
        ),
        (
            "alias_source",
            mutate(&["Expression"], Some(json!({"SourceRef":{"Source":"s"}}))),
            vec![],
        ),
        (
            "extended_source",
            mutate(
                &["Expression", "SourceRef", "Schema"],
                Some(json!("extension")),
            ),
            vec![],
        ),
        (
            "empty_target",
            mutate(&["Property"], Some(json!(""))),
            vec![],
        ),
        (
            "numeric_target",
            mutate(&["Property"], Some(json!(5))),
            vec![],
        ),
        (
            "measure_dependency",
            mutate(&["GroupedColumns", "0"], Some(total())),
            vec![],
        ),
        (
            "extra_dependency_key",
            mutate(&["GroupedColumns", "0", "Aggregation"], Some(json!({}))),
            vec![],
        ),
        (
            "foreign_dependency",
            mutate(
                &[
                    "GroupedColumns",
                    "0",
                    "Column",
                    "Expression",
                    "SourceRef",
                    "Entity",
                ],
                Some(json!("Other")),
            ),
            vec![],
        ),
        (
            "self_dependency",
            group("Sales", "Segment", &["Segment"]),
            vec![],
        ),
        (
            "duplicate_dependency",
            group("Sales", "Segment", &["Category", "Category"]),
            vec![],
        ),
        (
            "missing_target",
            group("Sales", "Missing", &["Category"]),
            vec![],
        ),
        (
            "physical_target",
            group("Sales", "Category", &["Amount"]),
            vec![],
        ),
        (
            "foreign_owner",
            group("Other", "Segment", &["Category"]),
            vec![("Other", other_category)],
        ),
        (
            "measure_shadow",
            valid.clone(),
            vec![(
                "Other",
                "table Other\n\tmeasure Segment = SUM(Sales[Amount])\n",
            )],
        ),
        (
            "parameter_shadow",
            valid.clone(),
            vec![("model", "model Retail\n\texpression Segment = \"x\"\n")],
        ),
        (
            "missing_dependency",
            group("Sales", "Segment", &["Missing"]),
            vec![],
        ),
        (
            "summarized_namesake_dependency",
            valid.clone(),
            vec![("Other", other_summarized)],
        ),
    ];
    for (name, field, extra) in cases {
        let root = scratch.path().join(name);
        project(&root, &field, &extra);
        let error = import_source_ast(&root, scratch.path())
            .err()
            .unwrap_or_else(|| panic!("{name} was accepted"))
            .to_string();
        assert!(
            error.starts_with("Unsupported PBIR projection"),
            "{name}: {error}"
        );
    }
}

#[test]
fn group_ref_import_matches_golden_ast() {
    let scratch = tempfile::tempdir().unwrap();
    let valid = scratch.path().join("valid");
    project(&valid, &group("Sales", "Segment", &["Category"]), &[]);
    let ast = import_source_ast(&valid, scratch.path()).unwrap();
    canonical::assert_ast(&ast, &golden::load("group_ast"));
}

#[test]
fn group_ref_compiler_bridge_reports_grouping_as_unavailable() {
    let ast = json!({
        "origin_kind":"power_bi","schema_version":"2.0.0",
        "root":{"name":"demo","children":[
            {"origin_tag":"semantic_model","children":[{"origin_tag":"table","name":"Sales","children":[
                {"origin_tag":"column","name":"Category","attributes":{}},
                {"origin_tag":"column","name":"Segment","attributes":{}},
                {"origin_tag":"measure","name":"Total","attributes":{"expression":"SUM(Sales[Amount])"}}
            ]}]},
            {"origin_tag":"report","children":[{"kind":"page","attributes":{"page_id":"p1"},
                "children":[{"kind":"visual","name":"columnChart",
                    "attributes":{"visual_id":"v1","visual_type":"columnChart"},
                    "raw_payload":visual_payload(&group("Sales", "Segment", &["Category"]))}]}]}
        ]}
    });
    let error = compile_imported(&ast).unwrap_err().to_string();
    assert!(
        error.contains("GroupRef grouping columns are unavailable"),
        "{error}"
    );
}

#[test]
fn group_ref_canonical_three_ir_route_executes_independent_grouped_totals() {
    let segment = json!({"kind":"conditional","children":[
        {"kind":"binary","op":"eq","children":[
            {"kind":"field_ref","entity":"Sales","name":"Category"},{"kind":"literal"}]},
        {"kind":"literal","value":"Missing","data_type":"string"},
        {"kind":"literal","value":"Present","data_type":"string"}]});
    let model = json!({"schema_version":"2.0.0","name":"retail","entities":[{"name":"Sales","fields":[
        {"name":"Category","data_type":"string"},
        {"name":"Amount","data_type":"decimal"},
        {"name":"Segment","data_type":"string","expression":segment}]}],
        "metrics":[{"name":"Total","data_type":"decimal","expression":{"kind":"agg","name":"sum",
            "children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]}}]});
    let golden_plans = golden::load("group_plans");
    let columns = json!(["Category", "Amount"]);
    let dataset = json!([
        [{"type":"string","value":"A"}, {"type":"decimal","value":"1"}],
        [{"type":"null"}, {"type":"decimal","value":"2"}],
        [{"type":"string","value":"B"}, {"type":"decimal","value":"4"}],
        [{"type":"null"}, {"type":"decimal","value":"8"}],
        [{"type":"string","value":"C"}, {"type":"decimal","value":"16"}]
    ]);
    let mut executed = 0;
    for (direction, expected) in [
        ("asc", json!([["Missing", "10"], ["Present", "21"]])),
        ("desc", json!([["Present", "21"], ["Missing", "10"]])),
    ] {
        let presentation = json!({"schema_version":"1.0.0","doc_id":"retail","pages":[{"page_id":"p","name":"Page",
            "visuals":[{"visual_id":"v","intent":"column","title":"Grouped",
                "geometry":{"x":0.0,"y":0.0,"width":100.0,"height":50.0,"z_index":0,"layout_mode":"tiled"},
                "bindings":[
                    {"binding_id":"g","field_name":"Segment","role":"x_axis","sort_order":direction},
                    {"binding_id":"t","field_name":"Total","role":"y_axis"}]}]}]});
        let plan = compile(&model, Some(&presentation), None, "power_bi").unwrap();
        assert_eq!(plan, golden_plans[direction]);
        let query = &plan["body"]["visuals"][0]["query"];
        assert_eq!(query["sort_by"][0]["direction"], direction);
        assert_eq!(query["sort_by"][0]["expression"]["name"], "Segment");
        let rows = runtime::execute(&model, query, &columns, &dataset).unwrap();
        let actual: Vec<Value> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| json!([row["Segment"], row["Total"]]))
            .collect();
        assert_eq!(Value::Array(actual), expected);
        executed += 1;
    }
    assert_eq!(executed, 2);
}
