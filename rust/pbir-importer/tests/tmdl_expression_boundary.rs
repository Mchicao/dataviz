mod fixtures;
mod golden;
mod runtime;

use dataviz_query_runtime::protocol::ErrorKind;
use serde_json::{Value, json};
use std::fs;

fn assert_model(actual: &Value, case: &Value) {
    let mut actual = actual["root"]["children"][0].clone();
    let mut expected = case["ast"]["root"]["children"][0].clone();
    actual.sort_all_objects();
    expected.sort_all_objects();
    assert_eq!(actual, expected);
}

fn verify_dax_and_ir(name: &str, case: &Value) -> Value {
    let dax_bytes =
        dataviz_dax_lowering::dax_lowering::respond(&serde_json::to_vec(&case["dax"]).unwrap());
    let dax: Value = serde_json::from_slice(&dax_bytes).unwrap();
    let results = dax["results"].as_array().unwrap();
    for (index, result) in results.iter().enumerate() {
        let key = (index + 5).to_string();
        assert_eq!(
            result.get("expression").unwrap_or(&Value::Null),
            &case["ir"]["lowered"][&key],
            "{name} dax[{index}]"
        );
    }
    let ir_bytes = dataviz_powerbi_ir_compiler::run(&serde_json::to_vec(&case["ir"]).unwrap());
    let ir: Value = serde_json::from_slice(&ir_bytes).unwrap();
    assert_eq!(ir["status"], "ok", "{name}: {ir}");
    assert_eq!(ir["model"], case["model"], "{name}");
    ir["model"].clone()
}

#[test]
fn expression_metadata_ownership_and_original_bytes() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("boundary");
    let tables = root.join("Boundary.SemanticModel/definition/tables");
    fs::create_dir_all(&tables).unwrap();
    let entry = root.join("Boundary.pbip");
    fs::write(&entry, r#"{"version":"1.0"}"#).unwrap();
    let source = concat!(
        "table Facts\n",
        "\tcolumn Category\n\t\tdataType: string\n",
        "\tcolumn Segment =\n",
        "\t\t\tSWITCH(TRUE(), ISBLANK(Facts[Category]), \"Missing\", \"Present\")\n",
        "\n",
        "\t\tdataType: string\n",
        "\t\tsummarizeBy: none\n",
        "\t\textendedProperty GroupingMetadata =\n",
        "\t\t\t\t{\"groupedColumns\":[\"Category\"]}\n",
        "\t\tannotation Retained = dataType: SWITCH(TRUE(), 1, 2)\n",
    );
    let table_path = tables.join("Facts.tmdl");
    fs::write(&table_path, source).unwrap();
    let ast = fixtures::read_model(&root).unwrap();
    let column = &ast["root"]["children"][0]["children"][0]["children"][1];
    assert_eq!(column["origin_tag"], "calculated_column");
    assert_eq!(column["attributes"]["tmdl_data_type"], "string");
    assert_eq!(
        column["attributes"]["expression"],
        r#"SWITCH(TRUE(), ISBLANK(Facts[Category]), "Missing", "Present")"#
    );
    assert_eq!(
        column["raw_payload"]["children"],
        json!([
            {"keyword":"extendedProperty", "name":"GroupingMetadata", "properties":{},
             "expression":"{\"groupedColumns\":[\"Category\"]}"},
            {"keyword":"annotation", "name":"Retained", "properties":{},
             "expression":"dataType: SWITCH(TRUE(), 1, 2)"}
        ])
    );
    assert_eq!(
        column["raw_payload"]["raw_text"],
        source[source.find("\tcolumn Segment").unwrap()..].trim_end_matches('\n')
    );
    assert_eq!(fs::read(&table_path).unwrap(), source.as_bytes());
    assert_eq!(fs::read(&entry).unwrap(), br#"{"version":"1.0"}"#);
}

#[test]
fn declared_expression_corpus_matches_golden_ast() {
    let scratch = tempfile::tempdir().unwrap();
    let cases = golden::load("expressions");
    for (name, case) in cases.as_object().unwrap() {
        let root = fixtures::write(scratch.path(), name, &case["files"]);
        let ast = fixtures::read_model(&root).unwrap();
        assert_model(&ast, case);
        assert_eq!(fixtures::contents(&root), case["files"], "{name}");
    }
}

#[test]
fn grouping_expression_compiles_and_executes_runtime_totals() {
    let scratch = tempfile::tempdir().unwrap();
    let runtime_cases = golden::load("expression_runtime");
    let case = &runtime_cases["grouping"];
    let root = fixtures::write(scratch.path(), "grouping", &case["files"]);
    let ast = fixtures::read_model(&root).unwrap();
    assert_model(&ast, case);
    let model = verify_dax_and_ir("grouping", case);
    let segment = model["entities"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "Segment")
        .unwrap();
    assert_eq!(segment["expression"]["kind"], "conditional");
    let grouping = json!({"kind":"field_ref","entity":"Facts","name":"Segment"});
    let query = json!({
        "from_datasource": "Facts",
        "select": [
            {"expression": grouping, "alias": ""},
            {"expression": {"kind":"measure_ref","name":"Total"}, "alias": ""}
        ],
        "group_by": [grouping],
        "sort_by": [{"expression": grouping, "direction": "asc"}]
    });
    let columns = json!(["Category", "Amount"]);
    let dataset = json!([
        [{"type":"null"}, {"type":"decimal","value":"2"}],
        [{"type":"string","value":"A"}, {"type":"decimal","value":"3"}],
        [{"type":"null"}, {"type":"decimal","value":"5"}],
        [{"type":"string","value":"B"}, {"type":"decimal","value":"11"}]
    ]);
    let rows = runtime::execute(&model, &query, &columns, &dataset).unwrap();
    let actual: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!([row["Segment"], row["Total"]]))
        .collect();
    assert_eq!(
        Value::Array(actual),
        json!([["Missing", "7"], ["Present", "14"]])
    );
    assert_eq!(fixtures::contents(&root), case["files"]);
}

