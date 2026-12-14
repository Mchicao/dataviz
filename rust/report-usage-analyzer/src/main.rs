use std::process::ExitCode;

use dataviz_report_usage_analyzer::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
