use dataviz_web_numeric_oracle::{MAX_REQUEST_BYTES, handle};
use std::io::{Read, Write};
use std::process::ExitCode;

const STACK_BYTES: usize = 64 * 1024 * 1024;

fn main() -> ExitCode {
    let mut input = Vec::new();
    let limit = u64::try_from(MAX_REQUEST_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    if std::io::stdin()
        .lock()
        .take(limit)
        .read_to_end(&mut input)
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let Ok(worker) = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || handle(&input))
    else {
        return ExitCode::FAILURE;
    };
    let Ok(output) = worker.join() else {
        return ExitCode::FAILURE;
    };
    if output.is_empty() {
        return ExitCode::FAILURE;
    }
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&output)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
