mod rls;

use rls::{
    ContractOutcome, ContractViolation, validate_role_contract, validate_sql_tenant_predicate,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_rls.v1";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = MAX_REQUEST_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn contract_error(violation: ContractViolation) -> Value {
    envelope(
        "contract_error",
        json!({
            "error_class": "RLSContractError",
            "error_code": "RLS_CONTRACT_VIOLATION",
            "status_code": 400,
            "reason": violation.reason,
            "message": violation.message,
        }),
    )
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    let Some(s) = val.as_str() else {
        return Err("bad_string_field");
    };
    if s.len() > MAX_STRING {
        return Err("string_budget");
    }
    Ok(s)
}

fn opt_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    match val {
        Value::String(s) => {
            if s.len() > MAX_STRING {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        Value::Null => Ok(None),
        _ => Err("bad_string_field"),
    }
}

fn any_or_str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    match val {
        Value::String(s) => {
            if s.len() > MAX_STRING {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        _ => Ok(None),
    }
}

fn outcome_to_response<T>(
    outcome: Result<T, ContractOutcome>,
    ok_builder: impl FnOnce(T) -> Value,
) -> Result<Value, &'static str> {
    match outcome {
        Ok(value) => Ok(envelope("ok", json!({"result": ok_builder(value)}))),
        Err(ContractOutcome::Violation(violation)) => Ok(contract_error(violation)),
        Err(ContractOutcome::Rejected(reason)) => Err(reason),
    }
}

fn execute_with_limits(input: &[u8], max_request_bytes: usize) -> Result<Value, &'static str> {
    if input.len() > max_request_bytes {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "validate_role_contract" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "role_name",
                    "table_name",
                    "filter_expression",
                    "tenant_key_column",
                    "expected_tenant_id",
                ],
            )?;
            let role_name = req_str_field(obj, "role_name")?;
            let table_name = req_str_field(obj, "table_name")?;
            let filter_expression = req_str_field(obj, "filter_expression")?;
            let tenant_key_column = req_str_field(obj, "tenant_key_column")?;
            let expected_tenant_id = opt_str_field(obj, "expected_tenant_id")?;
            let outcome = validate_role_contract(
                role_name,
                table_name,
                filter_expression,
                tenant_key_column,
                expected_tenant_id,
            );
            outcome_to_response(outcome, |()| json!({"valid": true}))
        }
        "validate_sql_tenant_predicate" => {
            require_keys(obj, &["protocol", "op", "sql_predicate", "tenant_column"])?;
            let sql_predicate = any_or_str_field(obj, "sql_predicate")?;
            let tenant_column = req_str_field(obj, "tenant_column")?;
            let outcome = validate_sql_tenant_predicate(sql_predicate, tenant_column);
            outcome_to_response(outcome, |cleaned| json!({"cleaned": cleaned}))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run_with_budgets(
    input: &[u8],
    max_request_bytes: usize,
    max_response_bytes: usize,
) -> Vec<u8> {
    let response = match execute_with_limits(input, max_request_bytes) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, max_response_bytes)
}

