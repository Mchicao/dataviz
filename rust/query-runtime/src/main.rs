use dataviz_query_runtime::execute_bytes;
use dataviz_query_runtime::protocol::{HARD_MAX_INPUT_BYTES, RuntimeError, encode_error_response};
use std::io::{self, Read, Write};

fn main() {
    let stdin = io::stdin();
    let mut handle = stdin.take((HARD_MAX_INPUT_BYTES as u64) + 1);
    let mut buf = Vec::new();
    let out = match handle.read_to_end(&mut buf) {
        Ok(_) if buf.len() > HARD_MAX_INPUT_BYTES => encode_error_response(
            &RuntimeError::resource_limit("stdin input exceeds hard byte limit"),
        ),
        Ok(_) => execute_bytes(&buf),
        Err(err) => encode_error_response(&RuntimeError::invalid_request(format!(
            "failed to read stdin: {err}"
        ))),
    };
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&out);
    let _ = stdout.flush();
}
