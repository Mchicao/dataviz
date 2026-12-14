use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use serde_json::Value;

const SERVE_FLAG: &str = "--serve";

pub fn serve(max_input: usize, run: fn(&[u8]) -> Vec<u8>) -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(SERVE_FLAG)) {
        return serve_framed(io::stdin().lock(), io::stdout().lock(), max_input, run);
    }
    serve_with(io::stdin(), || io::stdout().lock(), max_input, run)
}

fn serve_with<W: Write>(
    input: impl Read,
    output: impl FnOnce() -> W,
    max_input: usize,
    run: impl FnOnce(&[u8]) -> Vec<u8>,
) -> ExitCode {
    let mut bytes = Vec::new();
    let limit = (max_input as u64).saturating_add(1);
    if input.take(limit).read_to_end(&mut bytes).is_err() {
        return ExitCode::from(2);
    }
    let response = run(&bytes);
    let mut stdout = output();
    if stdout.write_all(&response).is_err() || stdout.flush().is_err() {
        return ExitCode::from(3);
    }
    ExitCode::SUCCESS
}

fn serve_framed(
    mut input: impl Read,
    mut output: impl Write,
    max_input: usize,
    mut run: impl FnMut(&[u8]) -> Vec<u8>,
) -> ExitCode {
    loop {
        let request = match read_frame(&mut input, max_input) {
            Ok(Some(request)) => request,
            Ok(None) => return ExitCode::SUCCESS,
            Err(_) => return ExitCode::from(2),
        };
        if write_frame(&mut output, &run(&request)).is_err() {
            return ExitCode::from(3);
        }
    }
}

fn invalid_frame() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn read_frame(input: &mut impl Read, max_input: usize) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0_u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match input.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = usize::try_from(u32::from_be_bytes(header)).map_err(|_| invalid_frame())?;
    if length == 0 || length > max_input {
        return Err(invalid_frame());
    }
    let mut frame = vec![0; length];
    input.read_exact(&mut frame)?;
    Ok(Some(frame))
}

fn write_frame(output: &mut impl Write, response: &[u8]) -> io::Result<()> {
    let length = u32::try_from(response.len()).map_err(|_| invalid_frame())?;
    output.write_all(&length.to_be_bytes())?;
    output.write_all(response)?;
    output.flush()
}

pub fn finish_response(protocol: &str, response: &Value, max_output: usize) -> Vec<u8> {
    let encoded =
        serde_json::to_vec(response).unwrap_or_else(|_| rejection(protocol, "encode_error"));
    if encoded.len() > max_output {
        return rejection(protocol, "output_budget");
    }
    encoded
}

fn rejection(protocol: &str, reason: &str) -> Vec<u8> {
    let protocol = serde_json::Value::String(protocol.to_owned());
    format!(r#"{{"protocol":{protocol},"status":"rejected","reason":"{reason}"}}"#).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const MAX: usize = 16;

    fn upper(bytes: &[u8]) -> Vec<u8> {
        bytes.to_ascii_uppercase()
    }

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut bytes = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    fn framed(input: &[u8]) -> (ExitCode, Vec<u8>, usize) {
        let mut output = Vec::new();
        let mut calls = 0;
        let code = serve_framed(Cursor::new(input), &mut output, MAX, |bytes| {
            calls += 1;
            upper(bytes)
        });
        (code, output, calls)
    }

    struct BrokenWriter;

    impl Write for BrokenWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn one_shot_echoes_whole_input_without_framing() {
        let mut output = Vec::new();
        let code = serve_with(Cursor::new(b"abc".to_vec()), || &mut output, MAX, upper);
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(output, b"ABC");
    }

    #[test]
    fn one_shot_passes_budget_overflow_marker_to_run() {
        let mut seen = 0;
        let mut output = Vec::new();
        let code = serve_with(
            Cursor::new(vec![b'a'; MAX * 4]),
            || &mut output,
            MAX,
            |bytes: &[u8]| {
                seen = bytes.len();
                Vec::new()
            },
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(seen, MAX + 1);
        assert!(output.is_empty());
    }

    #[test]
    fn one_shot_reports_write_failure() {
        let code = serve_with(Cursor::new(b"abc".to_vec()), || BrokenWriter, MAX, upper);
        assert_eq!(code, ExitCode::from(3));
    }

    #[test]
    fn serve_answers_every_frame_in_order() {
        let mut input = frame(b"one");
        input.extend(frame(b"two"));
        input.extend(frame(&[b'x'; MAX]));
        let (code, output, calls) = framed(&input);
        let mut expected = frame(b"ONE");
        expected.extend(frame(b"TWO"));
        expected.extend(frame(&[b'X'; MAX]));
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(calls, 3);
        assert_eq!(output, expected);
    }

    #[test]
    fn serve_exits_cleanly_on_eof_before_any_frame() {
        let (code, output, calls) = framed(b"");
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(calls, 0);
        assert!(output.is_empty());
    }

    #[test]
    fn serve_rejects_oversized_frame_without_running() {
        let mut input = frame(b"ok");
        input.extend(((MAX + 1) as u32).to_be_bytes());
        input.extend(vec![b'a'; MAX + 1]);
        let (code, output, calls) = framed(&input);
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(calls, 1);
        assert_eq!(output, frame(b"OK"));
    }

    #[test]
    fn serve_rejects_header_larger_than_any_budget() {
        let (code, output, calls) = framed(&u32::MAX.to_be_bytes());
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(calls, 0);
        assert!(output.is_empty());
    }

    #[test]
    fn serve_rejects_zero_length_frame() {
        let (code, output, calls) = framed(&0_u32.to_be_bytes());
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(calls, 0);
        assert!(output.is_empty());
    }

    #[test]
    fn serve_rejects_truncated_header() {
        let mut input = frame(b"ok");
        input.extend([0, 0]);
        let (code, output, calls) = framed(&input);
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(calls, 1);
        assert_eq!(output, frame(b"OK"));
    }

    #[test]
    fn serve_rejects_truncated_body() {
        let mut input = 5_u32.to_be_bytes().to_vec();
        input.extend(b"abc");
        let (code, output, calls) = framed(&input);
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(calls, 0);
        assert!(output.is_empty());
    }

    #[test]
    fn serve_reports_write_failure() {
        let code = serve_framed(Cursor::new(frame(b"ok")), BrokenWriter, MAX, upper);
        assert_eq!(code, ExitCode::from(3));
    }

    #[test]
    fn serve_reads_headers_split_across_reads() {
        struct Trickle(Cursor<Vec<u8>>);

        impl Read for Trickle {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let end = buffer.len().min(1);
                self.0.read(&mut buffer[..end])
            }
        }

        let mut output = Vec::new();
        let code = serve_framed(Trickle(Cursor::new(frame(b"hi"))), &mut output, MAX, upper);
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(output, frame(b"HI"));
    }
}
