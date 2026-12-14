use dataviz_pycompat::{py_lower, strip as py_trim};

use serde_json::{Map, Value, json};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

pub const PROTOCOL: &str = "dataviz.service_ssrf.v1";
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 100_000;
pub const MAX_ITEMS: usize = 16_384;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

const BLOCKED_HOSTNAMES: [&str; 8] = [
    "localhost",
    "loopback",
    "0",
    "0.0.0.0",
    "metadata.google.internal",
    "169.254.169.254",
    "metadata",
    "instance-data",
];

#[derive(Clone, Copy)]
enum BlockedNetwork {
    V4 { addr: u32, mask: u32 },
    V6 { addr: u128, mask: u128 },
}

const fn v4_net(octets: [u8; 4], prefix: u32) -> BlockedNetwork {
    let mask = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    let raw = u32::from_be_bytes(octets);
    BlockedNetwork::V4 {
        addr: raw & mask,
        mask,
    }
}

const fn v6_net(segments: [u16; 8], prefix: u32) -> BlockedNetwork {
    let mask = if prefix == 0 {
        0
    } else {
        !0u128 << (128 - prefix)
    };
    let mut raw: u128 = 0;
    let mut idx = 0;
    while idx < 8 {
        raw = (raw << 16) | (segments[idx] as u128);
        idx += 1;
    }
    BlockedNetwork::V6 {
        addr: raw & mask,
        mask,
    }
}

