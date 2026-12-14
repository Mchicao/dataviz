use dataviz_pycompat::{is_space, splitlines as py_splitlines, strip as py_strip};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

pub const PROTOCOL: &str = "dataviz.static_semantic_audit.v1";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_FILES: usize = 4_096;
pub const MAX_FILE_CONTENT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 16_384;

static DECLARATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^[\s\x1f]*(measure|column)[\s\x1f]+(?:'([^']+)'|"([^"]+)"|([^\s\x1f=]+))(?:[\s\x1f]*=[\s\x1f]*(.*))?$"#,
    )
    .unwrap()
});

static TABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^table[\s\x1f]+(?:'([^']+)'|"([^"]+)"|(.+))$"#).unwrap());

static QUALIFIED_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:'([^']+)'|([A-Za-z_][\p{L}\p{N}_]*))\[([^\]]+)\]").unwrap());

static UNQUALIFIED_REF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").unwrap());

static RELATIONSHIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^relationship[\s\x1f]+(.+)$").unwrap());

static PROPERTY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:dataType|formatString|sourceColumn|summarizeBy|lineageTag|displayFolder|description):",
    )
    .unwrap()
});

static DAX_STRING_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"]|"")*""#).unwrap());

static WORD_CHAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_]$").unwrap());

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
    in_files_array: bool,
    in_file_entry: bool,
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
            in_files_array: false,
            in_file_entry: self.in_files_array,
        })? {
            if items.len() >= MAX_FILES {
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
            if map.len() >= MAX_FILES {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("collection_budget_exceeded"));
            }
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate_key"));
            }
            let child_in_files =
                self.depth == 0 && (key == "table_files" || key == "all_tmdl_files");
            let child_max_str = if self.in_file_entry && key == "content" {
                MAX_FILE_CONTENT_BYTES
            } else {
                MAX_PATH_BYTES
            };
            let value = access.next_value_seed(StrictNode {
                state: self.state,
                depth: next_depth,
                max_string: child_max_str,
                in_files_array: child_in_files,
                in_file_entry: false,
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
        in_files_array: false,
        in_file_entry: false,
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

struct InputFile {
    content: String,
}

struct OrderedMap<V> {
    entries: Vec<(String, V)>,
    index: HashMap<String, usize>,
}

impl<V> OrderedMap<V> {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn insert(&mut self, key: String, value: V) {
        if let Some(&idx) = self.index.get(&key) {
            self.entries[idx].1 = value;
        } else {
            let idx = self.entries.len();
            self.index.insert(key.clone(), idx);
            self.entries.push((key, value));
        }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.index.get(key).map(|&idx| &self.entries[idx].1)
    }

    fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
}

struct Relationship {
    id: String,
    from_table: String,
    from_column: String,
    to_table: String,
    to_column: String,
}

fn is_py_word_char(ch: char) -> bool {
    if ch.is_ascii() {
        ch.is_ascii_alphanumeric() || ch == '_'
    } else {
        let mut buf = [0u8; 4];
        WORD_CHAR_RE.is_match(ch.encode_utf8(&mut buf))
    }
}

fn mask_dax_strings(expression: &str) -> String {
    let mut out = String::with_capacity(expression.len());
    let mut last = 0usize;
    for m in DAX_STRING_RE.find_iter(expression) {
        out.push_str(&expression[last..m.start()]);
        let count = m.as_str().chars().count();
        for _ in 0..count {
            out.push(' ');
        }
        last = m.end();
    }
    out.push_str(&expression[last..]);
    out
}

fn parse_tables(table_files: &[InputFile]) -> OrderedMap<OrderedMap<String>> {
    let mut tables = OrderedMap::new();
    for file in table_files {
        let lines = py_splitlines(&file.content);
        let Some(&first) = lines.first() else {
            continue;
        };
        let Some(table_caps) = TABLE_RE.captures(py_strip(first)) else {
            continue;
        };
        let raw_table = table_caps
            .get(1)
            .or_else(|| table_caps.get(2))
            .or_else(|| table_caps.get(3))
            .map(|m| m.as_str())
            .unwrap_or("");
        let table = py_strip(raw_table).to_string();
        let mut objects = OrderedMap::new();
        let mut index = 1usize;
        while index < lines.len() {
            let Some(caps) = DECLARATION_RE.captures(lines[index]) else {
                index += 1;
                continue;
            };
            let raw_name = caps
                .get(2)
                .or_else(|| caps.get(3))
                .or_else(|| caps.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            let name = py_strip(raw_name).to_string();
            let mut expression_lines: Vec<&str> = Vec::new();
            if let Some(expr_match) = caps.get(5) {
                expression_lines.push(expr_match.as_str());
            }
            index += 1;
            while index < lines.len() {
                let candidate = lines[index];
                if DECLARATION_RE.is_match(candidate)
                    || candidate
                        .trim_start_matches(is_space)
                        .starts_with("partition ")
                {
                    break;
                }
                let stripped = py_strip(candidate);
                if stripped.starts_with("///") {
                    index += 1;
                    continue;
                }
                if !stripped.is_empty() && !PROPERTY_RE.is_match(stripped) {
                    expression_lines.push(stripped);
                }
                index += 1;
            }
            let non_empty: Vec<&str> = expression_lines
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect();
            let expression = py_strip(&non_empty.join("\n")).to_string();
            objects.insert(name, expression);
        }
        tables.insert(table, objects);
    }
    tables
}

fn parse_relationships(all_tmdl_files: &[InputFile]) -> Vec<Relationship> {
    let mut relationships: Vec<Relationship> = Vec::new();
    for file in all_tmdl_files {
        let mut current: Option<usize> = None;
        for raw_line in py_splitlines(&file.content) {
            let line = py_strip(raw_line);
            if let Some(caps) = RELATIONSHIP_RE.captures(line) {
                let id = caps
                    .get(1)
                    .unwrap()
                    .as_str()
                    .trim_matches([' ', '\'', '"'])
                    .to_string();
                relationships.push(Relationship {
                    id,
                    from_table: String::new(),
                    from_column: String::new(),
                    to_table: String::new(),
                    to_column: String::new(),
                });
                current = Some(relationships.len() - 1);
                continue;
            }
            if let Some(idx) = current
                && let Some((key, value)) = line.split_once(':')
            {
                let cleaned = py_strip(value).trim_matches(['\'', '"']).to_string();
                match key {
                    "fromTable" => relationships[idx].from_table = cleaned,
                    "fromColumn" => relationships[idx].from_column = cleaned,
                    "toTable" => relationships[idx].to_table = cleaned,
                    "toColumn" => relationships[idx].to_column = cleaned,
                    _ => {}
                }
            }
        }
    }
    relationships
}

fn find_cycle(graph: &HashMap<String, HashSet<String>>) -> Option<Vec<String>> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut active: Vec<String> = Vec::new();
    let mut active_set: HashSet<String> = HashSet::new();

    let mut candidates: Vec<&String> = graph.keys().collect();
    candidates.sort();

    for candidate in candidates {
        if visited.contains(candidate.as_str()) {
            continue;
        }
        let mut stack: Vec<(String, Vec<String>, usize)> = Vec::new();
        visited.insert(candidate.clone());
        active.push(candidate.clone());
        active_set.insert(candidate.clone());
        let mut deps: Vec<String> = graph
            .get(candidate.as_str())
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        deps.sort();
        stack.push((candidate.clone(), deps, 0));

        while let Some((node, neighbors, next_idx)) = stack.last_mut() {
            if *next_idx < neighbors.len() {
                let dep = neighbors[*next_idx].clone();
                *next_idx += 1;
                if active_set.contains(&dep) {
                    let start = active.iter().position(|item| item == &dep).unwrap();
                    let mut cycle = active[start..].to_vec();
                    cycle.push(dep);
                    return Some(cycle);
                }
                if visited.contains(&dep) {
                    continue;
                }
                visited.insert(dep.clone());
                active.push(dep.clone());
                active_set.insert(dep.clone());
                let mut child_deps: Vec<String> = graph
                    .get(&dep)
                    .map(|s| s.iter().cloned().collect())
                    .unwrap_or_default();
                child_deps.sort();
                stack.push((dep, child_deps, 0));
            } else {
                let finished = node.clone();
                stack.pop();
                active.pop();
                active_set.remove(&finished);
            }
        }
    }
    None
}

fn parse_file_list(value: &Value) -> Result<Vec<InputFile>, &'static str> {
    let Some(arr) = value.as_array() else {
        return Err("invalid_file_list");
    };
    if arr.len() > MAX_FILES {
        return Err("file_budget_exceeded");
    }
    let mut files = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            return Err("invalid_file_entry");
        };
        if obj.len() != 2 || !obj.contains_key("path") || !obj.contains_key("content") {
            return Err("invalid_file_entry");
        }
        let Some(_path) = obj.get("path").and_then(Value::as_str) else {
            return Err("invalid_file_path");
        };
        let Some(content) = obj.get("content").and_then(Value::as_str) else {
            return Err("invalid_file_content");
        };
        files.push(InputFile {
            content: content.to_string(),
        });
    }
    Ok(files)
}

