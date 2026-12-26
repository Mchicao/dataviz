use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};
use std::collections::HashSet;

const TABLES: &str = "m.SemanticModel/definition/tables/";

fn files(model: Value, datasets: Value, presentation: Value) -> Vec<(String, String)> {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": model,
        "datasets": datasets,
        "presentation": presentation,
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    output["project"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["relative_path"].as_str().unwrap().to_owned(),
                file["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn text(name: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "entity": "T", "data_type": "string"})
}

fn literal(value: Value) -> Value {
    json!({"kind": "literal", "value": value})
}

fn call(name: &str, children: Value) -> Value {
    json!({"kind": "func", "name": name, "children": children})
}

fn binary(op: &str, left: Value, right: Value) -> Value {
    json!({"kind": "binary", "op": op, "children": [left, right]})
}

fn part(start: Value, length: Value) -> Value {
    call("substring", json!([text("s"), start, length]))
}

fn tail(length: i64) -> Value {
    let size = call("length", json!([text("s")]));
    part(
        binary("sub", size, literal(json!(length))),
        literal(json!(length)),
    )
}

fn assert_columns(cases: &[(&str, Value, &str)]) {
    let mut fields = vec![
        json!({"name": "s", "data_type": "string"}),
        json!({"name": "p", "data_type": "string"}),
    ];
    for (name, source, _) in cases {
        fields.push(json!({"name": name, "data_type": "string", "expression": source}));
    }
    let written = files(
        json!({
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": fields}],
        }),
        json!({"T": {"name": "T", "columns": ["s", "p"], "rows": [["abcdef", "a*"]]}}),
        Value::Null,
    );
    let path = format!("{TABLES}T.tmdl");
    let (_, table) = written.iter().find(|(name, _)| *name == path).unwrap();
    for (name, _, expected) in cases {
        let declaration = format!("\tcolumn '{name}' = {expected}");
        assert!(
            table.lines().any(|line| line == declaration),
            "missing {declaration:?} in\n{table}"
        );
    }
}

#[test]
fn table_tmdl_reads_text_from_one_based_positions() {
    let number = |value: i64| literal(json!(value));
    assert_columns(&[
        ("Mid", part(number(1), number(4)), "MID('T'[s], 2, 4)"),
        (
            "MidRest",
            part(number(2), number(1 << 30)),
            "MID('T'[s], 3, 1073741824)",
        ),
        ("Left", part(number(0), number(3)), "MID('T'[s], 1, 3)"),
        (
            "StartsWith",
            binary("eq", part(number(0), number(2)), literal(json!("ab"))),
            "(MID('T'[s], 1, 2) = \"ab\")",
        ),
        ("Right", tail(3), "RIGHT('T'[s], 3)"),
        ("RightPastTheText", tail(40), "RIGHT('T'[s], 40)"),
        (
            "EndsWith",
            binary("eq", tail(2), literal(json!("ef"))),
            "(RIGHT('T'[s], 2) = \"ef\")",
        ),
        (
            "Computed",
            part(call("length", json!([text("p")])), number(2)),
            "MID('T'[s], MAX(LEN('T'[p]), 0) + 1, MAX(2 + MIN(LEN('T'[p]), 0), 0))",
        ),
    ]);
}

#[test]
fn table_tmdl_searches_text_literally_and_by_case() {
    let search = |pattern: Value| call("contains", json!([text("s"), pattern]));
    assert_columns(&[
        (
            "Case",
            search(literal(json!("Bos"))),
            "CONTAINSSTRINGEXACT('T'[s], \"Bos\")",
        ),
        (
            "Star",
            search(literal(json!("*"))),
            "CONTAINSSTRINGEXACT('T'[s], \"*\")",
        ),
        (
            "Question",
            search(literal(json!("a?~"))),
            "CONTAINSSTRINGEXACT('T'[s], \"a?~\")",
        ),
        (
            "Empty",
            search(literal(json!(""))),
            "IF(ISBLANK('T'[s]) || ISBLANK(\"\"), FALSE(), LEN(\"\") = 0 || CONTAINSSTRINGEXACT('T'[s], \"\"))",
        ),
        (
            "Missing",
            search(literal(Value::Null)),
            "IF(ISBLANK('T'[s]) || ISBLANK(BLANK()), FALSE(), LEN(BLANK()) = 0 || CONTAINSSTRINGEXACT('T'[s], BLANK()))",
        ),
        (
            "Column",
            search(text("p")),
            "IF(ISBLANK('T'[s]) || ISBLANK('T'[p]), FALSE(), LEN('T'[p]) = 0 || CONTAINSSTRINGEXACT('T'[s], 'T'[p]))",
        ),
    ]);
}

#[test]
fn tables_with_colliding_file_names_keep_their_own_files() {
    let expected = [
        ("Orders (1)", "Orders_1"),
        ("orders 1", "orders_1_3"),
        ("Orders-1", "Orders_1_4"),
        ("ORDERS_1_2", "ORDERS_1_2"),
        ("\u{e9}\u{e9}", "bi_bridge_project"),
        ("\u{65e5}\u{672c}", "bi_bridge_project_2"),
        ("Plain", "Plain"),
    ];
    let mut entities = Vec::new();
    let mut datasets = serde_json::Map::new();
    for (name, _) in expected {
        entities.push(json!({"name": name, "fields": [{"name": "n", "data_type": "integer"}]}));
        datasets.insert(
            name.to_owned(),
            json!({"name": name, "columns": ["n"], "rows": [[1]]}),
        );
    }
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m", "entities": entities}),
        Value::Object(datasets),
        Value::Null,
    );
    let tables: Vec<(String, String)> = written
        .iter()
        .filter_map(|(path, content)| {
            let stem = path.strip_prefix(TABLES)?.strip_suffix(".tmdl")?;
            Some((content.lines().next()?.to_owned(), stem.to_owned()))
        })
        .collect();
    let wanted: Vec<(String, String)> = expected
        .iter()
        .map(|(name, stem)| (format!("table '{name}'"), (*stem).to_owned()))
        .collect();
    assert_eq!(tables, wanted);
    let folded: HashSet<String> = written
        .iter()
        .map(|(path, _)| path.to_lowercase())
        .collect();
    assert_eq!(folded.len(), written.len());
}

#[test]
fn a_table_declared_twice_is_still_refused() {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [
                {"name": "_Parameter_P", "fields": [{"name": "n", "data_type": "integer"}]}
            ],
            "parameters": [{"name": "P", "data_type": "string", "default_value": "x"}],
        },
        "datasets": {
            "_Parameter_P": {"name": "_Parameter_P", "columns": ["n"], "rows": [[1]]}
        },
    });
    let refused = process_request(&serde_json::to_vec(&request).unwrap()).unwrap_err();
    assert!(
        refused.message.contains("rutas PBIPFile duplicadas"),
        "{}",
        refused.message
    );
}

