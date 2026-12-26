use serde_json::Value;

pub fn finish_response(protocol: &str, response: &Value, max_output: usize) -> Vec<u8> {
    let encoded =
        serde_json::to_vec(response).unwrap_or_else(|_| rejection(protocol, "encode_error"));
    if encoded.len() > max_output {
        return rejection(protocol, "output_budget");
    }
    encoded
}

fn rejection(protocol: &str, reason: &str) -> Vec<u8> {
    let protocol = serde_json::Value::String(protocol.to_owned());
    format!(r#"{{"protocol":{protocol},"status":"rejected","reason":"{reason}"}}"#).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oversized_responses_become_a_rejection() {
        let response = json!({"value": "x".repeat(64)});
        assert_eq!(
            finish_response("demo.v1", &response, 1024),
            serde_json::to_vec(&response).unwrap()
        );
        assert_eq!(
            finish_response("demo.v1", &response, 16),
            br#"{"protocol":"demo.v1","status":"rejected","reason":"output_budget"}"#
        );
    }
}
