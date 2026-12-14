use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(dataviz_fidelity_gate::MAX_BYTES as u64 + 1)
        .read_to_end(&mut input);
    let output = if result.is_ok() {
        dataviz_fidelity_gate::execute_bytes(&input)
    } else {
        br#"{"protocol":"dataviz.fidelity_gate.v1","status":"error","code":"input_limit","message":"input read exceeded budget"}"#.to_vec()
    };
    let _ = io::stdout().lock().write_all(&output);
}
