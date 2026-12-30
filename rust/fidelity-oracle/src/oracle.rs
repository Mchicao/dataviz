use crate::{MAX_BYTES, MAX_DEPTH, MAX_NODES, OracleError, Result};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const SCHEMA_VERSION: &str = "1.0.0";

struct Tolerances {
    value_abs: f64,
    value_rel: f64,
    geometry_abs: f64,
    confidence_native: f64,
    confidence_extended: f64,
    confidence_approximate: f64,
}

impl Tolerances {
    fn from_value(v: &Value) -> Result<Self> {
        Ok(Self {
            value_abs: req_f64(v, "value_abs")?,
            value_rel: req_f64(v, "value_rel")?,
            geometry_abs: req_f64(v, "geometry_abs")?,
            confidence_native: req_f64(v, "confidence_native")?,
            confidence_extended: req_f64(v, "confidence_extended")?,
            confidence_approximate: req_f64(v, "confidence_approximate")?,
        })
    }

    fn value_within(&self, expected: f64, actual: f64) -> bool {
        let delta = (expected - actual).abs();
        delta <= self.value_abs.max(self.value_rel * expected.abs())
    }

    fn geometry_within(&self, expected: f64, actual: f64) -> bool {
        (expected - actual).abs() <= self.geometry_abs
    }
}

struct TableIndex {
    name: String,
    columns: HashSet<String>,
    file_path: String,
}

struct ArtifactIndex {
    field_owners: HashMap<String, String>,
    tables: Vec<TableIndex>,
    measures: HashMap<String, String>,
    relationships: Vec<(String, String)>,
    model_file: String,
    relationship_file: String,
    pages: Vec<(String, Value)>,
    page_positions: HashMap<String, usize>,
    visuals: HashMap<String, Vec<Value>>,
    report_filters: Vec<Value>,
    page_filters: Vec<(String, Vec<Value>)>,
    visual_filters: Vec<(String, Vec<Value>)>,
    report_file: String,
}

impl ArtifactIndex {
    fn table(&self, name: &str) -> Option<&TableIndex> {
        self.tables.iter().find(|t| t.name == name)
    }

    fn page_by_display(&self, display_name: &str) -> Option<&Value> {
        self.pages
            .iter()
            .map(|(_, page)| page)
            .find(|page| json_display_str(page.get("displayName")) == display_name)
    }

    fn page_filters_for(&self, display_name: &str) -> &[Value] {
        for (pname, filters) in &self.page_filters {
            if let Some(&idx) = self.page_positions.get(pname) {
                let page_json = &self.pages[idx].1;
                if json_display_str(page_json.get("displayName")) == display_name {
                    return filters.as_slice();
                }
            }
        }
        &[]
    }

    fn visual_filters_for(&self, display_name: &str) -> &[Value] {
        for (pname, filters) in &self.visual_filters {
            if let Some(&idx) = self.page_positions.get(pname) {
                let page_json = &self.pages[idx].1;
                if json_display_str(page_json.get("displayName")) == display_name {
                    return filters.as_slice();
                }
            }
        }
        &[]
    }
}

fn table_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^table\s+(.+)$").unwrap_or_else(|_| unreachable!()))
}

fn column_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\tcolumn\s+(.+?)\s*$").unwrap_or_else(|_| unreachable!()))
}

fn measure_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\tmeasure\s+'([^']+)'").unwrap_or_else(|_| unreachable!()))
}

fn relationship_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\trelationship\s+(?:'([^']+)'|\[([^\]]+)\])\s*\[([^\]]+)\]\s+to\s+(?:'([^']+)'|\[([^\]]+)\])\s*\[([^\]]+)\]",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

fn cred_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[a-zA-Z0-9_.%+\-]+:[^/@]+@").unwrap_or_else(|_| unreachable!()))
}

fn req_str<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| OracleError::Internal(format!("missing string {key}")))
}

fn req_f64(obj: &Value, key: &str) -> Result<f64> {
    let val = obj
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| OracleError::Internal(format!("missing number {key}")))?;
    if !val.is_finite() {
        return Err(OracleError::InvalidInput(format!("nonfinite {key}")));
    }
    Ok(val)
}

fn req_array<'a>(obj: &'a Value, key: &str) -> Result<&'a [Value]> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| OracleError::Internal(format!("missing array {key}")))
}

fn strip_quotes(value: &str) -> &str {
    let trimmed = dataviz_pycompat::strip(value);
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

pub(crate) fn sanitize_relative_path(path: &str) -> Result<String> {
    if dataviz_pycompat::strip(path).is_empty() {
        return Err(OracleError::InvalidInput(
            "La ruta no puede estar vacía".into(),
        ));
    }
    let normalized = path.replace('\\', "/");
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(OracleError::InvalidInput(format!(
            "Letra de unidad no permitida en la ruta: {path:?}"
        )));
    }
    if normalized.starts_with("//") {
        return Err(OracleError::InvalidInput(format!(
            "Ruta UNC no permitida: {path:?}"
        )));
    }
    if normalized.starts_with('/') {
        return Err(OracleError::InvalidInput(format!(
            "Ruta absoluta no permitida: {path:?}"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if parts.pop().is_none() {
                return Err(OracleError::InvalidInput(format!(
                    "La ruta escapa de la raíz del proyecto: {path:?}"
                )));
            }
            continue;
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        return Err(OracleError::InvalidInput(
            "La ruta relativa no puede quedar vacía".into(),
        ));
    }
    let sanitized = parts.join("/");
    if cred_re().is_match(&sanitized) {
        return Err(OracleError::InvalidInput(
            "La ruta contiene credenciales embebidas".into(),
        ));
    }
    Ok(sanitized)
}

pub(crate) fn validate_evidence_fields(kind: &str, locator: &str) -> Result<()> {
    if !matches!(
        kind,
        "screenshot"
            | "structural_audit"
            | "test_output"
            | "log"
            | "source_node"
            | "calculation_trace"
            | "other"
    ) {
        return Err(OracleError::InvalidInput(format!(
            "evidence kind not allowed: {kind:?}"
        )));
    }
    if dataviz_pycompat::strip(locator).is_empty() {
        return Err(OracleError::InvalidInput(
            "EvidenceRef.locator is required".into(),
        ));
    }
    if matches!(
        kind,
        "screenshot" | "structural_audit" | "test_output" | "log" | "calculation_trace"
    ) {
        let _ = sanitize_relative_path(locator)?;
    }
    Ok(())
}

fn is_native_filter_op(op: &str) -> bool {
    matches!(
        op,
        "eq" | "ne"
            | "gt"
            | "gte"
            | "lt"
            | "lte"
            | "in"
            | "not_in"
            | "between"
            | "is_null"
            | "is_not_null"
            | "contains"
            | "not_contains"
            | "starts_with"
            | "equals"
            | "not_equals"
            | "greater_than"
            | "less_than"
            | "not_starts_with"
    )
}

fn intent_to_pbir(intent: &str) -> (&'static str, bool) {
    match intent {
        "bar" => ("clusteredBarChart", true),
        "column" => ("clusteredColumnChart", true),
        "line" => ("lineChart", true),
        "area" => ("areaChart", true),
        "scatter" => ("scatterChart", true),
        "pie" => ("pieChart", true),
        "donut" => ("doughnutChart", true),
        "treemap" => ("treemap", true),
        "map" => ("azureMap", true),
        "table" => ("tableEx", true),
        "pivot_matrix" => ("pivotTable", true),
        "waterfall" => ("waterfallChart", true),
        "slicer_filter" => ("slicer", true),
        "text_box" => ("textbox", true),
        "image" => ("image", true),
        "kpi_card" => ("card", false),
        "heatmap" => ("tableEx", false),
        "gauge" => ("card", false),
        "container" => ("group", false),
        _ => ("textbox", false),
    }
}

fn py_repr_str(text: &str, escapes: &Value) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => {
                let mut key_buf = [0u8; 4];
                let key = c.encode_utf8(&mut key_buf);
                if let Some(esc) = escapes.get(&*key).and_then(Value::as_str) {
                    out.push_str(esc);
                } else if c.is_control() {
                    out.push_str(&format!("\\x{:02x}", c as u32));
                } else {
                    out.push(c);
                }
            }
        }
    }
    out.push(quote);
    out
}

