use std::process::ExitCode;

use dataviz_visual_origin_oracle::{MAX_INPUT_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_INPUT_BYTES, run)
}
