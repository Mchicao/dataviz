use std::io::{Read, Write};
use std::process::ExitCode;

use hyper_boundary::embedded::{DecodeError, MAX_EXPRESSION_BYTES, render_status, respond};

fn main() -> ExitCode {
    let mut input = Vec::new();
    let response = match std::io::stdin()
        .lock()
        .take(MAX_EXPRESSION_BYTES as u64 + 1)
        .read_to_end(&mut input)
    {
        Ok(_) => respond(&input),
        Err(_) => render_status(DecodeError::Invalid),
    };
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&response)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
