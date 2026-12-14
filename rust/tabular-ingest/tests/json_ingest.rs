use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_tabular_ingest::json_ingest::{JsonLimits, prepare_json_response, python_repr_f64};
use dataviz_tabular_ingest::{ErrorKind, process_bytes};
use serde_json::{Value, json};

fn run_prepare(body: &[u8], include_values: bool, limits: Value) -> Value {
    let req = json!({
        "protocol": 1,
        "op": "prepare_json",
        "json_version": 1,
        "body_base64": STANDARD.encode(body),
        "include_values": include_values,
        "limits": limits,
    });
    let raw = serde_json::to_vec(&req).unwrap();
    let out = process_bytes(&raw);
    serde_json::from_slice(&out).unwrap()
}

#[test]
fn protocol_strictness_and_duplicate_request_keys() {
    let dup_top = br#"{"protocol":1,"op":"prepare_json","json_version":1,"include_values":false,"body_base64":"W10=","protocol":1}"#;
    let res: Value = serde_json::from_slice(&process_bytes(dup_top)).unwrap();
    assert_eq!(res["status"], "invalid");
    assert_eq!(res["code"], "protocol_invalid");

    let dup_limits = br#"{"protocol":1,"op":"prepare_json","json_version":1,"include_values":false,"body_base64":"W10=","limits":{"max_rows":5,"max_rows":6}}"#;
    let res_lim: Value = serde_json::from_slice(&process_bytes(dup_limits)).unwrap();
    assert_eq!(res_lim["status"], "invalid");
    assert_eq!(res_lim["code"], "protocol_invalid");

    let unknown_key = json!({
        "protocol": 1,
        "op": "prepare_json",
        "json_version": 1,
        "body_base64": STANDARD.encode(b"[]"),
        "include_values": false,
        "extra": 1
    });
    let res_extra: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&unknown_key).unwrap())).unwrap();
    assert_eq!(res_extra["status"], "invalid");
    assert_eq!(res_extra["code"], "protocol_invalid");

    let bad_ver = json!({
        "protocol": 1,
        "op": "prepare_json",
        "json_version": 2,
        "body_base64": STANDARD.encode(b"[]"),
        "include_values": false
    });
    let res_ver: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&bad_ver).unwrap())).unwrap();
    assert_eq!(res_ver["status"], "unsupported");
    assert_eq!(res_ver["code"], "unsupported_json_version");

    let bad_inc = json!({
        "protocol": 1,
        "op": "prepare_json",
        "json_version": 1,
        "body_base64": STANDARD.encode(b"[]"),
        "include_values": "yes"
    });
    let res_inc: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&bad_inc).unwrap())).unwrap();
    assert_eq!(res_inc["status"], "invalid");
    assert_eq!(res_inc["code"], "protocol_invalid");
}

