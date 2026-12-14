#![forbid(unsafe_code)]

use pbip_exporter::model::MAX_INPUT_BYTES;
use pbip_exporter::process_bytes;
use std::io::{self, Read, Write};

fn main() {
    if std::env::args_os().nth(1).is_some() {
        let _ = io::stdout().write_all(
            b"{\"protocol\":\"dataviz.pbip_export.v1\",\"status\":\"error\",\"code\":\"invalid_input\",\"message\":\"unexpected command-line arguments\",\"value_error\":false}",
        );
        return;
    }
    let mut input = Vec::new();
    let response = match io::stdin()
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut input)
    {
        Ok(_) => process_bytes(&input),
        Err(_) => {
            b"{\"protocol\":\"dataviz.pbip_export.v1\",\"status\":\"error\",\"code\":\"invalid_input\",\"message\":\"stdin read failed\",\"value_error\":false}".to_vec()
        }
    };
    if io::stdout().write_all(&response).is_err() {
        std::process::exit(1);
    }
}
