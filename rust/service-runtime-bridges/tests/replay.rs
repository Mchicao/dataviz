#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        let mut output = Vec::new();
        let _ = dataviz_service_runtime_bridges::run(input, &mut output);
        output
    });
}