#[test]
fn utf8_bom_surrogates_root_and_unsupported_quirks() {
    let bom = run_prepare(b"\xef\xbb\xbf[]", false, json!({}));
    assert_eq!(bom["status"], "invalid");
    assert_eq!(bom["code"], "json_bom_unsupported");

    let bad_utf8 = run_prepare(b"[\"\xff\"]", false, json!({}));
    assert_eq!(bad_utf8["status"], "invalid");
    assert_eq!(bad_utf8["code"], "json_invalid_utf8");

    for bad_surrogate in [
        br#"[{"s":"\ud800"}]"#.as_slice(),
        br#"[{"s":"\udc00"}]"#.as_slice(),
        br#"[{"s":"\ud800\u0041"}]"#.as_slice(),
    ] {
        let res = run_prepare(bad_surrogate, true, json!({}));
        assert_eq!(res["status"], "invalid");
        assert_eq!(res["code"], "json_invalid_surrogate");
    }

    let valid_surrogate = run_prepare(br#"[{"s":"\ud83d\ude00"}]"#, true, json!({}));
    assert_eq!(valid_surrogate["status"], "ok");
    assert_eq!(valid_surrogate["column_values"][0][0], "\u{1f600}");

    for malformed in [
        b"[] 1".as_slice(),
        b"".as_slice(),
        b"[NaNx]".as_slice(),
        b"[{\"a\":+1}]".as_slice(),
        b"[{\"a\":01}]".as_slice(),
    ] {
        let res = run_prepare(malformed, false, json!({}));
        assert_eq!(res["status"], "invalid", "{malformed:?}");
    }

    for not_array in [
        b"{}".as_slice(),
        b"\"x\"".as_slice(),
        b"123".as_slice(),
        b"null".as_slice(),
    ] {
        let res = run_prepare(not_array, false, json!({}));
        assert_eq!(res["status"], "invalid");
        assert_eq!(res["code"], "json_root_not_array");
    }

    let not_obj = run_prepare(b"[{\"a\":1},[]]", false, json!({}));
    assert_eq!(not_obj["status"], "invalid");
    assert_eq!(not_obj["code"], "json_element_not_object");

    for dup in [
        br#"[{"a":1,"a":2}]"#.as_slice(),
        br#"[{"x":{"k":1,"k":2}}]"#.as_slice(),
    ] {
        let res = run_prepare(dup, false, json!({}));
        assert_eq!(res["status"], "unsupported");
        assert_eq!(res["code"], "json_duplicate_key");
    }

    for nonfinite in [
        br#"[{"v":NaN}]"#.as_slice(),
        br#"[{"v":Infinity}]"#.as_slice(),
        br#"[{"v":-Infinity}]"#.as_slice(),
        br#"[{"v":1e400}]"#.as_slice(),
        br#"[{"v":-1e400}]"#.as_slice(),
    ] {
        let res = run_prepare(nonfinite, false, json!({}));
        assert_eq!(res["status"], "unsupported");
        assert_eq!(res["code"], "json_nonfinite_number");
    }
}

#[test]
fn empty_zero_col_union_order_types_and_conversions() {
    let empty = run_prepare(b"[]", true, json!({}));
    assert_eq!(empty["status"], "ok");
    assert_eq!(empty["columns"], json!([]));
    assert_eq!(empty["column_types"], json!([]));
    assert_eq!(empty["row_count"], 0);
    assert_eq!(empty["column_values"], json!([]));

    let zero_col = run_prepare(b"[{},{}]", true, json!({}));
    assert_eq!(zero_col["status"], "ok");
    assert_eq!(zero_col["columns"], json!([]));
    assert_eq!(zero_col["column_types"], json!([]));
    assert_eq!(zero_col["row_count"], 2);
    assert_eq!(zero_col["column_values"], json!([]));

    let long_col = "c".repeat(200);
    let payload = format!(
        r#"[{{"":1,"b":true,"a":null,"big":9223372036854775808,"neg_big":-9223372036854775809,"huge":18446744073709551616}},{{"A":2,"b":3,"{long_col}":-0.0}}]"#
    );
    let no_vals = run_prepare(payload.as_bytes(), false, json!({}));
    assert_eq!(no_vals["status"], "ok", "{no_vals}");
    assert_eq!(
        no_vals["columns"],
        json!(["", "b", "a", "big", "neg_big", "huge", "A", long_col])
    );
    assert_eq!(
        no_vals["column_types"],
        json!([
            "integer", "integer", "string", "string", "string", "string", "integer", "float"
        ])
    );
    assert_eq!(no_vals["row_count"], 2);
    assert_eq!(no_vals["column_values"], json!([]));

    let typed = run_prepare(
        br#"[
            {"all_null":null,"bools":true,"bool_int":true,"int_float":1,"bool_float":true,"str_mix":true,"i64_edge":9223372036854775807},
            {"all_null":null,"bools":false,"bool_int":42,"int_float":-0.0,"bool_float":2.5,"str_mix":-0.0,"i64_edge":-9223372036854775808},
            {"bool_int":null,"str_mix":1e16,"i64_edge":null},
            {"str_mix":0.00001},
            {"str_mix":"text"}
        ]"#,
        true,
        json!({}),
    );
    assert_eq!(typed["status"], "ok", "{typed}");
    assert_eq!(
        typed["column_types"],
        json!([
            "string", "boolean", "integer", "float", "float", "string", "integer"
        ])
    );
    assert_eq!(typed["row_count"], 5);
    assert_eq!(
        typed["column_values"][0],
        json!([null, null, null, null, null])
    );
    assert_eq!(
        typed["column_values"][1],
        json!([true, false, null, null, null])
    );
    assert_eq!(
        typed["column_values"][2],
        json!(["1", "42", null, null, null])
    );
    assert_eq!(
        typed["column_values"][3],
        json!([1.0, -0.0, null, null, null])
    );
    assert_eq!(
        typed["column_values"][4],
        json!([1.0, 2.5, null, null, null])
    );
    assert_eq!(
        typed["column_values"][5],
        json!(["true", "-0.0", "1e+16", "1e-05", "text"])
    );
    assert_eq!(
        typed["column_values"][6],
        json!([
            "9223372036854775807",
            "-9223372036854775808",
            null,
            null,
            null
        ])
    );

    let resp_bytes =
        prepare_json_response(br#"[{"f":-0.0},{"f":1.0}]"#, true, &JsonLimits::default()).unwrap();
    let resp_text = std::str::from_utf8(&resp_bytes).unwrap();
    assert!(resp_text.contains("[-0.0,1.0]"), "{resp_text}");
}

#[test]
fn nested_canonical_json_unicode_controls_and_python_float_repr() {
    assert_eq!(python_repr_f64(-0.0), "-0.0");
    assert_eq!(python_repr_f64(0.0), "0.0");
    assert_eq!(python_repr_f64(1.0), "1.0");
    assert_eq!(python_repr_f64(1e15), "1000000000000000.0");
    assert_eq!(python_repr_f64(1e16), "1e+16");
    assert_eq!(python_repr_f64(1e-4), "0.0001");
    assert_eq!(python_repr_f64(1e-5), "1e-05");

    let payload = concat!(
        r#"[{"obj":{"z":[-0,-0.0,1.0,1e16,1e-5,18446744073709551616],"#,
        r#""b":"café 😀 \b\t\n\f\r\u0000\u001f","#,
        "\"del\":\"\x7f\",",
        r#""a":{"k2":2,"k1":1}}}]"#
    );
    let res = run_prepare(payload.as_bytes(), true, json!({}));
    assert_eq!(res["status"], "ok", "{res}");
    assert_eq!(
        res["column_values"][0][0],
        concat!(
            r#"{"a":{"k1":1,"k2":2},"b":"café 😀 \b\t\n\f\r\u0000\u001f","del":""#,
            "\x7f",
            r#"","z":[0,-0.0,1.0,1e+16,1e-05,18446744073709551616]}"#
        )
    );
}

#[test]
fn resource_budgets_fail_closed_including_deep_nesting_and_unused_nodes() {
    assert_eq!(
        run_prepare(b"[{\"a\":1}]", false, json!({"max_bytes": 4}))["code"],
        "byte_budget"
    );
    assert_eq!(
        run_prepare(b"[{},{}]", false, json!({"max_rows": 1}))["code"],
        "row_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":1,\"b\":2}]", false, json!({"max_columns": 1}))["code"],
        "column_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":1},{\"b\":2}]", false, json!({"max_cells": 3}))["code"],
        "cell_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":[1,2,3,4,5]}]", false, json!({"max_nodes": 5}))["code"],
        "node_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":{\"b\":1}}]", false, json!({"max_depth": 2}))["code"],
        "depth_budget"
    );
    assert_eq!(
        run_prepare(
            b"[{\"a\":\"abcdef\"}]",
            false,
            json!({"max_string_bytes": 5})
        )["code"],
        "string_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":256}]", false, json!({"max_int_bits": 8}))["code"],
        "int_bit_budget"
    );
    let huge_digits = format!("[{{\"a\":{}}}]", "9".repeat(4301));
    assert_eq!(
        run_prepare(huge_digits.as_bytes(), false, json!({}))["code"],
        "int_bit_budget"
    );
    assert_eq!(
        run_prepare(b"[{\"a\":[1,2,3]}]", false, json!({"max_work_units": 3}))["code"],
        "work_budget"
    );
    let mem_payload = format!(r#"[{{"a":"{}"}}]"#, "x".repeat(220));
    assert_eq!(
        run_prepare(
            mem_payload.as_bytes(),
            false,
            json!({"max_memory_bytes": 256})
        )["code"],
        "memory_budget"
    );
    assert_eq!(
        run_prepare(
            b"[{\"a\":\"abcdefgh\"}]",
            true,
            json!({"max_output_bytes": 128})
        )["code"],
        "output_budget"
    );

    let depth_128 = format!("[{{\"x\":{}{}}}]", "[".repeat(126), "]".repeat(126));
    let ok_deep = prepare_json_response(
        depth_128.as_bytes(),
        true,
        &JsonLimits {
            max_depth: 128,
            ..JsonLimits::default()
        },
    );
    assert!(ok_deep.is_ok(), "{ok_deep:?}");

    let depth_129 = format!("[{{\"x\":{}{}}}]", "[".repeat(127), "]".repeat(127));
    let err_deep = prepare_json_response(
        depth_129.as_bytes(),
        false,
        &JsonLimits {
            max_depth: 128,
            ..JsonLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(err_deep.kind, ErrorKind::Budget);
    assert_eq!(err_deep.code, "depth_budget");
}
