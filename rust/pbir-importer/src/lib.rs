pub mod compiler;
mod presentation;
mod sources;
mod tmdl;

pub use presentation::hierarchy_level;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tmdl::{Block, is_py_space};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const IMPORT_PROTOCOL: &str = "dataviz.powerbi_import.v1";

const MAX_JSON_NUMBER_CHARS: usize = 4000;
const PARAMETER_ANNOTATION: &str = "BI_Bridge_NeutralParameter";
const PARAMETER_MEASURE_ANNOTATION: &str = "BI_Bridge_ParameterMeasure";

pub fn rejection_code(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if error.is::<io::Error>() {
        return "io";
    }
    if error.is::<serde_json::Error>() || error.is::<std::string::FromUtf8Error>() {
        return "invalid_input";
    }
    let message = error.to_string();
    if message.contains("limit exceeded") {
        "input_limit"
    } else if message.starts_with("Symlinked/reparse")
        || message.starts_with("Nonregular")
        || message.contains("escapes project root")
    {
        "unsafe_entry"
    } else if message.starts_with("Invalid JSON") || message.starts_with("Invalid ") {
        "invalid_input"
    } else {
        "unsupported"
    }
}

pub fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pbi_import/synthetic_sales")
}

#[derive(Clone, Copy, Debug)]
pub struct InputLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_entries: usize,
    pub max_depth: usize,
}

impl Default for InputLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 16 * 1024 * 1024,
            max_total_bytes: 64 * 1024 * 1024,
            max_entries: 10_000,
            max_depth: 32,
        }
    }
}

fn artifact_metadata(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    if metadata.file_type().is_symlink() || reparse {
        return Err(
            "Symlinked/reparse artifacts are outside this experimental import scope".into(),
        );
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err("Nonregular artifacts are outside this experimental import scope".into());
    }
    Ok(metadata)
}

pub(crate) fn ensure_contained(path: &Path, root: &Path, allow_root: bool) -> Result<PathBuf> {
    artifact_metadata(root)?;
    if let Ok(rel) = path.strip_prefix(root) {
        let mut current = root.to_path_buf();
        for component in rel.components() {
            current.push(component.as_os_str());
            artifact_metadata(&current)?;
        }
    } else {
        artifact_metadata(path)?;
    }
    let resolved = path.canonicalize()?;
    if allow_root {
        if !resolved.starts_with(root) {
            return Err("PBIP artifact path escapes project root".into());
        }
    } else if resolved == root || !resolved.starts_with(root) {
        return Err("PBIP artifact path escapes project root".into());
    }
    Ok(resolved)
}

pub(crate) fn is_contained_dir(path: &Path, root: &Path, allow_root: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
        Ok(_) => {
            let safe = ensure_contained(path, root, allow_root)?;
            Ok(artifact_metadata(&safe)?.is_dir())
        }
    }
}

pub(crate) fn is_contained_file(path: &Path, root: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
        Ok(_) => {
            let safe = ensure_contained(path, root, false)?;
            Ok(artifact_metadata(&safe)?.is_file())
        }
    }
}

fn universal_newlines(decoded: &str) -> String {
    let decoded = decoded.strip_prefix('\u{feff}').unwrap_or(decoded);
    decoded.replace("\r\n", "\n").replace('\r', "\n")
}

pub(crate) fn text(path: &Path, root: &Path, limits: &InputLimits) -> Result<String> {
    Ok(universal_newlines(&String::from_utf8(bytes(
        path, root, limits,
    )?)?))
}

fn bytes(path: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<u8>> {
    let safe = ensure_contained(path, root, false)?;
    let metadata = artifact_metadata(&safe)?;
    if !metadata.is_file() || metadata.len() > limits.max_file_bytes {
        return Err(format!("File byte limit exceeded: {}", path.display()).into());
    }
    let mut bytes = Vec::new();
    fs::File::open(&safe)?
        .take(limits.max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limits.max_file_bytes {
        return Err(format!("File byte limit exceeded: {}", path.display()).into());
    }
    Ok(bytes)
}

fn long_number(value: &Value) -> bool {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Number(number) if number.to_string().len() > MAX_JSON_NUMBER_CHARS => {
                return true;
            }
            Value::Array(items) => pending.extend(items),
            Value::Object(map) => pending.extend(map.values()),
            _ => {}
        }
    }
    false
}

fn surrogate_escape(text: &str) -> bool {
    text.as_bytes().windows(4).any(|w| {
        w[0] == b'\\'
            && w[1] == b'u'
            && w[2].eq_ignore_ascii_case(&b'd')
            && matches!(w[3].to_ascii_lowercase(), b'8'..=b'9' | b'a'..=b'f')
    })
}

fn parse_json(text: &str) -> Result<Option<Value>> {
    let stripped = text.trim_matches(is_py_space);
    if stripped.is_empty() {
        return Ok(Some(json!({})));
    }
    match serde_json::from_str::<Value>(stripped) {
        Ok(value) if long_number(&value) => {
            Err("JSON numbers beyond Python parsing limits are outside the Rust import".into())
        }
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error.to_string().contains("recursion limit")
                || stripped.contains("NaN")
                || stripped.contains("Infinity")
                || surrogate_escape(stripped) =>
        {
            Err("JSON accepted only by Python is outside the Rust import".into())
        }
        Err(_) => Ok(None),
    }
}

pub(crate) fn read_json(path: &Path, root: &Path, limits: &InputLimits) -> Result<Value> {
    parse_json(&text(path, root, limits)?)?
        .ok_or_else(|| format!("Invalid JSON in {}", path.display()).into())
}

