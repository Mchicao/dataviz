use serde::Deserialize;
use serde_json::json;

pub mod parser;
pub use parser::{Error, Kind, Node, parse as parse_raw};

#[cfg(test)]
mod tests;

pub const PROTOCOL: &str = "dataviz.power_query_syntax.v1";
pub const REQUEST_BYTES: usize = 1024 * 1024;
pub const RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const STACK_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: String,
    source: String,
}

pub fn parse_source(source: &str) -> Result<Vec<parser::Node>, &'static str> {
    let owned = source.to_owned();
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || parser::parse(&owned))
        .map_err(|_| "parser_failed")?
        .join()
        .map_err(|_| "parser_failed")?
        .map_err(parser::Error::code)
}

fn parse_request(bytes: &[u8]) -> Result<Vec<parser::Node>, &'static str> {
    if bytes.len() > REQUEST_BYTES {
        return Err("request_budget");
    }
    let request: Request = serde_json::from_slice(bytes).map_err(|_| "invalid_request")?;
    if request.protocol != PROTOCOL {
        return Err("invalid_request");
    }
    parse_source(&request.source)
}

pub fn respond(bytes: &[u8]) -> Vec<u8> {
    let response = match parse_request(bytes) {
        Ok(nodes) => json!({"protocol": PROTOCOL, "status": "ok", "nodes": nodes}),
        Err(reason) => json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason}),
    };
    dataviz_response::finish_response(PROTOCOL, &response, RESPONSE_BYTES)
}

#[cfg(test)]
fn run(bytes: &[u8]) -> Vec<u8> {
    respond(bytes)
}
