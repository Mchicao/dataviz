use std::process::ExitCode;

use dataviz_static_semantic_audit::{MAX_BYTES, execute_bytes};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_BYTES, execute_bytes)
}
