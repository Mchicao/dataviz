use super::*;

fn sample() -> Value {
    serde_json::from_str(concat!(
        r#"{"z":[null,true,0,-7,0.1,1e300,-2.5,5e-324,-0.0,12345678901234567890],"#,
        "\"a\":{\"ñ\":\"\\u0001\\\"\\\\\\n\u{7f}😀\"},",
        r#""e":1e-7,"f":1e16,"g":1.0}"#,
    ))
    .unwrap()
}

#[test]
fn canonical_json_matches_python_byte_for_byte() {
    let expected = concat!(
        "{\"a\":{\"ñ\":\"\\u0001\\\"\\\\\\n\u{7f}😀\"},",
        r#""e":1e-07,"f":1e+16,"g":1.0,"#,
        r#""z":[null,true,0,-7,0.1,1e+300,-2.5,5e-324,-0.0,12345678901234567890]}"#,
    );
    assert_eq!(
        String::from_utf8(canonical_json(&sample()).unwrap()).unwrap(),
        expected
    );
    assert_eq!(
        canonical_sha256(&sample()).unwrap(),
        "ba48c258e157cd94bd23da4a9aec40a0f445245d105b7a78ad7cdce79a9adbc6"
    );
}

#[test]
fn job_fingerprint_matches_python_and_unifies_equal_numbers() {
    assert_eq!(
        job_input_sha256(&sample()).unwrap(),
        "9f806785886169c04d56d0b88506485c4f0c9028337431a0f835510412becd24"
    );
    let fingerprint = |value: Value| job_input_sha256(&value).unwrap();
    assert_eq!(
        fingerprint(json!({"a": true})),
        fingerprint(json!({"a": 1.0}))
    );
    assert_eq!(fingerprint(json!({"a": 1})), fingerprint(json!({"a": 1.0})));
    assert_ne!(fingerprint(json!({"a": "1"})), fingerprint(json!({"a": 1})));
}

#[test]
fn runtime_tokens_match_python() {
    assert_eq!(
        runtime_materialization_token("ten\"ñ", "v😀", "12:(0,1)"),
        "6fb21fc9c708df6e0f6d09a78aa49a97dcf57cb647e6901705873eba82ff8dac"
    );
    assert_eq!(
        runtime_materialization_token("t\u{7f}", "v", "1:(0,1)"),
        "cae2bb8f6d644bf217592a350717d0ea77647a0056ef33d6b220675c005b566c"
    );
}

#[test]
fn advisory_keys_match_python() {
    assert_eq!(
        advisory_key("dataviz:lifecycle:tenant-a"),
        8_128_585_017_601_980_724
    );
    assert_eq!(
        advisory_key("dataviz:workspace-membership:tenant-a"),
        7_794_710_696_907_522_881
    );
}

#[test]
fn non_finite_numbers_are_rejected() {
    let overflow: Value = serde_json::from_str("[1e999]").unwrap();
    assert_eq!(canonical_json(&overflow).unwrap_err().status, 400);
    assert_eq!(job_input_sha256(&overflow).unwrap_err().status, 400);
}

#[test]
fn stored_numbers_keep_their_type_and_digest() {
    let cases = [
        ("1e16", "10000000000000000.0"),
        ("-1.5E+17", "-150000000000000000.0"),
        ("1.2345678901234568e16", "12345678901234568.0"),
        ("1.5e1", "15.0"),
        ("1e-7", "1e-7"),
        ("0.1", "0.1"),
        ("10000000000000000", "10000000000000000"),
        ("10000000000000000.0", "10000000000000000.0"),
    ];
    for (token, expected) in cases {
        let original: Value = serde_json::from_str(token).unwrap();
        let mut stored = original.clone();
        normalize_stored_numbers(&mut stored);
        assert_eq!(stored.to_string(), expected, "{token}");
        assert_eq!(
            canonical_json(&stored).unwrap(),
            canonical_json(&original).unwrap(),
            "{token}"
        );
    }
    let mut nested: Value =
        serde_json::from_str(r#"{"a":[-0.0,0e5,{"b":1e300}],"c":1e999}"#).unwrap();
    normalize_stored_numbers(&mut nested);
    assert_eq!(nested["a"][0].to_string(), "0.0");
    assert_eq!(nested["a"][1].to_string(), "0.0");
    assert_eq!(
        nested["a"][2]["b"].to_string(),
        format!("1{}.0", "0".repeat(300))
    );
    assert_eq!(canonical_json(&nested).unwrap_err().status, 400);
}
