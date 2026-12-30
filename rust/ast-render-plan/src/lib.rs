mod compile;
mod format;
mod json;
mod py;
mod styles;
mod tables;
mod text;

pub use compile::compile;
pub use format::tableau as tableau_format;
pub use json::{parse, preflight};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_NODES: usize = 4_000_000;
pub const MAX_DEPTH: usize = 120;
pub const MAX_STRING: usize = 262_144;
pub const PROTOCOL: &str = "dataviz.ast_render_plan.v4";

pub fn error_bytes() -> Vec<u8> {
    br#"{"protocol":"dataviz.ast_render_plan.v4","status":"error"}"#.to_vec()
}

pub fn execute(input: &[u8]) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&compile(&parse(input)?)?)?;
    if bytes.len() > MAX_BYTES {
        return Err("output byte bound".into());
    }
    Ok(bytes)
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    execute(input).unwrap_or_else(|_| error_bytes())
}
