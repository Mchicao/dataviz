mod ask;
mod decomposition;
mod influencers;
mod input;
mod linalg;
mod stats;

use serde_json::{Value, json};

pub const PROTOCOL: &str = "dataviz.advanced_analytics.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub fn execute(request: &Value) -> Result<Value, &'static str> {
    let request = request.as_object().ok_or("invalid_request")?;
    match request.get("operation").and_then(Value::as_str) {
        Some("key_influencers") => influencers::run(request),
        Some("decomposition") => decomposition::run(request),
        Some("ask") => ask::run(request),
        _ => Err("unknown_operation"),
    }
}

pub fn run(bytes: &[u8]) -> Vec<u8> {
    let response = if bytes.len() > MAX_INPUT_BYTES {
        json!({"protocol": PROTOCOL, "status": "rejected", "reason": "input_budget"})
    } else {
        let limits = dataviz_json::Limits {
            max_depth: 32,
            max_nodes: 2_000_000,
            max_string: 4096,
            max_number_len: 64,
        };
        match dataviz_json::parse_with(bytes, &limits, &dataviz_json::Policy::DEFAULT) {
            Err(reason) => json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason}),
            Ok(request) => match execute(&request) {
                Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
                Err(reason) => {
                    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
                }
            },
        }
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_operations_and_malformed_input() {
        let output: Value = serde_json::from_slice(&run(br#"{"operation":"sql"}"#)).unwrap();
        assert_eq!(output["reason"], "unknown_operation");
        let output: Value = serde_json::from_slice(&run(b"{")).unwrap();
        assert_eq!(output["status"], "rejected");
    }

    #[test]
    fn key_influencers_recovers_a_planted_effect() {
        let mut rows = Vec::new();
        for (region, segment, yes, no) in [
            ("West", "Consumer", 80, 20),
            ("West", "Corporate", 60, 40),
            ("East", "Consumer", 40, 60),
            ("East", "Corporate", 20, 80),
            ("South", "Consumer", 41, 59),
            ("South", "Corporate", 19, 81),
        ] {
            rows.push(json!({"outcome": "Yes", "members": [region, segment], "count": yes}));
            rows.push(json!({"outcome": "No", "members": [region, segment], "count": no}));
        }
        let request = json!({"operation": "key_influencers", "factors": ["Region", "Segment"], "target": "Yes", "rows": rows});
        let result = execute(&request).unwrap();
        assert_eq!(result["model"]["converged"], true);
        let top = &result["influencers"][0];
        assert_eq!(top["member"], "West");
        assert_eq!(top["significant"], true);
        assert!(top["odds_ratio"].as_f64().unwrap() > 3.0);
        assert_eq!(result["segments"][0]["conditions"][0]["value"], "West");
    }

    #[test]
    fn separated_levels_fall_back_to_unadjusted_tests() {
        let rows = json!([
            {"outcome": true, "members": ["A"], "count": 30},
            {"outcome": false, "members": ["B"], "count": 30},
            {"outcome": true, "members": ["C"], "count": 15},
            {"outcome": false, "members": ["C"], "count": 15},
        ]);
        let request = json!({"operation": "key_influencers", "factors": ["Group"], "target": true, "rows": rows});
        let result = execute(&request).unwrap();
        let statuses = result["influencers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["status"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(statuses.contains(&"separated"));
    }
}
