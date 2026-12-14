use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(dataviz_tableau_formula::MAX_INPUT_BYTES + 1)
        .read_to_end(&mut input);
    let output = if result.is_ok() && input.len() as u64 <= dataviz_tableau_formula::MAX_INPUT_BYTES
    {
        dataviz_tableau_formula::execute_bytes(&input)
    } else {
        serde_json::to_vec(&serde_json::json!({
            "protocol": dataviz_tableau_formula::PROTOCOL,
            "status": "error",
            "code": "invalid"
        }))
        .unwrap_or_default()
    };
    let _ = io::stdout().lock().write_all(&output);
}
