use std::process::ExitCode;

use dataviz_dax_query_generator::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
