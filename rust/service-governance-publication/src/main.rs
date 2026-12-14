use std::process::ExitCode;

use dataviz_service_governance_publication::{MAX_INPUT_BYTES, run};

const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

fn main() -> ExitCode {
    let worker = std::thread::Builder::new()
        .stack_size(WORKER_STACK_BYTES)
        .spawn(|| dataviz_stdio::serve(MAX_INPUT_BYTES, run));
    match worker.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        _ => ExitCode::from(4),
    }
}