fn py_repr_list(items: &[String], escapes: &Value) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&py_repr_str(item, escapes));
    }
    out.push(']');
    out
}

fn py_repr_tuple(items: &[String], escapes: &Value) -> String {
    match items.len() {
        0 => "()".to_string(),
        1 => format!("({},)", py_repr_str(&items[0], escapes)),
        _ => {
            let mut out = String::from("(");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(&py_repr_str(item, escapes));
            }
            out.push(')');
            out
        }
    }
}

fn py_float_repr(value: f64) -> String {
    if !value.is_finite() {
        if value.is_nan() {
            return "nan".to_string();
        }
        return if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    let negative = value.is_sign_negative();
    let abs_val = value.abs();
    let sci = format!("{abs_val:e}");
    let (mantissa, exp_str) = match sci.split_once('e') {
        Some(parts) => parts,
        None => return value.to_string(),
    };
    let exp: i32 = match exp_str.parse() {
        Ok(v) => v,
        Err(_) => return value.to_string(),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let mut body = String::new();
    if (-4..16).contains(&exp) {
        if exp < 0 {
            body.push_str("0.");
            for _ in 0..((-exp - 1) as usize) {
                body.push('0');
            }
            body.push_str(&digits);
        } else {
            let int_digits = (exp + 1) as usize;
            if digits.len() <= int_digits {
                body.push_str(&digits);
                for _ in 0..(int_digits - digits.len()) {
                    body.push('0');
                }
                body.push_str(".0");
            } else {
                body.push_str(&digits[..int_digits]);
                body.push('.');
                body.push_str(&digits[int_digits..]);
            }
        }
    } else {
        if digits.len() <= 1 {
            body.push_str(&digits);
        } else {
            body.push_str(&digits[..1]);
            body.push('.');
            body.push_str(&digits[1..]);
        }
        if exp >= 0 {
            body.push_str(&format!("e+{exp:02}"));
        } else {
            body.push_str(&format!("e-{:02}", -exp));
        }
    }
    if negative { format!("-{body}") } else { body }
}

fn py_number_str(v: &Value) -> String {
    if let Some(i) = v.as_i64()
        && !v.to_string().contains(['.', 'e', 'E'])
    {
        return i.to_string();
    }
    if let Some(u) = v.as_u64()
        && !v.to_string().contains(['.', 'e', 'E'])
    {
        return u.to_string();
    }
    if let Some(f) = v.as_f64() {
        return py_float_repr(f);
    }
    v.to_string()
}

fn json_display_str(opt: Option<&Value>) -> String {
    match opt {
        None | Some(Value::Null) => String::new(),
        Some(val) => py_value_str(val),
    }
}

fn json_filter_label(f: &Value) -> Option<String> {
    if let Some(v) = f.get("displayName")
        && is_py_truthy(v)
    {
        return Some(py_value_str(v));
    }
    if let Some(v) = f.get("name")
        && is_py_truthy(v)
    {
        return Some(py_value_str(v));
    }
    None
}

fn is_py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else if let Some(f) = n.as_f64() {
                f != 0.0
            } else {
                false
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_value_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(_) => py_number_str(v),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn pbir_json_to_number_f64(v: &Value) -> Result<f64> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .ok_or_else(|| OracleError::InvalidInput("nonfinite number in PBIR JSON".into())),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .ok_or_else(|| OracleError::InvalidInput("invalid numeric string in PBIR JSON".into())),
        _ => Err(OracleError::InvalidInput(
            "expected numeric value in PBIR JSON".into(),
        )),
    }
}

fn safe_json_object(content: &str) -> Result<Option<Value>> {
    let bytes = content.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Ok(None);
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    for byte in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    nodes += 1;
                }
                b'}' | b']' => {
                    depth = match depth.checked_sub(1) {
                        Some(d) => d,
                        None => return Ok(None),
                    };
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err(OracleError::Budget("PBIR JSON structural bound".into()));
            }
        }
    }
    if quoted || depth != 0 {
        return Ok(None);
    }
    let parsed: Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    if parsed.is_object() {
        Ok(Some(parsed))
    } else {
        Ok(None)
    }
}

fn parent_page_name(visual_path: &str) -> Option<String> {
    let parts: Vec<&str> = visual_path.split('/').collect();
    if parts.len() < 4 {
        return None;
    }
    Some(parts[parts.len() - 4].to_string())
}

fn parse_table_file(path: &str, content: &str) -> Option<TableIndex> {
    let header = table_header_re().captures(content)?;
    let name = strip_quotes(header.get(1)?.as_str()).to_string();
    let mut columns = HashSet::new();
    for cap in column_re().captures_iter(content) {
        if let Some(m) = cap.get(1) {
            columns.insert(strip_quotes(m.as_str()).to_string());
        }
    }
    Some(TableIndex {
        name,
        columns,
        file_path: path.to_string(),
    })
}

fn parse_measures(content: &str) -> HashSet<String> {
    let mut measures = HashSet::new();
    for cap in measure_re().captures_iter(content) {
        if let Some(m) = cap.get(1) {
            measures.insert(m.as_str().to_string());
        }
    }
    measures
}

fn parse_relationships(content: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for cap in relationship_re().captures_iter(content) {
        let g1 = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let g2 = cap.get(2).map(|m| strip_quotes(m.as_str())).unwrap_or("");
        let from_entity = if !g1.is_empty() { g1 } else { g2 };
        let g4 = cap.get(4).map(|m| m.as_str()).unwrap_or("");
        let g5 = cap.get(5).map(|m| strip_quotes(m.as_str())).unwrap_or("");
        let to_entity = if !g4.is_empty() { g4 } else { g5 };
        if !from_entity.is_empty() && !to_entity.is_empty() {
            pairs.push((from_entity.to_string(), to_entity.to_string()));
        }
    }
    pairs
}

fn parse_tmdl_column_ref(value: &str) -> (String, String) {
    let text = dataviz_pycompat::strip(value);
    if text.is_empty() {
        return (String::new(), String::new());
    }
    let Some((table, column)) = text.rsplit_once('.') else {
        return (String::new(), String::new());
    };
    (
        strip_quotes(table).to_string(),
        strip_quotes(column).to_string(),
    )
}

