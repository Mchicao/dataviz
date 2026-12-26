use dataviz_data_prep::{error::PrepError, request::Request, transform};
use serde_json::{Value, json};

fn run(request: Value) -> Result<Vec<u8>, PrepError> {
    let bytes = serde_json::to_vec(&request).unwrap();
    transform(&serde_json::from_slice(&bytes).unwrap())
}

fn ok(request: Value) -> Value {
    let output: Value = serde_json::from_slice(&run(request).unwrap()).unwrap();
    assert!(output.get("error").is_none(), "unexpected error: {output}");
    output
}

fn fails(request: Value) -> (String, Option<usize>, &'static str) {
    let err = run(request).unwrap_err();
    (err.code.to_owned(), err.step_index, err.message)
}

fn values(output: &Value, column: &str) -> Vec<Value> {
    output["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[column].clone())
        .collect()
}

fn names(output: &Value) -> Vec<String> {
    output["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["name"].as_str().unwrap().to_owned())
        .collect()
}

fn field<'a>(output: &'a Value, name: &str) -> &'a Value {
    output["schema"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == name)
        .unwrap()
}

const SALES: &str = "id,zip,amount,flag,day,note\n1,00123,10.50,true,2024-01-02,alpha\n2,04000,3,FALSE,2024-02-29,\n3,00123,-7.25,true,2023-12-31,gamma\n";

#[test]
fn starts_as_nullable_strings_with_separate_suggestions() {
    let output = ok(json!({"csv_text": SALES, "steps": []}));
    assert_eq!(
        names(&output),
        ["id", "zip", "amount", "flag", "day", "note"]
    );
    for field in output["schema"].as_array().unwrap() {
        assert_eq!(field["physical_type"], "string");
        assert_eq!(field["nullable"], true);
        assert!(field.get("precision").is_none());
    }
    assert_eq!(
        field(&output, "id")["suggested_type"],
        json!({"physical_type": "int64"})
    );
    assert_eq!(
        field(&output, "zip")["suggested_type"],
        json!({"physical_type": "string"})
    );
    assert_eq!(
        field(&output, "amount")["suggested_type"],
        json!({"physical_type": "decimal", "precision": 4, "scale": 2})
    );
    assert_eq!(
        field(&output, "flag")["suggested_type"],
        json!({"physical_type": "boolean"})
    );
    assert_eq!(
        field(&output, "day")["suggested_type"],
        json!({"physical_type": "date"})
    );
    assert_eq!(
        values(&output, "zip"),
        [json!("00123"), json!("04000"), json!("00123")]
    );
    assert_eq!(values(&output, "amount")[0], json!("10.50"));
    assert_eq!(values(&output, "note")[1], Value::Null);
    assert_eq!(output["row_count"], 3);
    assert_eq!(output["next_offset"], Value::Null);
    assert!(output.get("csv_text").is_none());
}

#[test]
fn samples_are_bounded_and_paginated() {
    let mut csv = String::from("n\n");
    for index in 0..25 {
        csv.push_str(&format!("{index}\n"));
    }
    let first = ok(json!({"csv_text": csv, "steps": []}));
    assert_eq!(first["rows"].as_array().unwrap().len(), 10);
    assert_eq!(first["next_offset"], 10);
    let last = ok(json!({"csv_text": csv, "steps": [], "limit": 10, "offset": 20}));
    assert_eq!(
        values(&last, "n"),
        (20..25).map(|n| json!(n.to_string())).collect::<Vec<_>>()
    );
    assert_eq!(last["next_offset"], Value::Null);
    let beyond = ok(json!({"csv_text": csv, "steps": [], "offset": 500}));
    assert!(beyond["rows"].as_array().unwrap().is_empty());
    assert_eq!(beyond["row_count"], 25);
    for limit in [0, 101] {
        let (code, step, _) = fails(json!({"csv_text": csv, "steps": [], "limit": limit}));
        assert_eq!(code, "invalid_request");
        assert_eq!(step, None);
    }
}

#[test]
fn include_csv_returns_full_transformed_text() {
    let output = ok(json!({
        "csv_text": "a,b\n1,\"x,y\"\n2,\n",
        "steps": [{"op": "rename", "column": "b", "to": "label"}],
        "include_csv": true,
        "limit": 1
    }));
    assert_eq!(output["csv_text"], "a,label\n1,\"x,y\"\n2,\n");
    assert_eq!(output["rows"].as_array().unwrap().len(), 1);
}

