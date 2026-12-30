mod carrier;

pub use carrier::{
    UnsafeCarrier, scan_carrier_text, scan_property_value, scan_request_strings,
    validate_safe_properties,
};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_pycompat::strip;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::sync::LazyLock;

pub const PROTOCOL: &str = "dataviz.credential_safety.v1";
pub const REDACTED: &str = "[REDACTED]";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_FILES: usize = 4_096;
pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 64;
const NUL_PROBE_BYTES: usize = 4_096;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

const WS: &str = r"\t\n\x{0b}\x{0c}\r\x{1c}-\x{20}\x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}";
const WORD_EXTRA: &str = r"\x{130}\x{131}\x{17f}\x{212a}";

#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Budget(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Budget(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn invalid(message: &str) -> Error {
    Error::Invalid(message.to_string())
}

fn budget(message: &str) -> Error {
    Error::Budget(message.to_string())
}

fn lit(word: &str) -> String {
    word.chars()
        .map(|c| match c {
            'i' => r"[iI\x{130}\x{131}]".to_string(),
            'k' => r"[kK\x{212a}]".to_string(),
            's' => r"[sS\x{17f}]".to_string(),
            'a'..='z' => format!("[{c}{}]", c.to_ascii_uppercase()),
            other => other.to_string(),
        })
        .collect()
}

fn sensitive_keys() -> String {
    let sep = r"[_\-]?";
    [
        format!("{}{sep}{}{sep}{}", lit("secret"), lit("access"), lit("key")),
        format!("{}{sep}{}", lit("private"), lit("key")),
        format!("{}{sep}{}", lit("signing"), lit("key")),
        lit("password"),
        lit("passwd"),
        lit("pwd"),
        lit("secret"),
        lit("token"),
        format!("{}{sep}{}", lit("api"), lit("key")),
        format!("{}{sep}{}", lit("access"), lit("token")),
        format!("{}{sep}{}", lit("refresh"), lit("token")),
        format!("{}{sep}{}", lit("client"), lit("secret")),
        lit("authorization"),
        lit("sig"),
    ]
    .join("|")
}

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static credential pattern is valid")
}

static SENSITIVE_KEY: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!("(?:{})", sensitive_keys())));

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"^(?:\[REDACTED\]|\*+|{x}+|<[^>]+>|{your}[_ \-].*|{change}[_ \-].*|{none}|{null}|{fls}|{tru}|{credential}\.{current}\(\)|{environment}\.[a-zA-Z_{WORD_EXTRA}]+)$",
        x = lit("x"),
        your = lit("your"),
        change = lit("change"),
        none = lit("none"),
        null = lit("null"),
        fls = lit("false"),
        tru = lit("true"),
        credential = lit("credential"),
        current = lit("current"),
        environment = lit("environment"),
    ))
});

static QUOTED_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r#"(?P<key>{})["']?[{WS}]*[:=][{WS}]*(?P<quote>["'])"#,
        sensitive_keys()
    ))
});

static UNQUOTED: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r#"(?P<key>{})[{WS}]*[:=][{WS}]*(?P<value>(?:\[REDACTED\]|[^;,&{WS}\]\}}\)'"])(?:\[REDACTED\]|[^;,&{WS}\]\}}\)])*)"#,
        sensitive_keys()
    ))
});

static CONNECTION: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?P<key>{secret}{sep}{access}{sep}{key}|{private}{sep}{key}|{signing}{sep}{key}|{password}|{pwd}|{user}[{WS}]+{id}|(?:\b|_){uid}|{secret}|{access}{sep}{token})[{WS}]*=[{WS}]*(?P<value>[^;\r\n]+)",
        password = lit("password"),
        pwd = lit("pwd"),
        user = lit("user"),
        id = lit("id"),
        uid = lit("uid"),
        secret = lit("secret"),
        access = lit("access"),
        token = lit("token"),
        private = lit("private"),
        signing = lit("signing"),
        key = lit("key"),
        sep = r"[_ \-]?",
    ))
});

static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"{}[{WS}]+(?P<value>[A-Za-z0-9._~+/=\-{WORD_EXTRA}]{{8,}})",
        lit("bearer")
    ))
});

static AUTH_BASIC: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"{}[{WS}]*:[{WS}]*{}[{WS}]+(?P<value>[A-Za-z0-9+/=._~\-]{{4,}})",
        lit("authorization"),
        lit("basic"),
    ))
});

