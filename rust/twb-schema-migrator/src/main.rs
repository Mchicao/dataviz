use std::process::ExitCode;

use dataviz_twb_schema_migrator::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
