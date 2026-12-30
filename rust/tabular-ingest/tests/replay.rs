mod support;

use serde_json::Value;

#[test]
fn recorded_requests_keep_their_answers() {
    let mut protocol_only = 0;
    let mut checked = 0;
    for (index, line) in include_str!("replay.jsonl").lines().enumerate() {
        let record: Value = serde_json::from_str(line).unwrap();
        let raw = record["request"].as_str().unwrap();
        let typed = serde_json::from_str::<Value>(raw).ok().filter(|request| {
            request["protocol"] == 1
                && matches!(
                    request["op"].as_str(),
                    Some("read_csv" | "preview_csv" | "validate_schema" | "prepare_json")
                )
        });
        let expected: Value = serde_json::from_str(record["response"].as_str().unwrap()).unwrap();
        let Some(request) = typed else {
            assert!(matches!(
                expected["code"].as_str(),
                Some("unsupported_op" | "unsupported_protocol" | "protocol_invalid")
            ));
            protocol_only += 1;
            continue;
        };
        assert_eq!(
            support::run_json(&request),
            expected,
            "line {}: {}",
            index + 1,
            record["case"]
        );
        checked += 1;
    }
    assert_eq!(protocol_only, 4);
    assert!(checked >= 89);
}