fn split_py_lines(content: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            lines.push(&content[start..i]);
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            lines.push(&content[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < content.len() {
        lines.push(&content[start..]);
    }
    lines
}

fn parse_relationships_current(content: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut from_ref = String::new();
    let mut to_ref = String::new();
    for raw in split_py_lines(content) {
        let line = dataviz_pycompat::strip(raw);
        if line.starts_with("relationship ") {
            if !from_ref.is_empty() && !to_ref.is_empty() {
                let (from_table, _) = parse_tmdl_column_ref(&from_ref);
                let (to_table, _) = parse_tmdl_column_ref(&to_ref);
                if !from_table.is_empty() && !to_table.is_empty() {
                    pairs.push((from_table, to_table));
                }
            }
            from_ref.clear();
            to_ref.clear();
        } else if let Some(rest) = line.strip_prefix("fromColumn:") {
            from_ref = dataviz_pycompat::strip(rest).to_string();
        } else if let Some(rest) = line.strip_prefix("toColumn:") {
            to_ref = dataviz_pycompat::strip(rest).to_string();
        }
    }
    if !from_ref.is_empty() && !to_ref.is_empty() {
        let (from_table, _) = parse_tmdl_column_ref(&from_ref);
        let (to_table, _) = parse_tmdl_column_ref(&to_ref);
        if !from_table.is_empty() && !to_table.is_empty() {
            pairs.push((from_table, to_table));
        }
    }
    pairs
}

fn extract_filter_dicts(data: &Value) -> Vec<Value> {
    let Some(config) = data.get("filterConfig").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(filters) = config.get("filters").and_then(Value::as_array) else {
        return Vec::new();
    };
    filters
        .iter()
        .filter(|item| item.is_object())
        .cloned()
        .collect()
}

fn insert_page_filters(vec: &mut Vec<(String, Vec<Value>)>, page_name: &str, filters: Vec<Value>) {
    if let Some((_, slot)) = vec.iter_mut().find(|(k, _)| k == page_name) {
        *slot = filters;
    } else {
        vec.push((page_name.to_string(), filters));
    }
}

fn extend_visual_filters(
    vec: &mut Vec<(String, Vec<Value>)>,
    page_name: &str,
    filters: Vec<Value>,
) {
    if let Some((_, slot)) = vec.iter_mut().find(|(k, _)| k == page_name) {
        slot.extend(filters);
    } else {
        vec.push((page_name.to_string(), filters));
    }
}

fn build_index(project: &Value, model: &Value) -> Result<ArtifactIndex> {
    let mut field_owners = HashMap::<String, String>::new();
    for entity in req_array(model, "entities")? {
        let owner = req_str(entity, "name")?;
        for field in req_array(entity, "fields")? {
            field_owners
                .entry(req_str(field, "name")?.to_owned())
                .and_modify(|known| {
                    if known != owner {
                        known.clear();
                    }
                })
                .or_insert_with(|| owner.to_owned());
        }
    }
    for metric in req_array(model, "metrics")? {
        if let Some(owner) = metric["entity"].as_str().filter(|s| !s.is_empty()) {
            field_owners.insert(req_str(metric, "name")?.to_owned(), owner.to_owned());
        }
    }
    let mut tables: Vec<TableIndex> = Vec::new();
    let mut measures: HashMap<String, String> = HashMap::new();
    let mut relationships: Vec<(String, String)> = Vec::new();
    let mut model_file = String::new();
    let mut relationship_file = String::new();
    let mut pages: Vec<(String, Value)> = Vec::new();
    let mut page_positions: HashMap<String, usize> = HashMap::new();
    let mut visuals: HashMap<String, Vec<Value>> = HashMap::new();
    let mut report_filters: Vec<Value> = Vec::new();
    let mut page_filters: Vec<(String, Vec<Value>)> = Vec::new();
    let mut visual_filters: Vec<(String, Vec<Value>)> = Vec::new();
    let mut report_file = String::new();

    for file in req_array(project, "files")? {
        let path = req_str(file, "relative_path")?;
        let kind = req_str(file, "kind")?;
        let content = req_str(file, "content")?;
        if kind == "tmdl" {
            if path.ends_with("/model.tmdl") || path.ends_with("model.tmdl") {
                model_file = path.to_string();
                relationships.extend(parse_relationships(content));
            } else if path.ends_with("/relationships.tmdl") || path.ends_with("relationships.tmdl")
            {
                relationship_file = path.to_string();
                relationships.extend(parse_relationships_current(content));
            } else if (path.contains("/tables/") || path.ends_with(".tmdl"))
                && let Some(table) = parse_table_file(path, content)
            {
                for name in parse_measures(content) {
                    field_owners
                        .entry(name.clone())
                        .or_insert_with(|| table.name.clone());
                    measures.entry(name).or_insert_with(|| path.to_string());
                }
                tables.push(table);
            }
        } else if kind == "pbir_json" {
            let Some(data) = safe_json_object(content)? else {
                continue;
            };
            if path.ends_with("/report.json") || path.ends_with("report.json") {
                report_file = path.to_string();
                report_filters = extract_filter_dicts(&data);
            } else if path.ends_with("/page.json") || path.ends_with("page.json") {
                if let Some(page_name) = data.get("name").and_then(Value::as_str)
                    && !page_name.is_empty()
                {
                    let page_name_owned = page_name.to_string();
                    let has_filters_list = match data.get("filterConfig").and_then(Value::as_object)
                    {
                        Some(cfg) => cfg.get("filters").is_none_or(|f| f.is_array()),
                        None => true,
                    };
                    if has_filters_list {
                        insert_page_filters(
                            &mut page_filters,
                            &page_name_owned,
                            extract_filter_dicts(&data),
                        );
                    }
                    if let Some(&idx) = page_positions.get(&page_name_owned) {
                        pages[idx].1 = data;
                    } else {
                        let idx = pages.len();
                        page_positions.insert(page_name_owned.clone(), idx);
                        pages.push((page_name_owned, data));
                    }
                }
            } else if (path.ends_with("/visual.json") || path.ends_with("visual.json"))
                && let Some(page_name) = parent_page_name(path)
            {
                let has_filters_list = match data.get("filterConfig").and_then(Value::as_object) {
                    Some(cfg) => cfg.get("filters").is_none_or(|f| f.is_array()),
                    None => true,
                };
                if has_filters_list {
                    let filters = extract_filter_dicts(&data);
                    extend_visual_filters(&mut visual_filters, &page_name, filters);
                }
                visuals.entry(page_name).or_default().push(data);
            }
        }
    }

    Ok(ArtifactIndex {
        field_owners,
        tables,
        measures,
        relationships,
        model_file,
        relationship_file,
        pages,
        page_positions,
        visuals,
        report_filters,
        page_filters,
        visual_filters,
        report_file,
    })
}

fn make_evidence(locator: &str, description: &str) -> Result<Value> {
    let clean = sanitize_relative_path(locator)?;
    Ok(json!({
        "kind": "structural_audit",
        "locator": clean,
        "description": description,
    }))
}

fn native_verdict(
    element_kind: &str,
    name: &str,
    source_id: &str,
    destination: &str,
    confidence: f64,
    evidence: Vec<Value>,
) -> Value {
    json!({
        "element": {
            "element_kind": element_kind,
            "name": name,
            "source_id": source_id,
        },
        "destination": destination,
        "support_level": "native",
        "reason_code": "none",
        "reason": "",
        "confidence": confidence,
        "manual_review": false,
        "evidence": evidence,
    })
}

#[allow(clippy::too_many_arguments)]
fn non_native_verdict(
    element_kind: &str,
    name: &str,
    source_id: &str,
    destination: &str,
    support_level: &str,
    reason_code: &str,
    reason: String,
    confidence: f64,
    evidence: Vec<Value>,
    manual_review: bool,
) -> Value {
    json!({
        "element": {
            "element_kind": element_kind,
            "name": name,
            "source_id": source_id,
        },
        "destination": destination,
        "support_level": support_level,
        "reason_code": reason_code,
        "reason": reason,
        "confidence": confidence,
        "manual_review": manual_review,
        "evidence": evidence,
    })
}

fn assess_structure(
    model: &Value,
    index: &ArtifactIndex,
    destination: &str,
    tol: &Tolerances,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let mut verdicts = Vec::new();

    for entity in req_array(model, "entities")? {
        let ename = req_str(entity, "name")?;
        let source_id = format!("entity:{ename}");
        let table = index.table(ename);
        let Some(table) = table else {
            verdicts.push(non_native_verdict(
                "datasource",
                ename,
                &source_id,
                destination,
                "unsupported",
                "no_native_equivalent",
                format!(
                    "entity {} has no table in the generated model",
                    py_repr_str(ename, escapes)
                ),
                0.2,
                Vec::new(),
                true,
            ));
            continue;
        };
        let ev = vec![make_evidence(
            &table.file_path,
            &format!("table '{ename}' structural audit"),
        )?];
        let fields = req_array(entity, "fields")?;
        let mut missing = Vec::new();
        for f in fields {
            let fname = req_str(f, "name")?;
            if !table.columns.contains(fname) {
                missing.push(fname.to_string());
            }
        }
        if !missing.is_empty() {
            verdicts.push(non_native_verdict(
                "datasource",
                ename,
                &source_id,
                destination,
                "extended",
                "partial_support",
                format!(
                    "entity {} present but {} field(s) missing: {}",
                    py_repr_str(ename, escapes),
                    missing.len(),
                    py_repr_list(&missing, escapes),
                ),
                tol.confidence_extended,
                ev,
                false,
            ));
        } else {
            verdicts.push(native_verdict(
                "datasource",
                ename,
                &source_id,
                destination,
                tol.confidence_native,
                ev,
            ));
        }
        for fld in fields {
            let fname = req_str(fld, "name")?;
            let field_name = format!("{ename}.{fname}");
            let field_sid = format!("field:{ename}:{fname}");
            let present = table.columns.contains(fname);
            let state = if present { "present" } else { "absent" };
            let field_ev = vec![make_evidence(
                &table.file_path,
                &format!("column '{ename}.{fname}' {state}"),
            )?];
            if present {
                verdicts.push(native_verdict(
                    "layout",
                    &field_name,
                    &field_sid,
                    destination,
                    tol.confidence_native,
                    field_ev,
                ));
            } else {
                verdicts.push(non_native_verdict(
                    "layout",
                    &field_name,
                    &field_sid,
                    destination,
                    "unsupported",
                    "semantic_mismatch",
                    format!(
                        "column {ename}.{} not found in table",
                        py_repr_str(fname, escapes)
                    ),
                    0.2,
                    field_ev,
                    true,
                ));
            }
        }
    }

    for metric in req_array(model, "metrics")? {
        let mname = req_str(metric, "name")?;
        let declared_in = index.measures.get(mname);
        let ev_file = declared_in.unwrap_or(&index.model_file).as_str();
        let ev = if !ev_file.is_empty() {
            vec![make_evidence(
                ev_file,
                &format!("measure '{mname}' structural audit"),
            )?]
        } else {
            Vec::new()
        };
        let sid = format!("measure:{mname}");
        if declared_in.is_some() {
            verdicts.push(native_verdict(
                "calculated_field",
                mname,
                &sid,
                destination,
                tol.confidence_native,
                ev,
            ));
        } else {
            verdicts.push(non_native_verdict(
                "calculated_field",
                mname,
                &sid,
                destination,
                "unsupported",
                "no_native_equivalent",
                format!(
                    "measure {} not declared in the generated model",
                    py_repr_str(mname, escapes)
                ),
                0.2,
                ev,
                true,
            ));
        }
    }

    for rel in req_array(model, "relationships")? {
        let rname = req_str(rel, "name")?;
        let from_entity = req_str(rel, "from_entity")?;
        let to_entity = req_str(rel, "to_entity")?;
        let ev_file = if !index.relationship_file.is_empty() {
            index.relationship_file.as_str()
        } else {
            index.model_file.as_str()
        };
        let ev = if !ev_file.is_empty() {
            vec![make_evidence(
                ev_file,
                &format!("relationship '{rname}' audit"),
            )?]
        } else {
            Vec::new()
        };
        let sid = format!("relationship:{rname}");
        let found = index
            .relationships
            .iter()
            .any(|(f, t)| f == from_entity && t == to_entity);
        if found {
            verdicts.push(native_verdict(
                "relationship",
                rname,
                &sid,
                destination,
                tol.confidence_native,
                ev,
            ));
        } else {
            verdicts.push(non_native_verdict(
                "relationship",
                rname,
                &sid,
                destination,
                "unsupported",
                "semantic_mismatch",
                format!(
                    "relationship {} ({from_entity}->{to_entity}) not declared in relationships.tmdl/model.tmdl",
                    py_repr_str(rname, escapes)
                ),
                0.2,
                ev,
                true,
            ));
        }
    }

    for param in req_array(model, "parameters")? {
        let pname = req_str(param, "name")?;
        verdicts.push(non_native_verdict(
            "parameter",
            pname,
            &format!("parameter:{pname}"),
            destination,
            "approximate",
            "target_limitation",
            format!(
                "parameter {} has no native PBIP slot emitted; requires manual authoring",
                py_repr_str(pname, escapes)
            ),
            tol.confidence_approximate,
            Vec::new(),
            true,
        ));
    }

    Ok(verdicts)
}

fn assess_filters(
    model: &Value,
    index: &ArtifactIndex,
    destination: &str,
    tol: &Tolerances,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let mut preserved: HashSet<String> = HashSet::new();
    for f in &index.report_filters {
        if let Some(label) = json_filter_label(f) {
            preserved.insert(label);
        }
    }
    for (_, list) in &index.page_filters {
        for f in list {
            if let Some(label) = json_filter_label(f) {
                preserved.insert(label);
            }
        }
    }
    for (_, list) in &index.visual_filters {
        for f in list {
            if let Some(label) = json_filter_label(f) {
                preserved.insert(label);
            }
        }
    }

    let ev_file = index.report_file.as_str();
    let mut verdicts = Vec::new();
    for flt in req_array(model, "filters")? {
        let name = req_str(flt, "name")?;
        let op = req_str(flt, "operator")?;
        let ev = if !ev_file.is_empty() {
            vec![make_evidence(
                ev_file,
                &format!("filter '{name}' preservation audit"),
            )?]
        } else {
            Vec::new()
        };
        let sid = format!("filter:{name}");
        if !preserved.contains(name) {
            verdicts.push(non_native_verdict(
                "filter",
                name,
                &sid,
                destination,
                "unsupported",
                "semantic_mismatch",
                format!(
                    "filter {} not emitted in PBIR filterConfig",
                    py_repr_str(name, escapes)
                ),
                0.2,
                ev,
                true,
            ));
        } else if is_native_filter_op(op) {
            verdicts.push(native_verdict(
                "filter",
                name,
                &sid,
                destination,
                tol.confidence_native,
                ev,
            ));
        } else {
            verdicts.push(non_native_verdict(
                "filter",
                name,
                &sid,
                destination,
                "approximate",
                "target_limitation",
                format!(
                    "filter {} preserved but operator {} has no direct PBIR equivalent",
                    py_repr_str(name, escapes),
                    py_repr_str(op, escapes)
                ),
                tol.confidence_approximate,
                ev,
                false,
            ));
        }
    }
    Ok(verdicts)
}

struct Projection<'a> {
    role: &'a str,
    entity: &'a str,
    property: &'a str,
}

fn native_projections(visual_json: &Value) -> Vec<Projection<'_>> {
    let mut fields = Vec::new();
    let Some(query_state) = visual_json
        .get("visual")
        .and_then(|v| v.as_object())
        .and_then(|v| v.get("query"))
        .and_then(|q| q.as_object())
        .and_then(|q| q.get("queryState"))
        .and_then(|qs| qs.as_object())
    else {
        return fields;
    };
    for (bucket, role) in query_state {
        let Some(projections) = role
            .as_object()
            .and_then(|r| r.get("projections"))
            .and_then(|p| p.as_array())
        else {
            continue;
        };
        for projection in projections {
            let mut field = &projection["field"];
            while let Some(inner) = field
                .pointer("/Aggregation/Expression")
                .or_else(|| field.get("Expression"))
            {
                field = inner;
            }
            let reference = field.get("Measure").unwrap_or(&field["Column"]);
            fields.push(Projection {
                role: bucket,
                entity: reference
                    .pointer("/Expression/SourceRef/Entity")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                property: reference["Property"].as_str().unwrap_or_default(),
            });
        }
    }
    fields
}

