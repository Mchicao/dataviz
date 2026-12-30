mod support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_tabular_ingest::{
    CellValue, ErrorKind, Limits, MAX_IMPORT_BYTES, PhysicalField, PhysicalType, preview_csv_bytes,
    read_csv_bytes, validate_schema_value,
};
use serde_json::{Value, json};
use support::run_json;

fn read_req(body: &[u8], schema: Value, limits: Value) -> Value {
    json!({
        "protocol": 1,
        "op": "read_csv",
        "body_base64": STANDARD.encode(body),
        "schema": schema,
        "limits": limits,
    })
}

fn preview_req(body: &[u8], limits: Value) -> Value {
    json!({
        "protocol": 1,
        "op": "preview_csv",
        "body_base64": STANDARD.encode(body),
        "limits": limits,
    })
}

#[test]
fn validate_schema_defaults_and_bounds() {
    let valid = json!([
        {"name": "id", "physical_type": "int64", "nullable": false},
        {"name": "amount", "physical_type": "decimal", "nullable": true, "precision": 20, "scale": 4},
        {"name": "day", "physical_type": "date", "nullable": true},
        {"name": "flag", "physical_type": "boolean", "nullable": false},
        {"name": "label", "physical_type": "string", "nullable": true}
    ]);
    let res = run_json(&json!({"protocol": 1, "op": "validate_schema", "schema": valid}));
    assert_eq!(res["status"], "ok");
    assert_eq!(res["schema"].as_array().unwrap().len(), 5);

    for bad in [
        json!([{"name": "x".repeat(129), "physical_type": "string", "nullable": true}]),
        json!([{"name": "x", "physical_type": "int64", "nullable": true, "precision": 5}]),
    ] {
        assert!(validate_schema_value(&bad, 128).is_err());
    }
}

#[test]
fn read_csv_preserves_bom_quotes_newlines_nulls_and_types() {
    let schema = json!([
        {"name": "id", "physical_type": "int64", "nullable": false},
        {"name": "text", "physical_type": "string", "nullable": true},
        {"name": "amount", "physical_type": "decimal", "nullable": true, "precision": 20, "scale": 4},
        {"name": "flag", "physical_type": "boolean", "nullable": true},
        {"name": "day", "physical_type": "date", "nullable": true}
    ]);
    let csv = concat!(
        "\u{feff}id,text,amount,flag,day\r\n",
        "9007199254740993,\"\",1234567890123456.1234,true,2026-01-02\r\n",
        " -0 ,\"hello\r\n\"\"world\"\"\",-0.0,false, 2024-02-29 \r\n",
        "2,,1.2e-2,,\r\n",
        "-9223372036854775808,null,9223372036854775.8070,,0001-01-01\n",
        "9223372036854775807,\"a,b\",.5,,9999-12-31"
    );
    let res = run_json(&read_req(csv.as_bytes(), schema, json!({})));
    assert_eq!(res["status"], "ok", "{res}");
    assert_eq!(res["row_count"], 5);
    assert_eq!(res["source_row_count"], 5);
    assert_eq!(
        res["columns"],
        json!(["id", "text", "amount", "flag", "day"])
    );
    let rows = res["rows"].as_array().unwrap();
    assert_eq!(
        rows[0],
        json!([
            {"type": "int64", "value": "9007199254740993"},
            {"type": "string", "value": ""},
            {"type": "decimal", "value": "1234567890123456.1234"},
            {"type": "boolean", "value": true},
            {"type": "date", "value": "2026-01-02"}
        ])
    );
    assert_eq!(
        rows[1],
        json!([
            {"type": "int64", "value": "0"},
            {"type": "string", "value": "hello\r\n\"world\""},
            {"type": "decimal", "value": "0.0000"},
            {"type": "boolean", "value": false},
            {"type": "date", "value": "2024-02-29"}
        ])
    );
    assert_eq!(
        rows[2],
        json!([
            {"type": "int64", "value": "2"},
            null,
            {"type": "decimal", "value": "0.0120"},
            null,
            null
        ])
    );
    assert_eq!(
        rows[3],
        json!([
            {"type": "int64", "value": "-9223372036854775808"},
            {"type": "string", "value": "null"},
            {"type": "decimal", "value": "9223372036854775.8070"},
            null,
            {"type": "date", "value": "0001-01-01"}
        ])
    );
    assert_eq!(
        rows[4],
        json!([
            {"type": "int64", "value": "9223372036854775807"},
            {"type": "string", "value": "a,b"},
            {"type": "decimal", "value": "0.5000"},
            null,
            {"type": "date", "value": "9999-12-31"}
        ])
    );
}