static AUTH_DIGEST: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"{}[{WS}]*:[{WS}]*{}[{WS}]+(?P<value>[^\r\n]+)",
        lit("authorization"),
        lit("digest"),
    ))
});

static URL_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| compile(r"[A-Za-z][A-Za-z0-9+.\-]*://(?P<value>[^\s/@:]+:[^\s/@]+)@"));

static PEM_PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"(?s)(?P<value>-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----.*?-----END (?:[A-Z0-9 ]+ )?PRIVATE KEY-----|-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----[^\r\n]*)",
    )
});

static KNOWN_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    compile(r"(?P<value>(?:AKIA[0-9A-Z]{12,}|ghp_[A-Za-z0-9]{12,}|sk_[A-Za-z0-9_-]{12,}))")
});

static WORD_CHAR: LazyLock<Regex> = LazyLock::new(|| compile(r"^[\p{L}\p{N}]$"));

fn is_py_word(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    let mut buffer = [0_u8; 4];
    WORD_CHAR.is_match(c.encode_utf8(&mut buffer))
}

fn is_literal(value: &str) -> bool {
    let cleaned = strip(value).trim_matches(['\'', '"']);
    !cleaned.is_empty() && !PLACEHOLDER.is_match(cleaned)
}

fn next_char_len(text: &str, offset: usize) -> usize {
    text[offset..].chars().next().map_or(1, char::len_utf8)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub kind: &'static str,
    pub severity: &'static str,
    pub source: String,
    pub line: Option<usize>,
    pub message: String,
}

impl Finding {
    fn to_value(&self) -> Value {
        json!({
            "kind": self.kind,
            "severity": self.severity,
            "source": self.source,
            "line": self.line,
            "message": self.message,
        })
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub scanned_files: usize,
    pub redactions: usize,
    pub skipped_files: usize,
}

impl Report {
    fn to_value(&self) -> Value {
        json!({
            "findings": self.findings.iter().map(Finding::to_value).collect::<Vec<_>>(),
            "scanned_files": self.scanned_files,
            "redactions": self.redactions,
            "skipped_files": self.skipped_files,
        })
    }
}

fn field_finding(source: &str, key: &str) -> Finding {
    Finding {
        kind: "sensitive_field",
        severity: "high",
        source: source.to_string(),
        line: None,
        message: format!("Possible embedded credential in field '{key}'. The value was redacted."),
    }
}

fn dedupe(findings: Vec<Finding>, with_message: bool) -> Vec<Finding> {
    let mut seen: HashSet<(&'static str, String, Option<usize>, String)> = HashSet::new();
    let mut unique = Vec::with_capacity(findings.len());
    for finding in findings {
        let message = if with_message {
            finding.message.clone()
        } else {
            String::new()
        };
        if seen.insert((finding.kind, finding.source.clone(), finding.line, message)) {
            unique.push(finding);
        }
    }
    unique
}

struct Collector<'a> {
    source: &'a str,
    newlines: Vec<usize>,
    findings: Vec<Finding>,
    spans: Vec<(usize, usize)>,
}

impl Collector<'_> {
    fn add(&mut self, kind: &'static str, match_start: usize, value: Range<usize>, key: &str) {
        let line = self
            .newlines
            .partition_point(|&position| position < match_start)
            + 1;
        self.spans.push((value.start, value.end));
        self.findings.push(Finding {
            kind,
            severity: "high",
            source: self.source.to_string(),
            line: Some(line),
            message: format!(
                "Possible embedded credential in field '{key}'. The value was redacted."
            ),
        });
    }
}

fn scan_quoted(text: &str, collector: &mut Collector<'_>) {
    let mut position = 0;
    while position < text.len() {
        let Some(captures) = QUOTED_PREFIX.captures_at(text, position) else {
            break;
        };
        let (Some(whole), Some(key), Some(quote)) = (
            captures.get(0),
            captures.name("key"),
            captures.name("quote"),
        ) else {
            break;
        };
        let value_start = whole.end();
        let next_newline = collector
            .newlines
            .partition_point(|&index| index < value_start);
        let line_end = collector
            .newlines
            .get(next_newline)
            .copied()
            .unwrap_or(text.len());
        match text[value_start..line_end].find(quote.as_str()) {
            Some(offset) => {
                let value_end = value_start + offset;
                if is_literal(&text[value_start..value_end]) {
                    collector.add(
                        "embedded_secret",
                        whole.start(),
                        value_start..value_end,
                        key.as_str(),
                    );
                }
                position = value_end + 1;
            }
            None => position = whole.start() + next_char_len(text, whole.start()),
        }
    }
}

