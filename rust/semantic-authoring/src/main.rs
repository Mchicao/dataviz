use dataviz_semantic_authoring::{DEFAULT_BUDGET, EngineError, error_response, handle_request};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

fn respond() -> Vec<u8> {
    let mut input = Vec::new();
    let limit = DEFAULT_BUDGET.max_input_bytes as u64 + 1;
    match io::stdin().lock().take(limit).read_to_end(&mut input) {
        Ok(_) => handle_request(&input, &DEFAULT_BUDGET),
        Err(_) => error_response(&EngineError::invalid("io", "request could not be read")),
    }
}

fn main() -> ExitCode {
    let worker = std::thread::Builder::new()
        .stack_size(WORKER_STACK_BYTES)
        .spawn(respond);
    let Ok(Ok(response)) = worker.map(|handle| handle.join()) else {
        return ExitCode::FAILURE;
    };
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