#[test]
fn a_quoted_blank_row_is_rejected() {
    let schema = json!([
        {"name": "a", "physical_type": "string", "nullable": true},
        {"name": "b", "physical_type": "string", "nullable": true}
    ]);
    let quoted_blank = run_json(&read_req(b"a,b\n\"\"\n", schema, json!({})));
    assert_eq!(quoted_blank["status"], "invalid");
}

#[test]
fn nullable_coercion_rejections() {
    let non_null_decimal = json!([{"name": "amount", "physical_type": "decimal", "nullable": false, "precision": 10, "scale": 2}]);
    for bad in [
        b"amount\n\"\"\n".as_slice(),
        b"amount\n\n".as_slice(),
        b"amount\n1.234\n".as_slice(),
        b"amount\n999999999.00\n".as_slice(),
        b"amount\nNaN\n".as_slice(),
        b"amount\ninf\n".as_slice(),
        b"wrong\n1.00\n".as_slice(),
    ] {
        assert_eq!(
            run_json(&read_req(bad, non_null_decimal.clone(), json!({})))["status"],
            "invalid"
        );
    }

    let strict_int = json!([{"name": "id", "physical_type": "int64", "nullable": true}]);
    for bad in [
        b"id\n+42\n".as_slice(),
        b"id\n9223372036854775808\n".as_slice(),
        b"id\n-9223372036854775809\n".as_slice(),
        b"id\n\"\"\n".as_slice(),
    ] {
        assert_eq!(
            run_json(&read_req(bad, strict_int.clone(), json!({})))["status"],
            "invalid"
        );
    }

    let strict_bool = json!([{"name": "flag", "physical_type": "boolean", "nullable": true}]);
    for bad in [
        b"flag\nTrue\n".as_slice(),
        b"flag\n1\n".as_slice(),
        b"flag\n true \n".as_slice(),
    ] {
        assert_eq!(
            run_json(&read_req(bad, strict_bool.clone(), json!({})))["status"],
            "invalid"
        );
    }

    let strict_date = json!([{"name": "day", "physical_type": "date", "nullable": true}]);
    for bad in [
        b"day\n0000-01-01\n".as_slice(),
        b"day\n2025-02-29\n".as_slice(),
        b"day\n2026/01/02\n".as_slice(),
        b"day\n2026-1-2\n".as_slice(),
    ] {
        assert_eq!(
            run_json(&read_req(bad, strict_date.clone(), json!({})))["status"],
            "invalid"
        );
    }
}

#[test]
fn decimal_exponents_rescale_only_without_precision_loss() {
    for (scale, source, expected) in [
        (0, "100e-2", Some("1")),
        (0, "10000e-4", Some("1")),
        (2, "10000e-4", Some("1.00")),
        (2, "12300e-4", Some("1.23")),
        (2, "12301e-4", None),
    ] {
        let schema = json!([{
            "name":"amount", "physical_type":"decimal", "nullable":false,
            "precision":8, "scale":scale,
        }]);
        let body = format!("amount\n{source}\n");
        let result = run_json(&read_req(body.as_bytes(), schema, json!({})));
        if let Some(expected) = expected {
            assert_eq!(result["status"], "ok", "{source}: {result}");
            assert_eq!(result["rows"][0][0]["value"], expected);
        } else {
            assert_eq!(result["status"], "invalid", "{source}: {result}");
        }
    }
}

