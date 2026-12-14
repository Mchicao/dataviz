use std::process::ExitCode;

use dataviz_powerbi_ir_compiler::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