const BLOCKED_NETWORKS: &[BlockedNetwork] = &[
    v4_net([0, 0, 0, 0], 8),
    v4_net([127, 0, 0, 0], 8),
    v4_net([10, 0, 0, 0], 8),
    v4_net([172, 16, 0, 0], 12),
    v4_net([192, 168, 0, 0], 16),
    v4_net([169, 254, 0, 0], 16),
    v4_net([100, 64, 0, 0], 10),
    v4_net([192, 0, 0, 0], 24),
    v4_net([198, 18, 0, 0], 15),
    v4_net([224, 0, 0, 0], 4),
    v4_net([240, 0, 0, 0], 4),
    v4_net([255, 255, 255, 255], 32),
    v6_net([0, 0, 0, 0, 0, 0, 0, 0], 96),
    v6_net([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    v6_net([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),
    v6_net([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),
    v6_net([0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96),
    v6_net([0x0064, 0xff9b, 1, 0, 0, 0, 0, 0], 48),
    v6_net([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    v6_net([0x2001, 0, 0, 0, 0, 0, 0, 0], 32),
    v6_net([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),
];

enum ParsedIp {
    V4(Ipv4Addr),
    V6(Ipv6Addr, Option<String>),
}

impl fmt::Display for ParsedIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4(v4) => fmt::Display::fmt(v4, f),
            Self::V6(v6, Some(scope)) => write!(f, "{v6}%{scope}"),
            Self::V6(v6, None) => fmt::Display::fmt(v6, f),
        }
    }
}

fn parse_ip(raw: &str) -> Option<ParsedIp> {
    if let Ok(v4) = Ipv4Addr::from_str(raw) {
        return Some(ParsedIp::V4(v4));
    }
    if let Some((addr_part, scope)) = raw.split_once('%') {
        if scope.is_empty() || scope.contains('%') {
            return None;
        }
        return Ipv6Addr::from_str(addr_part)
            .ok()
            .map(|v6| ParsedIp::V6(v6, Some(scope.to_owned())));
    }
    Ipv6Addr::from_str(raw)
        .ok()
        .map(|v6| ParsedIp::V6(v6, None))
}

fn is_ambiguous_ipv4(hostname: &str) -> bool {
    hostname.split('.').all(|part| {
        if let Some(hex) = part.strip_prefix("0x") {
            return hex.bytes().all(|byte| byte.is_ascii_hexdigit());
        }
        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn check_ip(ip: &ParsedIp) -> Result<(), String> {
    let effective_v4: Option<Ipv4Addr> = match ip {
        ParsedIp::V4(v4) => Some(*v4),
        ParsedIp::V6(v6, _) => v6.to_ipv4_mapped(),
    };

    for &network in BLOCKED_NETWORKS {
        match (effective_v4, ip, network) {
            (Some(v4), _, BlockedNetwork::V4 { addr, mask }) if (u32::from(v4) & mask) == addr => {
                return Err(format!("Destination IP '{v4}' is in a restricted range."));
            }
            (_, ParsedIp::V6(v6, _), BlockedNetwork::V6 { addr, mask })
                if (u128::from(*v6) & mask) == addr =>
            {
                return Err(format!("Destination IP '{ip}' is in a restricted range."));
            }
            _ => {}
        }
    }
    Ok(())
}

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_opt_str(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max_len {
                return Err("string_budget");
            }
            Ok(Some(s.clone()))
        }
        _ => Err("bad_optional_string"),
    }
}

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_string_item");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn req_opt_str_list(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(_) => req_str_list(obj, key).map(Some),
        None => Err("bad_optional_array"),
    }
}

fn validate_response(cleaned_url: Option<String>, error_message: Option<String>) -> Value {
    let allowed = cleaned_url.is_some() && error_message.is_none();
    envelope(
        "ok",
        json!({
            "allowed": allowed,
            "cleaned_url": cleaned_url,
            "error_message": error_message,
        }),
    )
}

fn validate_url(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "url",
            "parsed_scheme",
            "parsed_hostname",
            "resolved_ips",
            "allowed_schemes",
            "allowed_domains",
        ],
    )?;

    let url = req_opt_str(obj, "url", MAX_STRING)?;
    let parsed_scheme = req_opt_str(obj, "parsed_scheme", MAX_STRING)?;
    let parsed_hostname = req_opt_str(obj, "parsed_hostname", MAX_STRING)?;
    let resolved_ips = req_opt_str_list(obj, "resolved_ips")?;
    let allowed_schemes: Vec<String> = req_str_list(obj, "allowed_schemes")?
        .into_iter()
        .map(|scheme| py_lower(&scheme))
        .collect();
    let allowed_domains: Option<Vec<String>> = req_opt_str_list(obj, "allowed_domains")?
        .map(|items| items.into_iter().map(|domain| py_lower(&domain)).collect());

    let Some(raw_url) = url else {
        return Ok(validate_response(
            None,
            Some("URL must not be empty.".to_owned()),
        ));
    };
    let cleaned_url = py_trim(&raw_url);
    if cleaned_url.is_empty() {
        return Ok(validate_response(
            None,
            Some("URL must not be empty.".to_owned()),
        ));
    }

    let scheme = parsed_scheme.unwrap_or_default();
    if !allowed_schemes.contains(&py_lower(&scheme)) {
        return Ok(validate_response(
            None,
            Some(format!("Forbidden URL scheme '{scheme}'.")),
        ));
    }

    let Some(hostname) = parsed_hostname else {
        return Ok(validate_response(
            None,
            Some("URL hostname could not be parsed.".to_owned()),
        ));
    };
    if hostname.is_empty() {
        return Ok(validate_response(
            None,
            Some("URL hostname could not be parsed.".to_owned()),
        ));
    }

    let hostname_lower = py_lower(py_trim(&hostname).trim_end_matches('.'));

    if BLOCKED_HOSTNAMES.contains(&hostname_lower.as_str())
        || hostname_lower.ends_with(".local")
        || hostname_lower.ends_with(".internal")
    {
        return Ok(validate_response(
            None,
            Some("Forbidden destination host.".to_owned()),
        ));
    }

    if let Some(domains) = allowed_domains.as_ref()
        && !domains.iter().any(|domain| {
            hostname_lower == *domain || hostname_lower.ends_with(&format!(".{domain}"))
        })
    {
        return Ok(validate_response(
            None,
            Some("Host not permitted by destination allowlist.".to_owned()),
        ));
    }

    if let Some(ip) = parse_ip(&hostname_lower) {
        if let Err(msg) = check_ip(&ip) {
            return Ok(validate_response(None, Some(msg)));
        }
    } else if is_ambiguous_ipv4(&hostname_lower) {
        return Ok(validate_response(
            None,
            Some("Forbidden destination host.".to_owned()),
        ));
    } else if let Some(ips) = resolved_ips {
        for ip_str in ips {
            let Some(ip) = parse_ip(&ip_str) else {
                return Err("bad_resolved_ip");
            };
            if let Err(msg) = check_ip(&ip) {
                return Ok(validate_response(None, Some(msg)));
            }
        }
    }

    Ok(validate_response(Some(cleaned_url.to_owned()), None))
}

fn dispatch(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let parsed = dataviz_json::parse(input, &limits)?;
    let Some(obj) = parsed.as_object() else {
        return Err("bad_request_type");
    };
    if req_str(obj, "protocol", 64)? != PROTOCOL {
        return Err("bad_protocol");
    }
    match req_str(obj, "op", 64)? {
        "validate_url" => validate_url(obj),
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_OUTPUT_BYTES => bytes,
        _ => serde_json::to_vec(&envelope("rejected", json!({"reason": "output_budget"})))
            .expect("static rejection response serializes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(url: Option<&str>, scheme: Option<&str>, host: Option<&str>) -> Value {
        json!({
            "protocol": PROTOCOL,
            "op": "validate_url",
            "url": url,
            "parsed_scheme": scheme,
            "parsed_hostname": host,
            "resolved_ips": null,
            "allowed_schemes": ["http", "https"],
            "allowed_domains": null,
        })
    }

    fn run_val(v: Value) -> Value {
        let bytes = serde_json::to_vec(&v).expect("request serializes");
        let out = run(&bytes);
        serde_json::from_slice(&out).expect("response parses")
    }

    #[test]
    fn allows_public_https() {
        let res = run_val(req(
            Some("  https://api.example.com/v1/data  "),
            Some("https"),
            Some("api.example.com"),
        ));
        assert_eq!(res["status"], "ok");
        assert_eq!(res["allowed"], true);
        assert_eq!(res["cleaned_url"], "https://api.example.com/v1/data");
    }

    #[test]
    fn blocks_mapped_ipv6_and_nat64() {
        let mapped_loopback = run_val(req(
            Some("http://[::ffff:127.0.0.1]/"),
            Some("http"),
            Some("::ffff:127.0.0.1"),
        ));
        assert_eq!(mapped_loopback["allowed"], false);
        assert_eq!(
            mapped_loopback["error_message"],
            "Destination IP '127.0.0.1' is in a restricted range."
        );

        let mapped_public = run_val(req(
            Some("http://[::ffff:8.8.8.8]/"),
            Some("http"),
            Some("::ffff:8.8.8.8"),
        ));
        assert_eq!(mapped_public["allowed"], false);
        assert_eq!(
            mapped_public["error_message"],
            "Destination IP '::ffff:8.8.8.8' is in a restricted range."
        );

        let nat64 = run_val(req(
            Some("http://[64:ff9b::127.0.0.1]/"),
            Some("http"),
            Some("64:ff9b::127.0.0.1"),
        ));
        assert_eq!(nat64["allowed"], false);
        assert_eq!(
            nat64["error_message"],
            "Destination IP '64:ff9b::7f00:1' is in a restricted range."
        );
    }

    #[test]
    fn rejects_duplicate_keys() {
        let raw = br#"{"protocol":"dataviz.service_ssrf.v1","protocol":"dataviz.service_ssrf.v1","op":"validate_url","url":null,"parsed_scheme":null,"parsed_hostname":null,"resolved_ips":null,"allowed_schemes":["http"],"allowed_domains":null}"#;
        let out: Value = serde_json::from_slice(&run(raw)).expect("response parses");
        assert_eq!(out["status"], "rejected");
        assert_eq!(out["reason"], "json_duplicate_key");
    }

    #[test]
    fn blocks_restricted_and_noncanonical_ip_hosts_without_dns() {
        for host in [
            "100.64.0.1",
            "192.0.0.8",
            "198.19.0.1",
            "64:ff9b:1::1",
            "2002::1",
            "2001::1",
            "::192.0.2.1",
            "127.1",
            "0x7f000001",
            "0177.0.0.1",
            "ff02::1",
            "ff0e::1",
        ] {
            let authority = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            let url = format!("https://{authority}/");
            let response = run_val(req(Some(&url), Some("https"), Some(host)));
            assert_eq!(response["allowed"], false, "{host}");
        }
    }
}

#[test]
fn unicode_destination_matches_the_python_allowlist() {
    let request = json!({
        "protocol": PROTOCOL,
        "op": "validate_url",
        "url": "https://\u{16ea0}Σ-example.test/data",
        "parsed_scheme": "https",
        "parsed_hostname": "\u{16ea0}Σ-example.test",
        "resolved_ips": null,
        "allowed_schemes": ["HTTPS"],
        "allowed_domains": ["\u{16ea0}σ-example.test"],
    });
    let response = validate_url(request.as_object().unwrap()).unwrap();
    assert_eq!(response["allowed"], true);
}
