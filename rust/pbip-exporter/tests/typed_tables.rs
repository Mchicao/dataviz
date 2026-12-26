use pbip_exporter::model::{Dataset, PROTOCOL};
use pbip_exporter::{build_project, process_bytes};
use serde_json::{Value, json};
use std::collections::HashMap;

fn request() -> Value {
    json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "origin": "tableau",
        "display_name": "Typed",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{
                "name": "T",
                "fields": [
                    {"name": "n", "data_type": "decimal"},
                    {"name": "s", "data_type": "string"}
                ]
            }]
        }
    })
}

fn rows() -> Vec<Vec<Value>> {
    let numbers = [
        0.0,
        -0.0,
        0.1,
        1.0,
        1e15,
        1e16,
        1.5e16,
        1e17,
        1e21,
        1.234e300,
        1e-5,
        1e-7,
        5e-324,
        f64::MAX,
    ];
    numbers
        .iter()
        .map(|&n| vec![json!(n), json!("\u{e1} \"x\"\n")])
        .chain([
            vec![json!(i64::MIN), Value::Null],
            vec![json!(u64::MAX), Value::Null],
        ])
        .collect()
}

#[test]
fn typed_tables_export_like_the_json_protocol() {
    let mut whole = request();
    whole["datasets"] = json!({"T": {"name": "T", "columns": ["n", "s"], "rows": rows()}});
    let answer: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&whole).unwrap())).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let dataset = Dataset {
        name: "T".to_owned(),
        columns: vec!["n".to_owned(), "s".to_owned()],
        rows: rows(),
    };
    let files = build_project(
        &serde_json::to_vec(&request()).unwrap(),
        HashMap::from([("T".to_owned(), dataset)]),
    )
    .unwrap();
    assert_eq!(json!(files), answer["project"]["files"]);
}

#[test]
fn typed_tables_are_validated_like_the_json_protocol() {
    let mut whole = request();
    whole["datasets"] = json!({"T": {"name": "T", "columns": ["n", "s"], "rows": [[1]]}});
    let answer: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&whole).unwrap())).unwrap();
    let dataset = Dataset {
        name: "T".to_owned(),
        columns: vec!["n".to_owned(), "s".to_owned()],
        rows: vec![vec![json!(1)]],
    };
    let refused = build_project(
        &serde_json::to_vec(&request()).unwrap(),
        HashMap::from([("T".to_owned(), dataset)]),
    )
    .unwrap_err();
    assert_eq!(answer["status"], "error");
    assert_eq!(refused, answer);
}
