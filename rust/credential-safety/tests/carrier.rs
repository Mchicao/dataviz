use dataviz_credential_safety::{
    UnsafeCarrier::{
        self, ExecutableSql, ForbiddenKey, NotAnObject, PrivateKey, SecretAssignment, Userinfo,
    },
    scan_carrier_text, scan_property_value, scan_request_strings, validate_safe_properties,
};
use serde_json::json;

fn check(cases: &[(&str, Option<UnsafeCarrier>)]) {
    for (text, expected) in cases {
        assert_eq!(scan_carrier_text(text).err(), *expected, "{text:?}");
    }
}

#[test]
fn detects_credentials_with_python_word_and_space_rules() {
    check(&[
        ("plain text", None),
        ("postgres://user:sample@host/db", Some(Userinfo)),
        ("http://host/path", None),
        ("http://a b:c@d", None),
        ("password=x", Some(SecretAssignment)),
        ("password = ", None),
        ("mypassword=x", None),
        ("mypassword=secret=1", Some(SecretAssignment)),
        ("password\u{a0}:\u{2003}x", Some(SecretAssignment)),
        ("API-KEY: v", Some(SecretAssignment)),
        ("apikey=v", Some(SecretAssignment)),
        ("Connection String=v", None),
        ("connection-string=v", Some(SecretAssignment)),
        ("\u{e9}token=1", None),
        ("tokenes=1", None),
        ("to\u{212a}en=1", Some(SecretAssignment)),
        ("\u{17f}ecret=1", Some(SecretAssignment)),
        ("d\u{17f}n:1", Some(SecretAssignment)),
        ("-----BEGIN RSA PRIVATE KEY-----", Some(PrivateKey)),
        ("-----BEGIN PRIVATE KEY-----", None),
        ("-----BEGIN A-B PRIVATE KEY-----", None),
    ]);
}

#[test]
fn detects_sql_with_python_gap_and_boundary_rules() {
    let gap = |size: usize| format!("select {} from x", "a".repeat(size));
    check(&[
        ("select a from b", Some(ExecutableSql)),
        ("SELECT a FROM b", Some(ExecutableSql)),
        ("selected from b", None),
        ("select\nfrom x", None),
        ("select;from x", None),
        (&gap(58), Some(ExecutableSql)),
        (&gap(59), None),
        ("Update the data set", Some(ExecutableSql)),
        ("\u{17f}elect a from b", Some(ExecutableSql)),
        ("in\u{17f}ert into x", Some(ExecutableSql)),
        ("delete fromage", None),
        ("select \u{1f600} from x", Some(ExecutableSql)),
        ("merge values", Some(ExecutableSql)),
        ("dropfrom", None),
        ("select\u{301} a from b", Some(ExecutableSql)),
        ("select a from\u{301} b", Some(ExecutableSql)),
        ("\u{301}select a from b", Some(ExecutableSql)),
        ("alter\u{200b}set", Some(ExecutableSql)),
        ("a\u{663}select x from y", None),
    ]);
}

#[test]
fn rejects_forbidden_keys_at_any_depth() {
    for value in [
        json!({"SQL": 1}),
        json!({"a": {"Query": null}}),
        json!({"a": [{"dsn": 1}]}),
        json!({"\u{17f}ql": 1}),
        json!({"to\u{212a}en": 1}),
    ] {
        assert_eq!(
            validate_safe_properties(&value),
            Err(ForbiddenKey),
            "{value}"
        );
        assert_eq!(scan_property_value(&value), Err(ForbiddenKey), "{value}");
    }
    assert_eq!(validate_safe_properties(&json!({"queries": 1})), Ok(()));
    assert_eq!(validate_safe_properties(&json!([])), Err(NotAnObject));
    assert_eq!(
        validate_safe_properties(&json!({"a": [1, "select a from b"]})),
        Err(ExecutableSql)
    );
}

#[test]
fn request_strings_include_keys_but_allow_contract_names() {
    assert_eq!(
        scan_request_strings(&json!({"query": {"a": [null, 1, "b"]}})),
        Ok(())
    );
    assert_eq!(
        scan_request_strings(&json!({"update the set": 1})),
        Err(ExecutableSql)
    );
    assert_eq!(
        scan_request_strings(&json!({"a": [{"b": "token: x"}]})),
        Err(SecretAssignment)
    );
}
