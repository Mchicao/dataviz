use std::process::ExitCode;

use dataviz_query_compiler::{MAX_INPUT, compile_bytes};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT, compile_bytes)
}
