use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const PROTOCOL: &str = "dataviz.pbip_export.v1";
pub const PBIP_SCHEMA_VERSION: &str = "1.0.0";
pub const MODEL_SCHEMA_VERSION: &str = "2.0.0";
pub const PRES_SCHEMA_VERSION: &str = "1.0.0";
pub const INTER_SCHEMA_VERSION: &str = "1.1.0";

pub const MAX_INPUT_BYTES: usize = 1024 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_EXPR_DEPTH: usize = 48;
pub const MAX_EXPR_VISITS: usize = 16_384;
pub const MAX_ENTITIES: usize = 512;
pub const MAX_DATASETS: usize = 1_024;
pub const MAX_FIELDS_PER_ENTITY: usize = 2_048;
pub const MAX_RELATIONSHIPS: usize = 4_096;
pub const MAX_RLS_INTENTS: usize = 2_048;
pub const MAX_ROWS_PER_DATASET: usize = 1_000_000;
pub const MAX_TOTAL_ROWS: usize = 1_000_000;
pub const MAX_METRICS: usize = 4_096;
pub const MAX_PARAMETERS: usize = 1_024;
pub const MAX_FILTERS: usize = 2_048;
pub const MAX_CROSS_FILTERS: usize = 4_096;
pub const MAX_PAGES: usize = 256;
pub const MAX_VISUALS_PER_PAGE: usize = 512;
pub const MAX_BINDINGS_PER_VISUAL: usize = 2_048;
pub const MAX_FILTER_VALUES: usize = 65_536;
pub const MAX_ALLOWED_VALUES: usize = 65_536;
pub const MAX_JSON_VALUE_DEPTH: usize = 64;
pub const MAX_JSON_VALUE_NODES: usize = 262_144;
pub const MAX_FILES: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorCode {
    InputLimit,
    OutputLimit,
    Bounds,
    InvalidInput,
    Unsupported,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InputLimit => "input_limit",
            Self::OutputLimit => "output_limit",
            Self::Bounds => "bounds",
            Self::InvalidInput => "invalid_input",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportError {
    pub code: ErrorCode,
    pub message: String,
    pub is_value_error: bool,
}

impl ExportError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidInput,
            message: message.into(),
            is_value_error: false,
        }
    }

    pub fn value_error(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidInput,
            message: message.into(),
            is_value_error: true,
        }
    }

    pub fn bounds(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Bounds,
            message: message.into(),
            is_value_error: false,
        }
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Unsupported,
            message: message.into(),
            is_value_error: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub protocol: String,
    pub operation: String,
    #[serde(default = "default_origin")]
    pub origin: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub relationship_strategy: String,
    #[serde(default)]
    pub model: Option<SemanticModel>,
    #[serde(default)]
    pub datasets: HashMap<String, Dataset>,
    #[serde(default)]
    pub presentation: Option<PresentationIR>,
    #[serde(default)]
    pub interaction: Option<InteractionIR>,
    #[serde(default)]
    pub expression: Option<Expression>,
    #[serde(default)]
    pub default_entity: String,
}