pub fn run(input: &[u8]) -> Vec<u8> {
    run_with_budgets(input, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(req: Value) -> Value {
        let raw = serde_json::to_vec(&req).unwrap();
        serde_json::from_slice(&run(&raw)).unwrap()
    }

    #[test]
    fn rejects_duplicate_keys_trailing_data_non_finite_and_nesting() {
        let dup = br#"{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":"tenant_id = 'a'","tenant_column":"tenant_id","op":"validate_sql_tenant_predicate"}"#;
        let out_dup: Value = serde_json::from_slice(&run(dup)).unwrap();
        assert_eq!(out_dup["status"], "rejected");
        assert_eq!(out_dup["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":"tenant_id = 'a'","tenant_column":"tenant_id"}{}"#;
        let out_trailing: Value = serde_json::from_slice(&run(trailing)).unwrap();
        assert_eq!(out_trailing["status"], "rejected");
        assert_eq!(out_trailing["reason"], "json_trailing_data");

        let nan_payload = br#"{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":NaN,"tenant_column":"tenant_id"}"#;
        let out_nan: Value = serde_json::from_slice(&run(nan_payload)).unwrap();
        assert_eq!(out_nan["status"], "rejected");
        assert_eq!(out_nan["reason"], "json_unexpected_token");

        let inf_float = br#"{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":1e500,"tenant_column":"tenant_id"}"#;
        let out_inf: Value = serde_json::from_slice(&run(inf_float)).unwrap();
        assert_eq!(out_inf["status"], "rejected");
        assert_eq!(out_inf["reason"], "json_bad_number");

        let mut nested = String::from(
            r#"{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","tenant_column":"tenant_id","sql_predicate":"#,
        );
        for _ in 0..70 {
            nested.push('[');
        }
        nested.push('1');
        for _ in 0..70 {
            nested.push(']');
        }
        nested.push('}');
        let out_nested: Value = serde_json::from_slice(&run(nested.as_bytes())).unwrap();
        assert_eq!(out_nested["status"], "rejected");
        assert_eq!(out_nested["reason"], "json_depth_budget");
    }

    #[test]
    fn enforces_request_and_response_byte_budgets() {
        let req = serde_json::to_vec(&json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_tenant_predicate",
            "sql_predicate": "tenant_id = 't1'",
            "tenant_column": "tenant_id",
        }))
        .unwrap();
        let over_req: Value = serde_json::from_slice(&run_with_budgets(&req, 16, 4096)).unwrap();
        assert_eq!(over_req["status"], "rejected");
        assert_eq!(over_req["reason"], "input_budget");

        let over_resp: Value = serde_json::from_slice(&run_with_budgets(&req, 4096, 32)).unwrap();
        assert_eq!(over_resp["status"], "rejected");
        assert_eq!(over_resp["reason"], "output_budget");
    }

    #[test]
    fn validates_role_contract_parity() {
        let valid = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_role_contract",
            "role_name": "tenant_reader",
            "table_name": "orders",
            "filter_expression": "  [TENANT_ID] = USERPRINCIPALNAME()  ",
            "tenant_key_column": "tenant_id",
            "expected_tenant_id": "t-123",
        }));
        assert_eq!(valid["status"], "ok");
        assert_eq!(valid["result"], json!({"valid": true}));

        let null_byte = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_role_contract",
            "role_name": "r1",
            "table_name": "orders",
            "filter_expression": "tenant_id = 'a\u{0000}b'",
            "tenant_key_column": "tenant_id",
            "expected_tenant_id": "t-123",
        }));
        assert_eq!(null_byte["status"], "contract_error");
        assert_eq!(null_byte["error_code"], "RLS_CONTRACT_VIOLATION");
        assert_eq!(null_byte["status_code"], 400);
        assert_eq!(null_byte["reason"], "null_byte");

        for expr in [
            "tenant_id = '1' OR 1=1",
            "tenant_id = '1' OR 0 = 0",
            "tenant_id = '1' OR 7 = 8",
            "tenant_id = '1' OR TRUE",
            "tenant_id = '1' OR true()",
            "tenant_id = '1' -- comment",
            "tenant_id = '1' \x2f\x2a comment \x2a\x2f",
            "tenant_id = '1' \x2f\x2f comment",
            "x'a'='a'x AND tenant_id = '1'",
        ] {
            let blocked = call(json!({
                "protocol": PROTOCOL,
                "op": "validate_role_contract",
                "role_name": "r1",
                "table_name": "orders",
                "filter_expression": expr,
                "tenant_key_column": "tenant_id",
                "expected_tenant_id": "t-123",
            }));
            assert_eq!(blocked["status"], "contract_error");
            assert_eq!(blocked["reason"], "bypass_predicate");
        }

        let quoted_literal = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_role_contract",
            "role_name": "r1",
            "table_name": "orders",
            "filter_expression": "tenant_id = '1' AND 'a'='a'",
            "tenant_key_column": "tenant_id",
            "expected_tenant_id": "t-123",
        }));
        assert_eq!(quoted_literal["status"], "ok");

        let missing_col = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_role_contract",
            "role_name": "r1",
            "table_name": "orders",
            "filter_expression": "region = 'west'",
            "tenant_key_column": "tenant_id",
            "expected_tenant_id": "t-123",
        }));
        assert_eq!(missing_col["status"], "contract_error");
        assert_eq!(missing_col["reason"], "missing_tenant_column");
    }

    #[test]
    fn validates_sql_tenant_predicate_parity() {
        let valid = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_tenant_predicate",
            "sql_predicate": "  \"Tenant_Id\" = 't1' AND true_flag = 1  ",
            "tenant_column": "tenant_id",
        }));
        assert_eq!(valid["status"], "ok");
        assert_eq!(
            valid["result"]["cleaned"],
            "\"Tenant_Id\" = 't1' AND true_flag = 1"
        );

        let non_str = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_tenant_predicate",
            "sql_predicate": null,
            "tenant_column": "tenant_id",
        }));
        assert_eq!(non_str["status"], "contract_error");
        assert_eq!(non_str["reason"], "empty_sql_predicate");

        let bypass = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_tenant_predicate",
            "sql_predicate": "tenant_id = 't1' OR 1 = 1",
            "tenant_column": "tenant_id",
        }));
        assert_eq!(bypass["status"], "contract_error");
        assert_eq!(bypass["reason"], "sql_bypass_predicate");
        assert_eq!(
            bypass["message"],
            "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."
        );

        let missing_col = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_tenant_predicate",
            "sql_predicate": "org_id = 't1'",
            "tenant_column": "tenant_id",
        }));
        assert_eq!(missing_col["status"], "contract_error");
        assert_eq!(missing_col["reason"], "sql_missing_tenant_column");
    }
}