#[test]
fn row_objects_follow_schema_order() {
    let request = json!({"csv_text": "z,a,m\n1,2,3\n", "steps": []});
    let bytes = run(request).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(
        text.contains(r#""rows":[{"z":"1","a":"2","m":"3"}]"#),
        "{text}"
    );
}

#[test]
fn rename_remove_and_select_reshape_columns() {
    let output = ok(json!({"csv_text": SALES, "steps": [
        {"op": "rename", "column": "zip", "to": "postal"},
        {"op": "remove", "columns": ["note", "flag"]},
        {"op": "select", "columns": ["postal", "id"]}
    ]}));
    assert_eq!(names(&output), ["postal", "id"]);
    assert_eq!(values(&output, "postal")[0], "00123");
    let (code, step, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "trim", "column": "id"},
        {"op": "rename", "column": "id", "to": "zip"}
    ]}));
    assert_eq!((code.as_str(), step), ("duplicate_column", Some(1)));
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "remove", "columns": ["id", "zip", "amount", "flag", "day", "note"]}
    ]}));
    assert_eq!(code, "invalid_step");
}

#[test]
fn typed_filters_compare_by_value() {
    let output = ok(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 10, "scale": 2},
        {"op": "filter", "column": "amount", "operator": "gt", "value": "3"}
    ]}));
    assert_eq!(values(&output, "amount"), [json!("10.50")]);
    assert_eq!(field(&output, "amount")["precision"], 10);
    assert_eq!(field(&output, "amount")["scale"], 2);
    let output = ok(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 10, "scale": 2},
        {"op": "filter", "column": "amount", "operator": "lte", "value": "3.000"}
    ]}));
    assert_eq!(values(&output, "amount"), [json!("3.00"), json!("-7.25")]);
    let output = ok(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "id", "physical_type": "int64"},
        {"op": "filter", "column": "id", "operator": "gte", "value": "2"},
        {"op": "filter", "column": "day", "operator": "lt", "value": "2024-01-01"}
    ]}));
    assert_eq!(values(&output, "id"), [json!("3")]);
    let nulls = ok(json!({"csv_text": SALES, "steps": [
        {"op": "filter", "column": "note", "operator": "is_null"}
    ]}));
    assert_eq!(values(&nulls, "id"), [json!("2")]);
    let contains = ok(json!({"csv_text": SALES, "steps": [
        {"op": "filter", "column": "note", "operator": "contains", "value": "mm"}
    ]}));
    assert_eq!(values(&contains, "id"), [json!("3")]);
    let not_equal = ok(json!({"csv_text": SALES, "steps": [
        {"op": "filter", "column": "zip", "operator": "ne", "value": "00123"}
    ]}));
    assert_eq!(values(&not_equal, "zip"), [json!("04000")]);
    let (code, step, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "id", "physical_type": "int64"},
        {"op": "filter", "column": "id", "operator": "eq", "value": "one"}
    ]}));
    assert_eq!((code.as_str(), step), ("invalid_filter_value", Some(1)));
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "filter", "column": "note", "operator": "is_null", "value": "x"}
    ]}));
    assert_eq!(code, "invalid_step");
}