fn scan_assignments(text: &str, pattern: &Regex, collector: &mut Collector<'_>) {
    for captures in pattern.captures_iter(text) {
        let (Some(whole), Some(key), Some(value)) = (
            captures.get(0),
            captures.name("key"),
            captures.name("value"),
        ) else {
            continue;
        };
        let authorization_scheme = key.as_str().eq_ignore_ascii_case("authorization")
            && ["bearer", "basic", "digest"]
                .iter()
                .any(|scheme| value.as_str().eq_ignore_ascii_case(scheme));
        if !authorization_scheme && is_literal(value.as_str()) {
            collector.add(
                "embedded_secret",
                whole.start(),
                value.range(),
                key.as_str(),
            );
        }
    }
}

fn scan_labeled(
    text: &str,
    pattern: &Regex,
    kind: &'static str,
    label: &str,
    collector: &mut Collector<'_>,
) {
    let mut position = 0;
    while position < text.len() {
        let Some(captures) = pattern.captures_at(text, position) else {
            break;
        };
        let (Some(whole), Some(value)) = (captures.get(0), captures.name("value")) else {
            break;
        };
        let previous = text[..whole.start()].chars().next_back();
        let boundary = match label {
            "token" => {
                let ascii_word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
                !previous.is_some_and(ascii_word)
                    && !text[whole.end()..].chars().next().is_some_and(ascii_word)
            }
            "Bearer" | "Authorization" => !previous.is_some_and(is_py_word),
            _ => true,
        };
        if !boundary {
            position = whole.start() + next_char_len(text, whole.start());
            continue;
        }
        if is_literal(value.as_str()) {
            collector.add(kind, whole.start(), value.range(), label);
        }
        position = whole.end();
    }
}

pub fn sanitize_text(text: &str, source: &str) -> (String, Report) {
    if text.is_empty() {
        return (String::new(), Report::default());
    }
    let mut collector = Collector {
        source,
        newlines: text.match_indices('\n').map(|(index, _)| index).collect(),
        findings: Vec::new(),
        spans: Vec::new(),
    };
    scan_quoted(text, &mut collector);
    scan_assignments(text, &CONNECTION, &mut collector);
    scan_assignments(text, &UNQUOTED, &mut collector);
    for (pattern, kind, label) in [
        (&BEARER, "bearer_token", "Bearer"),
        (&AUTH_BASIC, "embedded_secret", "Authorization"),
        (&AUTH_DIGEST, "embedded_secret", "Authorization"),
        (&URL_USERINFO, "embedded_secret", "url_userinfo"),
        (&PEM_PRIVATE_KEY, "embedded_secret", "private_key"),
        (&KNOWN_TOKEN, "bearer_token", "token"),
    ] {
        scan_labeled(text, pattern, kind, label, &mut collector);
    }

    let Collector {
        findings,
        mut spans,
        ..
    } = collector;
    spans.sort_by_key(|&(start, end)| (start, std::cmp::Reverse(end - start)));
    let mut accepted: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        if let Some(last) = accepted.last_mut().filter(|last| start < last.1) {
            last.1 = last.1.max(end);
        } else {
            accepted.push((start, end));
        }
    }

    let mut sanitized = String::with_capacity(text.len());
    let mut cursor = 0;
    for &(start, end) in &accepted {
        sanitized.push_str(&text[cursor..start]);
        sanitized.push_str(REDACTED);
        cursor = end;
    }
    sanitized.push_str(&text[cursor..]);

    let report = Report {
        findings: dedupe(findings, false),
        redactions: accepted.len(),
        ..Report::default()
    };
    (sanitized, report)
}

fn merge_reports(reports: Vec<Report>, scanned_files: usize, skipped_files: usize) -> Report {
    let mut findings = Vec::new();
    let mut redactions = 0;
    for report in reports {
        redactions += report.redactions;
        findings.extend(report.findings);
    }
    Report {
        findings: dedupe(findings, true),
        scanned_files,
        redactions,
        skipped_files,
    }
}

pub fn scan_files(files: &[(String, Vec<u8>)]) -> Report {
    let mut reports = Vec::new();
    for (source, raw) in files {
        let probe = &raw[..raw.len().min(NUL_PROBE_BYTES)];
        if probe.contains(&0) {
            continue;
        }
        let body = raw.strip_prefix(&UTF8_BOM[..]).unwrap_or(raw);
        let text = String::from_utf8_lossy(body);
        reports.push(sanitize_text(&text, source).1);
    }
    let scanned = reports.len();
    merge_reports(reports, scanned, files.len() - scanned)
}

