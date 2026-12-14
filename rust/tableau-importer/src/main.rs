use std::io::{self, Read, Write};

use serde_json::json;
use tableau_importer::{MAX_OUTPUT_BYTES, MAX_REQUEST_BYTES, PROTOCOL, import_request};

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len().saturating_add(bytes.len()) > MAX_OUTPUT_BYTES {
            return Err(io::Error::other("output_limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn run() {
    let mut input = Vec::new();
    let result = io::stdin()
        .take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut input)
        .map_err(|_| "io")
        .and_then(|_| {
            if input.len() > MAX_REQUEST_BYTES {
                Err("input_limit")
            } else {
                import_request(&input)
            }
        });
    let envelope = match result {
        Ok(source_ast) => json!({"protocol": PROTOCOL, "status": "ok", "source_ast": source_ast}),
        Err(code) => json!({"protocol": PROTOCOL, "status": "rejected", "code": code}),
    };
    let mut output = Output(Vec::new());
    if serde_json::to_writer(&mut output, &envelope).is_err() {
        output.0.clear();
        let _ = serde_json::to_writer(
            &mut output,
            &json!({"protocol": PROTOCOL, "status": "rejected", "code": "output_limit"}),
        );
    }
    let _ = io::stdout().lock().write_all(&output.0);
}

fn main() {
    let worker = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(run);
    if worker.is_err() || worker.is_ok_and(|worker| worker.join().is_err()) {
        std::process::exit(1);
    }
}
