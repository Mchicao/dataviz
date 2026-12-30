use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

pub const PROTOCOL: &str = "dataviz.validate_pbip_output.v1";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_ITEMS: usize = 8_192;
pub const MAX_PATH_BYTES: usize = 16_384;
const DECORATIVE_VISUALS: [&str; 5] = [
    "actionButton",
    "bookmarkNavigator",
    "pageNavigator",
    "shape",
    "textbox",
];
const MAX_LISTED_RESIDUALS: usize = 50;

static RE_LITERAL_OR_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"]|"")*"|'(?:[^']|'')*'|\[[^\]]+\]"#).unwrap());
static RE_TEXT_PROPERTY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][A-Za-z]*:(?:\s|$)").unwrap());
static RE_BARE_DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:table|column|measure|partition|hierarchy|level)\s+[^\s='"]+"#).unwrap()
});
static RE_RESIDUAL_SIMPLE: LazyLock<[Regex; 6]> = LazyLock::new(|| {
    [
        Regex::new(r"(?i)\bELSEIF\b").unwrap(),
        Regex::new(r"(?i)\bTHEN\b").unwrap(),
        Regex::new(r"(?i)\bEND\b").unwrap(),
        Regex::new(r"(?i)\b(CASE|WHEN)\b").unwrap(),
        Regex::new(r"(?i)\b(IIF|STR|DATEPART|DATETRUNC|IFNULL|ZN)\s*\(").unwrap(),
        Regex::new(r"(?i)\b(FIXED|INCLUDE|EXCLUDE)\b").unwrap(),
    ]
});
static RE_RESIDUAL_TABLE_CALC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:RUNNING_\w*|WINDOW_\w*|LOOKUP|INDEX|FIRST|LAST)\s*\(").unwrap()
});
static RE_TMDL_OBJ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*(?:column|measure)\s+(?:'((?:[^']|'')+)'|"([^"]+)"|([^\s=]+))"#).unwrap()
});

struct ParseState {
    nodes: usize,
    budget_exceeded: bool,
}

impl ParseState {
    fn bump_node(&mut self) -> Result<(), &'static str> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            self.budget_exceeded = true;
            return Err("structural_budget_exceeded");
        }
        Ok(())
    }
}

struct StrictNode<'a> {
    state: &'a mut ParseState,
    depth: usize,
    max_string: usize,
    in_content_array: bool,
    in_content_entry: bool,
}

impl<'de, 'a> DeserializeSeed<'de> for StrictNode<'a> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, 'a> Visitor<'de> for StrictNode<'a> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if !value.is_finite() {
            return Err(de::Error::custom("nonfinite_number"));
        }
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("nonfinite_number"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if value.len() > self.max_string {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("string_budget_exceeded"));
        }
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if value.len() > self.max_string {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("string_budget_exceeded"));
        }
        Ok(Value::String(value))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        self.state.bump_node().map_err(de::Error::custom)?;
        let next_depth = self.depth + 1;
        if next_depth > MAX_DEPTH {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("nesting_budget_exceeded"));
        }
        let mut items = Vec::new();
        while let Some(elem) = access.next_element_seed(StrictNode {
            state: self.state,
            depth: next_depth,
            max_string: MAX_PATH_BYTES,
            in_content_array: false,
            in_content_entry: self.in_content_array,
        })? {
            if items.len() >= MAX_ITEMS {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("collection_budget_exceeded"));
            }
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        self.state.bump_node().map_err(de::Error::custom)?;
        let next_depth = self.depth + 1;
        if next_depth > MAX_DEPTH {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("nesting_budget_exceeded"));
        }
        let mut map = Map::new();
        let mut seen = HashSet::new();
        while let Some(key) = access.next_key::<String>()? {
            if key.len() > MAX_PATH_BYTES {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("string_budget_exceeded"));
            }
            if map.len() >= MAX_ITEMS {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("collection_budget_exceeded"));
            }
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate_key"));
            }
            let child_in_content_array =
                key == "tmdl_files" || key == "pbip_files" || key == "visuals";
            let child_max_str = if self.in_content_entry && key == "content" {
                MAX_FILE_BYTES
            } else {
                MAX_PATH_BYTES
            };
            let value = access.next_value_seed(StrictNode {
                state: self.state,
                depth: next_depth,
                max_string: child_max_str,
                in_content_array: child_in_content_array,
                in_content_entry: false,
            })?;
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }
}

fn preflight(input: &[u8]) -> Result<(), &'static str> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err("request_budget_exceeded");
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut nodes = 1usize;
    for &byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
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
                    depth = depth.checked_sub(1).ok_or("malformed_json")?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
        }
        if depth > MAX_DEPTH || nodes > MAX_NODES {
            return Err("structural_budget_exceeded");
        }
    }
    if depth != 0 || quoted {
        return Err("malformed_json");
    }
    Ok(())
}

fn parse_request(input: &[u8]) -> Result<Value, &'static str> {
    preflight(input)?;
    let mut state = ParseState {
        nodes: 0,
        budget_exceeded: false,
    };
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let seed = StrictNode {
        state: &mut state,
        depth: 0,
        max_string: MAX_PATH_BYTES,
        in_content_array: false,
        in_content_entry: false,
    };
    let value = seed.deserialize(&mut deserializer).map_err(|_| {
        if state.budget_exceeded {
            "budget_exceeded"
        } else {
            "malformed_json"
        }
    })?;
    if deserializer.end().is_err() {
        return Err("malformed_json");
    }
    Ok(value)
}

fn rejected_envelope(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": PROTOCOL,
        "status": "rejected",
        "reason": reason,
    }))
    .unwrap_or_default()
}

fn is_py_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001c}'..='\u{001f}')
}

fn py_trim(s: &str) -> &str {
    s.trim_matches(is_py_whitespace)
}