pub(crate) fn entries(path: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<PathBuf>> {
    if !is_contained_dir(path, root, true)? {
        return Ok(Vec::new());
    }
    let safe_dir = ensure_contained(path, root, true)?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(&safe_dir)? {
        if paths.len() >= limits.max_entries {
            return Err("Directory entry limit exceeded".into());
        }
        let path = entry?.path();
        let safe = ensure_contained(&path, root, false)?;
        paths.push(safe);
    }
    paths.sort_by_cached_key(|p| {
        if cfg!(windows) {
            dataviz_pycompat::py_lower(&p.to_string_lossy())
        } else {
            p.to_string_lossy().into_owned()
        }
    });
    Ok(paths)
}

fn files(
    path: &Path,
    root: &Path,
    out: &mut Vec<PathBuf>,
    limits: &InputLimits,
    depth: usize,
    count: &mut usize,
    bytes: &mut u64,
) -> Result<()> {
    let safe_dir = ensure_contained(path, root, true)?;
    let mut children = Vec::new();
    for entry in fs::read_dir(&safe_dir)? {
        if *count >= limits.max_entries {
            return Err("Project entry limit exceeded".into());
        }
        *count += 1;
        let p = entry?.path();
        let safe = ensure_contained(&p, root, false)?;
        let metadata = artifact_metadata(&safe)?;
        if metadata.is_dir() {
            if depth >= limits.max_depth {
                return Err("Directory depth limit exceeded".into());
            }
            children.push(safe);
        } else {
            if metadata.len() > limits.max_file_bytes {
                return Err(format!("File byte limit exceeded: {}", safe.display()).into());
            }
            *bytes = bytes
                .checked_add(metadata.len())
                .ok_or("Project byte limit exceeded")?;
            if *bytes > limits.max_total_bytes {
                return Err("Project byte limit exceeded".into());
            }
            out.push(safe);
        }
    }
    for child in children {
        files(&child, root, out, limits, depth + 1, count, bytes)?;
    }
    Ok(())
}

fn sorted_files(dir: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    files(dir, root, &mut paths, limits, 0, &mut 0, &mut 0)?;
    paths.sort_by_cached_key(|p| {
        p.strip_prefix(dir)
            .unwrap_or(p)
            .components()
            .map(|c| {
                let part = c.as_os_str().to_string_lossy();
                if cfg!(windows) {
                    dataviz_pycompat::py_lower(&part)
                } else {
                    part.into_owned()
                }
            })
            .collect::<Vec<_>>()
    });
    Ok(paths)
}

fn relative_posix(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn folder_hash(root: &Path, limits: &InputLimits) -> Result<String> {
    let paths = sorted_files(root, root, limits)?;
    let mut hash = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 8192];
    for path in paths {
        let included = path.file_name().is_some_and(|n| n != ".platform");
        if included {
            hash.update(relative_posix(root, &path)?);
            hash.update([0]);
        }
        let safe = ensure_contained(&path, root, false)?;
        let available = limits.max_file_bytes.min(limits.max_total_bytes - total);
        let mut reader = fs::File::open(&safe)?.take(available.saturating_add(1));
        let mut size = 0_u64;
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if size > limits.max_file_bytes {
                return Err(format!("File byte limit exceeded: {}", path.display()).into());
            }
            if size > limits.max_total_bytes - total {
                return Err("Project byte limit exceeded".into());
            }
            if included {
                hash.update(&buffer[..read]);
            }
        }
        total += size;
        if included {
            hash.update([0]);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Artifact name is not UTF-8".into())
}

fn py_suffix(name: &str) -> &str {
    let stem = name.trim_start_matches('.');
    stem.rfind('.').map_or("", |index| &stem[index..])
}

pub(crate) fn node(
    kind: &str,
    tag: &str,
    label: &str,
    path: &[&str],
    attrs: Value,
    raw: Value,
    children: Vec<Value>,
) -> Result<Value> {
    if path.is_empty() || path.iter().any(|segment| segment.is_empty()) {
        return Err("Empty source identity segments are rejected by the SourceAST contract".into());
    }
    let key = std::iter::once("power_bi")
        .chain(path.iter().copied())
        .collect::<Vec<_>>()
        .join("\u{1f}");
    let id = format!("{:x}", Sha256::digest(key.as_bytes()));
    Ok(
        json!({"node_id": format!("sn_{}", &id[..16]), "kind":kind, "origin_kind":"power_bi",
        "origin_tag":tag, "name":label, "attributes":attrs, "raw_payload":raw, "children":children}),
    )
}

fn data_type(token: &str) -> &str {
    match token.trim_matches(is_py_space).to_lowercase().as_str() {
        "double" | "decimal" => "decimal",
        "int64" | "int32" => "integer",
        "datetime" => "datetime",
        "string" => "string",
        "boolean" => "boolean",
        "date" => "date",
        "time" => "time",
        "binary" => "binary",
        "variant" => "variant",
        _ => "unknown",
    }
}

fn flag(block: &Block, key: &str) -> bool {
    block.get(key).is_some_and(|v| v.to_lowercase() == "true") || block.child(key).is_some()
}

fn column(table: &str, b: &Block, index: &str) -> Result<Value> {
    let tmdl_type = b.prop("dataType");
    let mut attrs = json!({"data_type_hint":data_type(tmdl_type), "tmdl_data_type":tmdl_type,
        "summarize_by":b.prop("summarizeBy"), "source_column":b.get("sourceColumn").unwrap_or(&b.name)});
    if flag(b, "isHidden") {
        attrs["is_hidden"] = json!(true);
    }
    if flag(b, "isKey") {
        attrs["is_key"] = json!(true);
    }
    let calculated = matches!(
        b.keyword.as_str(),
        "calculatedColumn" | "calculatedTableColumn"
    ) || !b.expression.is_empty();
    let (kind, tag) = if calculated {
        ("calculation", "calculated_column")
    } else {
        ("field", "column")
    };
    let variations: Vec<Value> = b
        .children
        .iter()
        .filter(|c| c.keyword == "variation")
        .map(|variation| {
            let relationship: Vec<&str> = variation
                .children
                .iter()
                .filter(|c| c.keyword == "relationship:")
                .map(|c| c.name.as_str())
                .collect();
            json!({
                "name": variation.name,
                "relationship": match relationship.as_slice() {
                    [id] => Some(*id),
                    _ => None,
                },
                "default_hierarchy": variation.get("defaultHierarchy"),
            })
        })
        .collect();
    if !variations.is_empty() {
        attrs["variations"] = Value::Array(variations);
    }
    if calculated && !b.expression.is_empty() {
        attrs["expression"] = json!(b.expression);
    }
    node(
        kind,
        tag,
        &b.name,
        &["table", table, tag, &b.name, index],
        attrs,
        b.payload(),
        vec![],
    )
}

fn property_text(value: &str) -> String {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .map(|value| (value.replace("\"\"", ""), value))
        .filter(|(rest, _)| !rest.contains('"'))
        .map_or_else(
            || value.to_owned(),
            |(_, value)| value.replace("\"\"", "\""),
        )
}

fn measure(table: &str, b: &Block, index: &str) -> Result<Value> {
    let mut attrs = json!({"expression":b.expression,"format_string":property_text(b.prop("formatString")),
        "display_folder":b.prop("displayFolder")});
    if flag(b, "isHidden") {
        attrs["is_hidden"] = json!(true);
    }
    if let Some(description) = b.get("description") {
        attrs["description"] = json!(description);
    }
    if b.children.iter().any(|c| {
        c.keyword == "annotation"
            && c.name == PARAMETER_MEASURE_ANNOTATION
            && c.inline.trim_matches(is_py_space).to_lowercase() == "true"
    }) {
        attrs["neutral_parameter_measure"] = json!(true);
    }
    node(
        "calculation",
        "measure",
        &b.name,
        &["table", table, "measure", &b.name, index],
        attrs,
        b.payload(),
        vec![],
    )
}

fn annotation(owner: &[&str], b: &Block, suffix: &str) -> Result<Value> {
    let path: Vec<&str> = owner
        .iter()
        .copied()
        .chain(["annotation", b.name.as_str(), suffix])
        .collect();
    node(
        "unknown",
        "annotation",
        &b.name,
        &path,
        json!({"value":b.inline}),
        b.payload(),
        vec![],
    )
}

fn table_node(
    path: &Path,
    root: &Path,
    sources: &mut Vec<Value>,
    provenance: &Value,
    limits: &InputLimits,
) -> Result<Value> {
    let blocks = tmdl::parse(&text(path, root, limits)?)?;
    let [b] = blocks.as_slice() else {
        return Err("Table TMDL must contain exactly one top-level block".into());
    };
    if b.keyword != "table" {
        return Err("TMDL has no table block".into());
    }
    let table = b.name.as_str();
    let mut children = Vec::new();
    for (idx, child) in b.children.iter().enumerate() {
        let index = (idx + 1).to_string();
        let item = match child.keyword.as_str() {
            "column" | "calculatedColumn" | "calculatedTableColumn" => {
                column(table, child, &index)?
            }
            "measure" => measure(table, child, &index)?,
            "partition" => {
                let m = child.child("source").map_or("", |c| c.expression.as_str());
                let mut source = sources::classify(&child.name, table, &child.inline, m)?;
                source["provenance"] = provenance.clone();
                let status = source["status"].clone();
                sources.push(source);
                node(
                    "relationship",
                    "partition",
                    &child.name,
                    &["table", table, "partition", &child.name, &index],
                    json!({"mode":child.prop("mode"),"source_kind":child.inline,"table":table,"source_expression":m,"source_connection_status":status}),
                    child.payload(),
                    vec![],
                )?
            }
            "hierarchy" => {
                let level_blocks: Vec<&Block> = child
                    .children
                    .iter()
                    .filter(|c| c.keyword == "level")
                    .collect();
                let levels: Vec<&str> = level_blocks.iter().map(|c| c.name.as_str()).collect();
                let level_columns: Vec<Option<&str>> = level_blocks
                    .iter()
                    .map(|level| {
                        let mapped: Vec<&str> = level
                            .children
                            .iter()
                            .filter(|c| c.keyword == "column:")
                            .map(|c| c.name.as_str())
                            .collect();
                        match mapped.as_slice() {
                            [column] if !column.is_empty() => Some(*column),
                            _ => None,
                        }
                    })
                    .collect();
                node(
                    "layout_zone",
                    "hierarchy",
                    &child.name,
                    &["table", table, "hierarchy", &child.name, &index],
                    json!({"levels":levels, "level_columns":level_columns}),
                    child.payload(),
                    vec![],
                )?
            }
            "annotation" if child.name == PARAMETER_ANNOTATION => {
                return Err("Neutral parameter annotations are outside the Rust import".into());
            }
            "annotation" => annotation(&["table", table], child, &index)?,
            keyword => node(
                "unknown",
                keyword,
                if child.name.is_empty() {
                    keyword
                } else {
                    &child.name
                },
                &["table", table, keyword, &index],
                json!(child.properties),
                child.payload(),
                vec![],
            )?,
        };
        children.push(item);
    }
    let mut attrs = json!({"source_file":name(path)?});
    if !b.properties.is_empty() {
        attrs["table_properties"] = json!(b.properties);
    }
    node(
        "datasource",
        "table",
        table,
        &["table", table],
        attrs,
        Value::Null,
        children,
    )
}

fn unquoted_part(part: &str) -> String {
    let part = part.trim_matches(is_py_space);
    if part.len() >= 2 && part.starts_with('\'') && part.ends_with('\'') {
        part[1..part.len() - 1].replace("''", "'")
    } else {
        part.to_owned()
    }
}

fn unquoted_positions(text: &str, separator: char) -> impl Iterator<Item = usize> {
    let mut quoted = false;
    let mut opening = true;
    text.char_indices().filter_map(move |(index, c)| {
        if c == '\'' && (quoted || opening) {
            quoted = !quoted;
            opening = !quoted;
            return None;
        }
        if quoted {
            return None;
        }
        opening = c == separator || (opening && is_py_space(c));
        (c == separator).then_some(index)
    })
}

fn split_property_ref(raw: &str) -> (String, String) {
    let text = raw.trim_matches(is_py_space);
    let Some(dot) = unquoted_positions(text, '.').last() else {
        return (String::new(), String::new());
    };
    (unquoted_part(&text[..dot]), unquoted_part(&text[dot + 1..]))
}

fn split_ref(raw: &str) -> (String, String) {
    let text = raw.trim_matches(is_py_space);
    let Some(open) = unquoted_positions(text, '[')
        .next()
        .filter(|_| text.ends_with(']'))
    else {
        return (String::new(), String::new());
    };
    let column = text[open + 1..text.len() - 1].to_owned();
    (unquoted_part(&text[..open]), column)
}

fn role(b: &Block) -> Result<Value> {
    let described = |child: &Block| {
        matches!(
            child.keyword.as_str(),
            "annotation" | "extendedProperty" | "changedProperty"
        )
    };
    let mut permissions = Vec::new();
    let mut restricts_objects = false;
    for child in &b.children {
        match child.keyword.as_str() {
            "tablePermission" => {
                permissions.push(json!({"table":child.name,"filter_expression":child.expression}));
                restricts_objects |= !child.properties.is_empty()
                    || child.children.iter().any(|nested| !described(nested));
            }
            "member" => {}
            _ => restricts_objects |= !described(child),
        }
    }
    let mut attributes = json!({"model_permission":b.prop("modelPermission"),
        "table_permissions":permissions,"requires_manual_review":true});
    if restricts_objects {
        attributes["object_permissions"] = json!(true);
    }
    node(
        "filter",
        "security_role",
        &b.name,
        &["security_role", &b.name],
        attributes,
        b.payload(),
        vec![],
    )
}

fn relationship(b: &Block) -> Result<Value> {
    let from_ref = b.prop("fromColumn");
    let to_ref = b.prop("toColumn");
    let explicit_name = b.get("name").filter(|n| !n.is_empty());
    let (from_table, from_columns, to_table, to_columns, label) =
        if !from_ref.is_empty() && !to_ref.is_empty() {
            let (ft, fc) = split_property_ref(from_ref);
            let (tt, tc) = split_property_ref(to_ref);
            let label = explicit_name
                .map(str::to_owned)
                .or_else(|| (!b.name.is_empty()).then(|| b.name.clone()))
                .unwrap_or_else(|| format!("{ft}_{tt}"));
            let fcols: Vec<String> = Some(fc).filter(|c| !c.is_empty()).into_iter().collect();
            let tcols: Vec<String> = Some(tc).filter(|c| !c.is_empty()).into_iter().collect();
            (ft, fcols, tt, tcols, label)
        } else if let Some((left, right)) = b.signature.split_once(" to ") {
            let (ft, fc) = split_ref(left);
            let (tt, tc) = split_ref(right);
            let label = explicit_name.map_or_else(|| format!("{ft}_{tt}"), str::to_owned);
            (ft, vec![fc], tt, vec![tc], label)
        } else {
            let label = explicit_name.map_or_else(|| "_".to_owned(), str::to_owned);
            (String::new(), vec![], String::new(), vec![], label)
        };
    let cardinality = if b.get("fromCardinality").is_some() || b.get("toCardinality").is_some() {
        format!(
            "{}_to_{}",
            b.get("fromCardinality").unwrap_or("many"),
            b.get("toCardinality").unwrap_or("one")
        )
    } else {
        b.prop("cardinality").to_owned()
    };
    let mut attributes = json!({"from_table":from_table,"from_columns":from_columns,"to_table":to_table,"to_columns":to_columns,
        "cardinality":cardinality,"cross_filter":b.get("crossFilteringBehavior").unwrap_or("single"),
        "is_active":b.get("isActive").unwrap_or("true").to_lowercase() != "false"});
    match b.get("joinOnDateBehavior") {
        None | Some("dateAndTime") => {}
        Some("datePartOnly") => {
            attributes["join_key_mode"] = json!("date_part");
        }
        Some(_) => return Err("Unsupported Power BI relationship joinOnDateBehavior".into()),
    }
    node(
        "relationship",
        "relationship",
        &label,
        &["relationship", &label],
        attributes,
        b.payload(),
        vec![],
    )
}

fn expression(b: &Block, owner: &[&str; 2]) -> Result<Value> {
    node(
        "parameter",
        "expression",
        &b.name,
        &[owner[0], owner[1], "expression", &b.name],
        json!({"expression":b.expression,"kind":b.prop("kind")}),
        b.payload(),
        vec![],
    )
}

fn shared_expressions(file: &Path, sm_name: &str, root: &Path, limits: &InputLimits) -> Vec<Value> {
    let Ok(source) = text(file, root, limits) else {
        return Vec::new();
    };
    tmdl::parse(&source)
        .unwrap_or_default()
        .iter()
        .filter(|block| block.keyword == "expression")
        .filter_map(|block| expression(block, &["semantic_model", sm_name]).ok())
        .collect()
}

fn culture_metadata(b: &Block) -> bool {
    matches!(b.keyword.as_str(), "culture:" | "culture")
        && b.children.is_empty()
        && b.properties.is_empty()
        && b.expression.is_empty()
        && !b.raw.contains('=')
        && !b.raw.contains('\n')
        && b.raw
            .trim_start()
            .strip_prefix("culture")
            .is_some_and(|tail| tail.trim_start().starts_with(':'))
}

fn model_children(definition: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<Value>> {
    let path = definition.join("model.tmdl");
    if !is_contained_file(&path, root)? {
        return Ok(vec![]);
    }
    let include_relationships = !is_contained_file(&definition.join("relationships.tmdl"), root)?;
    let blocks = tmdl::parse(&text(&path, root, limits)?)?;
    let mut model = None;
    for block in &blocks {
        match block.keyword.as_str() {
            "model" if model.is_none() => model = Some(block),
            "ref" | "annotation" | "queryGroup" => {}
            _ => return Err(format!("Unsupported model.tmdl block: {}", block.keyword).into()),
        }
    }
    let Some(model) = model else {
        return Ok(vec![]);
    };
    let mut nodes = Vec::new();
    for b in &model.children {
        match b.keyword.as_str() {
            "relationship" if include_relationships => nodes.push(relationship(b)?),
            "relationship" | "dataAccessOptions" | "queryGroup" => {}
            "expression" => nodes.push(expression(b, &["model", &model.name])?),
            "annotation" => nodes.push(annotation(&["model", &model.name], b, "1")?),
            "role" => nodes.push(role(b)?),
            _ if culture_metadata(b) => {}
            _ => return Err(format!("Unsupported model block: {}", b.keyword).into()),
        }
    }
    Ok(nodes)
}

fn relationships_file(definition: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<Value>> {
    let path = definition.join("relationships.tmdl");
    if !is_contained_file(&path, root)? {
        return Ok(vec![]);
    }
    tmdl::parse(&text(&path, root, limits)?)?
        .iter()
        .map(|b| {
            if b.keyword == "relationship" {
                relationship(b)
            } else {
                Err(format!("Unsupported relationships.tmdl block: {}", b.keyword).into())
            }
        })
        .collect()
}

fn unknown_file(path: &[&str], file: &Path, root: &Path, limits: &InputLimits) -> Result<Value> {
    let label = name(file)?;
    let payload = match String::from_utf8(bytes(file, root, limits)?) {
        Ok(decoded) => {
            let content = universal_newlines(&decoded);
            match parse_json(&content)? {
                Some(value @ Value::Object(_)) => value,
                Some(value) => json!({"value": value}),
                None => json!({"text": content}),
            }
        }
        Err(invalid) => {
            json!({"text": universal_newlines(&String::from_utf8_lossy(invalid.as_bytes()))})
        }
    };
    node(
        "unknown",
        "file",
        label,
        path,
        json!({"source_file":label}),
        payload,
        vec![],
    )
}

fn table_file(name: &str) -> bool {
    if cfg!(windows) {
        name.to_ascii_lowercase().ends_with(".tmdl")
    } else {
        name.ends_with(".tmdl")
    }
}

fn semantic_model(
    sm: &Path,
    root: &Path,
    sources: &mut Vec<Value>,
    provenance: &Value,
    limits: &InputLimits,
) -> Result<Value> {
    let sm = ensure_contained(sm, root, false)?;
    let sm_name = name(&sm)?;
    let definition = sm.join("definition");
    if !is_contained_dir(&definition, root, false)? {
        return Err(
            "Semantic models without a definition folder are outside the Rust import".into(),
        );
    }
    for item in ["database.json", "model.bim"] {
        let candidate = definition.join(item);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {
                ensure_contained(&candidate, root, false)?;
                return Err("TOM models are outside the Rust import".into());
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let mut children = model_children(&definition, root, limits)?;
    children.extend(relationships_file(&definition, root, limits)?);
    let mut mapped: HashSet<String> = [
        "model.tmdl",
        "relationships.tmdl",
        "database.json",
        "model.bim",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for path in entries(&definition.join("tables"), root, limits)? {
        let file = name(&path)?;
        if table_file(file) {
            mapped.insert(format!("tables/{file}"));
            children.push(table_node(&path, root, sources, provenance, limits)?);
        }
    }
    let role_files = definition.join("roles");
    if is_contained_dir(&role_files, root, false)? {
        for path in entries(&role_files, root, limits)? {
            let file = name(&path)?;
            if table_file(file) {
                mapped.insert(format!("roles/{file}"));
                for block in tmdl::parse(&text(&path, root, limits)?)? {
                    if block.keyword != "role" {
                        return Err(format!("Unsupported role block: {}", block.keyword).into());
                    }
                    children.push(role(&block)?);
                }
            }
        }
    }
    let lowered: HashSet<String> = mapped
        .iter()
        .map(|path| dataviz_pycompat::py_lower(path))
        .collect();
    let mut counter = 0;
    for file in sorted_files(&definition, root, limits)? {
        let relative = relative_posix(&definition, &file)?;
        if mapped.contains(&relative) {
            continue;
        }
        if cfg!(windows) && lowered.contains(&dataviz_pycompat::py_lower(&relative)) {
            return Err("Case-colliding semantic model files are outside the Rust import".into());
        }
        counter += 1;
        let count = counter.to_string();
        let mut other = unknown_file(
            &["semantic_model", sm_name, name(&file)?, &count],
            &file,
            root,
            limits,
        )?;
        if relative == "expressions.tmdl" {
            other["children"] = Value::Array(shared_expressions(&file, sm_name, root, limits));
        }
        children.push(other);
    }
    node(
        "datasource",
        "semantic_model",
        sm_name,
        &["semantic_model", sm_name],
        json!({"format":"tmdl"}),
        Value::Null,
        children,
    )
}

fn single_part(dirs: &[PathBuf], suffix: &str) -> Result<Option<PathBuf>> {
    let mut found = None;
    for dir in dirs {
        if name(dir)?.to_lowercase().ends_with(suffix) {
            if found.is_some() {
                return Err("Multiple PBIP parts of one kind are outside the Rust import".into());
            }
            found = Some(dir.clone());
        }
    }
    Ok(found)
}

fn children_of(node: &Value) -> &[Value] {
    node["children"].as_array().map_or(&[], Vec::as_slice)
}

pub(crate) struct FieldTokens<'a> {
    tokens: HashMap<String, Vec<(&'a str, &'a str)>>,
}

impl<'a> FieldTokens<'a> {
    fn new(identities: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut tokens: HashMap<String, Vec<(&str, &str)>> = HashMap::new();
        for (entity, name) in identities {
            tokens
                .entry(name.to_owned())
                .or_default()
                .push((entity, name));
            tokens
                .entry(format!("{entity}.{name}"))
                .or_default()
                .push((entity, name));
        }
        Self { tokens }
    }

    fn binding(&self, entity: &str, name: &str, shadows: &HashSet<String>) -> Result<String> {
        self.resolve(entity, name, shadows, false)
    }

    fn resolve(
        &self,
        entity: &str,
        name: &str,
        shadows: &HashSet<String>,
        qualify_shadowed: bool,
    ) -> Result<String> {
        let qualified = format!("{entity}.{name}");
        let intended = [(entity, name)];
        if (shadows.contains(name) && !qualify_shadowed)
            || shadows.contains(&qualified)
            || self.tokens.get(&qualified).map(Vec::as_slice) != Some(&intended)
        {
            return Err("Unsupported PBIR projection: ambiguous or implicit measure column (ambiguous or shadowed field token)".into());
        }
        Ok(
            if !shadows.contains(name)
                && self.tokens.get(name).map(Vec::as_slice) == Some(&intended)
            {
                name.to_owned()
            } else {
                qualified
            },
        )
    }
}

type LevelColumns<'a> = HashMap<(String, String, String), Option<&'a str>>;

fn auto_date_levels(
    nodes: &[&Value],
    levels: &LevelColumns<'_>,
) -> HashMap<Vec<String>, Option<(String, String)>> {
    fn text<'a>(n: &'a Value, key: &str) -> &'a str {
        n[key].as_str().unwrap_or("")
    }
    fn only<'a>(items: Option<&Vec<&'a Value>>) -> Option<&'a Value> {
        items.filter(|items| items.len() == 1).map(|items| items[0])
    }
    fn kids<'a>(table: &'a Value, tags: &[&str], name: Option<&str>) -> Vec<&'a Value> {
        children_of(table)
            .iter()
            .filter(|child| {
                tags.contains(&text(child, "origin_tag"))
                    && name.is_none_or(|name| text(child, "name") == name)
            })
            .collect()
    }
    fn normalized(raw: &str) -> String {
        raw.split(is_py_space)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
    let mut tables: HashMap<&str, Vec<&Value>> = HashMap::new();
    let mut relationships: HashMap<&str, Vec<&Value>> = HashMap::new();
    for &node in nodes {
        match text(node, "origin_tag") {
            "table" => tables.entry(text(node, "name")).or_default().push(node),
            "relationship" => relationships
                .entry(text(node, "name"))
                .or_default()
                .push(node),
            _ => {}
        }
    }
    let local_date_table = |fact: &str, column: &str, local: &str, date: &str, target: &str| {
        let Some(table) = only(tables.get(local)) else {
            return false;
        };
        let marks = kids(table, &["annotation"], Some("__PBI_LocalDateTable"));
        let partitions = kids(table, &["partition"], None);
        let dates = kids(table, &["column"], Some(date));
        let quoted = format!("'{}'", fact.replace('\'', "''"));
        let calendar = format!(
            "Calendar(Date(Year(MIN({quoted}[{column}])), 1, 1), Date(Year(MAX({quoted}[{column}])), 12, 31))"
        );
        marks.len() == 1
            && text(&marks[0]["attributes"], "value")
                .trim_matches(is_py_space)
                .to_lowercase()
                == "true"
            && partitions.len() == 1
            && text(&partitions[0]["attributes"], "source_kind").to_lowercase() == "calculated"
            && normalized(text(&partitions[0]["attributes"], "source_expression")) == calendar
            && dates.len() == 1
            && text(&dates[0]["attributes"], "data_type_hint") == "datetime"
            && kids(table, &["column", "calculated_column"], Some(target)).len() == 1
    };
    let resolve = |fact: &str, column: &Value, variation: &Value, hierarchy: &str, level: &str| {
        let relationship =
            only(relationships.get(variation["relationship"].as_str().unwrap_or("")))?;
        let (local, default_hierarchy) =
            split_property_ref(variation["default_hierarchy"].as_str()?);
        let attributes = &relationship["attributes"];
        let properties = &relationship["raw_payload"]["properties"];
        let single = |key: &str| {
            attributes[key]
                .as_array()
                .filter(|items| items.len() == 1)
                .and_then(|items| items[0].as_str())
        };
        let date = single("to_columns")?;
        let valid = default_hierarchy == hierarchy
            && text(attributes, "from_table") == fact
            && single("from_columns") == Some(text(column, "name"))
            && text(attributes, "to_table") == local
            && attributes["is_active"].as_bool() == Some(true)
            && ["single", "oneDirection"].contains(&text(attributes, "cross_filter"))
            && ["", "many_to_one"].contains(&text(attributes, "cardinality"))
            && properties.is_object()
            && properties["joinOnDateBehavior"].as_str() == Some("datePartOnly")
            && ["datetime", "date"].contains(&text(&column["attributes"], "data_type_hint"));
        let target = levels
            .get(&(local.clone(), hierarchy.to_owned(), level.to_owned()))
            .copied()
            .flatten()?;
        (valid && local_date_table(fact, text(column, "name"), local.as_str(), date, target))
            .then(|| (local.clone(), target.to_owned()))
    };
    let mut resolved: HashMap<Vec<String>, Option<(String, String)>> = HashMap::new();
    for table in nodes
        .iter()
        .filter(|node| text(node, "origin_tag") == "table")
    {
        for column in kids(table, &["column", "calculated_column"], None) {
            let Some(variations) = column["attributes"]["variations"].as_array() else {
                continue;
            };
            for variation in variations {
                let (Some(name), Some(default)) = (
                    variation["name"].as_str(),
                    variation["default_hierarchy"].as_str(),
                ) else {
                    continue;
                };
                let count = variations
                    .iter()
                    .filter(|item| item["name"].as_str() == Some(name))
                    .count();
                let (local, hierarchy) = split_property_ref(default);
                for ((owner, candidate, level), target) in levels {
                    if *owner != local || *candidate != hierarchy || target.is_none() {
                        continue;
                    }
                    let key = vec![
                        text(table, "name").to_owned(),
                        text(column, "name").to_owned(),
                        name.to_owned(),
                        hierarchy.clone(),
                        level.clone(),
                    ];
                    let unique = count == 1 && !resolved.contains_key(&key);
                    let value = if unique {
                        resolve(
                            text(table, "name"),
                            column,
                            variation,
                            hierarchy.as_str(),
                            level.as_str(),
                        )
                    } else {
                        None
                    };
                    resolved.insert(key, value);
                }
            }
        }
    }
    resolved
}

fn validate_tree(root: &Value) -> Result<()> {
    let mut nodes = Vec::new();
    let mut pending = vec![root];
    let mut ids = HashSet::new();
    while let Some(node) = pending.pop() {
        if !ids.insert(node["node_id"].as_str().unwrap_or("")) {
            return Err("Duplicate node_id rejected by the SourceAST contract".into());
        }
        nodes.push(node);
        pending.extend(children_of(node));
    }
    fn text<'a>(n: &'a Value, key: &str) -> &'a str {
        n[key].as_str().unwrap_or("")
    }
    let mut owners: HashMap<&str, &str> = HashMap::new();
    let mut columns: HashMap<&str, Vec<&Value>> = HashMap::new();
    let mut measures: HashMap<&str, Vec<&Value>> = HashMap::new();
    let mut parameters: HashSet<&str> = HashSet::new();
    let mut hierarchy_columns: LevelColumns<'_> = HashMap::new();
    for node in &nodes {
        if text(node, "origin_tag") == "table" {
            for hierarchy in children_of(node)
                .iter()
                .filter(|c| text(c, "origin_tag") == "hierarchy")
            {
                let (Some(levels), Some(level_columns)) = (
                    hierarchy["attributes"]["levels"].as_array(),
                    hierarchy["attributes"]["level_columns"].as_array(),
                ) else {
                    continue;
                };
                if levels.len() != level_columns.len() {
                    continue;
                }
                for (level, column) in levels.iter().zip(level_columns) {
                    let Some(level) = level.as_str() else {
                        continue;
                    };
                    let key = (
                        text(node, "name").to_owned(),
                        text(hierarchy, "name").to_owned(),
                        level.to_owned(),
                    );
                    let column = column.as_str().filter(|column| {
                        !column.is_empty() && !hierarchy_columns.contains_key(&key)
                    });
                    hierarchy_columns.insert(key, column);
                }
            }
        }
    }
    let auto_dates = auto_date_levels(&nodes, &hierarchy_columns);
    for node in &nodes {
        let label = text(node, "name");
        match text(node, "origin_tag") {
            "table" => owners.extend(
                children_of(node)
                    .iter()
                    .map(|c| (text(c, "node_id"), label)),
            ),
            "column" | "calculated_column" => columns.entry(label).or_default().push(node),
            "measure" => measures.entry(label).or_default().push(node),
            "expression" => {
                parameters.insert(label);
            }
            _ => {}
        }
    }
    let tokens = FieldTokens::new(columns.iter().flat_map(|(name, matches)| {
        matches.iter().map(|node| {
            (
                owners.get(text(node, "node_id")).copied().unwrap_or(""),
                *name,
            )
        })
    }));
    let shadows: HashSet<String> = measures
        .keys()
        .copied()
        .chain(parameters.iter().copied())
        .chain(
            columns
                .iter()
                .filter(|(_, matches)| {
                    matches.iter().any(|node| {
                        !["", "none", "donotsummarize"].contains(
                            &text(&node["attributes"], "summarize_by")
                                .to_lowercase()
                                .as_str(),
                        )
                    })
                })
                .map(|(name, _)| *name),
        )
        .map(str::to_owned)
        .collect();
    for node in nodes.iter().filter(|n| n["kind"] == "visual") {
        let Some(Value::Object(state)) = node["raw_payload"]
            .get("visual")
            .and_then(|v| v.get("query"))
            .and_then(|q| q.get("queryState"))
        else {
            continue;
        };
        for bucket in state.values() {
            for projection in bucket["projections"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
            {
                let Some((kind, expression)) = projection["field"]
                    .as_object()
                    .and_then(|f| f.iter().next())
                else {
                    return Err("Unsupported PBIR projection field".into());
                };
                let (entity, name, operation) = if kind == "Aggregation" {
                    let (entity, name, operation) = presentation::aggregation(expression)?;
                    (entity, name, Some(operation))
                } else if kind == "HierarchyLevel" {
                    let key = presentation::hierarchy_level(expression)?;
                    let target = if key.len() == 5 {
                        auto_dates.get(&key).cloned().flatten()
                    } else {
                        hierarchy_columns
                            .get(&(key[0].clone(), key[1].clone(), key[2].clone()))
                            .copied()
                            .flatten()
                            .map(|column| (key[0].clone(), column.to_owned()))
                    };
                    let (entity, column) =
                        target.unwrap_or_else(|| (key[0].clone(), String::new()));
                    (entity, column, None)
                } else {
                    (
                        expression["Expression"]["SourceRef"]["Entity"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned(),
                        expression["Property"].as_str().unwrap_or("").to_owned(),
                        None,
                    )
                };
                let (entity, name) = (entity.as_str(), name.as_str());
                let owner_of =
                    |matches: &[&Value]| owners.get(text(matches[0], "node_id")).copied();
                let declared = |column: &str| {
                    let mut owned = columns
                        .get(column)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|node| owners.get(text(node, "node_id")).copied() == Some(entity));
                    let target = owned.next()?;
                    (owned.next().is_none()
                        && !measures.contains_key(column)
                        && !parameters.contains(column)
                        && tokens.binding(entity, column, &shadows).is_ok())
                    .then_some(target)
                };
                if kind == "GroupRef" {
                    let (_, _, dependencies) = presentation::group_ref(expression)?;
                    let target = declared(name).filter(|target| {
                        text(target, "origin_tag") == "calculated_column"
                            && ["", "none", "donotsummarize"].contains(
                                &target["attributes"]["summarize_by"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_lowercase()
                                    .as_str(),
                            )
                    });
                    if target.is_none()
                        || dependencies
                            .iter()
                            .any(|dependency| declared(dependency).is_none())
                    {
                        return Err("Unsupported PBIR projection: GroupRef target or grouped column is not a declared grouping identity".into());
                    }
                } else if kind == "Column" {
                    let matches: Vec<_> = columns
                        .get(name)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|node| owners.get(text(node, "node_id")).copied() == Some(entity))
                        .collect();
                    let summarize = matches.first().map_or(String::new(), |m| {
                        m["attributes"]["summarize_by"]
                            .as_str()
                            .unwrap_or("")
                            .to_lowercase()
                    });
                    if matches.len() != 1
                        || !["", "none", "donotsummarize"].contains(&summarize.as_str())
                    {
                        return Err(
                            "Unsupported PBIR projection: ambiguous or implicit measure column"
                                .into(),
                        );
                    }
                    tokens.binding(entity, name, &shadows)?;
                } else if let Some(operation) = operation {
                    let matches: Vec<_> = columns
                        .get(name)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|node| owners.get(text(node, "node_id")).copied() == Some(entity))
                        .collect();
                    let numeric = matches.first().is_some_and(|column| {
                        ["integer", "decimal"]
                            .contains(&text(&column["attributes"], "data_type_hint"))
                    });
                    if matches.len() != 1
                        || (presentation::NUMERIC_AGGREGATES.contains(&operation) && !numeric)
                    {
                        return Err("Unsupported PBIR projection: aggregation target is not a declared column of a compatible type".into());
                    }
                    tokens.resolve(entity, name, &shadows, true)?;
                } else if kind == "HierarchyLevel" {
                    let owned = columns
                        .get(name)
                        .into_iter()
                        .flatten()
                        .filter(|node| owners.get(text(node, "node_id")).copied() == Some(entity))
                        .count();
                    if owned != 1 {
                        return Err("Unsupported PBIR projection: HierarchyLevel has no declared physical column".into());
                    }
                    tokens.resolve(entity, name, &shadows, true)?;
                } else if kind == "Measure" {
                    let matches = measures.get(name).map_or(&[][..], Vec::as_slice);
                    if matches.len() != 1
                        || owner_of(matches) != Some(entity)
                        || columns.get(name).is_some_and(|matches| {
                            matches.iter().any(|node| {
                                !["", "none", "donotsummarize"].contains(
                                    &text(&node["attributes"], "summarize_by")
                                        .to_lowercase()
                                        .as_str(),
                                )
                            })
                        })
                    {
                        return Err(
                            "Unsupported PBIR projection: missing or ambiguous measure".into()
                        );
                    }
                } else {
                    return Err("Unsupported PBIR projection expression".into());
                }
            }
        }
    }
    Ok(())
}

