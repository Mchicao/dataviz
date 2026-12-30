use dataviz_service_runtime_bridges::{Error, PROTOCOL, execute};
use serde_json::json;

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let response = match execute(input) {
            Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
            Err(Error::Domain(class, message)) => {
                json!({"protocol": PROTOCOL, "status": "error", "class": class, "message": message})
            }
            Err(Error::Rejected(reason)) => {
                json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
            }
        };
        serde_json::to_vec(&response).unwrap()
    });
}
