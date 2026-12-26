#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(
        include_str!("replay.jsonl"),
        dataviz_validate_pbip_output::execute_bytes,
    );
}
