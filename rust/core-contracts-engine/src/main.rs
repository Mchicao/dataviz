use dataviz_core_contracts_engine::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, process, rejection};
use std::io::{self, Read, Write};

#[derive(Default)]
struct BoundedOutput(Vec<u8>);

impl Write for BoundedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_RESPONSE_BYTES - self.0.len() {
            return Err(io::Error::other("response byte limit exceeded"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut input)?;
    let mut output = BoundedOutput::default();
    let stdout = io::stdout().lock();
    if serde_json::to_writer(&mut output, &process(&input)).is_err() {
        serde_json::to_writer(stdout, &rejection("budget_exceeded"))?;
    } else {
        let mut stdout = stdout;
        stdout.write_all(&output.0)?;
    }
    Ok(())
}
