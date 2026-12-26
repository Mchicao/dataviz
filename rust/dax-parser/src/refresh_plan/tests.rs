use super::{BYTES, run};
use serde_json::{Value, json};

fn evaluate(request: &Value) -> Value {
    serde_json::from_slice(&run(&serde_json::to_vec(request).unwrap())).unwrap()
}

fn error(reason: &str) -> Value {
    json!({"error": reason})
}

fn calculated(name: &str, kind: &str, expression: &str) -> Value {
    json!({"type": "calculated", "name": name, "dataType": kind, "expression": expression})
}

fn projected(name: &str, source: &str) -> Value {
    json!({"type": "calculatedTableColumn", "name": name, "dataType": "int64",
           "sourceColumn": source})
}

fn columns(fields: Value, existing: Value) -> Value {
    evaluate(&json!({"calculated_columns": {
        "table": "Facts", "fields": fields, "today": "2026-08-15", "columns": existing
    }}))
}

fn table_request(expression: &str, fields: Value) -> Value {
    json!({
        "table": "Derived", "expression": expression, "fields": fields, "today": "2026-08-15",
        "datasets": ["Job's log", "Tasks"],
        "relationships": [{
            "is_active": true, "from_table": "Tasks", "to_table": "Derived",
            "cardinality": "many_to_one", "cross_filter": "onedirection",
            "from_columns": ["Group"], "to_columns": ["Key"]
        }],
        "remaining_rows": 100, "remaining_cells": 99
    })
}

fn table(expression: &str, fields: Value) -> Value {
    evaluate(&json!({"calculated_table": table_request(expression, fields)}))
}

fn altered(key: &str, value: Value) -> Value {
    let mut request = table_request(
        "ADDCOLUMNS(VALUES(Tasks[Id]), \"N\", 1)",
        json!([projected("Key", "[Key]")]),
    );
    request[key] = value;
    evaluate(&json!({ "calculated_table": request }))
}

#[test]
fn column_plans_keep_declared_order_types_and_formulas() {
    let response = columns(
        json!([
            {"type": "data", "name": "Raw", "dataType": "variant"},
            calculated("B", "Double", "[A] + 1"),
            calculated("A", "dateTime", "TODAY()"),
            calculated("C", "boolean", "TRUE()"),
            calculated("D", "string", "\"x\"")
        ]),
        json!(["Raw"]),
    );
    assert_eq!(
        response,
        json!({"plan": {
            "worker": "calculated_columns",
            "request": {"table": "Facts", "today": "2026-08-15", "calculated": [
                {"name": "B", "expression": "[A] + 1"}, {"name": "A", "expression": "TODAY()"},
                {"name": "C", "expression": "TRUE()"}, {"name": "D", "expression": "\"x\""}]},
            "bindings": [
                {"key": "B", "name": "B", "kind": "number"},
                {"key": "A", "name": "A", "kind": "datetime"},
                {"key": "C", "name": "C", "kind": "logical"},
                {"key": "D", "name": "D", "kind": "text"}],
            "source": null, "next": null
        }})
    );
    assert_eq!(columns(json!([]), json!(["Raw"])), json!({"plan": null}));
}

#[test]
fn event_functions_select_the_event_worker_for_the_whole_table() {
    for (expression, worker) in [
        ("path ([Id], [Parent])", "event_columns"),
        ("1+PATHITEM([P], 1)", "event_columns"),
        ("PATHLENGTH\n([P])", "event_columns"),
        ("RankX\u{1f}(Facts, [A])", "event_columns"),
        ("LOOKUPVALUE([A], [B], 1)", "event_columns"),
        ("MYPATH([A])", "calculated_columns"),
        ("\u{e9}PATH([A])", "calculated_columns"),
        ("[PATH] + 1", "calculated_columns"),
    ] {
        let response = columns(
            json!([
                calculated("One", "int64", "1"),
                calculated("X", "int64", expression)
            ]),
            json!([]),
        );
        assert_eq!(response["plan"]["worker"], worker, "{expression}");
    }
}