#[test]
fn visuals_that_cannot_be_exported_explain_themselves() {
    let missing = "This visual was not exported because the model has none of its fields. Add it again in Power BI.";
    let unknown = "This visual was not exported because its type cannot be converted to Power BI. Add it again in Power BI.";
    for (intent, title, expected) in [
        ("bar", "", format!("Untitled visual\n{missing}")),
        ("bar", "Sales", format!("Sales\n{missing}")),
        ("hologram", "", format!("Untitled visual\n{unknown}")),
        ("hologram", "Sales", format!("Sales\n{unknown}")),
    ] {
        let written = files(
            json!({
                "schema_version": "2.0.0",
                "name": "m",
                "entities": [{"name": "T", "fields": [{"name": "n", "data_type": "integer"}]}],
            }),
            json!({"T": {"name": "T", "columns": ["n"], "rows": [[1]]}}),
            json!({
                "schema_version": "1.0.0",
                "pages": [{
                    "page_id": "p",
                    "name": "Page",
                    "visuals": [{"visual_id": "v", "intent": intent, "title": title}],
                }],
            }),
        );
        let shown: Vec<Value> = written
            .iter()
            .filter(|(path, _)| path.ends_with("/visual.json"))
            .map(|(_, content)| serde_json::from_str(content).unwrap())
            .collect();
        assert_eq!(shown.len(), 1);
        let body = &shown[0]["visual"];
        assert_eq!(body["visualType"], "textbox");
        let paragraphs = &body["objects"]["general"][0]["properties"]["paragraphs"];
        assert_eq!(paragraphs[0]["textRuns"][0]["value"], json!(expected));
    }
}