#[test]
fn change_type_canonicalizes_and_reports_failures_without_data() {
    let output = ok(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "flag", "physical_type": "boolean", "nullable": false},
        {"op": "change_type", "column": "day", "physical_type": "date"},
        {"op": "change_type", "column": "zip", "physical_type": "int64"}
    ]}));
    assert_eq!(
        values(&output, "flag"),
        [json!("true"), json!("false"), json!("true")]
    );
    assert_eq!(
        values(&output, "zip"),
        [json!("123"), json!("4000"), json!("123")]
    );
    assert_eq!(field(&output, "flag")["nullable"], false);
    assert_eq!(
        field(&output, "flag")["suggested_type"],
        json!({"physical_type": "boolean"})
    );
    let (code, step, message) = fails(json!({"csv_text": "secret_col\nsecret_value\n", "steps": [
        {"op": "trim", "column": "secret_col"},
        {"op": "change_type", "column": "secret_col", "physical_type": "int64"}
    ]}));
    assert_eq!((code.as_str(), step), ("conversion_failed", Some(1)));
    assert!(!message.contains("secret"));
    let (code, step, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "note", "physical_type": "string", "nullable": false}
    ]}));
    assert_eq!((code.as_str(), step), ("null_violation", Some(0)));
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 3, "scale": 2}
    ]}));
    assert_eq!(code, "conversion_failed");
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 10, "scale": 1}
    ]}));
    assert_eq!(code, "conversion_failed");
    for bad in [
        json!({"op": "change_type", "column": "amount", "physical_type": "decimal", "scale": 2}),
        json!({"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 39, "scale": 2}),
        json!({"op": "change_type", "column": "amount", "physical_type": "int64", "scale": 2}),
    ] {
        let (code, step, _) = fails(json!({"csv_text": SALES, "steps": [bad]}));
        assert_eq!((code.as_str(), step), ("invalid_step", Some(0)));
    }
}

#[test]
fn a_decimal_without_precision_fits_every_value_of_its_column() {
    let output = ok(
        json!({"csv_text": "id,amount\n1,1250.5\n2,-3.125\n3,\n", "steps": [
            {"op": "change_type", "column": "amount", "physical_type": "decimal"}
        ]}),
    );
    assert_eq!(
        values(&output, "amount"),
        [json!("1250.500"), json!("-3.125"), Value::Null]
    );
    let field = output["schema"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "amount")
        .unwrap();
    assert_eq!(
        (&field["precision"], &field["scale"]),
        (&json!(7), &json!(3))
    );
    let (code, step, _) = fails(json!({"csv_text": "amount\nten\n", "steps": [
        {"op": "change_type", "column": "amount", "physical_type": "decimal"}
    ]}));
    assert_eq!((code.as_str(), step), ("conversion_failed", Some(0)));
}

#[test]
fn text_steps_replace_trim_split_and_combine() {
    let csv = "name,full\n  Ann  ,Lee|Smith|Jr\nBob,Ray\n   ,\n";
    let output = ok(json!({"csv_text": csv, "steps": [
        {"op": "trim", "column": "name"},
        {"op": "replace", "column": "name", "from": "Ann", "to": "Anna"},
        {"op": "split", "column": "full", "delimiter": "|", "into": ["last", "rest"]},
        {"op": "combine", "columns": ["rest", "name"], "delimiter": " ", "to": "label"}
    ]}));
    assert_eq!(names(&output), ["label", "last"]);
    assert_eq!(
        values(&output, "last"),
        [json!("Lee"), json!("Ray"), Value::Null]
    );
    assert_eq!(
        values(&output, "label"),
        [json!("Smith|Jr Anna"), json!("Bob"), Value::Null]
    );
    let (code, _, _) = fails(json!({"csv_text": csv, "steps": [
        {"op": "split", "column": "full", "delimiter": "|", "into": ["name", "x"]}
    ]}));
    assert_eq!(code, "duplicate_column");
    let (code, _, _) = fails(json!({"csv_text": csv, "steps": [
        {"op": "replace", "column": "name", "from": "", "to": "x"}
    ]}));
    assert_eq!(code, "invalid_step");
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "change_type", "column": "id", "physical_type": "int64"},
        {"op": "trim", "column": "id"}
    ]}));
    assert_eq!(code, "type_mismatch");
}

#[test]
fn skip_and_deduplicate_remove_rows() {
    let csv = "a,b\nx,1\nx,1\ny,1\nx,2\n";
    let output = ok(json!({"csv_text": csv, "steps": [{"op": "deduplicate", "columns": []}]}));
    assert_eq!(output["row_count"], 3);
    let output = ok(json!({"csv_text": csv, "steps": [
        {"op": "deduplicate", "columns": ["a"]},
        {"op": "skip", "count": 1}
    ]}));
    assert_eq!(values(&output, "a"), [json!("y")]);
    let output = ok(json!({"csv_text": csv, "steps": [{"op": "skip", "count": 99}]}));
    assert_eq!(output["row_count"], 0);
}

#[test]
fn append_unions_by_name_and_converts_to_existing_types() {
    let output = ok(json!({
        "csv_text": "id,amount\n1,2.5\n",
        "tables": {"more": "amount,extra\n3,x\n"},
        "steps": [
            {"op": "change_type", "column": "amount", "physical_type": "decimal", "precision": 8, "scale": 2},
            {"op": "append", "table": "more"}
        ]
    }));
    assert_eq!(names(&output), ["id", "amount", "extra"]);
    assert_eq!(values(&output, "amount"), [json!("2.50"), json!("3.00")]);
    assert_eq!(values(&output, "id"), [json!("1"), Value::Null]);
    assert_eq!(values(&output, "extra"), [Value::Null, json!("x")]);
    let (code, step, _) = fails(json!({
        "csv_text": "id\n1\n",
        "tables": {"more": "id\nabc\n"},
        "steps": [
            {"op": "change_type", "column": "id", "physical_type": "int64"},
            {"op": "append", "table": "more"}
        ]
    }));
    assert_eq!((code.as_str(), step), ("conversion_failed", Some(1)));
    let (code, step, _) =
        fails(json!({"csv_text": "id\n1\n", "steps": [{"op": "append", "table": "missing"}]}));
    assert_eq!((code.as_str(), step), ("unknown_table", Some(0)));
}