fn audit_model(
    semantic_model_count: usize,
    model_path: &str,
    table_files: &[InputFile],
    all_tmdl_files: &[InputFile],
) -> Value {
    if semantic_model_count != 1 {
        return json!({
            "ok": false,
            "evidence": "static_tmdl_only",
            "errors": [{"code": "SEMANTIC_MODEL_COUNT", "actual": semantic_model_count}],
            "limits": ["No ejecuta DAX ni abre el modelo en Analysis Services."],
        });
    }

    let tables = parse_tables(table_files);
    let mut object_locations: HashMap<String, Vec<String>> = HashMap::new();
    for (table, objects) in tables.iter() {
        for (name, _) in objects.iter() {
            object_locations
                .entry(name.to_string())
                .or_default()
                .push(table.to_string());
        }
    }

    let mut graph: HashMap<String, HashSet<String>> = HashMap::new();
    let mut reference_count = 0usize;
    let mut errors: Vec<Value> = Vec::new();

    for (table, objects) in tables.iter() {
        for (name, expression) in objects.iter() {
            if expression.is_empty() {
                continue;
            }
            let searchable = mask_dax_strings(expression);
            let source = format!("{table}.{name}");
            let mut qualified_spans: Vec<(usize, usize)> = Vec::new();

            for caps in QUALIFIED_REF_RE.captures_iter(&searchable) {
                reference_count += 1;
                let full = caps.get(0).unwrap();
                qualified_spans.push((full.start(), full.end()));
                let target_table = caps
                    .get(1)
                    .or_else(|| caps.get(2))
                    .map(|m| m.as_str())
                    .unwrap_or("");
                let target_name = caps.get(3).unwrap().as_str();
                let target = format!("{target_table}.{target_name}");
                let exists = tables
                    .get(target_table)
                    .is_some_and(|objs| objs.contains_key(target_name));
                if !exists {
                    errors.push(json!({
                        "code": "MISSING_QUALIFIED_REFERENCE",
                        "source": source,
                        "target": target,
                    }));
                } else {
                    graph.entry(source.clone()).or_default().insert(target);
                }
            }

            let mut pos = 0usize;
            while pos < searchable.len() {
                let Some(caps) = UNQUALIFIED_REF_RE.captures_at(&searchable, pos) else {
                    break;
                };
                let full = caps.get(0).unwrap();
                let start = full.start();
                let end = full.end();
                let prev = searchable[..start].chars().next_back();
                let blocked =
                    matches!(prev, Some(ch) if ch == '\'' || ch == ']' || is_py_word_char(ch));
                if blocked {
                    pos = start + 1;
                    continue;
                }
                pos = end;
                if qualified_spans
                    .iter()
                    .any(|&(q_start, q_end)| q_start <= start && start < q_end)
                {
                    continue;
                }
                reference_count += 1;
                let target_name = caps.get(1).unwrap().as_str();
                let candidate = if objects.contains_key(target_name) {
                    Some(table)
                } else if let Some(locs) = object_locations.get(target_name)
                    && locs.len() == 1
                {
                    Some(locs[0].as_str())
                } else {
                    None
                };
                if let Some(cand_table) = candidate {
                    graph
                        .entry(source.clone())
                        .or_default()
                        .insert(format!("{cand_table}.{target_name}"));
                } else {
                    errors.push(json!({
                        "code": "MISSING_UNQUALIFIED_REFERENCE",
                        "source": source,
                        "target": target_name,
                    }));
                }
            }
        }
    }

    let relationships = parse_relationships(all_tmdl_files);
    for relationship in &relationships {
        for (table, column) in [
            (&relationship.from_table, &relationship.from_column),
            (&relationship.to_table, &relationship.to_column),
        ] {
            let valid = tables
                .get(table.as_str())
                .is_some_and(|objs| objs.contains_key(column.as_str()));
            if !valid {
                errors.push(json!({
                    "code": "INVALID_RELATIONSHIP_ENDPOINT",
                    "relationship": relationship.id,
                    "target": format!("{table}.{column}"),
                }));
            }
        }
    }

    if let Some(cycle) = find_cycle(&graph) {
        errors.push(json!({
            "code": "DEPENDENCY_CYCLE",
            "path": cycle,
        }));
    }

    let total_objects: usize = tables.iter().map(|(_, objs)| objs.len()).sum();
    json!({
        "ok": errors.is_empty(),
        "evidence": "static_tmdl_only",
        "model": model_path,
        "summary": {
            "tables": tables.len(),
            "objects": total_objects,
            "expressionReferences": reference_count,
            "relationships": relationships.len(),
        },
        "errors": errors,
        "limits": [
            "No ejecuta DAX ni demuestra tipos, contexto de filtro o resultados.",
            "No valida carga/refresh del modelo ni fidelidad visual del reporte.",
            "Power BI Modeling MCP y SemanticOps requieren un modelo hospedado/conectado; no abren PBIP/TMDL offline.",
        ],
    })
}

