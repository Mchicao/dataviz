use std::process::ExitCode;

use dataviz_migration_planner::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
