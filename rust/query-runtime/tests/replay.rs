use dataviz_query_runtime::engine::execute_request;
use dataviz_query_runtime::protocol::{
    encode_error_response, encode_success_response, parse_request,
};

#[test]
fn recorded_requests_keep_their_answers() {
    dataviz_replay::check(include_str!("replay.jsonl"), |input| {
        parse_request(input)
            .and_then(|request| {
                let (columns, rows) = execute_request(&request)?;
                encode_success_response(&columns, &rows, request.limits.max_output_bytes)
            })
            .unwrap_or_else(|error| encode_error_response(&error))
    });
}
