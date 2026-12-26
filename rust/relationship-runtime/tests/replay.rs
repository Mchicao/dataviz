#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(
        include_str!("replay.jsonl"),
        dataviz_relationship_runtime::execute_bytes,
    );
}
