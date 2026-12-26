mod parser;

use roxmltree::{Document, ParsingOptions};
use serde_json::{Map, Value, json};

type Outcome<T> = Result<T, &'static str>;

pub const PROTOCOL: &str = "dataviz.tableau_parser.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 8;
pub const MAX_JSON_NODES: usize = 1_500_000;
const MAX_XML_NODES: u32 = 4_000_000;

fn envelope(status: &str, extra: Map<String, Value>) -> Value {
    let mut base = Map::new();
    base.insert("protocol".to_owned(), json!(PROTOCOL));
    base.insert("status".to_owned(), json!(status));
    base.extend(extra);
    Value::Object(base)
}

fn rejected(reason: &str) -> Vec<u8> {
    let mut extra = Map::new();
    extra.insert("reason".to_owned(), json!(reason));
    serde_json::to_vec(&envelope("rejected", extra)).unwrap_or_default()
}

fn require_keys(request: &Map<String, Value>, keys: &[&str]) -> Outcome<()> {
    if request.len() != keys.len() || !keys.iter().all(|key| request.contains_key(*key)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn xml_field<'a>(request: &'a Map<String, Value>, key: &str) -> Outcome<&'a str> {
    let value = request
        .get(key)
        .and_then(Value::as_str)
        .ok_or("bad_xml_field")?;
    if value.len() > MAX_XML_BYTES {
        return Err("xml_budget");
    }
    Ok(value)
}

fn parse_xml(text: &str) -> Outcome<Document<'_>> {
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XML_NODES,
        ..ParsingOptions::default()
    };
    Document::parse_with_options(text, options).map_err(|error| match error {
        roxmltree::Error::DtdDetected => "xml_dtd_forbidden",
        roxmltree::Error::NodesLimitReached => "xml_node_budget",
        _ => "malformed_xml",
    })
}

fn handle(input: &[u8]) -> Outcome<Value> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("request_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_XML_BYTES,
        max_number_len: 4400,
    };
    let parsed = dataviz_json::parse(input, &limits)?;
    let request = parsed.as_object().ok_or("bad_request")?;
    if request.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let op = request
        .get("op")
        .and_then(Value::as_str)
        .ok_or("bad_operation")?;
    if op != "workbook_ir" {
        return Err("unsupported_operation");
    }
    require_keys(request, &["protocol", "op", "xml"])?;
    let document = parse_xml(xml_field(request, "xml")?)?;
    Ok(parser::workbook_ir(document.root_element()))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    match handle(input) {
        Ok(result) => {
            let mut extra = Map::new();
            extra.insert("result".to_owned(), result);
            match serde_json::to_vec(&envelope("ok", extra)) {
                Ok(bytes) if bytes.len() <= MAX_OUTPUT_BYTES => bytes,
                Ok(_) => rejected("response_budget"),
                Err(_) => rejected("response_encoding"),
            }
        }
        Err(reason) => rejected(reason),
    }
}
