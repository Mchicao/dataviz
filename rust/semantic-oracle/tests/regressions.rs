use serde_json::{Value, json};

fn report(oracle: &Value, manifest: &Value, executions: &Value, tmdl: &str) -> Value {
    let tables: Vec<Value> = if tmdl.is_empty() {
        Vec::new()
    } else {
        vec![json!([0])]
    };
    let request = json!({
        "protocol": dataviz_semantic_oracle::PROTOCOL,
        "op": "report",
        "oracle": oracle.to_string(),
        "manifest": manifest.to_string(),
        "executions": executions,
        "tables": tables,
        "files": [tmdl],
        "oraclePath": "o",
        "migrationRoot": "m",
    });
    let response = dataviz_semantic_oracle::run(request.to_string().as_bytes());
    serde_json::from_slice(&response).unwrap()
}

fn supported() -> Value {
    json!({"name": "M", "status": "supported", "function": "f", "table": "T"})
}

fn matches_dax(expected: &str, tmdl: &str) -> bool {
    let response = report(
        &json!({"schemaVersion": 3, "measures": [
            {"name": "M", "expected": 1, "csv": "m.csv", "expectedDax": expected},
        ]}),
        &json!([supported()]),
        &json!([{"errors": [], "contexts": []}]),
        tmdl,
    );
    response["report"]["success"].as_bool().unwrap()
}

#[test]
fn the_whole_measure_expression_is_compared() {
    let plain = "table T\n\tmeasure M =\n\t\t\tVAR x = 1\n\t\t\tRETURN x + 2\n\t\tformatString: 0\n\n\tmeasure N = 5\n";
    assert!(matches_dax("VAR x = 1 RETURN x + 2", plain));
    assert!(!matches_dax("VAR x = 1", plain));
    assert!(!matches_dax("VAR x = 1 RETURN x + 3", plain));
    let fenced = "table T\n\tmeasure 'M' = ```\n\t\tVAR x = 1\n\t\tRETURN x + 2\n\t\t```\n\t\tformatString: 0\n";
    assert!(matches_dax("VAR x = 1 RETURN x + 2", fenced));
    assert!(!matches_dax("VAR x = 1", fenced));
}

#[test]
fn only_meaningless_spacing_is_ignored() {
    let equal = [
        ("SUM ( T[Net Sales] )", "SUM(T[Net Sales])"),
        ("1 + 2 // note", "1+2"),
        ("1 /* a */ + 2", "1 + 2"),
    ];
    for (expected, actual) in equal {
        assert!(
            matches_dax(expected, &format!("\tmeasure M = {actual}\n")),
            "{expected}"
        );
    }
    let different = [
        ("\"New York\"", "\"NewYork\""),
        ("SUM(T[Net Sales])", "SUM(T[NetSales])"),
        ("SUM('My T'[a])", "SUM('MyT'[a])"),
        ("NOT a", "NOTa"),
        ("\"a//b\"", "\"a//c\""),
        ("1 - -2", "1 --2"),
    ];
    for (expected, actual) in different {
        assert!(
            !matches_dax(expected, &format!("\tmeasure M = {actual}\n")),
            "{expected}"
        );
    }
}

fn covered(contexts: &Value, reports: &Value) -> Value {
    report(
        &json!({
            "schemaVersion": 3,
            "measures": [{"name": "M", "expected": 1, "csv": "m.csv", "contexts": contexts}],
            "visuals": [{
                "name": "V",
                "calculatedMeasures": ["M"],
                "filters": ["C"],
                "groupings": ["C"],
            }],
        }),
        &json!([supported()]),
        &json!([{"errors": [], "contexts": reports}]),
        "",
    )
}

#[test]
fn a_failed_context_is_not_hidden_by_a_later_one() {
    let context = json!({"name": "C", "filters": [1], "groupBy": ["K"]});
    let passed = json!({"name": "C", "errors": []});
    let failed = json!({"name": "C", "errors": ["bad"]});
    let response = covered(&json!([context]), &json!([passed]));
    assert_eq!(response["report"]["success"], true);
    let response = covered(&json!([context, context]), &json!([failed, passed]));
    let coverage = &response["report"]["visualCoverage"]["V"];
    assert_eq!(coverage["filters"]["covered"], false);
    assert_eq!(coverage["groupings"]["covered"], false);
}

#[test]
fn a_context_report_must_carry_the_declared_name() {
    let response = covered(
        &json!([{"name": "Other", "filters": [1], "groupBy": ["K"]}]),
        &json!([{"name": "C", "errors": []}]),
    );
    assert_eq!(response["status"], "rejected");
    assert_eq!(response["reason"], "bad_execution_context");
}

#[test]
fn a_repeated_oracle_measure_keeps_its_earlier_errors() {
    let measure = json!({"name": "M", "expected": 1, "csv": "m.csv"});
    let response = report(
        &json!({"schemaVersion": 3, "measures": [measure, measure]}),
        &json!([supported()]),
        &json!([{"errors": ["bad"], "contexts": []}, {"errors": [], "contexts": []}]),
        "",
    );
    assert_eq!(response["report"]["success"], false);
    assert_eq!(
        response["report"]["measures"]["M"]["errors"],
        json!(["bad"])
    );
}

#[test]
fn a_measure_generated_twice_is_not_accepted() {
    let response = report(
        &json!({"schemaVersion": 3, "measures": [{"name": "M", "expected": 1, "csv": "m.csv"}]}),
        &json!([{"name": "M", "status": "unsupported"}, supported()]),
        &json!([{"errors": [], "contexts": []}]),
        "",
    );
    assert_eq!(response["report"]["success"], false);
    assert_eq!(
        response["report"]["measures"]["M"]["errors"],
        json!(["medida duplicada en el manifiesto generado"])
    );
}

#[test]
fn visuals_with_the_same_label_keep_separate_coverage() {
    let response = report(
        &json!({
            "schemaVersion": 3,
            "measures": [{"name": "M", "expected": 1, "csv": "m.csv"}],
            "visuals": [
                {"name": "V", "calculatedMeasures": ["Lost"]},
                {"name": "V", "calculatedMeasures": ["M"]},
            ],
        }),
        &json!([supported()]),
        &json!([{"errors": [], "contexts": []}]),
        "",
    );
    let coverage = &response["report"]["visualCoverage"];
    assert_eq!(coverage["V"]["calculatedMeasures"]["covered"], false);
    assert_eq!(coverage["V (2)"]["calculatedMeasures"]["covered"], true);
    assert_eq!(coverage["V (2)"]["worksheet"], "V");
}
