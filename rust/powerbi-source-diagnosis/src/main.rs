use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(dataviz_powerbi_source_diagnosis::MAX_BYTES as u64 + 1)
        .read_to_end(&mut input);
    let output = if result.is_ok() {
        dataviz_powerbi_source_diagnosis::execute_bytes(&input)
    } else {
        br#"{"protocol":"dataviz.powerbi_source_diagnosis.v1","status":"error","code":"malformed_input"}"#.to_vec()
    };
    let _ = io::stdout().lock().write_all(&output);
}