#[test]
fn join_matches_typed_keys_and_prefixes_collisions() {
    let request = |how: &str| {
        json!({
            "csv_text": "id,name\n1,left one\n2,left two\n3,left three\n",
            "tables": {"dim": "key,name,region\n001,dim one,north\n2,dim two,south\n2,dim two b,east\n"},
            "steps": [
                {"op": "change_type", "column": "id", "physical_type": "int64"},
                {"op": "join", "table": "dim", "left_on": "id", "right_on": "key", "how": how}
            ]
        })
    };
    let inner = ok(request("inner"));
    assert_eq!(names(&inner), ["id", "name", "dim.name", "region"]);
    assert_eq!(values(&inner, "id"), [json!("1"), json!("2"), json!("2")]);
    assert_eq!(
        values(&inner, "region"),
        [json!("north"), json!("south"), json!("east")]
    );
    let left = ok(request("left"));
    assert_eq!(left["row_count"], 4);
    assert_eq!(values(&left, "dim.name")[3], Value::Null);
    let string_keys = ok(json!({
        "csv_text": "id\n1\n",
        "tables": {"dim": "key,v\n001,a\n1,b\n"},
        "steps": [{"op": "join", "table": "dim", "left_on": "id", "right_on": "key", "how": "inner"}]
    }));
    assert_eq!(values(&string_keys, "v"), [json!("b")]);
}

#[test]
fn join_explosion_is_rejected_before_materializing() {
    let mut left = String::from("k\n");
    let mut right = String::from("k,v\n");
    for index in 0..400 {
        left.push_str("same\n");
        right.push_str(&format!("same,{index}\n"));
    }
    let (code, step, _) = fails(json!({
        "csv_text": left,
        "tables": {"r": right},
        "steps": [{"op": "join", "table": "r", "left_on": "k", "right_on": "k", "how": "inner"}]
    }));
    assert_eq!((code.as_str(), step), ("row_limit_exceeded", Some(0)));
}

#[test]
fn unpivot_and_pivot_round_trip() {
    let csv = "region,q1,q2\nnorth,10,20\nsouth,,5\n";
    let long = ok(json!({"csv_text": csv, "steps": [
        {"op": "unpivot", "columns": ["q1", "q2"], "attribute": "quarter", "value": "sales"}
    ]}));
    assert_eq!(names(&long), ["region", "quarter", "sales"]);
    assert_eq!(
        values(&long, "quarter"),
        [json!("q1"), json!("q2"), json!("q2")]
    );
    assert_eq!(
        values(&long, "sales"),
        [json!("10"), json!("20"), json!("5")]
    );
    let wide = ok(json!({"csv_text": csv, "steps": [
        {"op": "unpivot", "columns": ["q1", "q2"], "attribute": "quarter", "value": "sales"},
        {"op": "pivot", "column": "quarter", "values_from": "sales"}
    ]}));
    assert_eq!(names(&wide), ["region", "q1", "q2"]);
    assert_eq!(values(&wide, "q1"), [json!("10"), Value::Null]);
    assert_eq!(values(&wide, "q2"), [json!("20"), json!("5")]);
    let (code, step, _) = fails(json!({"csv_text": "k,a,v\nx,p,1\nx,p,2\n", "steps": [
        {"op": "pivot", "column": "a", "values_from": "v"}
    ]}));
    assert_eq!((code.as_str(), step), ("pivot_conflict", Some(0)));
    let (code, _, _) = fails(json!({"csv_text": "k,a,v\nx,k,1\n", "steps": [
        {"op": "pivot", "column": "a", "values_from": "v"}
    ]}));
    assert_eq!(code, "duplicate_column");
}