pub fn hash_safe_text(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

struct JsonWalk<'a> {
    nodes: &'a [Value],
    cursor: usize,
    source: &'a str,
    text_bytes: usize,
    findings: Vec<Finding>,
    redactions: usize,
    output: Vec<Value>,
}

impl<'a> JsonWalk<'a> {
    fn charge(&mut self, length: usize) -> Result<()> {
        self.text_bytes += length;
        if self.text_bytes > MAX_TEXT_BYTES {
            return Err(budget("credential safety text budget exceeded"));
        }
        Ok(())
    }

    fn next(&mut self) -> Result<&'a [Value]> {
        let node = self
            .nodes
            .get(self.cursor)
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("credential safety node table is truncated"))?;
        self.cursor += 1;
        Ok(node.as_slice())
    }

    fn visit(&mut self, depth: usize, live: bool) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(budget("credential safety nesting budget exceeded"));
        }
        let node = self.next()?;
        let tag = node.first().and_then(Value::as_str).unwrap_or_default();
        match (tag, node.len()) {
            ("s", 2) => {
                let text = node[1]
                    .as_str()
                    .ok_or_else(|| invalid("credential safety string node is invalid"))?;
                self.charge(text.len())?;
                if live {
                    let (safe, report) = sanitize_text(text, self.source);
                    self.findings.extend(report.findings);
                    self.redactions += report.redactions;
                    self.output.push(json!(["s", safe]));
                }
            }
            ("o", 1) => {
                if live {
                    self.output.push(json!(["o"]));
                }
            }
            ("l" | "u", 2) => {
                let count = node[1]
                    .as_u64()
                    .ok_or_else(|| invalid("credential safety sequence length is invalid"))?;
                if live {
                    self.output.push(json!([tag, count]));
                }
                for _ in 0..count {
                    self.visit(depth + 1, live)?;
                }
            }
            ("d", 3) => {
                let (Some(keys), Some(blanks)) = (node[1].as_array(), node[2].as_array()) else {
                    return Err(invalid("credential safety mapping node is invalid"));
                };
                if keys.len() != blanks.len() {
                    return Err(invalid("credential safety mapping arrays differ"));
                }
                if live {
                    self.output.push(json!(["d", keys.len()]));
                }
                for (key, blank) in keys.iter().zip(blanks) {
                    let key_text = key
                        .as_str()
                        .ok_or_else(|| invalid("credential safety mapping key is invalid"))?;
                    self.charge(key_text.len())?;
                    if live && SENSITIVE_KEY.is_match(key_text) {
                        let blank = match blank {
                            Value::Bool(flag) => *flag,
                            _ => {
                                return Err(invalid(
                                    "credential safety blank state is unavailable for a sensitive key",
                                ));
                            }
                        };
                        let already_redacted = self
                            .nodes
                            .get(self.cursor)
                            .and_then(Value::as_array)
                            .is_some_and(|child| {
                                child.len() == 2
                                    && child[0].as_str() == Some("s")
                                    && child[1].as_str() == Some(REDACTED)
                            });
                        if !blank && !already_redacted {
                            self.output.push(json!(["s", REDACTED]));
                            self.redactions += 1;
                            self.findings.push(field_finding(self.source, key_text));
                            self.visit(depth + 1, false)?;
                            continue;
                        }
                    }
                    self.visit(depth + 1, live)?;
                }
            }
            _ => return Err(invalid("credential safety node is invalid")),
        }
        Ok(())
    }
}

fn walk_json(nodes: &[Value], source: &str) -> Result<(Vec<Value>, Report)> {
    if nodes.is_empty() || nodes.len() > MAX_NODES {
        return Err(budget("credential safety node budget exceeded"));
    }
    let mut walk = JsonWalk {
        nodes,
        cursor: 0,
        source,
        text_bytes: 0,
        findings: Vec::new(),
        redactions: 0,
        output: Vec::new(),
    };
    walk.visit(0, true)?;
    if walk.cursor != nodes.len() {
        return Err(invalid("credential safety node table has trailing nodes"));
    }
    let report = Report {
        findings: dedupe(walk.findings, true),
        redactions: walk.redactions,
        ..Report::default()
    };
    Ok((walk.output, report))
}

