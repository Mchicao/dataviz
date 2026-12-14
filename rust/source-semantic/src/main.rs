use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(dataviz_source_semantic::MAX_BYTES as u64 + 1)
        .read_to_end(&mut input);
    let output = if result.is_ok() {
        dataviz_source_semantic::execute_bytes(&input)
    } else {
        br#"{"protocol":"dataviz.source_semantic.v1","status":"error"}"#.to_vec()
    };
    let _ = io::stdout().lock().write_all(&output);
}
