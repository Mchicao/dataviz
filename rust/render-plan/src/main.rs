use std::io::{self, Read, Write};

fn main() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(dataviz_render_plan::MAX_BYTES as u64 + 1)
        .read_to_end(&mut input);
    let output = if result.is_ok() {
        dataviz_render_plan::execute_bytes(&input)
    } else {
        br#"{"protocol":"dataviz.render_plan.v1","status":"error"}"#.to_vec()
    };
    let _ = io::stdout().lock().write_all(&output);
}
