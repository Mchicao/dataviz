mod injection;

use injection::{sanitize_html, validate_dax_query, validate_sql_query};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_injection.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn oracle_error(message: &str) -> Value {
    envelope(
        "oracle_error",
        json!({
            "class": "InjectionError",
            "message": message,
        }),
    )
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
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
        _ => Ok(None),
    }
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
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
        "validate_sql_query" => {
            require_keys(obj, &["protocol", "op", "sql", "allow_write"])?;
            let sql = opt_str_field(obj, "sql")?;
            let allow_write = req_bool(obj, "allow_write")?;
            Ok(match validate_sql_query(sql, allow_write) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(message),
            })
        }
        "validate_dax_query" => {
            require_keys(obj, &["protocol", "op", "dax"])?;
            let dax = opt_str_field(obj, "dax")?;
            Ok(match validate_dax_query(dax) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(message),
            })
        }
        "sanitize_html" => {
            require_keys(obj, &["protocol", "op", "html"])?;
            let html = opt_str_field(obj, "html")?;
            Ok(match sanitize_html(html) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(message),
            })
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(req: Value) -> Value {
        let raw = serde_json::to_vec(&req).unwrap();
        serde_json::from_slice(&run(&raw)).unwrap()
    }

    #[test]
    fn rejects_duplicate_keys_and_trailing_data() {
        let dup = br#"{"protocol":"dataviz.service_injection.v1","op":"validate_dax_query","dax":"EVALUATE Sales","op":"validate_dax_query"}"#;
        let out: Value = serde_json::from_slice(&run(dup)).unwrap();
        assert_eq!(out["status"], "rejected");
        assert_eq!(out["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_injection.v1","op":"validate_dax_query","dax":"EVALUATE Sales"}{}"#;
        let out_trailing: Value = serde_json::from_slice(&run(trailing)).unwrap();
        assert_eq!(out_trailing["status"], "rejected");
        assert_eq!(out_trailing["reason"], "json_trailing_data");
    }

    #[test]
    fn validates_sql_boundaries() {
        let ok = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "  SELECT * FROM orders  ",
            "allow_write": false,
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"], "SELECT * FROM orders");

        let blocked_write = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "INSERT INTO orders VALUES (1)",
            "allow_write": false,
        }));
        assert_eq!(blocked_write["status"], "oracle_error");
        assert_eq!(blocked_write["class"], "InjectionError");

        let allowed_write = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "INSERT INTO orders VALUES (1)",
            "allow_write": true,
        }));
        assert_eq!(allowed_write["status"], "ok");

        let destructive = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "drop table orders",
            "allow_write": true,
        }));
        assert_eq!(destructive["status"], "oracle_error");
        assert_eq!(
            destructive["message"],
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden."
        );

        let stacked_upper = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "SELECT 1; DELETE FROM orders",
            "allow_write": true,
        }));
        assert_eq!(stacked_upper["status"], "oracle_error");
        assert_eq!(
            stacked_upper["message"],
            "Multi-statement stacked SQL queries are forbidden."
        );

        let stacked_lower = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": "SELECT 1; select 2",
            "allow_write": false,
        }));
        assert_eq!(stacked_lower["status"], "oracle_error");
        assert_eq!(
            stacked_lower["message"],
            "Multi-statement stacked SQL queries are forbidden."
        );

        let null_sql = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": null,
            "allow_write": false,
        }));
        assert_eq!(null_sql["status"], "oracle_error");
        assert_eq!(null_sql["message"], "SQL query must not be empty.");
    }

    #[test]
    fn validates_dax_and_sanitizes_html() {
        let dax_ok = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_dax_query",
            "dax": "\n EVALUATE Sales \t",
        }));
        assert_eq!(dax_ok["status"], "ok");
        assert_eq!(dax_ok["result"], "EVALUATE Sales");

        let dax_nul = call(json!({
            "protocol": PROTOCOL,
            "op": "validate_dax_query",
            "dax": "EVALUATE\0Sales",
        }));
        assert_eq!(dax_nul["status"], "oracle_error");
        assert_eq!(dax_nul["message"], "Null bytes in DAX query are forbidden.");

        let html_xss = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_html",
            "html": "<script\ntype='text/javascript'>alert(1)</script><div onclick=evil()><span data-url=\"j a v a s c r i p t:x()\">hi</span></div>",
        }));
        assert_eq!(html_xss["status"], "ok");
        assert_eq!(
            html_xss["result"],
            "alert(1)</script><div ><span data-url=\"forbidden-uri:x()\">hi</span></div>"
        );

        let html_non_str = call(json!({
            "protocol": PROTOCOL,
            "op": "sanitize_html",
            "html": null,
        }));
        assert_eq!(html_non_str["status"], "ok");
        assert_eq!(html_non_str["result"], "");
    }
}
