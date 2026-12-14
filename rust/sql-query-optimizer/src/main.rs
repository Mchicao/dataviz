use std::io::{self, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut input = Vec::new();
    let limit = dataviz_sql_query_optimizer::MAX_INPUT_BYTES as u64 + 1;
    if io::stdin().take(limit).read_to_end(&mut input).is_err() {
        return ExitCode::from(2);
    }
    let output = dataviz_sql_query_optimizer::run(&input);
    let mut stdout = io::stdout().lock();
    if stdout.write_all(&output).is_err() || stdout.flush().is_err() {
        return ExitCode::from(3);
    }
    ExitCode::SUCCESS
}
