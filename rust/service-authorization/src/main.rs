use std::process::ExitCode;

use dataviz_service_authorization::{MAX_REQUEST_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_REQUEST_BYTES, run)
}
