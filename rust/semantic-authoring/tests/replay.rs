#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        dataviz_semantic_authoring::handle_request(
            input,
            &dataviz_semantic_authoring::DEFAULT_BUDGET,
        )
    });
}
