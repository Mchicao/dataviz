use dataviz_knowledge_projection::{
    DEFAULT_BUDGET, ProjectionError, error_response, handle_request,
};
use std::io::{self, Read, Write};
use std::process::ExitCode;

fn respond() -> Vec<u8> {
    let mut input = Vec::new();
    let limit = DEFAULT_BUDGET.max_input_bytes as u64 + 1;
    match io::stdin().lock().take(limit).read_to_end(&mut input) {
        Ok(_) => handle_request(&input, &DEFAULT_BUDGET),
        Err(_) => error_response(&ProjectionError::invalid("io", "request could not be read")),
    }
}

fn main() -> ExitCode {
    let response = respond();
    let mut stdout = io::stdout().lock();
    if stdout
        .write_all(&response)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
