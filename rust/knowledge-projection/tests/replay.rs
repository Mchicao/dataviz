#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        dataviz_knowledge_projection::handle_request(
            input,
            &dataviz_knowledge_projection::DEFAULT_BUDGET,
        )
    });
}