#[test]
fn calculate_uses_exact_integer_and_decimal_arithmetic() {
    let csv = "a,b,x,y\n7,2,1.10,0.20\n-3,0,2.5,0\n,4,,1\n";
    let output = ok(json!({"csv_text": csv, "steps": [
        {"op": "change_type", "column": "a", "physical_type": "int64"},
        {"op": "change_type", "column": "b", "physical_type": "int64"},
        {"op": "change_type", "column": "x", "physical_type": "decimal", "precision": 10, "scale": 2},
        {"op": "change_type", "column": "y", "physical_type": "decimal", "precision": 10, "scale": 2},
        {"op": "calculate", "left": "a", "right": "b", "operator": "multiply", "to": "ab"},
        {"op": "calculate", "left": "a", "right": "b", "operator": "divide", "to": "ratio"},
        {"op": "calculate", "left": "x", "right": "y", "operator": "add", "to": "sum"},
        {"op": "calculate", "left": "x", "right": "y", "operator": "subtract", "to": "diff"},
        {"op": "calculate", "left": "x", "right": "y", "operator": "multiply", "to": "product"},
        {"op": "calculate", "left": "x", "right": "a", "operator": "divide", "to": "share"}
    ]}));
    assert_eq!(
        values(&output, "ab"),
        [json!("14"), json!("0"), Value::Null]
    );
    assert_eq!(field(&output, "ab")["physical_type"], "int64");
    assert_eq!(
        values(&output, "ratio"),
        [json!("3.500000"), Value::Null, Value::Null]
    );
    assert_eq!(field(&output, "ratio")["scale"], 6);
    assert_eq!(
        values(&output, "sum"),
        [json!("1.30"), json!("2.50"), Value::Null]
    );
    assert_eq!(
        values(&output, "diff"),
        [json!("0.90"), json!("2.50"), Value::Null]
    );
    assert_eq!(
        values(&output, "product"),
        [json!("0.2200"), json!("0.0000"), Value::Null]
    );
    assert_eq!(
        values(&output, "share"),
        [json!("0.157143"), json!("-0.833333"), Value::Null]
    );
    let (code, step, _) = fails(
        json!({"csv_text": "a,b\n9223372036854775807,1\n", "steps": [
            {"op": "change_type", "column": "a", "physical_type": "int64"},
            {"op": "change_type", "column": "b", "physical_type": "int64"},
            {"op": "calculate", "left": "a", "right": "b", "operator": "add", "to": "c"}
        ]}),
    );
    assert_eq!((code.as_str(), step), ("arithmetic_overflow", Some(2)));
    let (code, _, _) = fails(json!({"csv_text": csv, "steps": [
        {"op": "calculate", "left": "a", "right": "b", "operator": "add", "to": "c"}
    ]}));
    assert_eq!(code, "type_mismatch");
}

#[test]
fn sort_orders_typed_values_with_nulls_last() {
    let csv = "n,label\n10,b\n9,\n,a\n-2,c\n";
    let text = ok(json!({"csv_text": csv, "steps": [{"op": "sort", "column": "n"}]}));
    assert_eq!(
        values(&text, "n"),
        [json!("-2"), json!("10"), json!("9"), Value::Null]
    );
    let numeric = ok(json!({"csv_text": csv, "steps": [
        {"op": "change_type", "column": "n", "physical_type": "int64"},
        {"op": "sort", "column": "n", "descending": true}
    ]}));
    assert_eq!(
        values(&numeric, "n"),
        [json!("10"), json!("9"), json!("-2"), Value::Null]
    );
    let labels = ok(json!({"csv_text": csv, "steps": [{"op": "sort", "column": "label"}]}));
    assert_eq!(
        values(&labels, "label"),
        [json!("a"), json!("b"), json!("c"), Value::Null]
    );
}

