#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        serde_json::to_vec(&dataviz_core_pbi_analyzers::process(input)).unwrap()
    });
}
