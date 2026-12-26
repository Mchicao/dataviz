mod ask;
mod decomposition;
mod influencers;
mod input;
mod linalg;
mod plan;
mod stats;

use serde_json::{Value, json};

pub const PROTOCOL: &str = "dataviz.advanced_analytics.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub fn execute(request: &Value) -> Result<Value, &'static str> {
    let request = request.as_object().ok_or("invalid_request")?;
    match request.get("operation").and_then(Value::as_str) {
        Some("plan") => plan::run(request),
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
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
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
    fn wide_models_bin_observations_before_counting_levels() {
        let factors = (0..12).map(|i| format!("f{i}")).collect::<Vec<_>>();
        let rows = (0..1024)
            .map(|i| {
                let mut members = (0..10).map(|bit| (i >> bit) & 1).collect::<Vec<_>>();
                members.extend([1, i]);
                json!({"outcome": i % 2 == 0, "members": members, "count": 1})
            })
            .collect::<Vec<_>>();
        let mut request = json!({"operation": "key_influencers", "factors": factors,
            "numeric_factors": ["f11"], "target": true, "rows": rows});
        let result = execute(&request).unwrap();
        assert_eq!(result["total"], 1024.0);
        assert_eq!(result["constant_factors"], json!(["f10"]));
        assert_eq!(
            result["numeric_factors"][0]["cut_points"],
            json!([255.0, 511.0, 767.0])
        );
        assert_eq!(result["influencers"].as_array().unwrap().len(), 24);
        request["numeric_factors"] = json!([]);
        assert_eq!(execute(&request), Err("too_many_levels"));
        request["factors"]
            .as_array_mut()
            .unwrap()
            .push(json!("f12"));
        assert_eq!(execute(&request), Err("invalid_factors"));
    }

    #[test]
    fn quartiles_weight_counts_keep_ties_and_preserve_missing_values() {
        let mut request = json!({"operation": "key_influencers", "factors": ["cost"],
        "numeric_factors": ["cost"], "target": true, "rows": [
            {"outcome": true, "members": [1], "count": 30},
            {"outcome": false, "members": [1], "count": 40},
            {"outcome": false, "members": [2], "count": 5},
            {"outcome": true, "members": [3], "count": 25},
            {"outcome": true, "members": [null], "count": 20},
            {"outcome": null, "members": [100], "count": 500}
        ]});
        let result = execute(&request).unwrap();
        assert_eq!(
            result["numeric_factors"][0]["cut_points"],
            json!([1.0, 2.0])
        );
        let levels = result["influencers"].as_array().unwrap();
        assert_eq!(levels.len(), 4);
        assert!(
            levels
                .iter()
                .any(|i| i["member"] == "≤ 1" && i["count"] == 70.0)
        );
        assert!(
            levels
                .iter()
                .any(|i| i["member"].is_null() && i["count"] == 20.0)
        );
        request["rows"][0]["members"][0] = json!("1");
        assert_eq!(execute(&request), Err("invalid_numeric_member"));
    }

    #[test]
    fn parameter_and_row_limits_apply_before_fitting() {
        let mut rows = Vec::new();
        for i in 0..129 {
            for outcome in [true, false] {
                rows.push(json!({"outcome": outcome, "members": [i, i], "count": 10}));
            }
        }
        let mut request = json!({"operation": "key_influencers", "factors": ["a", "b"], "target": true, "rows": rows});
        assert_eq!(execute(&request), Err("too_many_levels"));
        request["rows"] = Value::Array(vec![Value::Null; 50_001]);
        assert_eq!(execute(&request), Err("too_many_rows"));
    }
}
