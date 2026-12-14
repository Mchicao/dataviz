use dataviz_query_compiler::compile_bytes;
use serde_json::{Value, json};

const PROTOCOL: &str = "dataviz.query_compiler.postgres.v1";

fn call(op: &str, args: Value) -> Value {
    let input = json!({"protocol": PROTOCOL, "op": op, "args": args});
    serde_json::from_slice(&compile_bytes(&serde_json::to_vec(&input).unwrap())).unwrap()
}

fn field(name: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "has_children": false})
}

fn query() -> Value {
    json!({
        "datasource": "catalog.public.orders",
        "select": [{"expression": field("amount"), "alias": "Sales \"net\" %"}],
        "predicates": [
            {"op": "between", "expression": field("amount"), "value_count": 2},
            {"op": "in", "expression": field("id"), "value_count": 2},
            {"op": "not_ends_with", "expression": field("name"), "value_count": 1, "like_text": "a\\%_"},
        ],
        "group_by": false,
        "sort_by": [{"expression": field("id"), "direction": "desc"}],
        "limit": 21,
        "row_cap": 9,
    })
}

#[test]
fn postgres_uses_psycopg_placeholders_and_opaque_value_indices() {
    assert_eq!(
        call("compile", query()),
        json!({"protocol": PROTOCOL, "status": "ok", "result": {
            "sql": r#"SELECT "amount" AS "Sales ""net"" %%" FROM "catalog"."public"."orders" WHERE "amount" BETWEEN %s AND %s AND "id" IN (%s, %s) AND "name" NOT LIKE %s ESCAPE '\' ORDER BY "id" DESC LIMIT %s"#,
            "params": [{"pred": 0, "value": 0}, {"pred": 0, "value": 1}, {"pred": 1, "value": 0}, {"pred": 1, "value": 1}, {"like": r"%a\\\%\_"}, {"limit": 9}],
            "output_names": ["Sales \"net\" %"],
        }})
    );
}

#[test]
fn compile_reports_first_domain_error() {
    let mut args = query();
    args["limit"] = json!(false);
    args["group_by"] = json!(true);
    args["predicates"][0]["op"] = json!("unknown");
    args["datasource"] = json!("a..b");
    assert_eq!(
        call("compile", args.clone())["reason"],
        "invalid_datasource"
    );
    args["datasource"] = json!("public.orders");
    assert_eq!(call("compile", args.clone())["reason"], "unknown_operator");
    args["predicates"][0]["op"] = json!("between");
    assert_eq!(
        call("compile", args.clone())["message"],
        "group_by is fail-closed unsupported (aggregation pushdown=false)"
    );
    args["group_by"] = json!(false);
    assert_eq!(call("compile", args)["reason"], "invalid_limit");
}

#[test]
fn strict_json_is_specific_to_the_string_protocol() {
    let duplicate = br#"{"protocol":"dataviz.query_compiler.postgres.v1","op":"compile","op":"neutral_type","args":{"sources":[]}}"#;
    let out: Value = serde_json::from_slice(&compile_bytes(duplicate)).unwrap();
    assert_eq!(out["reason"], "json_duplicate_key");
    let nested = format!(
        r#"{{"protocol":"{PROTOCOL}","op":"neutral_type","args":{{"sources":{}0{}}}}}"#,
        "[".repeat(40),
        "]".repeat(40)
    );
    let out: Value = serde_json::from_slice(&compile_bytes(nested.as_bytes())).unwrap();
    assert_eq!(out["reason"], "json_depth_budget");
    assert_eq!(
        compile_bytes(br#"{"protocol":1,"protocol":1}"#),
        br#"{"protocol":1,"status":"invalid"}"#
    );
}

#[test]
fn postgres_limits_parameter_output_before_expansion() {
    let mut args = query();
    args["predicates"][1]["value_count"] = json!(1_000_000_000);
    assert_eq!(call("compile", args)["reason"], "output_budget");
}

#[test]
fn neutral_types_use_python_normalization() {
    let result = call(
        "neutral_type",
        json!({"sources": ["\u{1c}BIGINT\u{85}", " DECIMAL\t", "BYTEA", "ARRAY", "TIMESTAMP WITH TIME ZONE"]}),
    );
    assert_eq!(
        result["result"],
        json!(["integer", "decimal", "binary", "string", "datetime"])
    );
}

#[test]
fn schema_drift_checks_metadata_before_extraction() {
    let mut args = json!({
        "projection": [{"name": "at", "physical_type": "timestamp", "nullable": false, "has_timezone": true}],
        "columns": [{"name": "at", "neutral_type": "datetime", "nullable": false, "source_type": "timestamp with time zone"}],
    });
    assert_eq!(call("schema_drift", args.clone())["status"], "ok");
    args["columns"][0]["source_type"] = json!("timestamp without time zone");
    assert_eq!(
        call("schema_drift", args)["message"],
        "Configured source schema drift detected."
    );
}

#[test]
fn profile_admission_rechecks_tls_and_bounds_before_types() {
    let mut args = json!({
        "config_valid": true, "verified_tls": true, "principals_valid": true,
        "tenant_id": "tenant", "project_id": "project", "profile_id": "profile", "label": "Source",
        "schema_name": "public", "table_name": "orders",
        "projection": [{"name": "At", "physical_type": "timestamp", "time_unit": "us"}],
        "max_rows": 1, "rows_ceiling": 100, "max_bytes": 12, "bytes_ceiling": 1024, "seconds_ceiling": 10,
        "timing": {"kind": "numeric", "seconds": 2, "connect": 1},
    });
    assert_eq!(call("profile_admission", args.clone())["status"], "ok");
    args["projection"][0]["time_unit"] = json!("ns");
    args["max_rows"] = json!(true);
    args["verified_tls"] = json!(false);
    assert_eq!(
        call("profile_admission", args.clone())["message"],
        "Configured extracts require verified TLS with sslmode=verify-full"
    );
    args["verified_tls"] = json!(true);
    assert_eq!(
        call("profile_admission", args.clone())["message"],
        "Invalid configured PostgreSQL budgets"
    );
    args["max_rows"] = json!(1);
    assert_eq!(
        call("profile_admission", args)["message"],
        "Configured extracts require exact types and microsecond timestamps"
    );
}
