mod compile;
mod format;
mod json;
mod py;
mod tables;
mod text;

pub use compile::compile;
pub use json::{parse, preflight};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
pub const MAX_DEPTH: usize = 64;
pub const MAX_STRING: usize = 65_536;
pub const PROTOCOL: &str = "dataviz.ast_render_plan.v4";

pub fn error_bytes() -> Vec<u8> {
    br#"{"protocol":"dataviz.ast_render_plan.v4","status":"error"}"#.to_vec()
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let output = parse(input)
        .and_then(|request| compile(&request))
        .and_then(|value| Ok(serde_json::to_vec(&value)?));
    match output {
        Ok(bytes) if bytes.len() <= MAX_BYTES => bytes,
        _ => error_bytes(),
    }
}
