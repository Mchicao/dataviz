use dataviz_motion_compiler::compile_request_bytes;
use dataviz_motion_compiler::protocol::HARD_MAX_INPUT_BYTES;
use std::io::{self, Read, Write};

fn main() {
    let stdin = io::stdin();
    let mut handle = stdin.take((HARD_MAX_INPUT_BYTES as u64) + 1);
    let mut buffer = Vec::new();
    let output = match handle.read_to_end(&mut buffer) {
        Ok(_) if buffer.len() > HARD_MAX_INPUT_BYTES => {
            dataviz_motion_compiler::protocol::encode_response("bounds", None)
        }
        Ok(_) => compile_request_bytes(&buffer),
        Err(_) => dataviz_motion_compiler::protocol::encode_response("invalid", None),
    };
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&output);
    let _ = stdout.flush();
}