#[test]
fn column_failures_keep_their_precedence() {
    let valid = || calculated("A", "int64", "1");
    for (fields, reason) in [
        (Value::Null, "calculation_invalid"),
        (json!([valid(), null]), "calculation_invalid"),
        (json!([calculated("", "int64", "1")]), "calculation_invalid"),
        (
            json!([{"type": "calculated", "name": 1}]),
            "calculation_invalid",
        ),
        (
            json!([valid(), calculated("a", "decimal", "")]),
            "field_identity_conflict",
        ),
        (
            json!([
                calculated("Stra\u{df}e", "int64", "1"),
                calculated("STRASSE", "int64", "1")
            ]),
            "field_identity_conflict",
        ),
        (
            json!([calculated("RAW", "decimal", "")]),
            "column_type_unsupported",
        ),
        (
            json!([{"type": "calculated", "name": "A", "expression": "1"}]),
            "column_type_unsupported",
        ),
        (
            json!([calculated("RAW", "int64", "")]),
            "field_identity_conflict",
        ),
        (
            json!([calculated("A", "int64", " \u{1f}\n")]),
            "calculation_invalid",
        ),
        (
            json!([calculated("A", "int64", "\"[REDACTED]\"")]),
            "calculation_invalid",
        ),
    ] {
        assert_eq!(
            columns(fields.clone(), json!(["Raw"])),
            error(reason),
            "{fields}"
        );
    }
    let dotless = json!([calculated("\u{131}", "int64", "1")]);
    assert!(columns(dotless, json!(["I"]))["plan"].is_object());
}

#[test]
fn tables_dispatch_by_expression_and_bind_escaped_sources() {
    let fields = || {
        json!([
            projected("Amount", "[Va]]lue]"),
            projected("Other", "[Other]")
        ])
    };
    for (expression, worker, source, request) in [
        (
            " {1}",
            "constructed_table",
            Value::Null,
            json!({"max_rows": 49}),
        ),
        (
            "\n generateseries (1, 2)",
            "constructed_table",
            Value::Null,
            json!({"max_rows": 49}),
        ),
        (
            "CALENDAR(MIN('Job''s log'[Day]), TODAY())",
            "calendar_table",
            json!("Job's log"),
            json!({"max_rows": 49, "today": "2026-08-15"}),
        ),
        (
            "SELECTCOLUMNS(FILTER( Tasks , [Id] = 1), \"Id\", [Id])",
            "project_table",
            json!("Tasks"),
            json!({"max_rows": 49, "calculated": [], "relationship": null}),
        ),
    ] {
        let mut request = request;
        request["expression"] = json!(expression);
        assert_eq!(
            table(expression, fields()),
            json!({"plan": {
                "worker": worker, "request": request, "source": source, "next": null,
                "bindings": [
                    {"key": "Va]lue", "name": "Amount", "kind": "int64"},
                    {"key": "Other", "name": "Other", "kind": "int64"}]
            }})
        );
    }
}

#[test]
fn grouped_tables_carry_the_relationship_and_calculated_fields() {
    let expression = "ADDCOLUMNS(VALUES(Tasks[Group]), \"N\", 1)";
    let response = table(
        expression,
        json!([
            projected("Renamed", "[Key]"),
            calculated("Total", "double", "SUM(Tasks[Id])")
        ]),
    );
    assert_eq!(
        response,
        json!({"plan": {
            "worker": "project_table", "source": "Tasks", "next": null,
            "request": {"expression": expression, "max_rows": 99, "relationship": ["Key", "Group"],
                "calculated": [{"name": "Total", "expression": "SUM(Tasks[Id])"}]},
            "bindings": [
                {"key": "Key", "name": "Renamed", "kind": "int64"},
                {"key": "Total", "name": "Total", "kind": "number"}]
        }})
    );
    assert_eq!(
        table(
            expression,
            json!([projected("Renamed", "[Key]"), calculated("Key", "bad", "1")])
        ),
        error("field_identity_conflict")
    );
}

