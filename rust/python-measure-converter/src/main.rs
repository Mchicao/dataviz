use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::thread;

const STACK_BYTES: usize = 256 * 1024 * 1024;

fn main() -> ExitCode {
    let mut input = Vec::new();
    let limit = dataviz_python_measure_converter::MAX_INPUT_BYTES as u64 + 1;
    if io::stdin().take(limit).read_to_end(&mut input).is_err() {
        return ExitCode::from(2);
    }
    let worker = thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || dataviz_python_measure_converter::run(&input));
    let Ok(output) = worker
        .map_err(|_| ())
        .and_then(|handle| handle.join().map_err(|_| ()))
    else {
        return ExitCode::from(4);
    };
    let mut stdout = io::stdout().lock();
    if stdout.write_all(&output).is_err() || stdout.flush().is_err() {
        return ExitCode::from(3);
    }
    ExitCode::SUCCESS
}
