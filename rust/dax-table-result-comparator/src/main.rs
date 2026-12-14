use std::process::ExitCode;

use dataviz_dax_table_result_comparator::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