fn native_visual_fields(visual_json: &Value) -> Vec<String> {
    let mut fields: Vec<_> = native_projections(visual_json)
        .into_iter()
        .map(|p| p.property.to_owned())
        .collect();
    fields.sort();
    fields
}

fn native_visual_title(visual_json: &Value) -> String {
    let value = visual_json
        .get("visual")
        .and_then(|v| v.get("visualContainerObjects"))
        .and_then(|o| o.get("title"))
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|item| item.get("properties"))
        .and_then(|p| p.get("text"))
        .and_then(|t| t.get("expr"))
        .and_then(|e| e.get("Literal"))
        .and_then(|l| l.get("Value"));
    match value {
        Some(v) => py_value_str(v).trim_matches('\'').to_string(),
        None => String::new(),
    }
}

type VisualSig = (String, Vec<String>, String);

fn visual_signature(visual_json: &Value) -> VisualSig {
    let visual_type = match visual_json.get("visual").and_then(|v| v.get("visualType")) {
        Some(v) => py_value_str(v),
        None => String::new(),
    };
    (
        visual_type,
        native_visual_fields(visual_json),
        native_visual_title(visual_json),
    )
}

fn source_visual_signature(visual: &Value) -> Result<VisualSig> {
    let intent = req_str(visual, "intent")?;
    let title = req_str(visual, "title")?.to_string();
    let (visual_type, _) = intent_to_pbir(intent);
    let mut fields = Vec::new();
    for b in req_array(visual, "bindings")? {
        fields.push(source_target(b)?.1.to_owned());
    }
    fields.sort();
    Ok((visual_type.to_string(), fields, title))
}