#[test]
fn malformed_or_unsupported_bodies_never_execute() {
    let scratch = tempfile::tempdir().unwrap();
    let runtime_cases = golden::load("expression_runtime");
    let opaque_query = json!({
        "from_datasource": "Facts",
        "select": [{"expression": {"kind":"field_ref","name":"Segment"}, "alias": ""}]
    });
    let columns = json!(["Category", "Amount", "Segment"]);
    let dataset = json!([
        [{"type":"string","value":"A"}, {"type":"int","value":"1"}, {"type":"string","value":"shadow"}]
    ]);
    for (name, case) in runtime_cases.as_object().unwrap() {
        if name == "grouping" || case.get("error").is_some() {
            continue;
        }
        let root = fixtures::write(scratch.path(), name, &case["files"]);
        let ast = fixtures::read_model(&root).unwrap();
        assert_model(&ast, case);
        let column = ast["root"]["children"][0]["children"][0]["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|child| child["name"] == "Segment")
            .unwrap();
        assert_eq!(column["origin_tag"], "calculated_column", "{name}");
        let model = verify_dax_and_ir(name, case);
        let field = model["entities"][0]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == "Segment")
            .unwrap();
        assert_eq!(field["expression"]["kind"], "opaque", "{name}");
        assert_eq!(
            field["expression"]["value"], column["attributes"]["expression"],
            "{name}"
        );
        let error = runtime::execute(&model, &opaque_query, &columns, &dataset).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{name}: {error:?}");
        assert_eq!(fixtures::contents(&root), case["files"], "{name}");
    }
}

#[test]
fn unterminated_fenced_tmdl_expressions_fail_closed() {
    let scratch = tempfile::tempdir().unwrap();
    let runtime_cases = golden::load("expression_runtime");
    for (name, case) in runtime_cases.as_object().unwrap() {
        let Some(expected_error) = case.get("error").and_then(Value::as_str) else {
            continue;
        };
        let root = fixtures::write(scratch.path(), name, &case["files"]);
        let error = fixtures::read_model(&root).unwrap_err();
        assert!(error.contains(expected_error), "{name}: {error}");
        assert_eq!(fixtures::contents(&root), case["files"], "{name}");
    }
}

#[test]
fn security_role_reader_matches_golden_ast() {
    let scratch = tempfile::tempdir().unwrap();
    let case = golden::load("role");
    let root = fixtures::write(scratch.path(), "role", &case["files"]);
    let ast = fixtures::read_model(&root).unwrap();
    assert_model(&ast, &case);
    let role = &ast["root"]["children"][0]["children"][0];
    assert_eq!(role["origin_tag"], "security_role");
    assert_eq!(role["raw_payload"]["properties"]["modelPermission"], "read");
    assert_eq!(
        role["raw_payload"]["raw_text"],
        "role Readers\n\tmodelPermission: read"
    );
    assert_eq!(role["raw_payload"]["children"][0]["name"], "Facts");
    assert_eq!(
        role["raw_payload"]["children"][0]["expression"],
        "[Category] = \"A\"\n&& [Other] = \"B\""
    );
    assert_eq!(
        role["raw_payload"]["children"][1]["expression"],
        "preserved"
    );
    assert_eq!(fixtures::contents(&root), case["files"]);
}
