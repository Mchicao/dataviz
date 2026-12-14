pub mod engine;
pub mod protocol;
pub mod scalar;
pub mod text;

use crate::engine::execute_request;
use crate::protocol::{encode_error_response, encode_success_response, parse_request};

pub fn execute_bytes(raw: &[u8]) -> Vec<u8> {
    let req = match parse_request(raw) {
        Ok(r) => r,
        Err(err) => return encode_error_response(&err),
    };
    let max_output_bytes = req.limits.max_output_bytes;
    match execute_request(&req) {
        Ok((columns, rows)) => match encode_success_response(&columns, &rows, max_output_bytes) {
            Ok(bytes) => bytes,
            Err(err) => encode_error_response(&err),
        },
        Err(err) => encode_error_response(&err),
    }
}