fn geometry_ok(correlated: &Value, visual: &Value, tol: &Tolerances) -> Result<bool> {
    let Some(pos) = correlated.get("position").and_then(Value::as_object) else {
        return Ok(false);
    };
    if pos.is_empty() {
        return Ok(false);
    }
    let geom = &visual["geometry"];
    for key in ["x", "y", "width", "height"] {
        let expected = req_f64(geom, key)?;
        let actual = match pos.get(key) {
            Some(v) => pbir_json_to_number_f64(v)?,
            None => 0.0,
        };
        if !tol.geometry_within(expected, actual) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn source_target(binding: &Value) -> Result<(&str, &str)> {
    let name = req_str(binding, "field_name")?;
    let owner = binding["entity"].as_str().unwrap_or_default();
    if owner.is_empty() {
        return Ok(name.split_once('.').unwrap_or(("", name)));
    }
    Ok((
        owner,
        name.strip_prefix(owner)
            .and_then(|rest| rest.strip_prefix('.'))
            .unwrap_or(name),
    ))
}

fn pbir_role<'a>(intent: &str, role: &'a str) -> &'a str {
    let role = role
        .rsplit_once('_')
        .filter(|(base, n)| {
            !base.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
        })
        .map_or(role, |(base, _)| base);
    match (intent, role) {
        ("table" | "slicer_filter" | "kpi_card" | "heatmap", _) => "Values",
        ("pivot_matrix", "row" | "y_axis") => "Rows",
        ("pivot_matrix", "column" | "x_axis") => "Columns",
        ("pivot_matrix", _) => "Values",
        ("scatter", "x_axis" | "x") => "X",
        ("scatter", "size") | ("map", "size" | "value" | "y_axis") => "Size",
        ("treemap", "detail" | "series") => "Details",
        ("treemap", "category" | "x_axis" | "row" | "column" | "color") => "Group",
        ("treemap", "value" | "size" | "y_axis") => "Values",
        ("waterfall", "series" | "color" | "detail") => "Breakdown",
        ("pie" | "donut", "color") => "Category",
        (_, "category" | "x_axis" | "row" | "column" | "detail" | "x") => "Category",
        (
            _,
            "value" | "y_axis" | "y" | "size" | "label" | "comparison_metric" | "target_metric",
        ) => "Y",
        (_, "series" | "color" | "legend") => "Series",
        (_, "tooltip") => "Tooltips",
        (_, "small_multiple") => "Rows",
        _ => role,
    }
}

fn bindings_ok(
    visual_json: &Value,
    visual: &Value,
    escapes: &Value,
    index: &ArtifactIndex,
) -> Result<(bool, String)> {
    let mut source = Vec::new();
    let bindings = req_array(visual, "bindings")?;
    let projections = native_projections(visual_json);
    let mut expected = Vec::new();
    let mut checked_owners = HashSet::new();
    let mut checked_roles = HashSet::new();
    let mut ambiguous = false;
    let intent = req_str(visual, "intent")?;
    let has_entities = projections.iter().any(|p| !p.entity.is_empty());
    for b in bindings {
        let (mut owner, name) = source_target(b)?;
        let role = b["role"].as_str().unwrap_or_default();
        if !role.is_empty() {
            checked_roles.insert(name);
        }
        if owner.is_empty()
            && (has_entities || !role.is_empty())
            && let Some(found) = index.field_owners.get(name)
        {
            ambiguous |= found.is_empty();
            owner = found;
        }
        if !owner.is_empty() {
            checked_owners.insert(name);
        }
        expected.push((
            name,
            owner,
            if role.is_empty() {
                ""
            } else {
                pbir_role(intent, role)
            },
        ));
        source.push(name.to_string());
    }
    source.sort();
    let mut emitted: Vec<_> = projections.iter().map(|p| p.property.to_owned()).collect();
    emitted.sort();
    if source != emitted {
        return Ok((
            false,
            format!(
                "native binding mismatch (source {} vs PBIR {})",
                py_repr_tuple(&source, escapes),
                py_repr_tuple(&emitted, escapes)
            ),
        ));
    }
    let mut actual: Vec<_> = projections
        .iter()
        .map(|p| {
            (
                p.property,
                if checked_owners.contains(p.property) {
                    p.entity
                } else {
                    ""
                },
                if checked_roles.contains(p.property) {
                    p.role
                } else {
                    ""
                },
            )
        })
        .collect();
    actual.sort_unstable();
    expected.sort_unstable();
    if ambiguous || expected != actual || source.iter().any(String::is_empty) {
        return Ok((false, "native binding role or entity mismatch".to_owned()));
    }
    Ok((true, String::new()))
}

fn match_visuals(
    sources: &[Value],
    candidates: &[Value],
    used: &mut Vec<bool>,
    tol: &Tolerances,
) -> Result<Vec<Option<usize>>> {
    used.resize(candidates.len(), false);
    let mut by_title: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_signature: HashMap<VisualSig, Vec<usize>> = HashMap::new();
    for (position, candidate) in candidates.iter().enumerate() {
        let title = native_visual_title(candidate);
        if !title.is_empty() {
            by_title.entry(title).or_default().push(position);
        }
        by_signature
            .entry(visual_signature(candidate))
            .or_default()
            .push(position);
    }
    let signatures = sources
        .iter()
        .map(source_visual_signature)
        .collect::<Result<Vec<_>>>()?;
    let mut matches = vec![None; sources.len()];
    for same_geometry in [true, false] {
        for (index, source) in sources.iter().enumerate() {
            if matches[index].is_some() {
                continue;
            }
            matches[index] = by_signature
                .get(&signatures[index])
                .into_iter()
                .flatten()
                .copied()
                .find(|&position| {
                    !used[position]
                        && (!same_geometry
                            || matches!(geometry_ok(&candidates[position], source, tol), Ok(true)))
                });
            if let Some(position) = matches[index] {
                used[position] = true;
            }
        }
    }
    for (index, source) in sources.iter().enumerate() {
        if matches[index].is_some() {
            continue;
        }
        let title = req_str(source, "title")?;
        matches[index] = by_title
            .get(title)
            .into_iter()
            .flatten()
            .copied()
            .find(|&position| !used[position]);
        if let Some(position) = matches[index] {
            used[position] = true;
        }
    }
    Ok(matches)
}

