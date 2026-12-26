#[test]
fn recorded_lowerings_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        dataviz_dax_lowering::dax_lowering::compile_request(input).unwrap_or_default()
    });
}

#[test]
fn recorded_power_query_scans_keep_their_answers() {
    dataviz_replay::check(
        include_str!("power_query_replay.jsonl"),
        dataviz_dax_lowering::power_query_syntax::respond,
    );
}
