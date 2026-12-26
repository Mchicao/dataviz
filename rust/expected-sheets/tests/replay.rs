use dataviz_expected_sheets::normalizar;
use serde_json::json;

#[test]
fn recorded_requests_keep_their_answers() {
    const PROTOCOL: &str = "dataviz.expected_sheets.v1";
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let limits = dataviz_json::Limits {
            max_depth: 32,
            max_nodes: 500_000,
            max_string: 24 * 1024 * 1024,
            max_number_len: 4400,
        };
        assert!(input.len() <= limits.max_string);
        let request = dataviz_json::parse(input, &limits).unwrap();
        assert_eq!(request.as_object().unwrap().len(), 3);
        assert_eq!(request["protocol"], PROTOCOL);
        assert_eq!(request["op"], "normalizar");
        let name = normalizar(request["nombre"].as_str().unwrap());
        let response = json!({"protocol": PROTOCOL, "status": "ok", "normalizado": name});
        serde_json::to_vec(&response).unwrap()
    });
}
