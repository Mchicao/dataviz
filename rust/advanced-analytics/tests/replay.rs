use dataviz_advanced_analytics::{PROTOCOL, execute};
use serde_json::json;

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let limits = dataviz_json::Limits {
            max_depth: 32,
            max_nodes: 2_000_000,
            max_string: 4096,
            max_number_len: 64,
        };
        let request = dataviz_json::parse(input, &limits).unwrap();
        let response = match execute(&request) {
            Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
            Err(reason) => json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason}),
        };
        serde_json::to_vec(&response).unwrap()
    });
}