fn check_keys(object: &Map<String, Value>, expected: &[&str]) -> Result<()> {
    if object.len() != expected.len() || expected.iter().any(|key| !object.contains_key(*key)) {
        return Err(invalid("credential safety request shape is invalid"));
    }
    Ok(())
}

fn string_field<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("credential safety request field is invalid"))
}

fn text_field<'a>(object: &'a Map<String, Value>, key: &str, limit: usize) -> Result<&'a str> {
    let text = string_field(object, key)?;
    if text.len() > limit {
        return Err(budget("credential safety text budget exceeded"));
    }
    Ok(text)
}

fn decode_files(value: &Value) -> Result<Vec<(String, Vec<u8>)>> {
    let entries = value
        .as_array()
        .ok_or_else(|| invalid("credential safety files must be a list"))?;
    if entries.len() > MAX_FILES {
        return Err(budget("credential safety file count budget exceeded"));
    }
    let mut files = Vec::with_capacity(entries.len());
    let mut total = 0_usize;
    for entry in entries {
        let object = entry
            .as_object()
            .ok_or_else(|| invalid("credential safety file entry is invalid"))?;
        check_keys(object, &["source", "raw_b64"])?;
        let source = string_field(object, "source")?;
        let encoded = string_field(object, "raw_b64")?;
        if encoded.len() > MAX_FILE_BYTES / 3 * 4 + 8 {
            return Err(budget("credential safety file budget exceeded"));
        }
        let raw = STANDARD
            .decode(encoded)
            .map_err(|_| invalid("credential safety file payload is not base64"))?;
        if raw.len() > MAX_FILE_BYTES {
            return Err(budget("credential safety file budget exceeded"));
        }
        total += raw.len();
        if total > MAX_TOTAL_BYTES {
            return Err(budget("credential safety total byte budget exceeded"));
        }
        files.push((source.to_string(), raw));
    }
    Ok(files)
}

fn nodes_field(object: &Map<String, Value>) -> Result<&Vec<Value>> {
    object
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("credential safety nodes must be a list"))
}

fn execute(input: &[u8]) -> Result<Value> {
    if input.len() > MAX_BYTES {
        return Err(budget("credential safety request budget exceeded"));
    }
    let request: Value = serde_json::from_slice(input)
        .map_err(|_| invalid("credential safety request is not valid JSON"))?;
    let object = request
        .as_object()
        .ok_or_else(|| invalid("credential safety request must be an object"))?;
    if object.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(invalid("credential safety protocol mismatch"));
    }
    match string_field(object, "op")? {
        "sanitize_text" => {
            check_keys(object, &["protocol", "op", "text", "source"])?;
            let text = text_field(object, "text", MAX_TEXT_BYTES)?;
            let source = string_field(object, "source")?;
            let (safe, report) = sanitize_text(text, source);
            Ok(json!({"text": safe, "report": report.to_value()}))
        }
        "sanitize_json_value" => {
            check_keys(object, &["protocol", "op", "source", "nodes"])?;
            let (nodes, report) = walk_json(nodes_field(object)?, string_field(object, "source")?)?;
            Ok(json!({"nodes": nodes, "report": report.to_value()}))
        }
        "report_from_json" => {
            check_keys(object, &["protocol", "op", "source", "nodes"])?;
            let (_, report) = walk_json(nodes_field(object)?, string_field(object, "source")?)?;
            Ok(json!({"report": report.to_value()}))
        }
        "scan_artifact" => {
            check_keys(object, &["protocol", "op", "files"])?;
            let files = decode_files(&object["files"])?;
            Ok(json!({"report": scan_files(&files).to_value()}))
        }
        "hash_safe_text" => {
            check_keys(object, &["protocol", "op", "text"])?;
            let text = text_field(object, "text", MAX_BYTES)?;
            Ok(json!({"digest": hash_safe_text(text)}))
        }
        _ => Err(invalid("credential safety operation is unsupported")),
    }
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(error) => {
            let code = match error {
                Error::Invalid(_) => "invalid_input",
                Error::Budget(_) => "budget",
            };
            json!({
                "protocol": PROTOCOL,
                "status": "error",
                "code": code,
                "message": error.to_string(),
            })
        }
    };
    serde_json::to_vec(&response).unwrap_or_else(|_| {
        br#"{"protocol":"dataviz.credential_safety.v1","status":"error","code":"internal","message":"response serialization failed"}"#.to_vec()
    })
}
