mod hierarchy;
mod tmdl;

pub use hierarchy::hierarchy_level;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tmdl::{Block, is_py_space};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_JSON_NUMBER_CHARS: usize = 4000;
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

pub(crate) fn name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Artifact name is not UTF-8".into())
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

fn calculation_group(table: &Block, group: &Block) -> Value {
    let columns: Vec<_> = table
        .children
        .iter()
        .filter(|column| column.keyword == "column")
        .map(|column| (&column.name, column.get("sourceColumn").map(property_text)))
        .collect();
    let mut items = Vec::new();
    let mut selections = Vec::new();
    for child in &group.children {
        match child.keyword.as_str() {
            "calculationItem" if !child.name.is_empty() && !child.expression.is_empty() => {
                items.push((&child.name, &child.expression));
            }
            "noSelectionExpression" | "multipleOrEmptySelectionExpression" => {
                selections.push(&child.expression);
            }
            _ => {}
        }
    }
    json!({"columns": columns, "items": items, "selections": selections})
}

fn table_node(path: &Path, root: &Path, limits: &InputLimits) -> Result<Value> {
    let blocks = tmdl::parse(&text(path, root, limits)?)?;
    let [b] = blocks.as_slice() else {
        return Err("Table TMDL must contain exactly one top-level block".into());
    };
    if b.keyword != "table" {
        return Err("TMDL has no table block".into());
    }
    let table = b.name.as_str();
    if b.children
        .iter()
        .filter(|c| c.keyword == "calculationGroup")
        .count()
        > 1
    {
        return Err("Table TMDL has multiple calculation groups".into());
    }
    let mut children = Vec::new();
    for (idx, child) in b.children.iter().enumerate() {
        let index = (idx + 1).to_string();
        let item = match child.keyword.as_str() {
            "column" | "calculatedColumn" | "calculatedTableColumn" => {
                column(table, child, &index)?
            }
            "measure" => measure(table, child, &index)?,
            "calculationGroup" => node(
                "calculation",
                "calculation_group",
                table,
                &["table", table, "calculation_group", &index],
                calculation_group(b, child),
                child.payload(),
                vec![],
            )?,
            "partition" => {
                let m = child.child("source").map_or("", |c| c.expression.as_str());
                node(
                    "relationship",
                    "partition",
                    &child.name,
                    &["table", table, "partition", &child.name, &index],
                    json!({"mode":child.prop("mode"),"source_kind":child.inline,"table":table,"source_expression":m}),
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

fn model_children(
    definition: &Path,
    root: &Path,
    limits: &InputLimits,
) -> Result<(Vec<Value>, Option<String>)> {
    let path = definition.join("model.tmdl");
    if !is_contained_file(&path, root)? {
        return Ok((vec![], None));
    }
    let include_relationships = !is_contained_file(&definition.join("relationships.tmdl"), root)?;
    let blocks = tmdl::parse(&text(&path, root, limits)?)?;
    let Some(model) = blocks.iter().find(|block| block.keyword == "model") else {
        return Ok((vec![], None));
    };
    let mut nodes = Vec::new();
    for b in &model.children {
        match b.keyword.as_str() {
            "relationship" if include_relationships => nodes.push(relationship(b)?),
            "expression" => nodes.push(expression(b, &["model", &model.name])?),
            "annotation" => nodes.push(annotation(&["model", &model.name], b, "1")?),
            "role" => nodes.push(role(b)?),
            _ => {}
        }
    }
    Ok((nodes, model.properties.get("culture").cloned()))
}

fn relationships_file(definition: &Path, root: &Path, limits: &InputLimits) -> Result<Vec<Value>> {
    let path = definition.join("relationships.tmdl");
    if !is_contained_file(&path, root)? {
        return Ok(vec![]);
    }
    tmdl::parse(&text(&path, root, limits)?)?
        .iter()
        .filter(|block| block.keyword == "relationship")
        .map(relationship)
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

fn semantic_model(root: &Path, limits: &InputLimits) -> Result<Value> {
    let sm_name = name(root)?;
    let definition = root.join("definition");
    if !is_contained_dir(&definition, root, false)? {
        return Err("The semantic model has no definition folder".into());
    }
    let (mut children, culture) = model_children(&definition, root, limits)?;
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
            children.push(table_node(&path, root, limits)?);
        }
    }
    let role_files = definition.join("roles");
    if is_contained_dir(&role_files, root, false)? {
        for path in entries(&role_files, root, limits)? {
            let file = name(&path)?;
            if table_file(file) {
                mapped.insert(format!("roles/{file}"));
                for block in tmdl::parse(&text(&path, root, limits)?)? {
                    if block.keyword == "role" {
                        children.push(role(&block)?);
                    }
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
    let mut attributes = json!({"format":"tmdl"});
    if let Some(culture) = culture {
        attributes["culture"] = culture.into();
    }
    node(
        "datasource",
        "semantic_model",
        sm_name,
        &["semantic_model", sm_name],
        attributes,
        Value::Null,
        children,
    )
}

pub fn read_semantic_model(folder: &Path) -> Result<Value> {
    read_semantic_model_with_limits(folder, InputLimits::default())
}

pub fn read_semantic_model_with_limits(folder: &Path, limits: InputLimits) -> Result<Value> {
    artifact_metadata(folder)?;
    let folder = folder.canonicalize()?;
    semantic_model(&folder, &limits)
}
