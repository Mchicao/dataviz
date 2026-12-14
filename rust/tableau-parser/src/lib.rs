mod parser;
mod py;

use roxmltree::{Document, ParsingOptions};
use serde_json::{Map, Value, json};

use parser::DatasourceMap;
use py::Outcome;

pub const PROTOCOL: &str = "dataviz.tableau_parser.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 8;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_DATASOURCES: usize = 65_536;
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

fn datasource_map(value: Option<&Value>) -> Outcome<DatasourceMap> {
    let object = value
        .and_then(Value::as_object)
        .ok_or("bad_datasource_map")?;
    if object.len() > MAX_DATASOURCES {
        return Err("datasource_map_budget");
    }
    object
        .iter()
        .map(|(key, item)| {
            item.as_str()
                .map(|caption| (key.clone(), caption.to_owned()))
                .ok_or("bad_datasource_map")
        })
        .collect()
}

fn workbook_operation(request: &Map<String, Value>, op: &str) -> Outcome<Value> {
    let keys: &[&str] = if op == "workbook_ir" {
        &["protocol", "op", "xml", "typed"]
    } else {
        &["protocol", "op", "xml"]
    };
    require_keys(request, keys)?;
    let document = parse_xml(xml_field(request, "xml")?)?;
    let root = document.root_element();
    Ok(match op {
        "datasources" => json!(parser::datasources(root)),
        "detailed_datasources" => json!(parser::detailed_datasources(root)),
        "dashboards_structure" => json!(parser::dashboards_structure(root)),
        _ => {
            let typed = request
                .get("typed")
                .and_then(Value::as_bool)
                .ok_or("bad_typed_flag")?;
            parser::workbook_ir(root, typed)?
        }
    })
}

fn worksheet_operation(request: &Map<String, Value>) -> Outcome<Value> {
    require_keys(
        request,
        &[
            "protocol",
            "op",
            "worksheet_xml",
            "datasources",
            "workbook_xml",
        ],
    )?;
    let mapa = datasource_map(request.get("datasources"))?;
    let worksheet = parse_xml(xml_field(request, "worksheet_xml")?)?;
    let workbook = match request.get("workbook_xml") {
        Some(Value::Null) => None,
        Some(_) => Some(parse_xml(xml_field(request, "workbook_xml")?)?),
        None => return Err("bad_request_keys"),
    };
    let info = parser::worksheet_info(
        worksheet.root_element(),
        &mapa,
        workbook.as_ref().map(Document::root_element),
    )?;
    Ok(info.unwrap_or(Value::Null))
}

fn title_operation(request: &Map<String, Value>) -> Outcome<Value> {
    require_keys(request, &["protocol", "op", "dashboard_xml", "zones_xml"])?;
    let dashboard = parse_xml(xml_field(request, "dashboard_xml")?)?;
    let zones = parse_xml(xml_field(request, "zones_xml")?)?;
    let title = parser::dashboard_title(dashboard.root_element(), zones.root_element())?;
    Ok(title.unwrap_or(Value::Null))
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
    match op {
        "datasources" | "detailed_datasources" | "dashboards_structure" | "workbook_ir" => {
            workbook_operation(request, op)
        }
        "worksheet_info" => worksheet_operation(request),
        "dashboard_title" => title_operation(request),
        _ => Err("unsupported_operation"),
    }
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
