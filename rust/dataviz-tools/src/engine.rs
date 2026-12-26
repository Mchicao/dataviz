use serde_json::Value;

use crate::cli::{Failure, Outcome};

pub fn call_engine(label: &str, request: Value, run: fn(&[u8]) -> Vec<u8>) -> Outcome<Value> {
    let encoded = serde_json::to_vec(&request)
        .map_err(|error| Failure::new(format!("{label} encoding failed: {error}")))?;
    drop(request);
    run_engine(label, &encoded, run)
}

pub fn run_engine(label: &str, encoded: &[u8], run: fn(&[u8]) -> Vec<u8>) -> Outcome<Value> {
    let response: Value = serde_json::from_slice(&run(encoded))
        .map_err(|error| Failure::new(format!("{label} invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let reason = response
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(Failure::new(format!("{label} rejected: {reason}")));
    }
    Ok(response)
}
