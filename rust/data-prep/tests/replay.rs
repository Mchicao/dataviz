use dataviz_data_prep::transform;
use serde_json::json;

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let request = serde_json::from_slice(input).unwrap();
        transform(&request).unwrap_or_else(|err| {
            let mut body = json!({"error": err.code, "message": err.message});
            if let Some(index) = err.step_index {
                body["step_index"] = json!(index);
            }
            serde_json::to_vec(&body).unwrap()
        })
    });
}
