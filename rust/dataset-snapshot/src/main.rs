use dataviz_dataset_snapshot::{MAX_INPUT_BYTES_HARD, process_bytes};
use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let response = match io::stdin()
        .take((MAX_INPUT_BYTES_HARD + 1) as u64)
        .read_to_end(&mut input)
    {
        Ok(_) => process_bytes(&input),
        Err(_) => b"{\"protocol\":1,\"status\":\"invalid\",\"code\":\"protocol_invalid\",\"message\":\"Failed reading stdin.\"}".to_vec(),
    };
    if io::stdout().write_all(&response).is_err() {
        std::process::exit(1);
    }
}