fn is_json_truthy(value: &Value) -> bool {
    match value {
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
                true
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn contains_tableau_residual_syntax(expression: &str) -> bool {
    let code = RE_LITERAL_OR_NAME.replace_all(expression, "[]");
    if RE_RESIDUAL_SIMPLE.iter().any(|re| re.is_match(&code)) {
        return true;
    }
    RE_RESIDUAL_TABLE_CALC
        .find_iter(&code)
        .any(|m| !code[..m.start()].ends_with('.'))
}

fn is_residual_line(line: &str) -> bool {
    !RE_TEXT_PROPERTY.is_match(line)
        && contains_tableau_residual_syntax(&RE_BARE_DECLARATION.replace(line, ""))
}

#[derive(Clone)]
struct TmdlFile {
    filename: String,
    readable: bool,
    content: String,
}

struct PbipFile {
    filename: String,
    readable: bool,
    content: String,
}

struct VisualSnapshot {
    is_dir: bool,
    visual_json_exists: bool,
    readable: bool,
    content: String,
}

struct PageSnapshot {
    folder: String,
    page_json_exists: bool,
    display_name: String,
    normalized_display_name: String,
    visuals_dir_exists: bool,
    visuals: Vec<VisualSnapshot>,
}

struct ReportCandidate {
    key: String,
    is_pbip_ref: bool,
    is_dir: bool,
    pages_path: String,
    pages_dir_exists: bool,
    pages_json_exists: bool,
    pages: Vec<PageSnapshot>,
}

struct SemanticModelSnapshot {
    found: bool,
    tables_dir_exists: bool,
    tables_entries: Vec<String>,
    tmdl_files: Vec<TmdlFile>,
    model_bim_exists: bool,
}

struct ExpectedPage {
    raw: String,
    normalized: String,
}

fn strip_tmdl_comments_line(raw_line: &str, in_block_comment: &mut bool) -> String {
    let bytes = raw_line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut seg_start = 0usize;
    let mut in_dq = false;
    let mut in_sq = false;

    while i < len {
        if *in_block_comment {
            if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
                out.push(' ');
                seg_start = i;
            } else {
                i += 1;
            }
            continue;
        }
        if in_dq {
            if bytes[i] == b'"' {
                if i + 1 < len && bytes[i + 1] == b'"' {
                    i += 2;
                } else {
                    in_dq = false;
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if in_sq {
            if bytes[i] == b'\'' {
                if i + 1 < len && bytes[i + 1] == b'\'' {
                    i += 2;
                } else {
                    in_sq = false;
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'[' {
            i += 1;
            while i < len {
                i += 1;
                if bytes[i - 1] == b']' {
                    if bytes.get(i) != Some(&b']') {
                        break;
                    }
                    i += 1;
                }
            }
        } else if bytes[i] == b'"' {
            in_dq = true;
            i += 1;
        } else if bytes[i] == b'\'' {
            in_sq = true;
            i += 1;
        } else if matches!(bytes.get(i..i + 2), Some(b"//" | b"--")) {
            out.push_str(&raw_line[seg_start..i]);
            seg_start = len;
            break;
        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.push_str(&raw_line[seg_start..i]);
            out.push(' ');
            *in_block_comment = true;
            i += 2;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    if !*in_block_comment && seg_start < len {
        out.push_str(&raw_line[seg_start..]);
    }
    py_trim(&out).to_owned()
}

fn check_tmdl_residual_syntax_impl(
    tables_dir_exists: bool,
    tmdl_files: &[TmdlFile],
) -> (Vec<String>, usize) {
    let mut residuals = Vec::new();
    let mut total_count = 0usize;
    if !tables_dir_exists {
        return (residuals, total_count);
    }
    let mut sorted_files: Vec<&TmdlFile> = tmdl_files.iter().collect();
    sorted_files.sort_by(|a, b| a.filename.cmp(&b.filename));
    for file in sorted_files {
        if !file.filename.ends_with(".tmdl") || !file.readable {
            continue;
        }
        let normalized = file.content.replace("\r\n", "\n").replace('\r', "\n");
        let mut in_block_comment = false;
        for (idx, raw_line) in normalized.split_terminator('\n').enumerate() {
            let line_number = idx + 1;
            let line = strip_tmdl_comments_line(raw_line, &mut in_block_comment);
            if is_residual_line(&line) {
                total_count += 1;
                if residuals.len() < MAX_LISTED_RESIDUALS {
                    residuals.push(format!("{}:{line_number}", file.filename));
                }
            }
        }
    }
    (residuals, total_count)
}

fn parse_tmdl_table_name(normalized: &str) -> Option<String> {
    let header = normalized
        .split('\n')
        .map(py_trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"))?;
    let after = header.strip_prefix("table")?;
    let first_ch = after.chars().next()?;
    if !is_py_whitespace(first_ch) {
        return None;
    }
    let rest = py_trim(after);
    if rest.is_empty() {
        return None;
    }
    let unquoted = if rest.starts_with('\'') && rest.ends_with('\'') && rest.len() >= 2 {
        rest[1..rest.len() - 1].replace("''", "'")
    } else if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
        rest[1..rest.len() - 1].to_owned()
    } else {
        rest.to_owned()
    };
    let cleaned = py_trim(&unquoted);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

fn field_target(field: &Value) -> Option<(&str, &str)> {
    let mut node = field;
    loop {
        if let Some(reference) = node.get("Measure").or_else(|| node.get("Column")) {
            let entity = reference
                .pointer("/Expression/SourceRef/Entity")?
                .as_str()?;
            let property = reference.get("Property")?.as_str()?;
            return (!entity.trim().is_empty() && !property.trim().is_empty())
                .then_some((entity, property));
        }
        if let Some(level) = node.get("HierarchyLevel") {
            let name = level.get("Level")?.as_str()?;
            let source = level.pointer("/Expression/Hierarchy/Expression")?;
            if name.trim().is_empty() {
                return None;
            }
            if let Some(variation) = source.get("PropertyVariationSource") {
                let entity = variation
                    .pointer("/Expression/SourceRef/Entity")?
                    .as_str()?;
                let property = variation.get("Property")?.as_str()?;
                return (!entity.trim().is_empty() && !property.trim().is_empty())
                    .then_some((entity, property));
            }
            if let Some(entity) = source.pointer("/SourceRef/Entity").and_then(Value::as_str) {
                return (!entity.trim().is_empty()).then_some((entity, name));
            }
            node = source;
            continue;
        }
        node = if let Some(expression) = node.get("Expression") {
            expression
        } else {
            node.as_object()
                .filter(|obj| obj.len() == 1)?
                .values()
                .next()?
        };
    }
}

fn missing_references(
    node: &Value,
    sources: &Value,
    valid_objects: &HashSet<String>,
    missing: &mut HashSet<String>,
) {
    if let Value::Array(items) = node {
        for item in items {
            missing_references(item, sources, valid_objects, missing);
        }
    }
    let Value::Object(members) = node else {
        return;
    };
    let sources = members.get("From").unwrap_or(sources);
    for (key, child) in members {
        if matches!(key.as_str(), "Column" | "Measure")
            && let Some(target) = reference_key(child, sources)
            && !valid_objects.contains(&target)
        {
            missing.insert(target);
        }
        missing_references(child, sources, valid_objects, missing);
    }
}

fn reference_key(reference: &Value, sources: &Value) -> Option<String> {
    let source = reference.pointer("/Expression/SourceRef")?;
    let property = dataviz_pycompat::py_lower(reference.get("Property")?.as_str()?);
    if source.get("Schema").is_some() {
        return None;
    }
    let entity = source.get("Entity").or_else(|| {
        let alias = source.get("Source")?;
        sources
            .as_array()?
            .iter()
            .find(|item| item.get("Name") == Some(alias))?
            .get("Entity")
    })?;
    Some(format!("{}.{property}", entity.as_str()?))
}

fn missing_outside_projections(document: &Value, valid_objects: &HashSet<String>) -> usize {
    let mut missing = HashSet::new();
    let sort = document.pointer("/visual/query/sortDefinition");
    let settings = document["visual"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "query")
        .map(|(_, value)| value);
    for part in settings.chain(sort).chain(document.get("filterConfig")) {
        missing_references(part, &Value::Null, valid_objects, &mut missing);
    }
    missing.len()
}

fn check_semantic_bindings_impl(
    tables_dir_exists: bool,
    tmdl_files: &[TmdlFile],
    pages: &[PageSnapshot],
    expected_empty_pages: Option<&[String]>,
) -> (Vec<String>, Vec<String>, bool) {
    let mut valid_objects: HashSet<String> = HashSet::new();
    if tables_dir_exists {
        for file in tmdl_files {
            if !file.filename.ends_with(".tmdl") || !file.readable {
                continue;
            }
            let normalized = file.content.replace("\r\n", "\n").replace('\r', "\n");
            let Some(table_name) = parse_tmdl_table_name(&normalized) else {
                continue;
            };
            for caps in RE_TMDL_OBJ.captures_iter(&normalized) {
                let raw_obj = if let Some(single) = caps.get(1) {
                    single.as_str().replace("''", "'")
                } else if let Some(other) = caps.get(2).or_else(|| caps.get(3)) {
                    other.as_str().to_owned()
                } else {
                    continue;
                };
                let obj_name = py_trim(&raw_obj);
                if !obj_name.is_empty() {
                    valid_objects.insert(format!("{table_name}.{obj_name}"));
                    valid_objects.insert(format!(
                        "{table_name}.{}",
                        dataviz_pycompat::py_lower(obj_name)
                    ));
                }
            }
        }
    }

    let has_inventory = !valid_objects.is_empty();
    let expected_empty_set: Option<HashSet<&str>> = expected_empty_pages
        .filter(|items| !items.is_empty())
        .map(|items| items.iter().map(String::as_str).collect());

    let mut broken_count = 0usize;
    let mut empty_count = 0usize;
    let mut invalid_series_count = 0usize;
    let mut paginas_esperadas_vacias: Vec<String> = Vec::new();

    for page in pages {
        if !page.visuals_dir_exists {
            continue;
        }
        for visual in &page.visuals {
            if !visual.visual_json_exists || !visual.readable {
                continue;
            }
            let Ok(vdata) = serde_json::from_str::<Value>(&visual.content) else {
                continue;
            };
            let Some(root_obj) = vdata.as_object() else {
                continue;
            };
            let visual_obj = root_obj.get("visual").and_then(Value::as_object);
            let visual_type = visual_obj
                .and_then(|v| v.get("visualType"))
                .and_then(Value::as_str);
            if visual_type.is_some_and(|kind| DECORATIVE_VISUALS.contains(&kind)) {
                continue;
            }
            let query_state = visual_obj
                .and_then(|v| v.get("query"))
                .and_then(Value::as_object)
                .and_then(|q| q.get("queryState"))
                .and_then(Value::as_object);

            let mut total_projections = 0usize;
            if let Some(qs) = query_state {
                for (role_name, role_data) in qs {
                    let Some(projections) = role_data
                        .as_object()
                        .and_then(|r| r.get("projections"))
                        .and_then(Value::as_array)
                    else {
                        continue;
                    };
                    for proj in projections {
                        let field_obj = proj
                            .as_object()
                            .and_then(|p| p.get("field"))
                            .and_then(Value::as_object);
                        let has_column = field_obj.is_some_and(|f| f.contains_key("Column"));
                        if role_name == "Series" && !has_column {
                            invalid_series_count += 1;
                        }

                        let Some((e, p)) = proj.get("field").and_then(field_target) else {
                            broken_count += 1;
                            continue;
                        };
                        total_projections += 1;
                        if has_inventory {
                            let key = format!("{e}.{}", dataviz_pycompat::py_lower(p));
                            if !valid_objects.contains(&key) {
                                broken_count += 1;
                            }
                        }
                    }
                }
            }

            if has_inventory {
                broken_count += missing_outside_projections(&vdata, &valid_objects);
            }

            let has_picture = visual_type == Some("image")
                && [
                    ("general", "imageUrl"),
                    ("image", "imageUrl"),
                    ("image", "sourceFile"),
                ]
                .iter()
                .any(|(object, property)| {
                    !vdata["visual"]["objects"][object][0]["properties"][property].is_null()
                });
            if total_projections == 0 && !has_picture {
                let is_expected_empty = expected_empty_set.as_ref().is_some_and(|set| {
                    !page.display_name.is_empty()
                        && set.contains(page.normalized_display_name.as_str())
                });
                if is_expected_empty {
                    if !page.display_name.is_empty()
                        && !paginas_esperadas_vacias.contains(&page.display_name)
                    {
                        paginas_esperadas_vacias.push(page.display_name.clone());
                    }
                } else {
                    empty_count += 1;
                }
            }
        }
    }

    let mut errors = Vec::new();
    if broken_count > 0 {
        errors.push(format!("BINDING_ROTO_{broken_count}"));
    }
    if empty_count > 0 {
        errors.push(format!("VISUAL_VACIO_{empty_count}"));
    }
    if invalid_series_count > 0 {
        errors.push(format!("ROL_INVALIDO_SERIES_{invalid_series_count}"));
    }

    (errors, paginas_esperadas_vacias, has_inventory)
}

#[derive(Default)]
struct ResultadoData {
    exito: bool,
    total_creadas: usize,
    total_visuales: usize,
    faltantes: Vec<String>,
    dax_residuals: Vec<String>,
    errores: Vec<String>,
    paginas_vacias_esperadas: Vec<String>,
    mensaje: String,
    extras: Option<Vec<String>>,
}

impl ResultadoData {
    fn into_value(self) -> Value {
        let mut map = Map::new();
        map.insert("exito".to_owned(), Value::Bool(self.exito));
        map.insert("total_creadas".to_owned(), json!(self.total_creadas));
        map.insert("total_visuales".to_owned(), json!(self.total_visuales));
        map.insert("faltantes".to_owned(), json!(self.faltantes));
        map.insert("dax_residuals".to_owned(), json!(self.dax_residuals));
        map.insert("errores".to_owned(), json!(self.errores));
        map.insert(
            "paginas_vacias_esperadas".to_owned(),
            json!(self.paginas_vacias_esperadas),
        );
        map.insert("mensaje".to_owned(), Value::String(self.mensaje));
        if let Some(extra_list) = self.extras {
            map.insert("extras".to_owned(), json!(extra_list));
        }
        Value::Object(map)
    }
}

fn report_folder_from_pbip<'a>(
    pbip_list: &[String],
    pbip_files: &[PbipFile],
    report_candidates: &'a [ReportCandidate],
) -> Option<&'a ReportCandidate> {
    let by_name: HashMap<&str, &PbipFile> = pbip_files
        .iter()
        .map(|f| (f.filename.as_str(), f))
        .collect();
    for filename in pbip_list {
        let Some(file) = by_name.get(filename.as_str()) else {
            continue;
        };
        if !file.readable {
            continue;
        }
        let Ok(pbip) = serde_json::from_str::<Value>(&file.content) else {
            continue;
        };
        let Some(artifacts) = pbip
            .as_object()
            .and_then(|o| o.get("artifacts"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for artifact in artifacts {
            let Some(report_path) = artifact
                .as_object()
                .and_then(|a| a.get("report"))
                .and_then(Value::as_object)
                .and_then(|r| r.get("path"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if report_path.is_empty() {
                continue;
            }
            if let Some(cand) = report_candidates
                .iter()
                .find(|c| c.is_pbip_ref && c.key == report_path && c.is_dir)
            {
                return Some(cand);
            }
        }
    }
    None
}

struct ProjectInput {
    project_exists: bool,
    root_entries: Vec<String>,
    selected_pbip: Option<String>,
    pbip_files: Vec<PbipFile>,
    report_candidates: Vec<ReportCandidate>,
    semantic_model: SemanticModelSnapshot,
    expected_pages: Option<Vec<ExpectedPage>>,
    expected_empty_pages: Option<Vec<String>>,
}

fn validar_proyecto_impl(input: &ProjectInput) -> Result<Value, &'static str> {
    let mut res = ResultadoData::default();

    if !input.project_exists {
        res.errores.push("RUTA_NO_EXISTE".to_owned());
        res.mensaje = "La ruta del proyecto no existe.".to_owned();
        return Ok(res.into_value());
    }

    let pbip_list: Vec<String> = if let Some(sel) = input.selected_pbip.as_deref() {
        vec![sel.to_owned()]
    } else {
        input
            .root_entries
            .iter()
            .filter(|f| f.ends_with(".pbip"))
            .cloned()
            .collect()
    };
    if pbip_list.is_empty() {
        res.errores.push("SIN_ARCHIVO_PBIP".to_owned());
        res.mensaje = "No se encontró archivo .pbip".to_owned();
        return Ok(res.into_value());
    }

    let mut chosen_report =
        report_folder_from_pbip(&pbip_list, &input.pbip_files, &input.report_candidates);
    if chosen_report.is_none()
        && let Some(item) = input.root_entries.iter().find(|i| i.ends_with(".Report"))
    {
        chosen_report = input
            .report_candidates
            .iter()
            .find(|c| !c.is_pbip_ref && c.key == *item);
    }

    let Some(report) = chosen_report else {
        res.errores.push("SIN_CARPETA_REPORT".to_owned());
        res.mensaje = "No se encontró la carpeta .Report".to_owned();
        return Ok(res.into_value());
    };

    if !input.semantic_model.found {
        res.errores.push("SIN_CARPETA_SEMANTIC".to_owned());
        res.mensaje = "No se encontró la carpeta .SemanticModel".to_owned();
        return Ok(res.into_value());
    }

    if !report.pages_dir_exists {
        res.errores.push("SIN_CARPETA_PAGES".to_owned());
        res.mensaje = format!("No existe la carpeta de páginas: {}", report.pages_path);
        return Ok(res.into_value());
    }

    if !report.pages_json_exists {
        res.errores.push("SIN_PAGES_JSON".to_owned());
    }

    let mut total_visuales = 0usize;
    for page in &report.pages {
        if !page.page_json_exists {
            res.errores
                .push(format!("Página {} sin page.json", page.folder));
            continue;
        }
        if page.visuals_dir_exists {
            for visual in &page.visuals {
                if !visual.is_dir || !visual.visual_json_exists || !visual.readable {
                    continue;
                }
                let Ok(vdata) = serde_json::from_str::<Value>(&visual.content) else {
                    continue;
                };
                if let Some(vt) = vdata
                    .as_object()
                    .and_then(|o| o.get("visual"))
                    .and_then(Value::as_object)
                    .and_then(|v| v.get("visualType"))
                    && is_json_truthy(vt)
                {
                    total_visuales += 1;
                }
            }
        }
    }

    res.total_creadas = report.pages.len();
    res.total_visuales = total_visuales;
    if res.total_creadas < 1 {
        res.errores.push("POCAS_PAGINAS".to_owned());
        res.mensaje = format!(
            "Se esperaba al menos 1 página, se encontraron {}",
            res.total_creadas
        );
        return Ok(res.into_value());
    }

    if total_visuales < 1 {
        res.errores.push("POCOS_VISUALES".to_owned());
        res.mensaje = format!("Se esperaba al menos 1 visual, se encontraron {total_visuales}");
        return Ok(res.into_value());
    }

    let has_tables = if input.semantic_model.tables_dir_exists {
        input
            .semantic_model
            .tables_entries
            .iter()
            .any(|f| f.ends_with(".tmdl"))
    } else {
        input.semantic_model.model_bim_exists
    };
    if !has_tables {
        res.errores.push("SIN_TABLAS_SEMANTIC".to_owned());
    }

    let (dax_residuals, dax_residual_total) = check_tmdl_residual_syntax_impl(
        input.semantic_model.tables_dir_exists,
        &input.semantic_model.tmdl_files,
    );
    if dax_residual_total > 0 {
        res.dax_residuals = dax_residuals;
        res.errores
            .push(format!("DAX_TABLEAU_RESIDUAL_{dax_residual_total}"));
    }

    let mut nombres_hojas: Vec<(&str, &str)> = Vec::new();
    for page in &report.pages {
        if page.page_json_exists && !page.display_name.is_empty() {
            nombres_hojas.push((
                page.display_name.as_str(),
                page.normalized_display_name.as_str(),
            ));
        }
    }

    if let Some(exp_pages) = input.expected_pages.as_deref() {
        let mut expected_order: Vec<(String, String)> = Vec::new();
        let mut expected_index: HashMap<String, usize> = HashMap::new();
        for item in exp_pages {
            if item.raw.is_empty() {
                continue;
            }
            if let Some(&idx) = expected_index.get(&item.normalized) {
                expected_order[idx].1 = item.raw.clone();
            } else {
                let idx = expected_order.len();
                expected_index.insert(item.normalized.clone(), idx);
                expected_order.push((item.normalized.clone(), item.raw.clone()));
            }
        }
        let actual_normalized: HashSet<&str> =
            nombres_hojas.iter().map(|(_, norm)| *norm).collect();
        res.faltantes = expected_order
            .iter()
            .filter(|(norm, _)| !actual_normalized.contains(norm.as_str()))
            .map(|(_, raw)| raw.clone())
            .collect();
        res.extras = Some(
            nombres_hojas
                .iter()
                .filter(|(_, norm)| !expected_index.contains_key(*norm))
                .map(|(raw, _)| (*raw).to_owned())
                .collect(),
        );
        if !res.faltantes.is_empty() {
            res.errores
                .push(format!("FALTAN_{}_PAGINAS_ESPERADAS", res.faltantes.len()));
        }
    }

    let (binding_errors, empty_pages_found, has_inventory) = check_semantic_bindings_impl(
        input.semantic_model.tables_dir_exists,
        &input.semantic_model.tmdl_files,
        &report.pages,
        input.expected_empty_pages.as_deref(),
    );
    if has_tables && !has_inventory {
        if !input.semantic_model.tables_dir_exists && input.semantic_model.model_bim_exists {
            res.errores
                .push("VALIDACION_SEMANTICA_NO_DISPONIBLE_BIM".to_owned());
        } else {
            res.errores.push("SIN_INVENTARIO_SEMANTICO".to_owned());
        }
    }
    res.paginas_vacias_esperadas = empty_pages_found;
    res.errores.extend(binding_errors);

    if res.errores.is_empty() {
        res.exito = true;
        res.mensaje = format!(
            "✅ Validación exitosa: {} páginas, {total_visuales} visuales.",
            res.total_creadas
        );
    } else {
        let has_critical_failure = res.errores.iter().any(|error| {
            error == "SIN_TABLAS_SEMANTIC"
                || error == "SIN_INVENTARIO_SEMANTICO"
                || error == "VALIDACION_SEMANTICA_NO_DISPONIBLE_BIM"
                || error.starts_with("BINDING_ROTO_")
                || error.starts_with("VISUAL_VACIO_")
                || error.starts_with("ROL_INVALIDO_SERIES_")
                || error.starts_with("DAX_TABLEAU_RESIDUAL_")
        });
        if !res.faltantes.is_empty() {
            res.mensaje = format!(
                "❌ Fallo de contrato: faltan {} páginas esperadas",
                res.faltantes.len()
            );
        } else if has_critical_failure {
            res.mensaje = "❌ Fallo semántico, de bindings o visuales vacíos".to_owned();
        } else {
            res.exito = true;
            res.mensaje = format!("⚠️ Validación con advertencias: {}", res.errores.join(", "));
        }
    }

    Ok(res.into_value())
}

fn parse_tmdl_files(val: &Value) -> Result<Vec<TmdlFile>, &'static str> {
    let arr = val.as_array().ok_or("invalid_tmdl_files")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or("invalid_tmdl_file")?;
        if obj.len() != 3 {
            return Err("invalid_tmdl_file_keys");
        }
        let filename = obj
            .get("filename")
            .and_then(Value::as_str)
            .ok_or("invalid_tmdl_filename")?
            .to_owned();
        let readable = obj
            .get("readable")
            .and_then(Value::as_bool)
            .ok_or("invalid_tmdl_readable")?;
        let content = obj
            .get("content")
            .and_then(Value::as_str)
            .ok_or("invalid_tmdl_content")?
            .to_owned();
        out.push(TmdlFile {
            filename,
            readable,
            content,
        });
    }
    Ok(out)
}

fn parse_pbip_files(val: &Value) -> Result<Vec<PbipFile>, &'static str> {
    let arr = val.as_array().ok_or("invalid_pbip_files")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or("invalid_pbip_file")?;
        if obj.len() != 3 {
            return Err("invalid_pbip_file_keys");
        }
        let filename = obj
            .get("filename")
            .and_then(Value::as_str)
            .ok_or("invalid_pbip_filename")?
            .to_owned();
        let readable = obj
            .get("readable")
            .and_then(Value::as_bool)
            .ok_or("invalid_pbip_readable")?;
        let content = obj
            .get("content")
            .and_then(Value::as_str)
            .ok_or("invalid_pbip_content")?
            .to_owned();
        out.push(PbipFile {
            filename,
            readable,
            content,
        });
    }
    Ok(out)
}

fn parse_str_array(val: &Value, err_code: &'static str) -> Result<Vec<String>, &'static str> {
    let arr = val.as_array().ok_or(err_code)?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or(err_code)?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_project_pages(val: &Value) -> Result<Vec<PageSnapshot>, &'static str> {
    let arr = val.as_array().ok_or("invalid_pages")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or("invalid_page")?;
        if obj.len() != 6 {
            return Err("invalid_page_keys");
        }
        let folder = obj
            .get("folder")
            .and_then(Value::as_str)
            .ok_or("invalid_page_folder")?
            .to_owned();
        let page_json_exists = obj
            .get("page_json_exists")
            .and_then(Value::as_bool)
            .ok_or("invalid_page_json_exists")?;
        let display_name = obj
            .get("display_name")
            .and_then(Value::as_str)
            .ok_or("invalid_page_display_name")?
            .to_owned();
        let normalized_display_name = obj
            .get("normalized_display_name")
            .and_then(Value::as_str)
            .ok_or("invalid_page_normalized_display_name")?
            .to_owned();
        let visuals_dir_exists = obj
            .get("visuals_dir_exists")
            .and_then(Value::as_bool)
            .ok_or("invalid_visuals_dir_exists")?;
        let visuals_arr = obj
            .get("visuals")
            .and_then(Value::as_array)
            .ok_or("invalid_page_visuals")?;
        let mut visuals = Vec::with_capacity(visuals_arr.len());
        for v in visuals_arr {
            let vobj = v.as_object().ok_or("invalid_visual")?;
            if vobj.len() != 5 {
                return Err("invalid_visual_keys");
            }
            let _vfolder = vobj
                .get("folder")
                .and_then(Value::as_str)
                .ok_or("invalid_visual_folder")?;
            let is_dir = vobj
                .get("is_dir")
                .and_then(Value::as_bool)
                .ok_or("invalid_visual_is_dir")?;
            let visual_json_exists = vobj
                .get("visual_json_exists")
                .and_then(Value::as_bool)
                .ok_or("invalid_visual_json_exists")?;
            let readable = vobj
                .get("readable")
                .and_then(Value::as_bool)
                .ok_or("invalid_visual_readable")?;
            let content = vobj
                .get("content")
                .and_then(Value::as_str)
                .ok_or("invalid_visual_content")?
                .to_owned();
            visuals.push(VisualSnapshot {
                is_dir,
                visual_json_exists,
                readable,
                content,
            });
        }
        out.push(PageSnapshot {
            folder,
            page_json_exists,
            display_name,
            normalized_display_name,
            visuals_dir_exists,
            visuals,
        });
    }
    Ok(out)
}

fn parse_report_candidates(val: &Value) -> Result<Vec<ReportCandidate>, &'static str> {
    let arr = val.as_array().ok_or("invalid_report_candidates")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or("invalid_report_candidate")?;
        if obj.len() != 7 {
            return Err("invalid_report_candidate_keys");
        }
        let key = obj
            .get("key")
            .and_then(Value::as_str)
            .ok_or("invalid_report_key")?
            .to_owned();
        let is_pbip_ref = obj
            .get("is_pbip_ref")
            .and_then(Value::as_bool)
            .ok_or("invalid_report_is_pbip_ref")?;
        let is_dir = obj
            .get("is_dir")
            .and_then(Value::as_bool)
            .ok_or("invalid_report_is_dir")?;
        let pages_path = obj
            .get("pages_path")
            .and_then(Value::as_str)
            .ok_or("invalid_report_pages_path")?
            .to_owned();
        let pages_dir_exists = obj
            .get("pages_dir_exists")
            .and_then(Value::as_bool)
            .ok_or("invalid_report_pages_dir_exists")?;
        let pages_json_exists = obj
            .get("pages_json_exists")
            .and_then(Value::as_bool)
            .ok_or("invalid_report_pages_json_exists")?;
        let pages = parse_project_pages(obj.get("pages").ok_or("missing_report_pages")?)?;
        out.push(ReportCandidate {
            key,
            is_pbip_ref,
            is_dir,
            pages_path,
            pages_dir_exists,
            pages_json_exists,
            pages,
        });
    }
    Ok(out)
}

fn parse_semantic_model(val: &Value) -> Result<SemanticModelSnapshot, &'static str> {
    let obj = val.as_object().ok_or("invalid_semantic_model")?;
    if obj.len() != 5 {
        return Err("invalid_semantic_model_keys");
    }
    let found = obj
        .get("found")
        .and_then(Value::as_bool)
        .ok_or("invalid_semantic_found")?;
    let tables_dir_exists = obj
        .get("tables_dir_exists")
        .and_then(Value::as_bool)
        .ok_or("invalid_semantic_tables_dir_exists")?;
    let tables_entries = parse_str_array(
        obj.get("tables_entries").ok_or("missing_tables_entries")?,
        "invalid_tables_entries",
    )?;
    let tmdl_files = parse_tmdl_files(obj.get("tmdl_files").ok_or("missing_tmdl_files")?)?;
    let model_bim_exists = obj
        .get("model_bim_exists")
        .and_then(Value::as_bool)
        .ok_or("invalid_model_bim_exists")?;
    Ok(SemanticModelSnapshot {
        found,
        tables_dir_exists,
        tables_entries,
        tmdl_files,
        model_bim_exists,
    })
}

fn parse_expected_pages(val: &Value) -> Result<Option<Vec<ExpectedPage>>, &'static str> {
    if val.is_null() {
        return Ok(None);
    }
    let arr = val.as_array().ok_or("invalid_expected_pages")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or("invalid_expected_page")?;
        if obj.len() != 2 {
            return Err("invalid_expected_page_keys");
        }
        let raw = obj
            .get("raw")
            .and_then(Value::as_str)
            .ok_or("invalid_expected_page_raw")?
            .to_owned();
        let normalized = obj
            .get("normalized")
            .and_then(Value::as_str)
            .ok_or("invalid_expected_page_normalized")?
            .to_owned();
        out.push(ExpectedPage { raw, normalized });
    }
    Ok(Some(out))
}

fn parse_optional_str_array(
    val: &Value,
    err_code: &'static str,
) -> Result<Option<Vec<String>>, &'static str> {
    if val.is_null() {
        return Ok(None);
    }
    parse_str_array(val, err_code).map(Some)
}

fn handle_request(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let op = obj.get("op").and_then(Value::as_str).ok_or("invalid_op")?;

    match op {
        "validar_proyecto" => {
            if obj.len() != 10 {
                return Err("invalid_request_keys");
            }
            let project_exists = obj
                .get("project_exists")
                .and_then(Value::as_bool)
                .ok_or("invalid_project_exists")?;
            let root_entries = parse_str_array(
                obj.get("root_entries").ok_or("missing_root_entries")?,
                "invalid_root_entries",
            )?;
            let selected_pbip = match obj.get("selected_pbip").ok_or("missing_selected_pbip")? {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                _ => return Err("invalid_selected_pbip"),
            };
            let pbip_files = parse_pbip_files(obj.get("pbip_files").ok_or("missing_pbip_files")?)?;
            let report_candidates = parse_report_candidates(
                obj.get("report_candidates")
                    .ok_or("missing_report_candidates")?,
            )?;
            let semantic_model =
                parse_semantic_model(obj.get("semantic_model").ok_or("missing_semantic_model")?)?;
            let expected_pages =
                parse_expected_pages(obj.get("expected_pages").ok_or("missing_expected_pages")?)?;
            let expected_empty_pages = parse_optional_str_array(
                obj.get("expected_empty_pages")
                    .ok_or("missing_expected_empty_pages")?,
                "invalid_expected_empty_pages",
            )?;
            let project_input = ProjectInput {
                project_exists,
                root_entries,
                selected_pbip,
                pbip_files,
                report_candidates,
                semantic_model,
                expected_pages,
                expected_empty_pages,
            };
            let resultado = validar_proyecto_impl(&project_input)?;
            Ok(json!({
                "protocol": PROTOCOL,
                "status": "ok",
                "resultado": resultado,
            }))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let request = match parse_request(input) {
        Ok(val) => val,
        Err(reason) => return rejected_envelope(reason),
    };
    let Some(obj) = request.as_object() else {
        return rejected_envelope("invalid_request");
    };
    let response = match handle_request(obj) {
        Ok(resp) => resp,
        Err(reason) => return rejected_envelope(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_BYTES => bytes,
        _ => rejected_envelope("response_budget_exceeded"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_project(semantic_model: Value, visuals: Vec<Value>) -> Value {
        let payload = json!({
            "protocol": PROTOCOL,
            "op": "validar_proyecto",
            "project_exists": true,
            "root_entries": ["a.pbip", "a.Report"],
            "selected_pbip": Value::Null,
            "pbip_files": [],
            "report_candidates": [{
                "key": "a.Report",
                "is_pbip_ref": false,
                "is_dir": true,
                "pages_path": "r/pages",
                "pages_dir_exists": true,
                "pages_json_exists": true,
                "pages": [{
                    "folder": "p1",
                    "page_json_exists": true,
                    "display_name": "Home",
                    "normalized_display_name": "home",
                    "visuals_dir_exists": true,
                    "visuals": visuals,
                }],
            }],
            "semantic_model": semantic_model,
            "expected_pages": Value::Null,
            "expected_empty_pages": Value::Null,
        });
        let raw = execute_bytes(&serde_json::to_vec(&payload).unwrap());
        let resp: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(resp["status"], "ok");
        resp["resultado"].clone()
    }

    fn visual_entry(content: Value) -> Value {
        json!({
            "folder": "v1",
            "is_dir": true,
            "visual_json_exists": true,
            "readable": true,
            "content": content.to_string(),
        })
    }

    fn sales_table() -> Value {
        json!({
            "found": true, "tables_dir_exists": true, "tables_entries": ["Sales.tmdl"],
            "tmdl_files": [{"filename": "Sales.tmdl", "readable": true, "content": "table Sales\n\tcolumn Amount\n\tmeasure Total = 1\n"}],
            "model_bim_exists": false,
        })
    }

    #[test]
    fn pictures_are_not_blank_visuals() {
        let picture = |objects: Value| {
            visual_entry(json!({"visual": {"visualType": "image", "objects": objects}}))
        };
        for objects in [
            json!({"general": [{"properties": {"imageUrl": {"expr": {}}}}]}),
            json!({"image": [{"properties": {"sourceFile": {"image": {}}}}]}),
        ] {
            let result = run_project(sales_table(), vec![picture(objects)]);
            assert_eq!(result["errores"], json!([]));
        }
        let shape = visual_entry(json!({"visual": {"visualType": "shape", "objects": {}}}));
        assert_eq!(
            run_project(sales_table(), vec![shape])["errores"],
            json!([])
        );
        let result = run_project(sales_table(), vec![picture(json!({}))]);
        assert_eq!(result["errores"], json!(["VISUAL_VACIO_1"]));
    }

    #[test]
    fn projections_require_resolved_targets() {
        let semantic = sales_table();
        let card = |projection: Value| {
            visual_entry(
                json!({"visual": {"visualType":"card", "query":{"queryState":{"Y":{"projections":[projection]}}}}}),
            )
        };
        for invalid in [
            json!({}),
            json!({"field":{"Measure":{"Property":"Total"}}}),
            json!({"field":{"Column":{"Expression":{"SourceRef":{"Entity":"Sales"}}}}}),
        ] {
            let result = run_project(semantic.clone(), vec![card(invalid)]);
            assert_eq!(result["exito"], false);
            assert_eq!(
                result["errores"],
                json!(["BINDING_ROTO_1", "VISUAL_VACIO_1"])
            );
        }
        let source = json!({"SourceRef":{"Entity":"Sales"}});
        let col = json!({"Column":{"Expression":source,"Property":"Amount"}});
        let measure = json!({"Measure":{"Expression":source,"Property":"Total"}});
        for field in [
            json!({"Aggregation":{"Function":0,"Expression":col}}),
            json!({"HierarchyLevel":{"Expression":{"Hierarchy":{"Expression":source,"Hierarchy":"Sales"}},"Level":"Amount"}}),
            json!({"Expression":measure}),
            json!({"Expression":col}),
            measure,
        ] {
            assert_eq!(
                run_project(semantic.clone(), vec![card(json!({"field":field}))])["errores"],
                json!([])
            );
        }
    }

    #[test]
    fn references_outside_the_projections_need_a_model_object() {
        let column = |source: Value, name: &str| json!({"Column": {"Expression": {"SourceRef": source}, "Property": name}});
        let sales = |name: &str| column(json!({"Entity": "Sales"}), name);
        let card = |name: &str| {
            let filtered = column(json!({"Source": "s"}), name);
            let filter = json!({"From": [{"Name": "s", "Entity": "Sales"}], "Where": [{"Condition": filtered}]});
            [
                json!({"visual": {"query": {"sortDefinition": {"sort": [{"field": sales(name)}]}}}}),
                json!({"visual": {"objects": {"dataPoint": [{"properties": {"fill": {"FillRule": {"Input": sales(name)}}}}]}}}),
                json!({"filterConfig": {"filters": [{"field": sales(name), "filter": filter}]}}),
            ]
        };
        let errors = |extra: &Value| {
            let mut document = json!({"visual": {"visualType": "card", "query": {"queryState": {
                "Y": {"projections": [{"field": sales("Amount")}]}
            }}}});
            if let Some(filters) = extra.get("filterConfig") {
                document["filterConfig"] = filters.clone();
            }
            if let Some(objects) = extra.pointer("/visual/objects") {
                document["visual"]["objects"] = objects.clone();
            }
            if let Some(sort) = extra.pointer("/visual/query/sortDefinition") {
                document["visual"]["query"]["sortDefinition"] = sort.clone();
            }
            run_project(sales_table(), vec![visual_entry(document)])["errores"].clone()
        };
        for extra in card("Gone") {
            assert_eq!(errors(&extra), json!(["BINDING_ROTO_1"]));
        }
        for extra in card("AMOUNT") {
            assert_eq!(errors(&extra), json!([]));
        }
        let unknown = json!([{"field": column(json!({"Source": "x"}), "Gone")}, {"field": column(json!({"Entity": "Sales", "Schema": "extension"}), "Gone")}]);
        assert_eq!(
            errors(&json!({"filterConfig": {"filters": unknown}})),
            json!([])
        );
    }

    #[test]
    fn dax_line_comments_do_not_hide_code_or_turn_prose_into_tableau_syntax() {
        for (raw, residual) in [
            ("  -- End color by region", false),
            ("VAR x = 1 -- just in CASE", false),
            ("IF [a] THEN 1 -- end", true),
            ("[a--b] THEN 1", true),
            ("\"--\" & ELSEIF", true),
        ] {
            let code = strip_tmdl_comments_line(raw, &mut false);
            assert_eq!(is_residual_line(&code), residual, "{raw}");
        }
    }

    #[test]
    fn names_with_tableau_words_are_not_residual_syntax() {
        for line in [
            "column 'End'",
            "column End",
            "sourceColumn: End",
            "measure 'Case Exclude 1 (copy)' = SUM(Sales[Amount])",
            "table '_Parameter_Choose Fixed Dims (copy)'",
            "partition Case = calculated",
            "measure Pick = SELECTEDVALUE('_Parameter_Choose Fixed Dims (copy)'[Value], 2)",
            "VAR x = 'It''s the END'[Then]",
        ] {
            assert!(!is_residual_line(line), "{line}");
        }
        for line in [
            "measure Case = IF [a] THEN 1",
            "measure 'Case' = {FIXED [a] : SUM([b])}",
            "'Sales'[a] THEN 'Sales'[b]",
            "column End = ELSEIF",
            "END",
            "CASE: x",
        ] {
            assert!(is_residual_line(line), "{line}");
        }
    }

    #[test]
    fn empty_or_unparsed_tmdl_inventory_does_not_false_pass_or_skip_visual_checks() {
        let semantic = json!({
            "found": true,
            "tables_dir_exists": true,
            "tables_entries": ["Sales.tmdl"],
            "tmdl_files": [{"filename": "Sales.tmdl", "readable": false, "content": ""}],
            "model_bim_exists": false,
        });
        let empty_card = visual_entry(json!({
            "visual": {"visualType": "card", "query": {"queryState": {}}}
        }));
        let bad_series = visual_entry(json!({
            "visual": {
                "visualType": "lineChart",
                "query": {
                    "queryState": {
                        "Series": {
                            "projections": [{
                                "field": {
                                    "Measure": {
                                        "Expression": {"SourceRef": {"Entity": "Sales"}},
                                        "Property": "Total"
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        }));
        let result = run_project(semantic, vec![empty_card, bad_series]);
        assert_eq!(result["exito"], false);
        assert_eq!(
            result["errores"],
            json!([
                "SIN_INVENTARIO_SEMANTICO",
                "VISUAL_VACIO_1",
                "ROL_INVALIDO_SERIES_1"
            ])
        );
    }

    #[test]
    fn bim_fallback_distinguishes_unavailable_semantic_validation_from_success() {
        let semantic = json!({
            "found": true,
            "tables_dir_exists": false,
            "tables_entries": [],
            "tmdl_files": [],
            "model_bim_exists": true,
        });
        let empty_card = visual_entry(json!({
            "visual": {"visualType": "card", "query": {"queryState": {}}}
        }));
        let result = run_project(semantic, vec![empty_card]);
        assert_eq!(result["exito"], false);
        assert_eq!(
            result["errores"],
            json!(["VALIDACION_SEMANTICA_NO_DISPONIBLE_BIM", "VISUAL_VACIO_1"])
        );
    }

    #[test]
    fn comments_inside_quotes_and_inline_block_comment_suffixes_preserve_code() {
        let tmdl = concat!(
            "table Sales\n",
            "\tcolumn Amount\n",
            "\tmeasure Url = \"https://example.com\" & THEN\n",
            "\tmeasure FakeBlock = \"/* not a comment\" & ELSEIF\n",
            "\tmeasure Inline = /* note */ THEN\n",
            "\tmeasure LineBeforeBlock = 1 // /* not block\n",
            "\tmeasure AfterLine = THEN\n",
            "\tmeasure Clean = /* THEN */ SUM(Sales[Amount]) // END\n",
        );
        let semantic = json!({
            "found": true,
            "tables_dir_exists": true,
            "tables_entries": ["Sales.tmdl"],
            "tmdl_files": [{"filename": "Sales.tmdl", "readable": true, "content": tmdl}],
            "model_bim_exists": false,
        });
        let valid_chart = visual_entry(json!({
            "visual": {
                "visualType": "barChart",
                "query": {
                    "queryState": {
                        "Y": {
                            "projections": [{
                                "field": {
                                    "Column": {
                                        "Expression": {"SourceRef": {"Entity": "Sales"}},
                                        "Property": "Amount"
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        }));
        let result = run_project(semantic, vec![valid_chart]);
        assert_eq!(result["exito"], false);
        assert_eq!(
            result["dax_residuals"],
            json!([
                "Sales.tmdl:3",
                "Sales.tmdl:4",
                "Sales.tmdl:5",
                "Sales.tmdl:7"
            ])
        );
        assert_eq!(result["errores"], json!(["DAX_TABLEAU_RESIDUAL_4"]));
    }

    #[test]
    fn leading_blank_lines_and_table_prefix_in_name_are_preserved() {
        let tmdl = "\n/// doc comment\ntable 'Stable data'\n\tcolumn 'Customer''s Amount'\n";
        let semantic = json!({
            "found": true,
            "tables_dir_exists": true,
            "tables_entries": ["Stable.tmdl"],
            "tmdl_files": [{"filename": "Stable.tmdl", "readable": true, "content": tmdl}],
            "model_bim_exists": false,
        });
        let chart = visual_entry(json!({
            "visual": {
                "visualType": "barChart",
                "query": {
                    "queryState": {
                        "Y": {
                            "projections": [{
                                "field": {
                                    "Column": {
                                        "Expression": {"SourceRef": {"Entity": "Stable data"}},
                                        "Property": "Customer's Amount"
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        }));
        let result = run_project(semantic, vec![chart]);
        assert_eq!(result["exito"], true);
        assert_eq!(result["errores"], json!([]));
    }
}
