#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let envelope = match tableau_importer::import_request(input) {
            Ok(ast) => {
                serde_json::json!({"protocol": tableau_importer::PROTOCOL, "status": "ok", "source_ast": ast})
            }
            Err(code) => {
                serde_json::json!({"protocol": tableau_importer::PROTOCOL, "status": "rejected", "code": code})
            }
        };
        serde_json::to_vec(&envelope).unwrap()
    });
}
