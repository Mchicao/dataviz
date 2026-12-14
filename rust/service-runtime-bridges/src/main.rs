use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    if dataviz_service_runtime_bridges::run(io::stdin().lock(), io::stdout().lock()).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
