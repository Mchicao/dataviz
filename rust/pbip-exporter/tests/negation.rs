use pbip_exporter::dax::expression_to_dax;
use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};

fn negated(child: &Value) -> Value {
    json!({"kind": "unary", "op": "neg", "data_type": "decimal", "children": [child]})
}

fn added(left: &Value, right: &Value) -> Value {
    json!({"kind": "binary", "op": "add", "data_type": "decimal", "children": [left, right]})
}

fn cases() -> Vec<(&'static str, Value, &'static str)> {
    let number = json!({"kind": "field_ref", "name": "n", "entity": "T", "data_type": "decimal"});
    let total = json!({"kind": "agg", "name": "sum", "children": [number]});
    let one = json!({"kind": "literal", "value": 1, "data_type": "integer"});
    let below = json!({"kind": "literal", "value": -2, "data_type": "integer"});
    let twice = negated(&negated(&number));
    let summed = json!({"kind": "agg", "name": "sum", "children": [twice]});
    vec![
        ("Plain", negated(&number), "-'T'[n]"),
        (
            "Grouped",
            negated(&added(&number, &one)),
            "-IF(ISBLANK('T'[n]), BLANK(), 'T'[n] + 1)",
        ),
        ("Nested", twice.clone(), "-(-'T'[n])"),
        ("Triple", negated(&twice), "-(-(-'T'[n]))"),
        ("Literal", negated(&below), "-(-2)"),
        (
            "Trailing",
            added(&twice, &one),
            "(VAR __left0 = -(-'T'[n]) RETURN IF(ISBLANK(__left0), BLANK(), __left0 + 1))",
        ),
        (
            "TrailingLiteral",
            added(&negated(&below), &number),
            "IF(ISBLANK('T'[n]), BLANK(), -(-2) + 'T'[n])",
        ),
        (
            "SummedTotal",
            added(&summed, &one),
            "(VAR __left0 = SUMX('T', -(-'T'[n])) RETURN IF(ISBLANK(__left0), BLANK(), __left0 + 1))",
        ),
        ("PlainTotal", negated(&total), "-SUM('T'[n])"),
        (
            "NestedTotal",
            added(&negated(&negated(&total)), &one),
            "(VAR __left0 = -(-SUM('T'[n])) RETURN IF(ISBLANK(__left0), BLANK(), __left0 + 1))",
        ),
    ]
}

#[test]
fn nested_negation_never_opens_a_dax_comment() {
    for (name, source, expected) in cases() {
        let expression = serde_json::from_value(source).unwrap();
        let (dax, notes) = expression_to_dax(&expression, "T").unwrap();
        assert_eq!(dax, expected, "{name}");
        assert!(notes.is_empty(), "{name}: {notes:?}");
    }
}

#[test]
fn table_tmdl_keeps_nested_negation_and_what_follows_it() {
    let mut fields = vec![json!({"name": "n", "data_type": "decimal"})];
    let mut metrics = Vec::new();
    for (name, source, _) in cases() {
        if name.ends_with("Total") {
            metrics.push(json!({"name": name, "entity": "T", "expression": source}));
        } else {
            fields.push(json!({"name": name, "data_type": "decimal", "expression": source}));
        }
    }
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": fields}],
            "metrics": metrics,
        },
        "datasets": {"T": {"name": "T", "columns": ["n"], "rows": [[3]]}},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let tables: Vec<&str> = output["project"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|file| {
            file["relative_path"]
                .as_str()
                .unwrap()
                .ends_with("/definition/tables/T.tmdl")
        })
        .map(|file| file["content"].as_str().unwrap())
        .collect();
    assert_eq!(tables.len(), 1);
    let lines: Vec<&str> = tables[0].lines().collect();
    for (name, _, expected) in cases() {
        let kind = if name.ends_with("Total") {
            "measure"
        } else {
            "column"
        };
        let declaration = format!("\t{kind} '{name}' = {expected}");
        let block = [
            format!("\t{kind} '{name}' = ```"),
            format!("\t\t{expected}"),
        ];
        assert!(
            lines.contains(&declaration.as_str()) || lines.windows(2).any(|pair| pair == block),
            "missing {declaration:?} in\n{}",
            tables[0]
        );
    }
    assert!(
        !lines
            .iter()
            .any(|line| line.contains(" = ") && line.contains("--"))
    );
}