#[test]
fn ambiguous_or_unsupported_relationships_are_rejected() {
    let link = table_request("", json!([]))["relationships"][0].clone();
    let mut variants = vec![json!([]), json!([link, link])];
    for (key, value) in [
        ("is_active", json!(1)),
        ("from_table", json!("tasks")),
        ("to_table", Value::Null),
        ("cardinality", json!("one_to_one")),
        ("cross_filter", json!("bothdirections")),
        ("to_columns", json!(["A", "B"])),
        ("from_columns", json!("Group")),
        ("from_columns", json!([1])),
    ] {
        let mut changed = link.clone();
        changed[key] = value;
        variants.push(json!([changed]));
    }
    for relationships in variants {
        assert_eq!(
            altered("relationships", relationships.clone()),
            error("calculation_relationship_unsupported"),
            "{relationships}"
        );
    }
    let mut inactive = link.clone();
    inactive["is_active"] = json!(false);
    assert!(altered("relationships", json!([inactive, link]))["plan"].is_object());
}

#[test]
fn appended_column_failures_are_deferred_until_the_table_is_built() {
    let response = table(
        "{1}",
        json!([
            projected("Amount", "[Value]"),
            calculated("AMOUNT", "int64", "1")
        ]),
    );
    assert_eq!(response["plan"]["worker"], "constructed_table");
    assert_eq!(response["plan"]["next"], error("field_identity_conflict"));
    let response = table(
        "{1}",
        json!([
            projected("Amount", "[Value]"),
            calculated("Rank", "int64", "RANKX(Derived, [Amount])")
        ]),
    );
    assert_eq!(response["plan"]["next"]["plan"]["worker"], "event_columns");
}

#[test]
fn table_failures_keep_their_precedence() {
    let valid = || json!([projected("A", "[A]")]);
    let plan = table("FILTER(Tasks)", valid());
    assert_eq!(plan["plan"]["worker"], "project_table");
    assert_eq!(plan["plan"]["source"], "Tasks");
    assert_eq!(plan["plan"]["request"]["expression"], "FILTER(Tasks)");
    for (expression, fields, reason) in [
        ("{1}", json!([]), "source_columns_undeclared"),
        ("{1}", json!([projected("A", "A")]), "source_column_missing"),
        ("{1}", json!([projected("A", "[")]), "source_column_missing"),
        (
            "{1}",
            json!([projected("A", "[]")]),
            "field_identity_conflict",
        ),
        (
            "{1}",
            json!([projected("A", "[A]"), projected("B", "[A]")]),
            "field_identity_conflict",
        ),
        ("ROW(\"A\", 1)", valid(), "calculation_unsupported"),
        ("CALENDAR(1, 2)", valid(), "calculation_unsupported"),
        ("FILTER()", valid(), "calculation_unsupported"),
        (
            "FILTER(Absent, TRUE())",
            valid(),
            "calculation_dependency_missing",
        ),
        (
            "ADDCOLUMNS(FILTER(Absent, TRUE()), \"N\", 1)",
            valid(),
            "calculation_dependency_missing",
        ),
    ] {
        assert_eq!(table(expression, fields), error(reason), "{expression}");
    }
}

#[test]
fn malformed_and_oversized_requests_are_rejected() {
    for input in [
        &b""[..],
        b"{}",
        b"[]",
        b"{\"other\":{}}",
        b"{\"calculated_columns\":{\"table\":\"T\"}}",
    ] {
        assert_eq!(run(input), br#"{"error":"calculation_invalid"}"#);
    }
    assert_eq!(altered("extra", json!(1)), error("calculation_invalid"));
    assert_eq!(
        altered("remaining_rows", json!(-1)),
        error("calculation_invalid")
    );
    assert_eq!(
        run(&vec![b' '; BYTES + 1]),
        br#"{"error":"hydration_budget"}"#
    );
}