fn rejected_envelope(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": PROTOCOL,
        "status": "rejected",
        "reason": reason,
    }))
    .unwrap_or_default()
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let request = match parse_request(input) {
        Ok(val) => val,
        Err(reason) => return rejected_envelope(reason),
    };
    let Some(obj) = request.as_object() else {
        return rejected_envelope("invalid_request");
    };
    if obj.len() != 5
        || !obj.contains_key("protocol")
        || !obj.contains_key("semantic_model_count")
        || !obj.contains_key("model_path")
        || !obj.contains_key("table_files")
        || !obj.contains_key("all_tmdl_files")
    {
        return rejected_envelope("invalid_request_keys");
    }
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return rejected_envelope("protocol_mismatch");
    }
    let Some(count_u64) = obj.get("semantic_model_count").and_then(Value::as_u64) else {
        return rejected_envelope("invalid_model_count");
    };
    let Ok(semantic_model_count) = usize::try_from(count_u64) else {
        return rejected_envelope("invalid_model_count");
    };
    let Some(model_path) = obj.get("model_path").and_then(Value::as_str) else {
        return rejected_envelope("invalid_model_path");
    };
    let table_files = match parse_file_list(obj.get("table_files").unwrap()) {
        Ok(files) => files,
        Err(reason) => return rejected_envelope(reason),
    };
    let all_tmdl_files = match parse_file_list(obj.get("all_tmdl_files").unwrap()) {
        Ok(files) => files,
        Err(reason) => return rejected_envelope(reason),
    };
    if semantic_model_count != 1 && (!table_files.is_empty() || !all_tmdl_files.is_empty()) {
        return rejected_envelope("unexpected_files_for_model_count");
    }
    if semantic_model_count == 1 && model_path.is_empty() {
        return rejected_envelope("missing_model_path");
    }

    let report = audit_model(
        semantic_model_count,
        model_path,
        &table_files,
        &all_tmdl_files,
    );
    let response = json!({
        "protocol": PROTOCOL,
        "status": "ok",
        "report": report,
    });
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_BYTES => bytes,
        _ => rejected_envelope("response_budget_exceeded"),
    }
}