fn default_origin() -> String {
    "unknown".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SemanticModel {
    pub schema_version: String,
    pub name: String,
    #[serde(default)]
    pub entities: Vec<Entity>,
    #[serde(default)]
    pub relationships: Vec<Relationship>,
    #[serde(default)]
    pub metrics: Vec<Metric>,
    #[serde(default)]
    pub parameters: Vec<Parameter>,
    #[serde(default)]
    pub filters: Vec<Filter>,
    #[serde(default)]
    pub rls_intents: Vec<RLSIntent>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Entity {
    pub name: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub grain: Option<Grain>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Grain {
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Field {
    pub name: String,
    #[serde(default = "default_unknown")]
    pub data_type: String,
    #[serde(default)]
    pub is_key: bool,
    #[serde(default = "default_true")]
    pub nullable: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source_column: String,
    #[serde(default)]
    pub expression: Option<Expression>,
}

fn default_unknown() -> String {
    "unknown".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Relationship {
    pub name: String,
    pub from_entity: String,
    pub from_fields: Vec<String>,
    pub to_entity: String,
    pub to_fields: Vec<String>,
    #[serde(default = "default_cardinality")]
    pub cardinality: String,
    #[serde(default = "default_cross_filter")]
    pub cross_filter: String,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub join_key_mode: JoinKeyMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinKeyMode {
    #[default]
    Exact,
    DatePart,
}

fn default_cardinality() -> String {
    "many_to_one".to_string()
}

fn default_cross_filter() -> String {
    "single".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Metric {
    pub name: String,
    pub expression: Expression,
    #[serde(default)]
    pub entity: String,
    #[serde(default = "default_unknown")]
    pub data_type: String,
    #[serde(default)]
    pub format_string: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Parameter {
    pub name: String,
    pub data_type: String,
    #[serde(default)]
    pub is_set: bool,
    #[serde(default)]
    pub default_value: Value,
    #[serde(default)]
    pub allowed_values: Vec<Value>,
    #[serde(default)]
    pub expression: Option<Expression>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Filter {
    pub name: String,
    pub target: Expression,
    pub operator: String,
    #[serde(default)]
    pub values: Vec<Value>,
    #[serde(default)]
    pub applies_to: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub viewer_hidden: bool,
    #[serde(default)]
    pub viewer_locked: bool,
    #[serde(default)]
    pub context: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RLSIntent {
    pub name: String,
    pub entity: String,
    pub expression: Expression,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Expression {
    pub kind: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default = "default_unknown")]
    pub data_type: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub distinct: bool,
    #[serde(default)]
    pub children: Vec<Expression>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Dataset {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PresentationIR {
    pub schema_version: String,
    #[serde(default)]
    pub doc_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pages: Vec<PagePresentation>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PagePresentation {
    pub page_id: String,
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default = "default_page_width")]
    pub width: f64,
    #[serde(default = "default_page_height")]
    pub height: f64,
    #[serde(default)]
    pub visuals: Vec<VisualPresentation>,
}

fn default_page_width() -> f64 {
    1280.0
}

fn default_page_height() -> f64 {
    720.0
}

#[derive(Debug, Clone, Deserialize)]
pub struct VisualPresentation {
    pub visual_id: String,
    pub intent: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub geometry: VisualGeometry,
    #[serde(default)]
    pub bindings: Vec<DataBinding>,
    #[serde(default = "default_true")]
    pub is_visible: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VisualGeometry {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default = "default_vis_width")]
    pub width: f64,
    #[serde(default = "default_vis_height")]
    pub height: f64,
    #[serde(default)]
    pub z_index: i64,
}

impl Default for VisualGeometry {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
            z_index: 0,
        }
    }
}

fn default_vis_width() -> f64 {
    400.0
}

fn default_vis_height() -> f64 {
    300.0
}

#[derive(Debug, Clone, Deserialize)]
pub struct DataBinding {
    pub binding_id: String,
    pub field_name: String,
    pub role: String,
    #[serde(default)]
    pub aggregation: Option<String>,
    #[serde(default)]
    pub format_string: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub sort_order: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InteractionIR {
    pub schema_version: String,
    #[serde(default)]
    pub doc_id: String,
    #[serde(default)]
    pub global_filters: Vec<FilterCondition>,
    #[serde(default)]
    pub pages: Vec<PageInteractionSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PageInteractionSpec {
    pub page_id: String,
    #[serde(default)]
    pub selections: Vec<Value>,
    #[serde(default)]
    pub filters: Vec<FilterCondition>,
    #[serde(default)]
    pub cross_filters: Vec<CrossFilterRule>,
    #[serde(default)]
    pub drills: Vec<Value>,
    #[serde(default)]
    pub tooltips: Vec<Value>,
    #[serde(default)]
    pub navigations: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FilterCondition {
    pub filter_id: String,
    #[serde(default)]
    pub name: String,
    pub target_field: String,
    pub operator: String,
    #[serde(default)]
    pub values: Vec<Value>,
    #[serde(default = "default_scope_page")]
    pub scope: String,
    #[serde(default)]
    pub target_visual_ids: Vec<String>,
    #[serde(default)]
    pub is_interactive_slicer: bool,
}

fn default_scope_page() -> String {
    "page".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct CrossFilterRule {
    pub rule_id: String,
    pub source_visual_id: String,
    #[serde(default)]
    pub target_visual_ids: Vec<String>,
    #[serde(default = "default_behavior_filter")]
    pub behavior: String,
    #[serde(default)]
    pub bidirectional: bool,
}

fn default_behavior_filter() -> String {
    "filter".to_string()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PBIPFile {
    pub relative_path: String,
    pub content: String,
    pub kind: String,
}

impl PBIPFile {
    pub fn new(
        relative_path: impl Into<String>,
        content: impl Into<String>,
        kind: impl Into<String>,
    ) -> Result<Self, ExportError> {
        let relative_path = relative_path.into();
        let content = content.into();
        let kind = kind.into();
        if relative_path.is_empty() {
            return Err(ExportError::value_error(
                "PBIPFile.relative_path is required",
            ));
        }
        if !matches!(
            kind.as_str(),
            "pbip_entry" | "platform" | "pbir_json" | "tmdl"
        ) {
            return Err(ExportError::value_error(format!(
                "PBIPFile.kind no permitido: {}",
                py_repr_str(&kind)
            )));
        }
        if relative_path.contains('\\') || relative_path.starts_with('/') {
            return Err(ExportError::value_error(format!(
                "PBIPFile.relative_path debe ser POSIX relativa: {}",
                py_repr_str(&relative_path)
            )));
        }
        if relative_path.split('/').any(|seg| seg == "..") {
            return Err(ExportError::value_error(format!(
                "PBIPFile.relative_path con '..': {}",
                py_repr_str(&relative_path)
            )));
        }
        Ok(Self {
            relative_path,
            content,
            kind,
        })
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PBIPProject {
    pub schema_version: String,
    pub display_name: String,
    pub origin: String,
    pub source_model: String,
    pub files: Vec<PBIPFile>,
    pub approximations: Vec<BTreeMap<String, String>>,
}

impl PBIPProject {
    pub fn new(
        display_name: String,
        origin: String,
        source_model: String,
        files: Vec<PBIPFile>,
        approximations: Vec<BTreeMap<String, String>>,
    ) -> Result<Self, ExportError> {
        if display_name.is_empty() {
            return Err(ExportError::value_error(
                "PBIPProject.display_name is required",
            ));
        }
        if source_model.is_empty() {
            return Err(ExportError::value_error(
                "PBIPProject.source_model is required",
            ));
        }
        if files.len() > MAX_FILES {
            return Err(ExportError::bounds("PBIPProject file budget exceeded"));
        }
        let mut seen = HashSet::with_capacity(files.len());
        for f in &files {
            if !seen.insert(f.relative_path.as_str()) {
                return Err(ExportError::value_error(format!(
                    "rutas PBIPFile duplicadas: ['{}']",
                    f.relative_path
                )));
            }
        }
        Ok(Self {
            schema_version: PBIP_SCHEMA_VERSION.to_string(),
            display_name,
            origin,
            source_model,
            files,
            approximations,
        })
    }
}

pub fn make_approx(
    category: &str,
    source: &str,
    detail: impl Into<String>,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("category".to_string(), category.to_string());
    map.insert("source".to_string(), source.to_string());
    map.insert("detail".to_string(), detail.into());
    map
}

pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0x0f));
    }
    out
}

fn hex_nibble(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'a' + (v - 10)) as char,
        _ => '0',
    }
}

pub fn format_uuid_bytes(bytes: &[u8; 16]) -> String {
    let mut s = String::with_capacity(36);
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push(hex_nibble(b >> 4));
        s.push(hex_nibble(b & 0x0f));
    }
    s
}

pub fn uuid5_namespace_url(name: &str) -> String {
    const NAMESPACE_URL: [u8; 16] = [
        0x6b, 0xa7, 0xb8, 0x11, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30,
        0xc8,
    ];
    let mut hasher = Sha1::new();
    hasher.update(NAMESPACE_URL);
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid_bytes(&bytes)
}

pub fn safe_stem(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_sep = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            in_sep = false;
        } else if !in_sep {
            out.push('_');
            in_sep = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "bi_bridge_project".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn py_repr_str(s: &str) -> String {
    let has_single = s.contains('\'');
    let has_double = s.contains('"');
    let quote = if has_single && !has_double { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !dataviz_pycompat::is_printable(c) => {
                use std::fmt::Write;
                let code = c as u32;
                match code {
                    0..=0xff => write!(out, "\\x{code:02x}"),
                    0x100..=0xffff => write!(out, "\\u{code:04x}"),
                    _ => write!(out, "\\U{code:08x}"),
                }
                .expect("writing to a string cannot fail");
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

pub fn py_repr_str_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| py_repr_str(s)).collect();
    format!("[{}]", inner.join(", "))
}

pub use dataviz_pycompat::casefold as casefold_str;

pub fn py_splitlines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            lines.push(&s[start..i]);
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            lines.push(&s[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        lines.push(&s[start..]);
    }
    lines
}

pub fn sort_json_value(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(sort_json_value).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = Map::with_capacity(entries.len());
            for (k, v) in entries {
                sorted.insert(k, sort_json_value(v));
            }
            Value::Object(sorted)
        }
        other => other,
    }
}

pub fn canonical_json(value: &Value) -> Result<String, ExportError> {
    let sorted = sort_json_value(value.clone());
    serde_json::to_string_pretty(&sorted)
        .map_err(|e| ExportError::invalid(format!("json serialization failed: {e}")))
}

#[derive(Debug, Clone, Copy)]
pub enum ParsedNumber<'a> {
    Int(&'a str),
    Float(f64),
}

pub fn canonical_int_str(raw: &str) -> Cow<'_, str> {
    if raw == "-0" {
        Cow::Borrowed("0")
    } else {
        Cow::Borrowed(raw)
    }
}

pub fn parse_json_number(n: &Number) -> Result<ParsedNumber<'_>, ExportError> {
    let raw = n.as_str();
    if !raw.contains(['.', 'e', 'E']) {
        return Ok(ParsedNumber::Int(raw));
    }
    match n.as_f64() {
        Some(f) if f.is_finite() => Ok(ParsedNumber::Float(f)),
        _ => Err(ExportError::invalid("unsupported JSON number")),
    }
}

fn f64_abs_exact_decimal(abs_val: f64) -> String {
    let bits = abs_val.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let mant = bits & ((1u64 << 52) - 1);
    let exp = exp_bits - 1023;
    let sig = (1u64 << 52) | mant;
    if exp <= 52 {
        let shift = (52 - exp) as u32;
        return (sig >> shift).to_string();
    }
    const BASE: u64 = 1_000_000_000;
    let mut limbs = vec![(sig % BASE) as u32, (sig / BASE) as u32];
    if limbs.last() == Some(&0) {
        limbs.pop();
    }
    let mut rem = (exp - 52) as u32;
    while rem > 0 {
        let step = rem.min(29);
        let factor = 1u64 << step;
        let mut carry = 0u64;
        for limb in &mut limbs {
            let prod = u64::from(*limb) * factor + carry;
            *limb = (prod % BASE) as u32;
            carry = prod / BASE;
        }
        while carry > 0 {
            limbs.push((carry % BASE) as u32);
            carry /= BASE;
        }
        rem -= step;
    }
    let mut out = String::with_capacity(limbs.len() * 9);
    if let Some((&top, rest)) = limbs.split_last() {
        out.push_str(&top.to_string());
        for &limb in rest.iter().rev() {
            out.push_str(&format!("{limb:09}"));
        }
    }
    out
}

pub fn int_str_eq_f64(int_raw: &str, f: f64) -> bool {
    if !f.is_finite() || f.fract() != 0.0 {
        return false;
    }
    let canon = canonical_int_str(int_raw);
    if f == 0.0 {
        return canon == "0";
    }
    let int_neg = canon.starts_with('-');
    if int_neg != (f < 0.0) {
        return false;
    }
    let int_digits = canon.strip_prefix('-').unwrap_or(canon.as_ref());
    if int_digits.len() > 309 {
        return false;
    }
    f64_abs_exact_decimal(f.abs()) == int_digits
}

pub fn scalar_eq_python(a: &Value, b: &Value) -> bool {
    if let Some(tx) = decode_nonfinite_marker(a) {
        if let Some(ty) = decode_nonfinite_marker(b) {
            return tx != "nan" && tx == ty;
        }
        return false;
    }
    if decode_nonfinite_marker(b).is_some() {
        return false;
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Bool(x), Value::Number(y)) | (Value::Number(y), Value::Bool(x)) => {
            let target = if *x { 1 } else { 0 };
            match parse_json_number(y) {
                Ok(ParsedNumber::Int(s)) => {
                    canonical_int_str(s) == if target == 1 { "1" } else { "0" }
                }
                Ok(ParsedNumber::Float(f)) => f == f64::from(target),
                Err(_) => false,
            }
        }
        (Value::Number(x), Value::Number(y)) => {
            match (parse_json_number(x), parse_json_number(y)) {
                (Ok(ParsedNumber::Int(xs)), Ok(ParsedNumber::Int(ys))) => {
                    canonical_int_str(xs) == canonical_int_str(ys)
                }
                (Ok(ParsedNumber::Float(xf)), Ok(ParsedNumber::Float(yf))) => xf == yf,
                (Ok(ParsedNumber::Int(xs)), Ok(ParsedNumber::Float(yf)))
                | (Ok(ParsedNumber::Float(yf)), Ok(ParsedNumber::Int(xs))) => {
                    int_str_eq_f64(xs, yf)
                }
                _ => false,
            }
        }
        (Value::String(x), Value::String(y)) => x == y,
        _ => a == b,
    }
}

pub fn format_number_python(n: &Number) -> Result<String, ExportError> {
    match parse_json_number(n)? {
        ParsedNumber::Int(s) => Ok(canonical_int_str(s).into_owned()),
        ParsedNumber::Float(f) => format_f64_python(f),
    }
}

pub fn format_f64_python(f: f64) -> Result<String, ExportError> {
    if !f.is_finite() {
        return Err(ExportError::value_error(
            "PBIR filter literals must be finite",
        ));
    }
    let s = serde_json::to_string(&f)
        .map_err(|_| ExportError::value_error("PBIR filter literals must be finite"))?;
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else {
        (false, s.as_str())
    };
    let abs = f.abs();
    let formatted = if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        if let Some((mant, exp_str)) = body.split_once(['e', 'E']) {
            let exp_val: i32 = exp_str.parse().unwrap_or(0);
            let sign = if exp_val < 0 { '-' } else { '+' };
            format!("{mant}e{sign}{:02}", exp_val.abs())
        } else if let Some((int_part, frac_part)) = body.split_once('.') {
            if abs >= 1e16 {
                let digits = format!("{int_part}{frac_part}");
                let trimmed = digits.trim_end_matches('0');
                let sig = if trimmed.is_empty() { "0" } else { trimmed };
                let exp = (int_part.len() as i32) - 1;
                let mant = if sig.len() == 1 {
                    sig.to_string()
                } else {
                    format!("{}.{}", &sig[..1], &sig[1..])
                };
                format!("{mant}e+{exp:02}")
            } else {
                let zeros = frac_part.bytes().take_while(|&b| b == b'0').count();
                let sig_all = &frac_part[zeros..];
                let sig = sig_all.trim_end_matches('0');
                let exp = -((zeros as i32) + 1);
                let mant = if sig.len() <= 1 {
                    sig.to_string()
                } else {
                    format!("{}.{}", &sig[..1], &sig[1..])
                };
                format!("{mant}e-{:02}", exp.abs())
            }
        } else {
            body.to_string()
        }
    } else if let Some((mant, exp_str)) = body.split_once(['e', 'E']) {
        let exp_val: i32 = exp_str.parse().unwrap_or(0);
        let sign = if exp_val < 0 { '-' } else { '+' };
        format!("{mant}e{sign}{:02}", exp_val.abs())
    } else {
        body.to_string()
    };
    if neg {
        Ok(format!("-{formatted}"))
    } else {
        Ok(formatted)
    }
}

pub fn decode_nonfinite_marker(value: &Value) -> Option<&'static str> {
    if let Value::Object(map) = value
        && map.len() == 1
        && let Some(Value::String(tag)) = map.get("$nonfinite")
    {
        return match tag.as_str() {
            "nan" => Some("nan"),
            "inf" => Some("inf"),
            "-inf" => Some("-inf"),
            _ => None,
        };
    }
    None
}

pub fn sanitize_nonfinite_to_null(value: &Value) -> Value {
    if decode_nonfinite_marker(value).is_some() {
        return Value::Null;
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sanitize_nonfinite_to_null).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), sanitize_nonfinite_to_null(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn validate_json_value(
    value: &Value,
    depth: usize,
    visits: &mut usize,
) -> Result<(), ExportError> {
    if depth > MAX_JSON_VALUE_DEPTH {
        return Err(ExportError::bounds("json value depth budget exceeded"));
    }
    *visits += 1;
    if *visits > MAX_JSON_VALUE_NODES {
        return Err(ExportError::bounds("json value node budget exceeded"));
    }
    match value {
        Value::Number(n) => {
            parse_json_number(n)?;
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                validate_json_value(item, depth + 1, visits)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for v in map.values() {
                validate_json_value(v, depth + 1, visits)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_expression_tree(expr: &Expression) -> Result<(), ExportError> {
    let mut visits = 0usize;
    let mut val_visits = 0usize;
    validate_expr_node(expr, 0, &mut visits, &mut val_visits)
}

fn is_forbidden_opaque_dax_lead(text: &str) -> bool {
    let trimmed = text.trim_start();
    let end = trimmed
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(trimmed.len());
    if end == 0 {
        return false;
    }
    let word = &trimmed[..end];
    matches!(
        word.to_ascii_lowercase().as_str(),
        "select"
            | "insert"
            | "update"
            | "delete"
            | "create"
            | "alter"
            | "drop"
            | "truncate"
            | "merge"
            | "grant"
            | "revoke"
            | "execute"
            | "exec"
            | "pragma"
            | "attach"
            | "detach"
            | "vacuum"
            | "import"
            | "from"
            | "def"
            | "class"
            | "lambda"
            | "print"
            | "eval"
    )
}

fn validate_expr_node(
    expr: &Expression,
    depth: usize,
    visits: &mut usize,
    val_visits: &mut usize,
) -> Result<(), ExportError> {
    if depth > MAX_EXPR_DEPTH {
        return Err(ExportError::bounds("expression depth budget exceeded"));
    }
    *visits += 1;
    if *visits > MAX_EXPR_VISITS {
        return Err(ExportError::bounds("expression node budget exceeded"));
    }
    let allowed_kind = matches!(
        expr.kind.as_str(),
        "literal"
            | "field_ref"
            | "parameter_ref"
            | "measure_ref"
            | "principal"
            | "unary"
            | "binary"
            | "func"
            | "agg"
            | "modify"
            | "conditional"
            | "lod"
            | "window"
            | "lookup_map"
            | "set_membership"
            | "opaque"
    );
    if !allowed_kind {
        return Err(ExportError::value_error(format!(
            "expression kind not allowed: {}",
            py_repr_str(&expr.kind)
        )));
    }
    validate_json_value(&expr.value, 0, val_visits)?;
    match expr.kind.as_str() {
        "literal" => {
            if !expr.children.is_empty() {
                return Err(ExportError::value_error("literal must have no children"));
            }
            if !matches!(
                expr.value,
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
            ) && decode_nonfinite_marker(&expr.value).is_none()
            {
                return Err(ExportError::value_error(
                    "literal value must be a scalar (bool, int, float, str)",
                ));
            }
        }
        "lookup_map" => {
            if expr.name.is_empty() || !expr.value.is_object() || !expr.children.is_empty() {
                return Err(ExportError::value_error(
                    "lookup_map requires a source field name and mapping value",
                ));
            }
        }
        "set_membership" => {
            if expr.name.is_empty() || expr.entity.is_empty() || !expr.children.is_empty() {
                return Err(ExportError::value_error(
                    "set_membership requires set name and target field",
                ));
            }
            if !expr.value.is_null() {
                let Some(arr) = expr.value.as_array() else {
                    return Err(ExportError::value_error(
                        "set_membership value must be a list or tuple of scalars",
                    ));
                };
                for item in arr {
                    if !matches!(
                        item,
                        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
                    ) && decode_nonfinite_marker(item).is_none()
                    {
                        return Err(ExportError::value_error(
                            "set_membership value items must be scalars",
                        ));
                    }
                }
            }
        }
        "window" => {
            if !expr.value.is_null() && !expr.value.is_object() {
                return Err(ExportError::value_error(
                    "window value must be a mapping of table-calc metadata or None",
                ));
            }
            if !matches!(
                expr.name.as_str(),
                "lookup" | "min" | "max" | "sum" | "size"
            ) {
                return Err(ExportError::value_error(format!(
                    "window function not allowed: {}",
                    py_repr_str(&expr.name)
                )));
            }
        }
        "opaque" => {
            if expr.name != "dax" {
                return Err(ExportError::value_error(
                    "opaque expression language must be 'dax'",
                ));
            }
            let Some(text) = expr.value.as_str() else {
                return Err(ExportError::value_error(
                    "opaque dax expression requires a non-empty string value",
                ));
            };
            if text.trim().is_empty() {
                return Err(ExportError::value_error(
                    "opaque dax expression requires a non-empty string value",
                ));
            }
            if is_forbidden_opaque_dax_lead(text) {
                return Err(ExportError::value_error(
                    "opaque dax expression must not carry SQL/Python source",
                ));
            }
            if !expr.children.is_empty() {
                return Err(ExportError::value_error(
                    "opaque dax expression must have no children",
                ));
            }
        }
        _ => {
            if !expr.value.is_null() {
                return Err(ExportError::value_error(format!(
                    "{} expression must not have a value",
                    expr.kind
                )));
            }
        }
    }

    match expr.kind.as_str() {
        "field_ref" | "parameter_ref" | "measure_ref" => {
            if expr.name.is_empty() {
                return Err(ExportError::value_error(format!(
                    "{} requires name",
                    expr.kind
                )));
            }
            if !expr.children.is_empty() {
                return Err(ExportError::value_error(format!(
                    "{} must have no children",
                    expr.kind
                )));
            }
        }
        "principal" => {
            if !expr.children.is_empty() {
                return Err(ExportError::value_error("principal must have no children"));
            }
        }
        "unary" => {
            if !matches!(expr.op.as_str(), "neg" | "not") {
                return Err(ExportError::value_error(format!(
                    "unary op not allowed: {}",
                    py_repr_str(&expr.op)
                )));
            }
            if expr.children.len() != 1 {
                return Err(ExportError::value_error("unary requires exactly one child"));
            }
        }
        "binary" => {
            if !matches!(
                expr.op.as_str(),
                "add"
                    | "sub"
                    | "mul"
                    | "div"
                    | "concat"
                    | "eq"
                    | "ne"
                    | "lt"
                    | "le"
                    | "gt"
                    | "ge"
                    | "and"
                    | "or"
            ) {
                return Err(ExportError::value_error(format!(
                    "binary op not allowed: {}",
                    py_repr_str(&expr.op)
                )));
            }
            if expr.children.len() != 2 {
                return Err(ExportError::value_error(
                    "binary requires exactly two children",
                ));
            }
        }
        "func" => {
            if expr.name == "to_integer" && expr.children.len() != 1 {
                return Err(ExportError::value_error(
                    "to_integer requires exactly one argument",
                ));
            }
            if !matches!(
                expr.name.as_str(),
                "abs"
                    | "round"
                    | "floor"
                    | "ceil"
                    | "coalesce"
                    | "is_blank"
                    | "lower"
                    | "upper"
                    | "substring"
                    | "length"
                    | "trim"
                    | "year"
                    | "month"
                    | "day"
                    | "quarter"
                    | "hour"
                    | "minute"
                    | "second"
                    | "date_add"
                    | "date_diff"
                    | "date_trunc"
                    | "today"
                    | "now"
                    | "cast"
                    | "contains"
                    | "regexp_extract"
                    | "regexp_replace"
                    | "split"
                    | "to_string"
                    | "to_integer"
            ) {
                return Err(ExportError::value_error(format!(
                    "scalar function not allowed: {}",
                    py_repr_str(&expr.name)
                )));
            }
        }
        "agg" => {
            if !matches!(
                expr.name.as_str(),
                "sum" | "avg" | "count" | "count_distinct" | "min" | "max" | "median"
            ) {
                return Err(ExportError::value_error(format!(
                    "aggregation function not allowed: {}",
                    py_repr_str(&expr.name)
                )));
            }
            if !(1..=2).contains(&expr.children.len()) {
                return Err(ExportError::value_error(
                    "agg requires one or two children (expression [, filter])",
                ));
            }
        }
        "modify" => {
            if expr.children.is_empty() {
                return Err(ExportError::value_error(
                    "modify requires a body expression",
                ));
            }
        }
        "conditional" => {
            if expr.children.len() != 3 {
                return Err(ExportError::value_error(
                    "conditional requires condition, true and false expressions",
                ));
            }
        }
        "lod" => {
            if !matches!(expr.name.as_str(), "fixed" | "include" | "exclude") {
                return Err(ExportError::value_error(format!(
                    "lod name not allowed: {}",
                    py_repr_str(&expr.name)
                )));
            }
            if expr.children.is_empty() {
                return Err(ExportError::value_error("lod requires a body expression"));
            }
        }
        _ => {}
    }

    for child in &expr.children {
        validate_expr_node(child, depth + 1, visits, val_visits)?;
    }
    Ok(())
}

pub fn check_opaque_scope(
    expr: &Expression,
    context: &str,
    allow_root: bool,
) -> Result<(), ExportError> {
    let count = count_opaque_nodes(expr);
    if count == 0 {
        return Ok(());
    }
    if allow_root && expr.kind == "opaque" && count == 1 {
        return Ok(());
    }
    Err(ExportError::value_error(format!(
        "{context}: opaque DAX is only allowed as a whole metric or field expression"
    )))
}

fn count_opaque_nodes(expr: &Expression) -> usize {
    let self_count = usize::from(expr.kind == "opaque");
    self_count + expr.children.iter().map(count_opaque_nodes).sum::<usize>()
}
