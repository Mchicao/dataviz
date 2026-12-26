use dataviz_motion_compiler::compile::{MotionError, compile};
use dataviz_motion_compiler::request::SpecDto;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: i64,
    font_family: String,
    spec: SpecDto,
    snapshot_json: String,
}

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        assert!(input.len() <= 8 * 1024 * 1024);
        let error = match serde_json::from_slice::<Request>(input) {
            Ok(req) if req.protocol == 1 => {
                compile(&req.spec, &req.snapshot_json, &req.font_family)
                    .err()
                    .expect("a rejected motion compiled successfully")
            }
            _ => MotionError::Invalid,
        };
        let status = match error {
            MotionError::Invalid => "invalid",
            MotionError::Unsupported => "unsupported",
            MotionError::Bounds => "bounds",
        };
        serde_json::to_vec(&json!({"protocol": 1, "status": status})).unwrap()
    });
}