fn assess_visuals(
    page: &Value,
    index: &ArtifactIndex,
    used_visuals: &mut HashMap<String, Vec<bool>>,
    destination: &str,
    tol: &Tolerances,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let page_id = req_str(page, "page_id")?;
    let page_name = req_str(page, "name")?;
    let display_raw = req_str(page, "display_name")?;
    let display = if display_raw.is_empty() {
        page_name
    } else {
        display_raw
    };
    let pbir_page_name = match index.page_by_display(display) {
        Some(p) => json_display_str(p.get("name")),
        None => String::new(),
    };
    let pbir_visuals: &[Value] = index
        .visuals
        .get(&pbir_page_name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let sources = req_array(page, "visuals")?;
    let used = used_visuals.entry(pbir_page_name).or_default();
    let matches = match_visuals(sources, pbir_visuals, used, tol)?;

    let mut verdicts = Vec::new();
    for (visual, position) in sources.iter().zip(matches) {
        let visual_id = req_str(visual, "visual_id")?;
        let intent = req_str(visual, "intent")?;
        let source_id = format!("visual:{page_id}:{visual_id}");
        let Some(correlated) = position.map(|position| &pbir_visuals[position]) else {
            verdicts.push(non_native_verdict(
                "visual",
                visual_id,
                &source_id,
                destination,
                "unsupported",
                "no_native_equivalent",
                format!(
                    "visual {} on page {} has no correlated PBIR visual.json",
                    py_repr_str(visual_id, escapes),
                    py_repr_str(page_name, escapes)
                ),
                0.2,
                Vec::new(),
                true,
            ));
            continue;
        };
        let ev_name = match correlated.get("name") {
            Some(v) => py_value_str(v),
            None => visual_id.to_string(),
        };
        let vev = vec![make_evidence(
            &ev_name,
            &format!("visual '{visual_id}' layout audit"),
        )?];
        let (expected_type, native_intent_flag) = intent_to_pbir(intent);
        let actual_type = match correlated.get("visual").and_then(|v| v.get("visualType")) {
            Some(v) => py_value_str(v),
            None => String::new(),
        };
        let is_native_intent = native_intent_flag && actual_type == expected_type;
        let geom_ok = geometry_ok(correlated, visual, tol)?;
        let (bind_ok, bind_reason) = bindings_ok(correlated, visual, escapes, index)?;
        if is_native_intent && geom_ok && bind_ok {
            verdicts.push(native_verdict(
                "visual",
                visual_id,
                &source_id,
                destination,
                tol.confidence_native,
                vev,
            ));
            continue;
        }
        let (level, reason_code, reason, confidence, manual) = if !bind_ok {
            ("unsupported", "semantic_mismatch", bind_reason, 0.2, true)
        } else if !is_native_intent {
            (
                "approximate",
                "partial_support",
                format!(
                    "visual intent {} mapped to a non-native PBIR visualType",
                    py_repr_str(intent, escapes)
                ),
                tol.confidence_approximate,
                false,
            )
        } else {
            (
                "approximate",
                "known_fidelity_gap",
                "visual present but layout geometry outside tolerance".to_string(),
                tol.confidence_approximate,
                false,
            )
        };
        verdicts.push(non_native_verdict(
            "visual",
            visual_id,
            &source_id,
            destination,
            level,
            reason_code,
            reason,
            confidence,
            vev,
            manual,
        ));
    }
    Ok(verdicts)
}

fn assess_presentation(
    presentation: &Value,
    index: &ArtifactIndex,
    destination: &str,
    tol: &Tolerances,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let mut verdicts = Vec::new();
    if presentation.is_null() {
        return Ok(verdicts);
    }
    let mut used_visuals = HashMap::new();
    for page in req_array(presentation, "pages")? {
        let pname = req_str(page, "name")?;
        let display_raw = req_str(page, "display_name")?;
        let display = if display_raw.is_empty() {
            pname
        } else {
            display_raw
        };
        let sid = format!("page:{pname}");
        let Some(pbir_page) = index.page_by_display(display) else {
            verdicts.push(non_native_verdict(
                "worksheet",
                pname,
                &sid,
                destination,
                "unsupported",
                "no_native_equivalent",
                format!(
                    "page {} has no PBIR page.json",
                    py_repr_str(display, escapes)
                ),
                0.2,
                Vec::new(),
                true,
            ));
            continue;
        };
        let pbir_name = json_display_str(pbir_page.get("name"));
        let ev = vec![make_evidence(
            &pbir_name,
            &format!("page '{display}' layout audit (displayName lookup)"),
        )?];
        let src_w = req_f64(page, "width")?;
        let src_h = req_f64(page, "height")?;
        let pbir_w = match pbir_page.get("width") {
            Some(v) => pbir_json_to_number_f64(v)?,
            None => 0.0,
        };
        let pbir_h = match pbir_page.get("height") {
            Some(v) => pbir_json_to_number_f64(v)?,
            None => 0.0,
        };
        let width_ok = tol.geometry_within(src_w, pbir_w);
        let height_ok = tol.geometry_within(src_h, pbir_h);
        if width_ok && height_ok {
            verdicts.push(native_verdict(
                "worksheet",
                pname,
                &sid,
                destination,
                tol.confidence_native,
                ev,
            ));
        } else {
            let src_w_str = py_number_str(&page["width"]);
            let src_h_str = py_number_str(&page["height"]);
            let pbir_w_str = match pbir_page.get("width") {
                Some(v) => py_value_str(v),
                None => "None".to_string(),
            };
            let pbir_h_str = match pbir_page.get("height") {
                Some(v) => py_value_str(v),
                None => "None".to_string(),
            };
            verdicts.push(non_native_verdict(
                "worksheet",
                pname,
                &sid,
                destination,
                "approximate",
                "known_fidelity_gap",
                format!(
                    "page {} present but dimensions differ (source {src_w_str}x{src_h_str} vs PBIR {pbir_w_str}x{pbir_h_str})",
                    py_repr_str(display, escapes)
                ),
                tol.confidence_approximate,
                ev,
                false,
            ));
        }
        verdicts.extend(assess_visuals(
            page,
            index,
            &mut used_visuals,
            destination,
            tol,
            escapes,
        )?);
    }
    Ok(verdicts)
}

fn pbir_visual_name(page_name: &str, visual_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("visual\x1f{page_name}\x1f{visual_id}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(20);
    for byte in &digest[..10] {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn assess_context(
    interaction: &Value,
    index: &ArtifactIndex,
    destination: &str,
    tol: &Tolerances,
    presentation: &Value,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let mut verdicts = Vec::new();
    if interaction.is_null() {
        return Ok(verdicts);
    }

    let mut page_display: HashMap<String, String> = HashMap::new();
    let mut pres_pages: Vec<(&str, &str)> = Vec::new();
    if !presentation.is_null() {
        for p in req_array(presentation, "pages")? {
            let pid = req_str(p, "page_id")?;
            let pname = req_str(p, "name")?;
            let dname = req_str(p, "display_name")?;
            let display = if dname.is_empty() { pname } else { dname };
            page_display.insert(pid.to_string(), display.to_string());
            pres_pages.push((pid, pname));
        }
    }

    let mut preserved_global: HashSet<String> = HashSet::new();
    for f in &index.report_filters {
        if let Some(label) = json_filter_label(f) {
            preserved_global.insert(label);
        }
    }
    let ev_file = index.report_file.as_str();
    for gf in req_array(interaction, "global_filters")? {
        let name = req_str(gf, "name")?;
        let op_value = req_str(gf, "operator")?;
        let ev = if !ev_file.is_empty() {
            vec![make_evidence(
                ev_file,
                &format!("global filter '{name}' audit"),
            )?]
        } else {
            Vec::new()
        };
        let sid = format!("global_filter:{name}");
        if !preserved_global.contains(name) {
            verdicts.push(non_native_verdict(
                "filter",
                name,
                &sid,
                destination,
                "unsupported",
                "semantic_mismatch",
                format!(
                    "global filter {} not emitted in report filterConfig",
                    py_repr_str(name, escapes)
                ),
                0.2,
                ev,
                true,
            ));
        } else if is_native_filter_op(op_value) {
            verdicts.push(native_verdict(
                "filter",
                name,
                &sid,
                destination,
                tol.confidence_native,
                ev,
            ));
        } else {
            verdicts.push(non_native_verdict(
                "filter",
                name,
                &sid,
                destination,
                "approximate",
                "target_limitation",
                format!(
                    "global filter {} preserved but operator {} has no direct PBIR equivalent",
                    py_repr_str(name, escapes),
                    py_repr_str(op_value, escapes)
                ),
                tol.confidence_approximate,
                ev,
                false,
            ));
        }
    }

    for page in req_array(interaction, "pages")? {
        let page_id = req_str(page, "page_id")?;
        let display = page_display
            .get(page_id)
            .map(String::as_str)
            .unwrap_or(page_id);
        let mut preserved_page: HashSet<String> = HashSet::new();
        for f in index.page_filters_for(display) {
            if let Some(label) = json_filter_label(f) {
                preserved_page.insert(label);
            }
        }
        for f in index.visual_filters_for(display) {
            if let Some(label) = json_filter_label(f) {
                preserved_page.insert(label);
            }
        }
        for flt in req_array(page, "filters")? {
            let fname = req_str(flt, "name")?;
            let op_value = req_str(flt, "operator")?;
            let sid = format!("page_filter:{page_id}:{fname}");
            if !preserved_page.contains(fname) {
                verdicts.push(non_native_verdict(
                    "filter",
                    fname,
                    &sid,
                    destination,
                    "unsupported",
                    "semantic_mismatch",
                    format!(
                        "page filter {} on {} not preserved in page.json",
                        py_repr_str(fname, escapes),
                        py_repr_str(page_id, escapes)
                    ),
                    0.2,
                    Vec::new(),
                    true,
                ));
            } else if is_native_filter_op(op_value) {
                verdicts.push(native_verdict(
                    "filter",
                    fname,
                    &sid,
                    destination,
                    tol.confidence_native,
                    Vec::new(),
                ));
            } else {
                verdicts.push(non_native_verdict(
                    "filter",
                    fname,
                    &sid,
                    destination,
                    "approximate",
                    "target_limitation",
                    format!(
                        "page filter {} preserved but operator {} has no direct PBIR equivalent",
                        py_repr_str(fname, escapes),
                        py_repr_str(op_value, escapes)
                    ),
                    tol.confidence_approximate,
                    Vec::new(),
                    false,
                ));
            }
        }

        let mut emitted: HashSet<(String, String, String)> = HashSet::new();
        if let Some(page_json) = index.page_by_display(display)
            && let Some(edges) = page_json
                .get("visualInteractions")
                .and_then(Value::as_array)
        {
            for edge in edges {
                if edge.is_object() {
                    let s = match edge.get("source") {
                        Some(v) => py_value_str(v),
                        None => String::new(),
                    };
                    let t = match edge.get("target") {
                        Some(v) => py_value_str(v),
                        None => String::new(),
                    };
                    let tp = match edge.get("type") {
                        Some(v) => py_value_str(v),
                        None => String::new(),
                    };
                    emitted.insert((s, t, tp));
                }
            }
        }

        let pres_page_name = pres_pages
            .iter()
            .find(|(pid, _)| *pid == page_id)
            .map(|(_, pname)| *pname);

        for cf in req_array(page, "cross_filters")? {
            let rule_id = req_str(cf, "rule_id")?;
            let source_visual_id = req_str(cf, "source_visual_id")?;
            let behavior = req_str(cf, "behavior")?;
            let bidirectional = cf["bidirectional"]
                .as_bool()
                .ok_or_else(|| OracleError::Internal("missing bidirectional".into()))?;
            let targets = req_array(cf, "target_visual_ids")?;
            let pbir_type = match behavior {
                "filter" => Some("DataFilter"),
                "highlight" => Some("HighlightFilter"),
                "none" => Some("NoFilter"),
                _ => None,
            };
            let sid = format!("cross_filter:{page_id}:{rule_id}");
            let (Some(pres_name), Some(pbir_type)) = (pres_page_name, pbir_type) else {
                verdicts.push(non_native_verdict(
                    "layout",
                    rule_id,
                    &sid,
                    destination,
                    "approximate",
                    "needs_manual_verification",
                    format!(
                        "cross-filter rule {} lacks an explicit PBIR edge (page/targets/behavior incomplete); default interaction requires review",
                        py_repr_str(rule_id, escapes)
                    ),
                    tol.confidence_approximate,
                    Vec::new(),
                    true,
                ));
                continue;
            };
            if targets.is_empty() {
                verdicts.push(non_native_verdict(
                    "layout",
                    rule_id,
                    &sid,
                    destination,
                    "approximate",
                    "needs_manual_verification",
                    format!(
                        "cross-filter rule {} lacks an explicit PBIR edge (page/targets/behavior incomplete); default interaction requires review",
                        py_repr_str(rule_id, escapes)
                    ),
                    tol.confidence_approximate,
                    Vec::new(),
                    true,
                ));
                continue;
            }
            let src_pbir = pbir_visual_name(pres_name, source_visual_id);
            let mut expected: HashSet<(String, String, String)> = HashSet::new();
            for t in targets {
                let tid = t
                    .as_str()
                    .ok_or_else(|| OracleError::Internal("target string required".into()))?;
                let tgt_pbir = pbir_visual_name(pres_name, tid);
                expected.insert((src_pbir.clone(), tgt_pbir.clone(), pbir_type.to_string()));
                if bidirectional {
                    expected.insert((tgt_pbir, src_pbir.clone(), pbir_type.to_string()));
                }
            }
            if expected.is_subset(&emitted) {
                verdicts.push(native_verdict(
                    "layout",
                    rule_id,
                    &sid,
                    destination,
                    tol.confidence_native,
                    Vec::new(),
                ));
            } else {
                verdicts.push(non_native_verdict(
                    "layout",
                    rule_id,
                    &sid,
                    destination,
                    "unsupported",
                    "semantic_mismatch",
                    format!(
                        "cross-filter rule {} missing native PBIR visualInteractions edge",
                        py_repr_str(rule_id, escapes)
                    ),
                    0.2,
                    Vec::new(),
                    true,
                ));
            }
        }
    }
    Ok(verdicts)
}

fn assess_values(checks: &[Value], destination: &str, tol: &Tolerances) -> Result<Vec<Value>> {
    let mut verdicts = Vec::new();
    for check in checks {
        let name = req_str(check, "name")?;
        let source_id = req_str(check, "source_id")?;
        let element_kind = req_str(check, "element_kind")?;
        let expected = req_f64(check, "expected")?;
        let actual = req_f64(check, "actual")?;
        let exp_str = py_number_str(&check["expected"]);
        let act_str = py_number_str(&check["actual"]);
        if tol.value_within(expected, actual) {
            verdicts.push(non_native_verdict(
                element_kind,
                name,
                source_id,
                destination,
                "approximate",
                "needs_manual_verification",
                format!(
                    "value within tolerance but validated in Python, not via DAX execution (expected={exp_str}, actual={act_str})"
                ),
                tol.confidence_approximate,
                Vec::new(),
                true,
            ));
        } else {
            verdicts.push(non_native_verdict(
                element_kind,
                name,
                source_id,
                destination,
                "unsupported",
                "semantic_mismatch",
                format!("value outside tolerance (expected={exp_str}, actual={act_str})"),
                0.1,
                Vec::new(),
                true,
            ));
        }
    }
    Ok(verdicts)
}

fn assess_forecasts(
    forecasts: &[Value],
    destination: &str,
    tol: &Tolerances,
    escapes: &Value,
) -> Result<Vec<Value>> {
    let mut verdicts = Vec::new();
    for fc in forecasts {
        let name = req_str(fc, "name")?;
        let source_id = req_str(fc, "source_id")?;
        let trace_path = req_str(fc, "trace_path")?;
        let algorithm = req_str(fc, "algorithm")?;
        let mut parts = vec![
            format!(
                "forecast {} backed by {algorithm}",
                py_repr_str(name, escapes)
            ),
            "fidelity preserved as 'approximate'".to_string(),
            "no destination forecast oracle exists; source model values not read".to_string(),
        ];
        for lim in req_array(fc, "limitations")? {
            let line = lim
                .as_str()
                .ok_or_else(|| OracleError::Internal("limitation string required".into()))?;
            let line = dataviz_pycompat::strip(line);
            if !line.is_empty() {
                parts.push(format!("limitation: {line}"));
            }
        }
        let reason = parts.join("; ");
        let evidence = if !dataviz_pycompat::strip(trace_path).is_empty() {
            vec![json!({
                "kind": "calculation_trace",
                "locator": sanitize_relative_path(trace_path)?,
                "description": format!("forecast {} execution metadata trace", py_repr_str(name, escapes)),
            })]
        } else {
            vec![json!({
                "kind": "other",
                "locator": format!("forecast_metadata:{name}"),
                "description": format!("forecast {} execution metadata ({algorithm})", py_repr_str(name, escapes)),
            })]
        };
        verdicts.push(non_native_verdict(
            "calculation",
            name,
            source_id,
            destination,
            "approximate",
            "needs_manual_verification",
            reason,
            tol.confidence_approximate,
            evidence,
            true,
        ));
    }
    Ok(verdicts)
}

fn py_fsum(values: &[f64]) -> f64 {
    let mut partials: Vec<f64> = Vec::new();
    for &x_init in values {
        let mut x = x_init;
        let mut i = 0_usize;
        for j in 0..partials.len() {
            let mut y = partials[j];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let hi = x + y;
            let lo = y - (hi - x);
            if lo != 0.0 {
                partials[i] = lo;
                i += 1;
            }
            x = hi;
        }
        partials.truncate(i);
        if x != 0.0 {
            partials.push(x);
        }
    }
    let mut n = partials.len();
    let mut hi = 0.0_f64;
    if n > 0 {
        n -= 1;
        hi = partials[n];
        while n > 0 {
            let x = hi;
            n -= 1;
            let y = partials[n];
            hi = x + y;
            let lo = y - (hi - x);
            if lo != 0.0 {
                if n > 0 {
                    let prev = partials[n - 1];
                    if (lo < 0.0 && prev < 0.0) || (lo > 0.0 && prev > 0.0) {
                        let y2 = lo * 2.0;
                        let x2 = hi + y2;
                        let yr = x2 - hi;
                        if y2 == yr {
                            hi = x2;
                        }
                    }
                }
                break;
            }
        }
    }
    hi
}

fn compute_summary(verdicts: &[Value]) -> Result<Value> {
    let mut native = 0usize;
    let mut extended = 0usize;
    let mut approximate = 0usize;
    let mut unsupported = 0usize;
    let mut manual_review = 0usize;
    let mut reason_counts: Vec<(String, usize)> = Vec::new();
    let mut reason_pos: HashMap<String, usize> = HashMap::new();
    let mut confs: Vec<f64> = Vec::with_capacity(verdicts.len());
    let mut min_conf: Option<f64> = None;

    for v in verdicts {
        let level = req_str(v, "support_level")?;
        match level {
            "native" => native += 1,
            "extended" => extended += 1,
            "approximate" => approximate += 1,
            "unsupported" => unsupported += 1,
            _ => return Err(OracleError::Internal("invalid support_level".into())),
        }
        let rcode = req_str(v, "reason_code")?;
        if let Some(&idx) = reason_pos.get(rcode) {
            reason_counts[idx].1 += 1;
        } else {
            let idx = reason_counts.len();
            reason_pos.insert(rcode.to_string(), idx);
            reason_counts.push((rcode.to_string(), 1));
        }
        if v["manual_review"].as_bool().unwrap_or(false) {
            manual_review += 1;
        }
        let c = req_f64(v, "confidence")?;
        confs.push(c);
        min_conf = Some(match min_conf {
            Some(cur) => cur.min(c),
            None => c,
        });
    }
    let total = verdicts.len();
    let (mn, mean) = if let Some(m) = min_conf {
        (m, py_fsum(&confs) / (total as f64))
    } else {
        (0.0, 0.0)
    };
    let mut reason_map = Map::new();
    for (k, v) in reason_counts {
        reason_map.insert(k, Value::from(v as u64));
    }
    Ok(json!({
        "total": total,
        "native": native,
        "extended": extended,
        "approximate": approximate,
        "unsupported": unsupported,
        "manual_review": manual_review,
        "reason_code_counts": Value::Object(reason_map),
        "min_confidence": mn,
        "mean_confidence": mean,
    }))
}

pub(crate) fn assess(request: &Value) -> Result<Value> {
    let destination = req_str(request, "destination")?;
    let origin = req_str(request, "origin")?;
    let tol = Tolerances::from_value(&request["tolerances"])?;
    let model = &request["model"];
    let project = &request["project"];
    let presentation = &request["presentation"];
    let interaction = &request["interaction"];
    let value_checks = req_array(request, "value_checks")?;
    let forecasts = req_array(request, "forecasts")?;
    let accepted = request["accepted"]
        .as_bool()
        .ok_or_else(|| OracleError::Internal("accepted boolean required".into()))?;
    let reviewed_by = req_str(request, "reviewed_by")?;
    let notes = req_str(request, "notes")?;
    let escapes = &request["repr_escapes"];

    let mut report_evidence = Vec::new();
    for ev in req_array(request, "evidence")? {
        let kind = req_str(ev, "kind")?;
        let raw_locator = req_str(ev, "locator")?;
        let desc = req_str(ev, "description")?;
        let locator = if matches!(
            kind,
            "screenshot" | "structural_audit" | "test_output" | "log" | "calculation_trace"
        ) {
            sanitize_relative_path(raw_locator)?
        } else {
            raw_locator.to_string()
        };
        report_evidence.push(json!({
            "kind": kind,
            "locator": locator,
            "description": desc,
        }));
    }

    let index = build_index(project, model)?;
    let mut verdicts = Vec::new();
    verdicts.extend(assess_structure(model, &index, destination, &tol, escapes)?);
    verdicts.extend(assess_filters(model, &index, destination, &tol, escapes)?);
    verdicts.extend(assess_presentation(
        presentation,
        &index,
        destination,
        &tol,
        escapes,
    )?);
    verdicts.extend(assess_context(
        interaction,
        &index,
        destination,
        &tol,
        presentation,
        escapes,
    )?);
    verdicts.extend(assess_values(value_checks, destination, &tol)?);
    verdicts.extend(assess_forecasts(forecasts, destination, &tol, escapes)?);

    let mut seen_source_ids = HashSet::new();
    let mut any_verdict_evidence = false;
    for v in &verdicts {
        let sid = v["element"]["source_id"].as_str().unwrap_or("");
        if !sid.is_empty() && !seen_source_ids.insert(sid.to_string()) {
            return Err(OracleError::InvalidInput(format!(
                "duplicate element source_id in profile: {}",
                py_repr_str(sid, escapes)
            )));
        }
        if v["evidence"].as_array().is_some_and(|arr| !arr.is_empty()) {
            any_verdict_evidence = true;
        }
    }

    if accepted && report_evidence.is_empty() && !any_verdict_evidence {
        return Err(OracleError::InvalidInput(
            "an accepted report requires at least one evidence reference (report-level or on a verdict)".into(),
        ));
    }

    let model_name = req_str(model, "name")?;
    let summary = compute_summary(&verdicts)?;
    let profile = json!({
        "schema_version": SCHEMA_VERSION,
        "destination": destination,
        "origin": origin,
        "description": format!(
            "Fidelity oracle assessment of {} against destination {}",
            py_repr_str(model_name, escapes),
            py_repr_str(destination, escapes)
        ),
        "verdicts": verdicts,
    });

    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "profile": profile,
        "summary": summary,
        "accepted": accepted,
        "evidence": report_evidence,
        "reviewed_by": reviewed_by,
        "notes": notes,
    }))
}
