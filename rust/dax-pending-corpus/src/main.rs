use std::process::ExitCode;

use dataviz_dax_pending_corpus::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
