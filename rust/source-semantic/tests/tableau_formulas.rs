use dataviz_semantic_authoring::DEFAULT_BUDGET;
use serde_json::{Value, json};

fn parsed(formula: &str) -> Value {
    let request = json!({"protocol": dataviz_tableau_formula::PROTOCOL, "formula": formula});
    let answer = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&request).unwrap());
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["status"], "ok", "{formula}");
    answer["expression"].clone()
}

fn tagged(expression: &Value) -> Value {
    let mut out = expression.clone();
    out["value"] = match &expression["value"] {
        Value::Null => json!(["null", null]),
        Value::Bool(flag) => json!(["boolean", flag]),
        Value::String(text) => json!(["string", text]),
        number => json!(["integer", number.to_string()]),
    };
    let children = expression["children"].as_array().unwrap();
    out["children"] = children.iter().map(tagged).collect();
    out
}

fn compiled(expression: &Value) -> Value {
    let item = |index: usize, kind: &str, name: &str, proof: Value| {
        json!({"index": index, "kind": kind, "name": name, "datatype": "datetime",
            "role": "dimension", "aggregation": "sum", "is_set": false, "security": false,
            "target": "", "members": ["null", null], "raw_set": null, "default": ["null", null],
            "supported": true, "failed": false, "proof": proof})
    };
    let request = json!({"protocol": "dataviz.source_semantic.v1", "name": "Book", "datasources": [
        {"name": "[ds]", "children": [
            item(1, "field", "[Created]", Value::Null),
            item(2, "calculation", "[Calc]", tagged(expression)),
        ]},
    ]});
    let answer = dataviz_source_semantic::execute_bytes(&serde_json::to_vec(&request).unwrap());
    serde_json::from_slice(&answer).unwrap()
}

fn authored(expression: &Value) -> Value {
    let request = json!({
        "protocol": dataviz_semantic_authoring::PROTOCOL,
        "operation": "materialize",
        "model": {"schema_version": "2.0.0", "name": "Book", "metrics": [],
            "entities": [{"name": "ds", "fields": [{"name": "Created", "data_type": "datetime"}]}]},
        "ops": [{"kind": "add", "target": "metric", "name": "Calc",
            "payload": {"name": "Calc", "expression": expression}}],
    });
    let bytes = serde_json::to_vec(&request).unwrap();
    let answer = dataviz_semantic_authoring::handle_request(&bytes, &DEFAULT_BUDGET);
    serde_json::from_slice(&answer).unwrap()
}

#[test]
fn parsed_time_formulas_reach_the_model_and_can_be_edited() {
    for formula in [
        "HOUR([Created])",
        "MINUTE([Created])",
        "SECOND([Created])",
        "DATEPART('minute', [Created])",
        "[Created] > #2024-01-02 03:04:05#",
        "[Created] >= #2024-01-02#",
    ] {
        let expression = parsed(formula);
        let model = compiled(&expression);
        assert_eq!(model["status"], "ok", "{formula}");
        let calculated = &model["model"]["entities"][0]["fields"][1]["expression"];
        assert_eq!(calculated["kind"], expression["kind"], "{formula}");
        let edited = authored(&expression);
        assert_eq!(edited["status"], "ok", "{formula}: {edited}");
    }
}