fn artifact_path(root: &Path, workspace: &Path, label: &str) -> Result<String> {
    let relative = root.strip_prefix(workspace).map_or_else(
        |_| label.to_owned(),
        |p| p.to_string_lossy().replace('\\', "/"),
    );
    let relative = if relative.is_empty() {
        label.to_owned()
    } else {
        relative
    };
    let bytes = relative.as_bytes();
    if relative.trim_matches(is_py_space).is_empty()
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (relative.contains(':') && relative.contains('@'))
    {
        return Err("Artifact path is rejected by the provenance contract".into());
    }
    Ok(relative)
}

fn resolve_contained_part(
    root: &Path,
    base: &Path,
    relative_ref: &str,
    label: &str,
) -> Result<PathBuf> {
    let cleaned = relative_ref.trim_matches(is_py_space);
    if cleaned.is_empty() {
        return Err(format!("Unresolved PBIP {label} reference: empty path").into());
    }
    let normalized_ref = cleaned.replace('\\', "/");
    let bytes = normalized_ref.as_bytes();
    if normalized_ref.starts_with('/')
        || Path::new(&normalized_ref).is_absolute()
        || (bytes.len() >= 2 && bytes[1] == b':')
    {
        return Err(format!("PBIP {label} reference escapes project root: {relative_ref}").into());
    }
    let mut current = ensure_contained(base, root, true)?;
    for segment in normalized_ref.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if current == root {
                return Err(
                    format!("PBIP {label} reference escapes project root: {relative_ref}").into(),
                );
            }
            current.pop();
        } else {
            current.push(segment);
            match fs::symlink_metadata(&current) {
                Ok(_) => {
                    artifact_metadata(&current)?;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
    if current == root || !current.starts_with(root) {
        return Err(format!("PBIP {label} reference escapes project root: {relative_ref}").into());
    }
    if !is_contained_dir(&current, root, false)? {
        return Err(format!("Unresolved PBIP {label} reference: {relative_ref}").into());
    }
    ensure_contained(&current, root, false)
}

fn import_with(source: &Path, workspace: &Path, limits: InputLimits) -> Result<Value> {
    artifact_metadata(source)?;
    let source = source.canonicalize()?;
    let (root, entry) = if source.is_file() {
        if !py_suffix(name(&source)?).eq_ignore_ascii_case(".pbip") {
            return Err("Expected .pbip entry".into());
        }
        let parent = source.parent().ok_or("Entry has no parent")?.to_path_buf();
        artifact_metadata(&parent)?;
        (parent.canonicalize()?, Some(source))
    } else {
        if is_contained_file(&source.join(".pbixproj.json"), &source)?
            || (is_contained_dir(&source.join("Model"), &source, false)?
                && is_contained_dir(&source.join("Report"), &source, false)?)
        {
            return Err("PbixProj projects are outside the Rust PBIP import".into());
        }
        (source, None)
    };
    let artifact_hash = folder_hash(&root, &limits)?;
    let listing = entries(&root, &root, &limits)?;
    let entry = if let Some(entry) = entry {
        ensure_contained(&entry, &root, false)?
    } else {
        let pbip_entries: Vec<PathBuf> = listing
            .iter()
            .filter(|p| {
                p.is_file() && name(p).is_ok_and(|n| py_suffix(n).eq_ignore_ascii_case(".pbip"))
            })
            .cloned()
            .collect();
        if pbip_entries.is_empty() {
            return Err("No .pbip entry".into());
        }
        if pbip_entries.len() > 1 {
            return Err("Ambiguous PBIP project: multiple .pbip entry files found".into());
        }
        pbip_entries[0].clone()
    };
    let entry_data = read_json(&entry, &root, &limits)?;
    let label = name(&root)?;
    let workspace = workspace.canonicalize()?;
    let provenance = json!({"schema_version":"1.0","artifact_path":artifact_path(&root, &workspace, label)?,
        "artifact_hash":artifact_hash,"hash_algorithm":"sha256","origin":"power_bi"});
    let dirs: Vec<PathBuf> = listing.iter().filter(|p| p.is_dir()).cloned().collect();
    let mut report_dir: Option<PathBuf> = None;
    let mut semantic_dir: Option<PathBuf> = None;
    if let Some(entry_obj) = entry_data.as_object()
        && let Some(artifacts_val) = entry_obj.get("artifacts")
    {
        let Some(artifacts) = artifacts_val.as_array() else {
            return Err("Invalid PBIP manifest: artifacts must be a list".into());
        };
        let mut report_refs: Vec<&str> = Vec::new();
        for artifact in artifacts {
            let Some(artifact_obj) = artifact.as_object() else {
                continue;
            };
            if let Some(report_obj) = artifact_obj.get("report").and_then(Value::as_object)
                && let Some(raw_path) = report_obj.get("path")
            {
                let Some(path_str) = raw_path.as_str() else {
                    return Err("Invalid PBIP manifest: report.path must be a string".into());
                };
                report_refs.push(path_str);
            }
        }
        if report_refs.len() > 1 {
            return Err("Ambiguous PBIP manifest: multiple report references declared".into());
        }
        if let Some(raw_path) = report_refs.first() {
            report_dir = Some(resolve_contained_part(&root, &root, raw_path, "report")?);
        }
    }
    if report_dir.is_none() {
        report_dir = single_part(&dirs, ".report")?;
    }
    if let Some(ref rep) = report_dir {
        let pbir_path = rep.join("definition.pbir");
        if is_contained_file(&pbir_path, &root)? {
            let pbir_data = read_json(&pbir_path, &root, &limits)?;
            if let Some(raw_model_path) = pbir_data
                .as_object()
                .and_then(|o| o.get("datasetReference"))
                .and_then(Value::as_object)
                .and_then(|o| o.get("byPath"))
                .and_then(Value::as_object)
                .and_then(|o| o.get("path"))
            {
                let Some(path_str) = raw_model_path.as_str() else {
                    return Err(
                        "Invalid definition.pbir: datasetReference.byPath.path must be a string"
                            .into(),
                    );
                };
                semantic_dir = Some(resolve_contained_part(
                    &root,
                    rep,
                    path_str,
                    "semantic model",
                )?);
            }
        }
    }
    if semantic_dir.is_none() {
        semantic_dir = single_part(&dirs, ".semanticmodel")?;
    }
    let mut data_sources = Vec::new();
    let mut children = Vec::new();
    if let Some(sm) = semantic_dir {
        children.push(semantic_model(
            &sm,
            &root,
            &mut data_sources,
            &provenance,
            &limits,
        )?);
    }
    if let Some(report) = report_dir {
        children.push(presentation::report(&report, &root, &limits)?);
    }
    let mut root_files: Vec<(&str, &PathBuf)> = Vec::new();
    for path in listing.iter().filter(|p| p.is_file()) {
        root_files.push((name(path)?, path));
    }
    root_files.sort_by_key(|(file, _)| *file);
    let mut counter = 0;
    for (file, path) in root_files {
        let suffix = py_suffix(file);
        if file == ".platform" || suffix.to_lowercase() == ".pbip" {
            continue;
        }
        if file.starts_with('.') && file[1..].contains('.') {
            return Err("Hidden dotted root files are outside the Rust import".into());
        }
        counter += 1;
        let count = counter.to_string();
        children.push(unknown_file(
            &["pbip", "root", file, &count],
            path,
            &root,
            &limits,
        )?);
    }
    let document = node(
        "document",
        "pbip",
        label,
        &["pbip", label],
        json!({"format":"pbip"}),
        Value::Null,
        children,
    )?;
    validate_tree(&document)?;
    let mut metadata = Map::new();
    metadata.insert("source_name".into(), json!(label));
    metadata.insert("data_sources".into(), Value::Array(data_sources));
    Ok(
        json!({"schema_version":"2.0.0","origin_kind":"power_bi","root":document,"provenance":provenance,"metadata":metadata}),
    )
}

pub fn import_source_ast(source: &Path, workspace: &Path) -> Result<Value> {
    import_with(source, workspace, InputLimits::default())
}

pub fn import_source_ast_with_limits(
    source: &Path,
    workspace: &Path,
    limits: InputLimits,
) -> Result<Value> {
    import_with(source, workspace, limits)
}

pub fn import_project(source: &Path, workspace: &Path) -> Result<Value> {
    import_source_ast(source, workspace)
}

pub fn import_project_with_limits(
    source: &Path,
    workspace: &Path,
    limits: InputLimits,
) -> Result<Value> {
    import_source_ast_with_limits(source, workspace, limits)
}

pub fn normalize_for_parity(doc: &mut Value) {
    fn visit(node: &mut Value) {
        if let Some(children) = node["children"].as_array_mut() {
            for (kind, key) in [("page", "name"), ("visual", "node_id")] {
                let indices: Vec<_> = children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c["kind"] == kind)
                    .map(|(i, _)| i)
                    .collect();
                let mut ordered: Vec<_> = indices.iter().map(|i| children[*i].clone()).collect();
                ordered.sort_by(|a, b| a[key].as_str().cmp(&b[key].as_str()));
                for (index, value) in indices.into_iter().zip(ordered) {
                    children[index] = value;
                }
            }
            for child in children {
                visit(child);
            }
        }
    }
    visit(&mut doc["root"]);
    if let Some(sources) = doc["metadata"]["data_sources"].as_array_mut() {
        sources.sort_by(|a, b| a["datasource"].as_str().cmp(&b["datasource"].as_str()));
    }
    doc.sort_all_objects();
}