#[test]
fn request_contract_is_strict() {
    let rejection = |input: &[u8]| {
        let error = serde_json::from_slice::<Request>(input).unwrap_err();
        if error.is_data() {
            "invalid_request"
        } else {
            "invalid_json"
        }
    };
    assert_eq!(rejection(b"{not json"), "invalid_json");
    let duplicate = br#"{"csv_text":"a\n1\n","steps":[],"tables":{"t":"a\n","t":"b\n"}}"#;
    assert_eq!(rejection(duplicate), "invalid_request");
    let tables: Value = (0..17)
        .map(|i| (format!("t{i}"), json!("a\n1\n")))
        .collect();
    for request in [
        json!({"csv_text": SALES, "steps": [], "extra": 1}),
        json!({"csv_text": SALES, "steps": [{"op": "trim", "column": "id", "x": 1}]}),
        json!({"csv_text": SALES, "steps": [{"op": "eval", "code": "1"}]}),
        json!({"csv_text": SALES}),
        json!({"csv_text": SALES, "steps": [{"op": "skip", "count": -1}]}),
        json!({"csv_text": SALES, "steps": [], "tables": tables}),
    ] {
        assert_eq!(
            rejection(&serde_json::to_vec(&request).unwrap()),
            "invalid_request"
        );
    }
    let steps: Vec<Value> = (0..65).map(|_| json!({"op": "skip", "count": 0})).collect();
    let (code, _, _) = fails(json!({"csv_text": SALES, "steps": steps}));
    assert_eq!(code, "step_limit_exceeded");
    let (code, step, message) = fails(json!({"csv_text": SALES, "steps": [
        {"op": "rename", "column": "private_name", "to": "x"}
    ]}));
    assert_eq!((code.as_str(), step), ("unknown_column", Some(0)));
    assert!(!message.contains("private_name"));
}

#[test]
fn csv_shape_is_validated() {
    let (code, _, _) = fails(json!({"csv_text": "a,b\n1\n", "steps": []}));
    assert_eq!(code, "invalid_csv");
    let (code, _, _) = fails(json!({"csv_text": "", "steps": []}));
    assert_eq!(code, "invalid_csv");
    let (code, _, _) = fails(json!({"csv_text": "a,a\n1,2\n", "steps": []}));
    assert_eq!(code, "duplicate_column");
    let (code, _, _) = fails(json!({"csv_text": "a, \n1,2\n", "steps": []}));
    assert_eq!(code, "invalid_column_name");
    let output = ok(json!({"csv_text": "\u{feff}a\n1\n", "steps": []}));
    assert_eq!(names(&output), ["a"]);
}

#[test]
fn budgets_bound_sources_rows_columns_and_memory() {
    let header: Vec<String> = (0..129).map(|index| format!("c{index}")).collect();
    let (code, _, _) = fails(json!({"csv_text": format!("{}\n", header.join(",")), "steps": []}));
    assert_eq!(code, "column_limit_exceeded");
    let rows = format!("n\n{}", "1\n".repeat(100_001));
    let (code, _, _) = fails(json!({"csv_text": rows, "steps": []}));
    assert_eq!(code, "row_limit_exceeded");
    let big = "a\n".to_owned() + &"x".repeat(8 * 1024 * 1024);
    let (code, _, _) = fails(json!({"csv_text": big, "steps": []}));
    assert_eq!(code, "source_too_large");
    let half = "x".repeat(4 * 1024 * 1024 + 1);
    let (code, _, _) = fails(
        json!({"csv_text": "a\n1\n", "tables": {"one": half.clone(), "two": half}, "steps": []}),
    );
    assert_eq!(code, "source_too_large");
    let header: Vec<String> = (0..128).map(|index| format!("c{index}")).collect();
    let row = ",".repeat(127) + "\n";
    let sparse = format!("{}\n{}", header.join(","), row.repeat(40_000));
    let (code, _, _) = fails(json!({"csv_text": sparse, "steps": []}));
    assert_eq!(code, "memory_limit_exceeded");
    let wide = format!("v\n{}\n", "x".repeat(1024 * 1024));
    let (code, step, _) = fails(json!({"csv_text": wide, "steps": [
        {"op": "replace", "column": "v", "from": "x", "to": "yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"}
    ]}));
    assert_eq!((code.as_str(), step), ("memory_limit_exceeded", Some(0)));
    let rows = format!("v\n{}", format!("{}\n", "x".repeat(1000)).repeat(5_000));
    let (code, step, _) = fails(json!({"csv_text": rows, "steps": [
        {"op": "combine", "columns": ["v", "v2"], "delimiter": "", "to": "w"}
    ]}));
    assert_eq!((code.as_str(), step), ("unknown_column", Some(0)));
    let (code, step, _) = fails(json!({"csv_text": rows, "steps": [
        {"op": "split", "column": "v", "delimiter": "x", "into": ["a", "b"]},
        {"op": "combine", "columns": ["a", "b"], "delimiter": "", "to": "c"},
        {"op": "combine", "columns": ["c"], "delimiter": "", "to": "d"},
        {"op": "replace", "column": "d", "from": "x", "to": "xx"}
    ]}));
    assert_eq!((code.as_str(), step), ("output_too_large", None));
}