#[test]
fn budgets_and_unsupported_types_fail_closed_without_truncation() {
    let schema = json!([{"name": "a", "physical_type": "string", "nullable": true}]);
    assert_eq!(run_json(&preview_req(b"", json!({})))["status"], "budget");
    assert_eq!(
        run_json(&read_req(
            b"a\n1\n2\n",
            schema.clone(),
            json!({"max_rows": 1})
        ))["status"],
        "budget"
    );
    assert_eq!(
        run_json(&read_req(
            b"a\n123456\n",
            schema.clone(),
            json!({"max_bytes": 5})
        ))["status"],
        "budget"
    );
    assert_eq!(
        run_json(&read_req(
            b"a\nhello\n",
            schema.clone(),
            json!({"max_cell_bytes": 4})
        ))["status"],
        "budget"
    );
    assert_eq!(
        run_json(&read_req(
            b"a\nhello\n",
            schema.clone(),
            json!({"max_output_bytes": 128})
        ))["status"],
        "budget"
    );

    let err = preview_csv_bytes(
        b"a,b\n1,2\n",
        &Limits {
            max_columns: 1,
            ..Limits::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Budget);

    let unsupported_schema = json!([{"name": "x", "physical_type": "float64", "nullable": true}]);
    assert_eq!(
        validate_schema_value(&unsupported_schema, 128)
            .unwrap_err()
            .code,
        "schema_invalid"
    );

    let too_big_csv = vec![b'a'; MAX_IMPORT_BYTES + 1];
    assert!(read_csv_bytes(&too_big_csv, &[], &Limits::default()).is_err());
}

fn string_field(name: &str) -> PhysicalField {
    PhysicalField {
        name: name.to_string(),
        physical_type: PhysicalType::String,
        nullable: true,
        precision: None,
        scale: None,
    }
}

fn decimal_field(name: &str, precision: u8, scale: u8) -> PhysicalField {
    PhysicalField {
        name: name.to_string(),
        physical_type: PhysicalType::Decimal,
        nullable: false,
        precision: Some(precision),
        scale: Some(scale),
    }
}

#[test]
fn unterminated_quotes_are_rejected_while_valid_quoted_edges_succeed() {
    let limits = Limits::default();
    let two_cols = [string_field("id"), string_field("label")];
    let one_col = [string_field("label")];

    for (body, schema) in [
        (
            b"id,label\n1,\"open\n2,second\n".as_slice(),
            two_cols.as_slice(),
        ),
        (b"label\n\"open\n".as_slice(), one_col.as_slice()),
        (b"label\n\"".as_slice(), one_col.as_slice()),
        (b"label\n\"\"\"".as_slice(), one_col.as_slice()),
    ] {
        let preview_err = preview_csv_bytes(body, &limits).unwrap_err();
        assert_eq!(preview_err.kind, ErrorKind::Invalid);
        assert_eq!(preview_err.code, "csv_malformed");

        let read_err = read_csv_bytes(body, schema, &limits).unwrap_err();
        assert_eq!(read_err.kind, ErrorKind::Invalid);
        assert_eq!(read_err.code, "csv_malformed");
    }

    let header_err = preview_csv_bytes(b"\"unterm\n1\n", &limits).unwrap_err();
    assert_eq!(header_err.kind, ErrorKind::Invalid);
    assert_eq!(header_err.code, "csv_header_invalid");

    let tight_cell = Limits {
        max_cell_bytes: 4,
        ..Limits::default()
    };
    let preview_budget = preview_csv_bytes(b"id,label\n1,\"abcdef\n", &tight_cell).unwrap_err();
    assert_eq!(preview_budget.kind, ErrorKind::Budget);
    assert_eq!(preview_budget.code, "cell_budget");
    let read_budget =
        read_csv_bytes(b"id,label\n1,\"abcdef\n", &two_cols, &tight_cell).unwrap_err();
    assert_eq!(read_budget.kind, ErrorKind::Budget);
    assert_eq!(read_budget.code, "cell_budget");

    let closed_eof = b"id,label\n1,\"closed\"";
    assert_eq!(preview_csv_bytes(closed_eof, &limits).unwrap().row_count, 1);
    let closed_read = read_csv_bytes(closed_eof, &two_cols, &limits).unwrap();
    assert_eq!(
        closed_read.rows,
        vec![vec![
            CellValue::String("1".to_string()),
            CellValue::String("closed".to_string()),
        ]]
    );

    let quoted_newlines = b"id,label\n1,\"line1\nline2\"\n2,\"line3\n\"\"q\"\"\"";
    assert_eq!(
        preview_csv_bytes(quoted_newlines, &limits)
            .unwrap()
            .row_count,
        2
    );
    let newlines_read = read_csv_bytes(quoted_newlines, &two_cols, &limits).unwrap();
    assert_eq!(
        newlines_read.rows,
        vec![
            vec![
                CellValue::String("1".to_string()),
                CellValue::String("line1\nline2".to_string()),
            ],
            vec![
                CellValue::String("2".to_string()),
                CellValue::String("line3\n\"q\"".to_string()),
            ],
        ]
    );

    let empty_quoted = read_csv_bytes(b"label\n\"\"", &one_col, &limits).unwrap();
    assert_eq!(
        empty_quoted.rows,
        vec![vec![CellValue::String(String::new())]]
    );

    let escaped_quote = read_csv_bytes(b"label\n\"\"\"\"", &one_col, &limits).unwrap();
    assert_eq!(
        escaped_quote.rows,
        vec![vec![CellValue::String("\"".to_string())]]
    );

    let relaxed_data_quote = read_csv_bytes(b"id,label\n\"ab\"cd,2\n", &two_cols, &limits).unwrap();
    assert_eq!(
        relaxed_data_quote.rows,
        vec![vec![
            CellValue::String("abcd".to_string()),
            CellValue::String("2".to_string()),
        ]]
    );
}

#[test]
fn decimal_max_i32_exponent_returns_coercion_error_without_overflow() {
    let limits = Limits::default();
    let scaled = [decimal_field("amount", 10, 2)];
    let unscaled = [decimal_field("amount", 10, 0)];

    for (body, schema) in [
        (b"amount\n1e2147483647\n".as_slice(), scaled.as_slice()),
        (b"amount\n10e2147483646\n".as_slice(), scaled.as_slice()),
        (b"amount\n1e2147483647\n".as_slice(), unscaled.as_slice()),
    ] {
        let err = read_csv_bytes(body, schema, &limits).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.code, "csv_coercion_error");
    }

    let zero = read_csv_bytes(b"amount\n0e2147483647\n", &scaled, &limits).unwrap();
    assert_eq!(
        zero.rows,
        vec![vec![CellValue::Decimal("0.00".to_string())]]
    );
}

#[test]
fn read_csv_rejects_malformed_header_quotes_and_keeps_valid_headers() {
    let limits = Limits::default();
    let ab = [string_field("ab")];
    let err = read_csv_bytes(b"\"a\"b\n1\n", &ab, &limits).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(err.code, "csv_header_invalid");

    let unterm = [string_field("unterm")];
    let err = read_csv_bytes(b"\"unterm\n1\n", &unterm, &limits).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(err.code, "csv_header_invalid");

    let valid_schema = [string_field("a \"q\""), string_field("b")];
    let valid = read_csv_bytes(
        b"\xef\xbb\xbf\"a \"\"q\"\"\",\"b\"\r\n1,2\r\n",
        &valid_schema,
        &limits,
    )
    .unwrap();
    assert_eq!(
        valid.rows,
        vec![vec![
            CellValue::String("1".to_string()),
            CellValue::String("2".to_string()),
        ]]
    );
}
