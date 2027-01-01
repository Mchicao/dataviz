mod fixtures;

use serde_json::{Value, json};

const SALES: &str = "table Sales\n\tcolumn Id\n\t\tdataType: int64\n";

fn import(files: &[(&str, &str)]) -> Result<Value, String> {
    let mut project = json!({"Demo.pbip": r#"{"version":"1.0"}"#});
    for (name, text) in files {
        project[format!("Demo.SemanticModel/definition/{name}")] = json!(text);
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = fixtures::write(scratch.path(), "demo", &project);
    let ast = fixtures::read_model(&root)?;
    assert_eq!(fixtures::contents(&root), project);
    Ok(ast)
}

fn model_nodes<'a>(ast: &'a Value, tag: &str) -> Vec<&'a Value> {
    ast["root"]["children"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["origin_tag"] == tag)
        .collect()
}

fn serialize(node: &Value, nodes: &mut Vec<Value>) -> usize {
    let index = nodes.len();
    nodes.push(
        json!({"k": node["kind"], "t": node["origin_tag"], "n": node["name"],
        "a": node["attributes"], "re": null}),
    );
    let children: Vec<usize> = node["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| serialize(child, nodes))
        .collect();
    nodes[index]["c"] = json!(children);
    index
}

fn compiled_model(ast: &Value) -> Value {
    let mut nodes = Vec::new();
    serialize(&ast["root"], &mut nodes);
    let request = json!({"protocol": "dataviz.powerbi_ir_compiler.v1",
        "model_schema_version": "2.0.0", "root_name": "demo", "nodes": nodes, "lowered": {},
        "fold": {}, "lower": {}, "escapes": {}, "digits": {}});
    let answer = dataviz_powerbi_ir_compiler::run(&serde_json::to_vec(&request).unwrap());
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    answer["model"].clone()
}

#[test]
fn tmdl_calculation_groups_preserve_item_dax_and_selection_expressions() {
    let table = "table 'Time Shift'
    calculationGroup
        precedence: 10
        calculationItem 'Prior year' =
                SELECTEDMEASURE() - 1
            ordinal: 1
            formatStringDefinition = SELECTEDMEASUREFORMATSTRING()
        calculationItem 'Today''s' = SELECTEDMEASURE()
        noSelectionExpression = SELECTEDMEASURE()
        multipleOrEmptySelectionExpression = 0
    column Period
        sourceColumn: Name
    column Order
        sourceColumn: Ordinal
    partition 'Time Shift' = calculationGroup";
    let ast = import(&[("tables/Time.tmdl", table)]).unwrap();
    let tables = model_nodes(&ast, "table");
    let group = &tables[0]["children"][0];
    assert_eq!(group["origin_tag"], "calculation_group");
    assert_eq!(
        group["attributes"],
        json!({
            "columns": [["Period", "Name"], ["Order", "Ordinal"]],
            "items": [["Prior year", "SELECTEDMEASURE() - 1"], ["Today's", "SELECTEDMEASURE()"]],
            "selections": ["SELECTEDMEASURE()", "0"]
        })
    );
    let duplicate = format!("{table}\n    calculationGroup");
    assert!(import(&[("tables/Time.tmdl", &duplicate)]).is_err());
}

#[test]
fn quoted_measure_formats_are_read_without_their_delimiters() {
    let cases = [
        (r##""""$""#,##0""##, r##""$"#,##0"##),
        (r##""$"#,##0"##, r##""$"#,##0"##),
        (r##"#,##0.0,,"M""##, r##"#,##0.0,,"M""##),
        (r#""0.0%""#, "0.0%"),
        ("0.0%", "0.0%"),
    ];
    for (written, expected) in cases {
        let table =
            format!("{SALES}\tmeasure Total = SUM(Sales[Id])\n\t\tformatString: {written}\n");
        let ast = import(&[("tables/Sales.tmdl", &table)]).unwrap();
        let nodes = ast["root"]["children"][0]["children"][0]["children"]
            .as_array()
            .unwrap();
        let measure = nodes
            .iter()
            .find(|node| node["origin_tag"] == "measure")
            .unwrap();
        assert_eq!(
            measure["attributes"]["format_string"], expected,
            "{written}"
        );
    }
}

#[test]
fn quoted_relationship_endpoints_survive_import_and_compilation() {
    let cases = [
        (
            "dotted_column",
            "Sales.'Net.Amount'",
            "Sales[Net.Amount]",
            ("Sales", "Net.Amount"),
        ),
        (
            "apostrophe_table",
            "'O''Brien'.Id",
            "'O''Brien'[Id]",
            ("O'Brien", "Id"),
        ),
        (
            "apostrophe_column",
            "Sales.'Buyer''s.Id'",
            "Sales[Buyer's.Id]",
            ("Sales", "Buyer's.Id"),
        ),
        (
            "bracketed_table",
            "'East [A].Side'.Id",
            "'East [A].Side'[Id]",
            ("East [A].Side", "Id"),
        ),
        (
            "dotted_table",
            "'East.Side'.Id",
            "'East.Side'[Id]",
            ("East.Side", "Id"),
        ),
        (
            "unquoted_dotted_table",
            "East.Side.Id",
            "East.Side[Id]",
            ("East.Side", "Id"),
        ),
    ];
    let mut relationships = String::new();
    for (name, property, bracket, _) in cases {
        relationships.push_str(&format!(
            "relationship {name}\n\tfromColumn: {property}\n\ttoColumn: Dates.Id\n\n\
             relationship {bracket} to Dates[Id]\n\tname: {name}_from\n\n\
             relationship Dates[Id] to {bracket}\n\tname: {name}_to\n\n"
        ));
    }
    let ast = import(&[
        ("relationships.tmdl", &relationships),
        (
            "tables/Sales.tmdl",
            "table Sales\n\tcolumn 'Net.Amount'\n\t\tdataType: int64\n\tcolumn 'Buyer''s.Id'\n\t\tdataType: int64\n",
        ),
        (
            "tables/OBrien.tmdl",
            "table 'O''Brien'\n\tcolumn Id\n\t\tdataType: int64\n",
        ),
        (
            "tables/EastA.tmdl",
            "table 'East [A].Side'\n\tcolumn Id\n\t\tdataType: int64\n",
        ),
        (
            "tables/East.tmdl",
            "table 'East.Side'\n\tcolumn Id\n\t\tdataType: int64\n",
        ),
        (
            "tables/Dates.tmdl",
            "table Dates\n\tcolumn Id\n\t\tdataType: int64\n",
        ),
    ])
    .unwrap();
    let imported = model_nodes(&ast, "relationship");
    let model = compiled_model(&ast);
    let survived = model["relationships"].as_array().unwrap();
    assert_eq!(imported.len(), cases.len() * 3);
    assert_eq!(survived.len(), imported.len());
    for (name, _, _, (table, column)) in cases {
        let endpoint = (json!(table), json!([column]));
        let date = (json!("Dates"), json!(["Id"]));
        for (label, from, to) in [
            (name.to_owned(), &endpoint, &date),
            (format!("{name}_from"), &endpoint, &date),
            (format!("{name}_to"), &date, &endpoint),
        ] {
            let node = imported.iter().find(|node| node["name"] == label).unwrap();
            let attributes = &node["attributes"];
            assert_eq!(attributes["from_table"], from.0, "{label}");
            assert_eq!(attributes["from_columns"], from.1, "{label}");
            assert_eq!(attributes["to_table"], to.0, "{label}");
            assert_eq!(attributes["to_columns"], to.1, "{label}");
            let kept = survived.iter().find(|item| item["name"] == label).unwrap();
            assert_eq!(kept["from_entity"], from.0, "{label}");
            assert_eq!(kept["from_fields"], from.1, "{label}");
            assert_eq!(kept["to_entity"], to.0, "{label}");
            assert_eq!(kept["to_fields"], to.1, "{label}");
        }
    }
}

#[test]
fn descriptions_attach_to_the_next_object() {
    let ast = import(&[
        (
            "model.tmdl",
            "/// Company = model\nmodel Model\n\tculture: en-US\n\n\t/// Who may read\n\trole Readers\n\t\tmodelPermission: read\n\t\ttablePermission Sales = [Id] = 1\n",
        ),
        (
            "tables/Sales.tmdl",
            "/// First line\n///\n/// a = b\ntable Sales\n\n\t/// Key: main\n\tcolumn Id\n\t\tdataType: int64\n\n\t/// Row count\n\tmeasure Rows = COUNTROWS(Sales)\n",
        ),
    ])
    .unwrap();
    let table = model_nodes(&ast, "table")[0];
    assert_eq!(table["name"], "Sales");
    assert_eq!(
        table["attributes"]["table_properties"],
        json!({"description": "First line\n\na = b"})
    );
    let children = table["children"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["origin_tag"], "column");
    assert_eq!(
        children[0]["raw_payload"]["properties"],
        json!({"dataType": "int64", "description": "Key: main"})
    );
    assert_eq!(children[1]["attributes"]["description"], "Row count");
    assert_eq!(children[1]["attributes"]["expression"], "COUNTROWS(Sales)");
    let role = model_nodes(&ast, "security_role")[0];
    assert_eq!(
        role["raw_payload"]["properties"],
        json!({"description": "Who may read", "modelPermission": "read"})
    );
    assert_eq!(
        role["attributes"]["table_permissions"],
        json!([{"table": "Sales", "filter_expression": "[Id] = 1"}])
    );
    assert!(role["attributes"].get("object_permissions").is_none());
}

#[test]
fn bare_booleans_equal_explicit_true() {
    let project = |value: &str| {
        import(&[
            (
                "model.tmdl",
                &format!(
                    "model Model\n\tdiscourageImplicitMeasures{value}\n\n\tannotation Kept = 1\n"
                ),
            ),
            (
                "tables/Sales.tmdl",
                &format!("table Sales\n\tisHidden{value}\n\n\tcolumn Id\n\t\tdataType: int64\n"),
            ),
        ])
        .unwrap()
    };
    let bare = project("");
    assert_eq!(bare["root"], project(": true")["root"]);
    let table = model_nodes(&bare, "table")[0];
    assert_eq!(
        table["attributes"]["table_properties"],
        json!({"isHidden": "true"})
    );
    assert_eq!(table["children"].as_array().unwrap().len(), 1);
    assert_eq!(model_nodes(&bare, "annotation").len(), 1);
}

#[test]
fn fenced_expressions_keep_description_and_boolean_text() {
    let ast = import(&[(
        "tables/Sales.tmdl",
        "table Sales\n\tmeasure Rows = ```\n\t\t\t/// kept\n\t\t\tisHidden\n\t\t\tCOUNTROWS(Sales)\n\t\t\t```\n\t\tisHidden\n",
    )])
    .unwrap();
    let measure = &model_nodes(&ast, "table")[0]["children"][0];
    assert_eq!(
        measure["attributes"]["expression"],
        "/// kept\nisHidden\nCOUNTROWS(Sales)"
    );
    assert_eq!(measure["attributes"]["is_hidden"], true);
    assert_eq!(
        measure["raw_payload"]["properties"],
        json!({"isHidden": "true"})
    );
}

#[test]
fn unknown_model_blocks_are_tolerated_and_unknown_role_rules_need_review() {
    let ast = import(&[
        ("model.tmdl", "model Model\n\tunknownFlag\n"),
        ("tables/Sales.tmdl", SALES),
    ])
    .unwrap();
    assert_eq!(model_nodes(&ast, "table").len(), 1);
    for line in [
        "\tisHidden\n",
        "\t/// Unexpected\n",
        "\ttablePermission Sales = [Id] = 1\n\t\tisHidden\n",
        "\ttablePermission Sales = [Id] = 1\n\t\t/// Unexpected\n",
    ] {
        let role = format!("/// Readers\nrole Readers\n\tmodelPermission: read\n{line}");
        let ast = import(&[("roles/Readers.tmdl", &role), ("tables/Sales.tmdl", SALES)]).unwrap();
        let node = model_nodes(&ast, "security_role")[0];
        assert_eq!(node["attributes"]["object_permissions"], true, "{line}");
        assert_eq!(node["attributes"]["requires_manual_review"], true);
    }
}
