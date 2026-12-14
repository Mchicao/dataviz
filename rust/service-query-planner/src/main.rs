use std::process::ExitCode;

use dataviz_service_query_planner::{MAX_REQUEST_BYTES, run};

fn main() -> ExitCode {
    dataviz_stdio::serve(MAX_REQUEST_BYTES, run)
}
