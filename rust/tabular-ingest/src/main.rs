use dataviz_tabular_ingest::{MAX_REQUEST_BYTES, process_bytes};
use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let response = match io::stdin()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut input)
    {
        Ok(_) => process_bytes(&input),
        Err(_) => b"{\"protocol\":1,\"status\":\"invalid\",\"code\":\"protocol_invalid\",\"message\":\"Failed reading stdin.\"}".to_vec(),
    };
    if io::stdout().write_all(&response).is_err() {
        std::process::exit(1);
    }
}
