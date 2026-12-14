use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_tabular_ingest::{
    ErrorKind, Limits, MAX_IMPORT_BYTES, MAX_REQUEST_BYTES, preview_csv_bytes, process_bytes,
    read_csv_bytes, validate_schema_value,
};
use serde_json::{Value, json};

fn run_json(req: &Value) -> Value {
    let bytes = serde_json::to_vec(req).unwrap();
    let out = process_bytes(&bytes);
    serde_json::from_slice(&out).unwrap()
}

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
fn validate_schema_casefold_and_bounds() {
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

    for dup in [
        json!([
            {"name": "ß", "physical_type": "string", "nullable": true},
            {"name": "SS", "physical_type": "string", "nullable": true}
        ]),
        json!([
            {"name": "İ", "physical_type": "string", "nullable": true},
            {"name": "i\u{0307}", "physical_type": "string", "nullable": true}
        ]),
        json!([
            {"name": "Amount", "physical_type": "string", "nullable": true},
            {"name": "amount", "physical_type": "string", "nullable": true}
        ]),
    ] {
        let err = validate_schema_value(&dup, 128).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
    }

    for bad in [
        json!([]),
        json!([{"name": "   ", "physical_type": "string", "nullable": true}]),
        json!([{"name": "bad\nname", "physical_type": "string", "nullable": true}]),
        json!([{"name": "x".repeat(129), "physical_type": "string", "nullable": true}]),
        json!([{"name": "x", "physical_type": "float64", "nullable": true}]),
        json!([{"name": "x", "physical_type": "decimal", "nullable": true, "precision": 5, "scale": 6}]),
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
fn blank_lines_trailing_commas_and_cr_line_endings() {
    let schema = json!([
        {"name": "a", "physical_type": "string", "nullable": true},
        {"name": "b", "physical_type": "string", "nullable": true}
    ]);
    let res = run_json(&read_req(b"a,b\r1,\r\r,2\r", schema.clone(), json!({})));
    assert_eq!(res["status"], "ok");
    assert_eq!(res["row_count"], 3);
    assert_eq!(
        res["rows"],
        json!([
            [{"type": "string", "value": "1"}, null],
            [null, null],
            [null, {"type": "string", "value": "2"}]
        ])
    );

    let trailing_comma = run_json(&read_req(b"a,b\n1,", schema.clone(), json!({})));
    assert_eq!(trailing_comma["status"], "ok");
    assert_eq!(
        trailing_comma["rows"],
        json!([[{"type": "string", "value": "1"}, null]])
    );

    let header_only = run_json(&read_req(b"a,b\n", schema.clone(), json!({})));
    assert_eq!(header_only["status"], "ok");
    assert_eq!(header_only["row_count"], 0);
    assert_eq!(header_only["rows"], json!([]));

    let header_no_nl = run_json(&read_req(b"a,b", schema.clone(), json!({})));
    assert_eq!(header_no_nl["status"], "invalid");

    let lf_blank = run_json(&read_req(b"a,b\n1,2\n\n3,4\n", schema.clone(), json!({})));
    assert_eq!(lf_blank["status"], "ok");
    assert_eq!(
        lf_blank["rows"],
        json!([
            [{"type": "string", "value": "1"}, {"type": "string", "value": "2"}],
            [null, null],
            [{"type": "string", "value": "3"}, {"type": "string", "value": "4"}]
        ])
    );

    let crlf_blank = run_json(&read_req(b"a,b\r\n\r\n1,2\r\n", schema.clone(), json!({})));
    assert_eq!(crlf_blank["status"], "ok");
    assert_eq!(
        crlf_blank["rows"],
        json!([
            [null, null],
            [{"type": "string", "value": "1"}, {"type": "string", "value": "2"}]
        ])
    );

    let leading_nl = run_json(&preview_req(b"\na\n1\n", json!({})));
    assert_eq!(leading_nl["status"], "invalid");

    let quoted_blank = run_json(&read_req(b"a,b\n\"\"\n", schema, json!({})));
    assert_eq!(quoted_blank["status"], "invalid");
}

#[test]
fn nullable_coercion_and_strict_header_rejections() {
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

    for bad_preview in [
        b"\"unterm\n1\n".as_slice(),
        b"\"ab\"cd\n1\n".as_slice(),
        b"a,A\n1,2\n".as_slice(),
        b"a,b".as_slice(),
        b"\xef\xbb\xbf".as_slice(),
    ] {
        assert_eq!(
            run_json(&preview_req(bad_preview, json!({})))["status"],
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
        run_json(&read_req(b"x\n1.5\n", unsupported_schema, json!({})))["status"],
        "unsupported"
    );

    let huge = vec![b' '; MAX_REQUEST_BYTES + 1];
    let huge_out: Value = serde_json::from_slice(&process_bytes(&huge)).unwrap();
    assert_eq!(huge_out["status"], "budget");

    let malformed: Value = serde_json::from_slice(&process_bytes(b"{")).unwrap();
    assert_eq!(malformed["status"], "invalid");

    let too_big_csv = vec![b'a'; MAX_IMPORT_BYTES + 1];
    assert!(read_csv_bytes(&too_big_csv, &[], &Limits::default()).is_err());
}
