use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use regex::{Captures, Regex};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Map, Number, Value, json};

use dataviz_pycompat::{
    casefold, is_space as is_py_space, parse_float as py_float, strip, strip_brackets,
};

use crate::pytext::{collapse_runs, collapse_space, lower};

pub const MAX_XML_NODES: u32 = 8_000_000;
pub const MAX_XML_DEPTH: usize = 1024;

const CONTROL_ZONE_TYPES: [&str; 4] = ["filter", "paramctrl", "parameter", "quickfilter"];
const LAYOUT_ZONE_TYPES: [&str; 4] = ["", "empty", "layout-basic", "layout-flow"];
const MEASURE_PREFIXES: [&str; 8] = ["sum", "avg", "min", "max", "count", "cnt", "cntd", "med"];
const TEMPORAL_PREFIXES: [&str; 6] = ["yr", "qr", "mn", "wk", "twk", "dy"];
const SPACE_CLASS: &str = r"[\t\n\x0B\x0C\r\x1C-\x1F \x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}]";

type XmlNode<'a, 'i> = Node<'a, 'i>;
type Roles = Vec<(String, String)>;

fn mark_to_visual_kind(mark: &str) -> &'static str {
    match mark {
        "area" => "area",
        "bar" => "bar",
        "column" => "column",
        "donut" => "donut",
        "heatmap" => "heatmap",
        "line" => "line",
        "map" | "multipolygon" => "map",
        "pie" => "pie",
        "scatter" => "scatter",
        "text" | "textbox" => "text_box",
        _ => "",
    }
}

fn encoding_role(channel: &str) -> Option<&'static str> {
    match channel {
        "color" => Some("color"),
        "detail" | "lod" => Some("detail"),
        "geometry" => Some("shape"),
        "label" | "text" => Some("label"),
        "path" => Some("series"),
        "size" => Some("size"),
        _ => None,
    }
}

fn ignore_case(word: &str) -> String {
    word.chars()
        .map(|ch| match ch {
            'i' => r"[iI\x{130}\x{131}]".to_owned(),
            'k' => r"[kK\x{212A}]".to_owned(),
            's' => r"[sS\x{17F}]".to_owned(),
            other => format!("[{}{}]", other, other.to_ascii_uppercase()),
        })
        .collect()
}

fn alternation(words: &[&str]) -> String {
    words
        .iter()
        .map(|word| ignore_case(word))
        .collect::<Vec<_>>()
        .join("|")
}

fn qualified_field_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]+\]\.\[([^\]]+)\]").expect("static regex"))
}

fn bracketed_field_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]").expect("static regex"))
}

fn parameter_title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pattern = format!(
            r"<{space}*\[{word}\]\.\[([^\]]+)\]{space}*>",
            space = SPACE_CLASS,
            word = ignore_case("parameters"),
        );
        Regex::new(&pattern).expect("static regex")
    })
}

fn serialized_field_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let prefixes = alternation(&[
            "none", "yr", "qr", "mn", "wk", "twk", "dy", "sum", "avg", "min", "max", "attr",
            "count", "cnt", "cntd", "med", "usr", "io",
        ]);
        let suffixes = alternation(&["nk", "ok", "qk"]);
        let pattern = format!(r"^({prefixes}):(.+):({suffixes})$");
        Regex::new(&pattern).expect("static regex")
    })
}

#[derive(Clone, Default)]
struct ColumnMetadata {
    role: String,
    field_type: String,
    datatype: String,
}

struct FieldFacts {
    reference: Option<String>,
    quantitative: bool,
    temporal: bool,
    cause: String,
}

struct WorksheetFacts {
    name: String,
    title: String,
    kind: String,
    kind_cause: String,
    roles: Roles,
    role_causes: Vec<String>,
}

struct SerializedMatch {
    prefix: String,
    name: String,
    suffix: String,
}

struct Workbook {
    parameters: HashSet<String>,
    metadata: HashMap<String, ColumnMetadata>,
    display_values: HashMap<String, String>,
}

struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    z_index: i64,
    floating: bool,
}

fn is_named(node: &XmlNode<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

fn children_named<'a, 'i>(node: XmlNode<'a, 'i>, name: &str) -> Vec<XmlNode<'a, 'i>> {
    node.children()
        .filter(|child| is_named(child, name))
        .collect()
}

fn elements<'a, 'i>(node: XmlNode<'a, 'i>) -> impl Iterator<Item = XmlNode<'a, 'i>> {
    node.descendants().filter(XmlNode::is_element)
}

fn descendants_named<'a, 'i>(node: XmlNode<'a, 'i>, name: &str) -> Vec<XmlNode<'a, 'i>> {
    elements(node).filter(|item| is_named(item, name)).collect()
}

fn attr<'a>(node: &XmlNode<'a, '_>, key: &str) -> Option<&'a str> {
    node.attributes()
        .find(|item| item.namespace().is_none() && item.name() == key)
        .map(|item| item.value())
}

fn attr_or<'a>(node: &XmlNode<'a, '_>, keys: &[&str]) -> &'a str {
    keys.iter()
        .filter_map(|key| attr(node, key))
        .find(|value| !value.is_empty())
        .unwrap_or("")
}

fn element_text(node: XmlNode) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            out.push_str(child.text().unwrap_or(""));
        }
    }
    out
}

fn iter_text(node: XmlNode) -> String {
    node.descendants()
        .filter(XmlNode::is_text)
        .filter_map(|child| child.text())
        .collect()
}

fn is_true(value: Option<&str>) -> bool {
    matches!(
        casefold(strip(value.unwrap_or(""))).as_str(),
        "1" | "true" | "yes"
    )
}

fn top_level_items<'a, 'i>(
    root: XmlNode<'a, 'i>,
    container: &str,
    item: &str,
) -> Vec<XmlNode<'a, 'i>> {
    children_named(root, container)
        .into_iter()
        .flat_map(|group| children_named(group, item))
        .collect()
}

fn field_tokens(text: &str) -> Vec<String> {
    let qualified: Vec<&str> = qualified_field_re()
        .captures_iter(text)
        .filter_map(|caps| caps.get(1).map(|value| value.as_str()))
        .collect();
    let values = if qualified.is_empty() {
        bracketed_field_re()
            .captures_iter(text)
            .filter_map(|caps| caps.get(1).map(|value| value.as_str()))
            .collect()
    } else {
        qualified
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in values {
        let token = strip(value);
        if !token.is_empty() && seen.insert(token) {
            out.push(token.to_owned());
        }
    }
    out
}

fn serialized_field_match(token: &str) -> Option<SerializedMatch> {
    let mut raw = strip(token);
    if casefold(raw).starts_with("fval:") {
        let offset = raw.char_indices().nth(5).map_or(raw.len(), |item| item.0);
        raw = &raw[offset..];
    }
    let caps = serialized_field_re().captures(raw)?;
    Some(SerializedMatch {
        prefix: caps.get(1)?.as_str().to_owned(),
        name: caps.get(2)?.as_str().to_owned(),
        suffix: caps.get(3)?.as_str().to_owned(),
    })
}

fn logical_field_name(token: &str) -> String {
    match serialized_field_match(token) {
        Some(found) => strip(&found.name).to_owned(),
        None => strip_brackets(strip(token)).to_owned(),
    }
}

fn metadata_by_field(node: XmlNode) -> HashMap<String, ColumnMetadata> {
    let mut candidates: HashMap<String, Vec<ColumnMetadata>> = HashMap::new();
    for column in elements(node) {
        if !is_named(&column, "column") {
            continue;
        }
        let name = attr(&column, "name").unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let tokens = field_tokens(name);
        let logical = logical_field_name(tokens.last().map_or(name, String::as_str));
        let read = |key: &str| casefold(strip(attr(&column, key).unwrap_or("")));
        candidates
            .entry(casefold(&logical))
            .or_default()
            .push(ColumnMetadata {
                role: read("role"),
                field_type: read("type"),
                datatype: read("datatype"),
            });
    }
    candidates
        .into_iter()
        .map(|(logical, values)| {
            let unique = |pick: fn(&ColumnMetadata) -> &str| {
                let set: BTreeSet<&str> = values
                    .iter()
                    .map(pick)
                    .filter(|item| !item.is_empty())
                    .collect();
                if set.len() == 1 {
                    set.into_iter().next().unwrap_or("").to_owned()
                } else {
                    String::new()
                }
            };
            let resolved = ColumnMetadata {
                role: unique(|item| item.role.as_str()),
                field_type: unique(|item| item.field_type.as_str()),
                datatype: unique(|item| item.datatype.as_str()),
            };
            (logical, resolved)
        })
        .collect()
}

fn is_virtual_field(logical: &str) -> bool {
    let folded = casefold(strip(logical).trim_start_matches(':'));
    let normalized = collapse_runs(&folded, |ch| ch == '_' || is_py_space(ch));
    normalized == "measure names" || normalized == "measure values"
}

fn field_facts(
    token: &str,
    workbook: &Workbook,
    local_metadata: &HashMap<String, ColumnMetadata>,
) -> FieldFacts {
    let logical = logical_field_name(token);
    if workbook.parameters.contains(&logical) {
        return FieldFacts {
            reference: Some(format!("parameter:{logical}")),
            quantitative: false,
            temporal: false,
            cause: String::new(),
        };
    }
    if is_virtual_field(&logical) {
        return FieldFacts {
            cause: format!(
                "el campo virtual Tableau '{logical}' no tiene una referencia neutral exacta"
            ),
            reference: None,
            quantitative: false,
            temporal: false,
        };
    }
    let found = serialized_field_match(token);
    let key = casefold(&logical);
    let column = local_metadata
        .get(&key)
        .or_else(|| workbook.metadata.get(&key))
        .cloned()
        .unwrap_or_default();
    let prefix = found.as_ref().map(|item| lower(&item.prefix));
    let suffix = found.as_ref().map(|item| lower(&item.suffix));
    let reference_type = if column.role == "measure" {
        "measure"
    } else if column.role == "dimension" {
        "field"
    } else if column.field_type == "quantitative" {
        "measure"
    } else if column.field_type == "nominal" || column.field_type == "ordinal" {
        "field"
    } else if let Some(prefix) = prefix.as_deref()
        && (MEASURE_PREFIXES.contains(&prefix)
            || (prefix == "usr" && suffix.as_deref() == Some("qk")))
    {
        "measure"
    } else {
        "field"
    };
    let temporal = column.datatype == "date"
        || column.datatype == "datetime"
        || prefix
            .as_deref()
            .is_some_and(|value| TEMPORAL_PREFIXES.contains(&value));
    FieldFacts {
        reference: Some(format!("{reference_type}:{logical}")),
        quantitative: reference_type == "measure",
        temporal,
        cause: String::new(),
    }
}

struct RoleSink {
    roles: Roles,
    keys: HashSet<String>,
    next_suffix: HashMap<String, usize>,
}

impl RoleSink {
    fn new() -> Self {
        Self {
            roles: Vec::new(),
            keys: HashSet::new(),
            next_suffix: HashMap::new(),
        }
    }

    fn add(&mut self, role: &str, reference: &str) {
        let mut key = role.to_owned();
        let mut suffix = self.next_suffix.get(role).copied().unwrap_or(2);
        if self.keys.contains(&key) {
            key = format!("{role}_{suffix}");
            suffix += 1;
            while self.keys.contains(&key) {
                key = format!("{role}_{suffix}");
                suffix += 1;
            }
            self.next_suffix.insert(role.to_owned(), suffix);
        }
        self.keys.insert(key.clone());
        self.roles.push((key, reference.to_owned()));
    }
}

fn last_nonempty_descendant<'a, 'i>(node: XmlNode<'a, 'i>, name: &str) -> Option<XmlNode<'a, 'i>> {
    elements(node)
        .filter(|child| is_named(child, name) && !strip(&element_text(*child)).is_empty())
        .last()
}

fn worksheet_title(
    worksheet: XmlNode,
    fallback: &str,
    display_values: &HashMap<String, String>,
) -> String {
    for layout in children_named(worksheet, "layout-options") {
        for title in children_named(layout, "title") {
            let text = iter_text(title);
            let value = strip(&text);
            if value.is_empty() {
                continue;
            }
            let rendered = value.replace("<Sheet Name>", fallback);
            let rendered = parameter_title_re().replace_all(&rendered, |caps: &Captures| {
                let whole = caps.get(0).map_or("", |item| item.as_str());
                let name = caps.get(1).map_or("", |item| item.as_str());
                display_values
                    .get(strip(name))
                    .cloned()
                    .unwrap_or_else(|| whole.to_owned())
            });
            return strip(&collapse_space(&rendered)).to_owned();
        }
    }
    fallback.to_owned()
}

fn forecast_enabled(node: XmlNode) -> bool {
    elements(node).any(|candidate| {
        is_named(&candidate, "forecast-specification") && is_true(attr(&candidate, "enabled"))
    })
}

fn forecast_worksheet_names(root: XmlNode) -> HashSet<String> {
    let mut names = HashSet::new();
    for worksheet in descendants_named(root, "worksheet") {
        if forecast_enabled(worksheet) {
            names.insert(strip(attr_or(&worksheet, &["name"])).to_owned());
        }
    }
    for window in descendants_named(root, "window") {
        if casefold(strip(attr_or(&window, &["class"]))) == "worksheet" && forecast_enabled(window)
        {
            names.insert(strip(attr_or(&window, &["name"])).to_owned());
        }
    }
    names.remove("");
    names
}

fn collect_fields(
    tokens: &[String],
    workbook: &Workbook,
    local_metadata: &HashMap<String, ColumnMetadata>,
) -> Vec<FieldFacts> {
    tokens
        .iter()
        .map(|token| field_facts(token, workbook, local_metadata))
        .collect()
}

fn infer_kind(
    mark_types: &BTreeSet<String>,
    rows: (&[FieldFacts], &[String]),
    columns: (&[FieldFacts], &[String]),
    sink: &RoleSink,
    channels: &HashSet<String>,
    forecast: bool,
) -> (String, String) {
    let (row_fields, row_tokens) = rows;
    let (column_fields, column_tokens) = columns;
    let ambiguous = mark_types.len() > 1;
    let mut kind = if ambiguous {
        ""
    } else {
        mark_types
            .iter()
            .next()
            .map_or("", |mark| mark_to_visual_kind(mark))
    };
    let has_shelf = sink
        .roles
        .iter()
        .any(|(key, _)| key.starts_with("x_axis") || key.starts_with("y_axis"));
    let row_quantitative = row_fields.iter().any(|field| field.quantitative);
    let column_quantitative = column_fields.iter().any(|field| field.quantitative);
    let quantitative_shelf = row_quantitative || column_quantitative;
    let time_measure_axes = (row_fields.iter().any(|field| field.temporal) && column_quantitative)
        || (column_fields.iter().any(|field| field.temporal) && row_quantitative);
    let row_text = casefold(&row_tokens.join(" "));
    let column_text = casefold(&column_tokens.join(" "));
    let text_only = !channels.is_empty()
        && channels
            .iter()
            .all(|channel| channel == "text" || channel == "label");
    let map_axes = (row_text.contains("latitude") && column_text.contains("longitude"))
        || (row_text.contains("longitude") && column_text.contains("latitude"));
    let measure_role = sink
        .roles
        .iter()
        .any(|(_, reference)| reference.starts_with("measure:"));
    let mut kind_cause = String::new();
    if ambiguous {
        kind_cause = format!(
            "múltiples clases de marca Tableau en panes: {}",
            mark_types.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    } else if kind.is_empty() {
        kind = if map_axes || channels.contains("geometry") {
            "map"
        } else if forecast && time_measure_axes {
            "line"
        } else if row_quantitative && column_quantitative {
            "scatter"
        } else if channels.contains("size") {
            "treemap"
        } else if has_shelf && quantitative_shelf {
            "bar"
        } else if !has_shelf && measure_role {
            "kpi"
        } else if !has_shelf && text_only {
            "text_box"
        } else if has_shelf {
            "table"
        } else {
            ""
        };
    }
    if !kind.is_empty() {
        kind_cause = String::new();
    } else if !ambiguous {
        kind_cause =
            "tipo de marca Tableau no soportado y sin codificación suficiente para inferirlo"
                .to_owned();
    }
    (kind.to_owned(), kind_cause)
}

fn worksheet_facts(worksheet: XmlNode, workbook: &Workbook, forecast: bool) -> WorksheetFacts {
    let name = strip(attr_or(&worksheet, &["name"])).to_owned();
    let title = worksheet_title(worksheet, &name, &workbook.display_values);
    let Some(table) = children_named(worksheet, "table").into_iter().next() else {
        return WorksheetFacts {
            name,
            title,
            kind: String::new(),
            kind_cause: "worksheet sin tabla visual declarada".to_owned(),
            roles: Vec::new(),
            role_causes: Vec::new(),
        };
    };
    let local_metadata = metadata_by_field(worksheet);
    let row_tokens = last_nonempty_descendant(table, "rows")
        .map(|node| field_tokens(&element_text(node)))
        .unwrap_or_default();
    let column_tokens = last_nonempty_descendant(table, "cols")
        .map(|node| field_tokens(&element_text(node)))
        .unwrap_or_default();
    let mut sink = RoleSink::new();
    let mut role_causes: Vec<String> = Vec::new();
    let column_fields = collect_fields(&column_tokens, workbook, &local_metadata);
    let row_fields = collect_fields(&row_tokens, workbook, &local_metadata);
    for (role, fields) in [("x_axis", &column_fields), ("y_axis", &row_fields)] {
        for field in fields {
            if let Some(reference) = &field.reference {
                sink.add(role, reference);
            } else if !field.cause.is_empty() {
                role_causes.push(format!("rol {role} omitido: {}", field.cause));
            }
        }
    }
    let mut channels: HashSet<String> = HashSet::new();
    for element in elements(table) {
        let channel = lower(element.tag_name().name());
        let Some(role) = encoding_role(&channel) else {
            continue;
        };
        let tokens = field_tokens(attr_or(&element, &["column", "field"]));
        if !tokens.is_empty() {
            channels.insert(channel);
        }
        for token in tokens {
            let field = field_facts(&token, workbook, &local_metadata);
            if let Some(reference) = &field.reference {
                sink.add(role, reference);
            } else if !field.cause.is_empty() {
                role_causes.push(format!("rol {role} omitido: {}", field.cause));
            }
        }
    }
    let mut mark_types: BTreeSet<String> = elements(table)
        .filter(|mark| is_named(mark, "mark"))
        .map(|mark| strip(attr_or(&mark, &["class"])).to_owned())
        .filter(|value| !value.is_empty())
        .map(|value| casefold(&value))
        .collect();
    if mark_types.is_empty() {
        mark_types.insert("automatic".to_owned());
    }
    let (kind, kind_cause) = infer_kind(
        &mark_types,
        (&row_fields, &row_tokens),
        (&column_fields, &column_tokens),
        &sink,
        &channels,
        forecast,
    );
    let mut seen = HashSet::new();
    role_causes.retain(|cause| seen.insert(cause.clone()));
    WorksheetFacts {
        name,
        title,
        kind,
        kind_cause,
        roles: sink.roles,
        role_causes,
    }
}

fn walk_zones<'a, 'i>(container: XmlNode<'a, 'i>) -> Vec<XmlNode<'a, 'i>> {
    let mut ordered = Vec::new();
    let mut stack: Vec<XmlNode> = children_named(container, "zone");
    stack.reverse();
    while let Some(zone) = stack.pop() {
        ordered.push(zone);
        let mut nested = children_named(zone, "zone");
        nested.reverse();
        stack.extend(nested);
    }
    ordered
}

fn zone_type(zone: &XmlNode) -> String {
    lower(strip(attr_or(zone, &["type", "type-v2"])))
}

fn attr_with_default<'a>(node: &XmlNode<'a, '_>, key: &str, fallback: &str) -> Option<&'a str> {
    attr(node, key).or_else(|| attr(node, fallback))
}

fn geometry(zone: &XmlNode, normalized: bool) -> Result<Option<Geometry>, &'static str> {
    let raw = [
        attr(zone, "x"),
        attr(zone, "y"),
        attr_with_default(zone, "w", "width"),
        attr_with_default(zone, "h", "height"),
    ];
    let mut parsed = [0.0f64; 4];
    for (slot, value) in parsed.iter_mut().zip(raw) {
        let Some(value) = value else {
            return Ok(None);
        };
        let Some(number) = py_float(value) else {
            return Ok(None);
        };
        *slot = number;
    }
    let z_raw = attr_with_default(zone, "z-order", "z_order").unwrap_or("");
    let z_value = if z_raw.is_empty() {
        0.0
    } else {
        match py_float(z_raw) {
            Some(value) => value,
            None => return Ok(None),
        }
    };
    if z_value.is_nan() {
        return Ok(None);
    }
    if z_value.is_infinite() {
        return Err("z_index_overflow");
    }
    let truncated = z_value.trunc();
    if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&truncated) {
        return Err("z_index_budget");
    }
    let [mut x, mut y, mut width, mut height] = parsed;
    if width <= 0.0 || height <= 0.0 {
        return Ok(None);
    }
    if normalized {
        x = x * 1280.0 / 100000.0;
        width = width * 1280.0 / 100000.0;
        y = y * 720.0 / 100000.0;
        height = height * 720.0 / 100000.0;
    }
    if ![x, y, width, height].iter().all(|value| value.is_finite()) {
        return Err("non_finite_geometry");
    }
    Ok(Some(Geometry {
        x,
        y,
        width,
        height,
        z_index: truncated as i64,
        floating: is_true(attr(zone, "floating")),
    }))
}

fn finite(value: f64) -> Result<Value, &'static str> {
    Number::from_f64(value)
        .map(Value::Number)
        .ok_or("non_finite_geometry")
}

fn geometry_json(geometry: Option<Geometry>) -> Result<Value, &'static str> {
    let Some(item) = geometry else {
        return Ok(Value::Object(Map::new()));
    };
    let mut out = Map::new();
    out.insert("x".to_owned(), finite(item.x)?);
    out.insert("y".to_owned(), finite(item.y)?);
    out.insert("width".to_owned(), finite(item.width)?);
    out.insert("height".to_owned(), finite(item.height)?);
    out.insert("z_index".to_owned(), Value::from(item.z_index));
    out.insert(
        "layout_mode".to_owned(),
        Value::from(if item.floating { "floating" } else { "tiled" }),
    );
    Ok(Value::Object(out))
}

fn uses_normalized_layout(zones: &[XmlNode]) -> bool {
    zones.iter().any(|zone| {
        ["x", "y", "w", "h", "width", "height"].iter().any(|key| {
            let raw = attr(zone, key).unwrap_or("");
            let value = if raw.is_empty() {
                Some(0.0)
            } else {
                py_float(raw)
            };
            value.is_some_and(|number| number.abs() > 5000.0)
        })
    })
}

fn set_names(root: XmlNode) -> HashSet<String> {
    let mut result = HashSet::new();
    for element in elements(root) {
        if !is_named(&element, "group") {
            continue;
        }
        let name = attr(&element, "name").unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let has_group_filter = elements(element).any(|child| is_named(&child, "groupfilter"));
        let ui_builder = element
            .attributes()
            .find(|item| item.name() == "ui-builder")
            .map_or("", |item| item.value());
        if has_group_filter || ui_builder == "filter-group" {
            result.insert(strip_brackets(strip(name)).to_owned());
        }
    }
    result
}

fn parameter_columns<'a, 'i>(root: XmlNode<'a, 'i>) -> impl Iterator<Item = XmlNode<'a, 'i>> {
    elements(root).filter(|element| {
        is_named(element, "column") && !attr(element, "param-domain-type").unwrap_or("").is_empty()
    })
}

fn parameter_names(root: XmlNode) -> HashSet<String> {
    parameter_columns(root)
        .filter_map(|element| attr(&element, "name").filter(|name| !name.is_empty()))
        .map(|name| strip_brackets(strip(name)).to_owned())
        .collect()
}

fn parameter_display_values(root: XmlNode) -> HashMap<String, String> {
    let mut candidates: HashMap<String, BTreeSet<String>> = HashMap::new();
    for element in parameter_columns(root) {
        let internal = strip_brackets(strip(attr_or(&element, &["name"])));
        if internal.is_empty() {
            continue;
        }
        let mut display = strip(attr_or(&element, &["alias"])).to_owned();
        if display.is_empty() {
            display = strip(attr_or(&element, &["value"])).to_owned();
            let chars: Vec<char> = display.chars().collect();
            if chars.len() >= 2
                && chars[0] == chars[chars.len() - 1]
                && matches!(chars[0], '\'' | '"')
            {
                display = chars[1..chars.len() - 1].iter().collect();
            }
        }
        if !display.is_empty() {
            candidates
                .entry(internal.to_owned())
                .or_default()
                .insert(display);
        }
    }
    candidates
        .into_iter()
        .filter(|(_, values)| values.len() == 1)
        .filter_map(|(name, values)| values.into_iter().next().map(|value| (name, value)))
        .collect()
}

pub fn parameter_captions(root: XmlNode) -> Vec<(String, String)> {
    let mut order: Vec<(String, String)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for element in parameter_columns(root) {
        let internal = strip_brackets(strip(attr_or(&element, &["name"]))).to_owned();
        let caption = strip(attr_or(&element, &["caption"])).to_owned();
        if internal.is_empty() || caption.is_empty() {
            continue;
        }
        match index.get(&internal) {
            Some(position) => order[*position].1 = caption,
            None => {
                index.insert(internal.clone(), order.len());
                order.push((internal, caption));
            }
        }
    }
    order
}

fn skip_past(bytes: &[u8], from: usize, marker: &[u8]) -> Result<usize, &'static str> {
    bytes[from..]
        .windows(marker.len())
        .position(|window| window == marker)
        .map(|offset| from + offset + marker.len())
        .ok_or("invalid_xml")
}

fn check_nesting(xml: &str) -> Result<(), &'static str> {
    let bytes = xml.as_bytes();
    let mut depth = 0usize;
    let mut pos = 0usize;
    while let Some(offset) = bytes[pos..].iter().position(|byte| *byte == b'<') {
        let start = pos + offset;
        let rest = &bytes[start..];
        if rest.starts_with(b"<!--") {
            pos = skip_past(bytes, start + 4, b"-->")?;
        } else if rest.starts_with(b"<![CDATA[") {
            pos = skip_past(bytes, start + 9, b"]]>")?;
        } else if rest.starts_with(b"<?") {
            pos = skip_past(bytes, start + 2, b"?>")?;
        } else if rest.starts_with(b"<!") {
            return Err("invalid_xml");
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            pos = skip_past(bytes, start + 2, b">")?;
        } else {
            let mut cursor = start + 1;
            let mut quote = 0u8;
            loop {
                let Some(&byte) = bytes.get(cursor) else {
                    return Err("invalid_xml");
                };
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if matches!(byte, b'"' | 0x27) {
                    quote = byte;
                } else if byte == b'>' {
                    break;
                }
                cursor += 1;
            }
            if bytes[cursor - 1] != b'/' {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err("xml_depth_budget");
                }
            }
            pos = cursor + 1;
        }
    }
    Ok(())
}

pub fn parse_document(xml: &str) -> Result<Document<'_>, &'static str> {
    check_nesting(xml)?;
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XML_NODES,
        entity_resolver: None,
    };
    Document::parse_with_options(xml, options).map_err(|_| "invalid_xml")
}

fn issue(fact: &str, scope: &str, cause: &str) -> Value {
    json!({"fact": fact, "scope": scope, "status": "not_evaluable", "cause": cause})
}

fn roles_json(roles: &Roles) -> Value {
    Value::Object(
        roles
            .iter()
            .map(|(key, value)| (key.clone(), Value::from(value.as_str())))
            .collect(),
    )
}

fn visual_json(
    name: &str,
    kind: &str,
    page: &str,
    title: &str,
    roles: Value,
    geometry: Value,
) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "page": page,
        "title": title,
        "data_roles": roles,
        "geometry": geometry,
    })
}

fn push_facts_issues(not_evaluable: &mut Vec<Value>, facts: &WorksheetFacts, scope: &str) {
    if facts.kind.is_empty() {
        not_evaluable.push(issue("visual.kind", scope, &facts.kind_cause));
    }
    for cause in &facts.role_causes {
        not_evaluable.push(issue("visual.data_roles", scope, cause));
    }
}

struct PageContext<'w> {
    page_name: String,
    worksheets: &'w [WorksheetFacts],
    worksheet_index: &'w HashMap<String, usize>,
    captions: &'w HashMap<String, String>,
}

struct PageOutput {
    visuals: Vec<Value>,
    placed: Vec<String>,
    has_controls: bool,
}

fn control_zone(
    zone: &XmlNode,
    index: usize,
    normalized: bool,
    context: &PageContext,
    not_evaluable: &mut Vec<Value>,
) -> Result<Value, &'static str> {
    let kind = zone_type(zone);
    let raw_target = strip(attr_or(zone, &["param", "field", "name"]));
    let tokens = field_tokens(raw_target);
    let target = logical_field_name(tokens.last().map_or(raw_target, String::as_str));
    let page_name = &context.page_name;
    let control_name = format!("{page_name}::control_{index}");
    let geometry = geometry(zone, normalized)?;
    if geometry.is_none() {
        not_evaluable.push(issue(
            "control.geometry",
            &control_name,
            "la zona de control no declara geometría numérica positiva completa",
        ));
    }
    let is_parameter = kind == "paramctrl" || kind == "parameter";
    let reference_type = if is_parameter { "parameter" } else { "field" };
    let mut title = attr_or(zone, &["title"]);
    if title.is_empty() && is_parameter {
        title = context.captions.get(&target).map_or("", String::as_str);
    }
    if title.is_empty() {
        title = &target;
    }
    let roles = if target.is_empty() {
        Value::Object(Map::new())
    } else {
        json!({"filter_target": format!("{reference_type}:{target}")})
    };
    let visual = visual_json(
        &control_name,
        "slicer",
        page_name,
        strip(title),
        roles,
        geometry_json(geometry)?,
    );
    if target.is_empty() {
        not_evaluable.push(issue(
            "control.target",
            &control_name,
            "la zona de control no declara param, field ni name resoluble",
        ));
    }
    Ok(visual)
}

fn dashboard_page(
    dashboard: XmlNode,
    context: &PageContext,
    not_evaluable: &mut Vec<Value>,
) -> Result<PageOutput, &'static str> {
    let page_name = context.page_name.as_str();
    let zones = children_named(dashboard, "zones")
        .into_iter()
        .next()
        .map(walk_zones)
        .unwrap_or_default();
    let normalized = uses_normalized_layout(&zones);
    let kinds: Vec<String> = zones.iter().map(zone_type).collect();
    let mut output = PageOutput {
        visuals: Vec::new(),
        placed: Vec::new(),
        has_controls: false,
    };
    let mut captured = vec![false; zones.len()];
    let mut occurrences: HashMap<String, usize> = HashMap::new();
    for (position, zone) in zones.iter().enumerate() {
        let kind = kinds[position].as_str();
        if CONTROL_ZONE_TYPES.contains(&kind) {
            continue;
        }
        let declared = strip(attr_or(zone, &["name"]));
        if kind != "worksheet" && !context.worksheet_index.contains_key(declared) {
            continue;
        }
        captured[position] = true;
        let worksheet_name = strip(attr_or(zone, &["name", "param"]));
        let Some(facts) = context
            .worksheet_index
            .get(worksheet_name)
            .map(|index| &context.worksheets[*index])
        else {
            not_evaluable.push(issue(
                "visual.worksheet_reference",
                &format!("{page_name}::zone_{}", attr(zone, "id").unwrap_or("")),
                &format!("la zona referencia una worksheet no declarada: {worksheet_name}"),
            ));
            continue;
        };
        output.placed.push(worksheet_name.to_owned());
        let base_name = format!("{page_name}::{worksheet_name}");
        let occurrence = occurrences.get(&base_name).copied().unwrap_or(0);
        occurrences.insert(base_name.clone(), occurrence + 1);
        let visual_name = if occurrence == 0 {
            base_name
        } else {
            match attr(zone, "id") {
                Some(id) => format!("{base_name}::{id}"),
                None => format!("{base_name}::{occurrence}"),
            }
        };
        let geometry = geometry(zone, normalized)?;
        if geometry.is_none() {
            not_evaluable.push(issue(
                "visual.geometry",
                &visual_name,
                "la zona no declara x, y, ancho y alto numéricos positivos",
            ));
        }
        push_facts_issues(not_evaluable, facts, &visual_name);
        let hidden = casefold(attr_or(zone, &["show-title"])) == "false";
        let title = if hidden {
            String::new()
        } else {
            match attr_or(zone, &["title"]) {
                "" => facts.title.clone(),
                value => value.to_owned(),
            }
        };
        output.visuals.push(visual_json(
            &visual_name,
            &facts.kind,
            page_name,
            &title,
            roles_json(&facts.roles),
            geometry_json(geometry)?,
        ));
    }
    let mut control_count = 0usize;
    for (position, zone) in zones.iter().enumerate() {
        if !CONTROL_ZONE_TYPES.contains(&kinds[position].as_str()) {
            continue;
        }
        captured[position] = true;
        let visual = control_zone(zone, control_count, normalized, context, not_evaluable)?;
        output.visuals.push(visual);
        control_count += 1;
    }
    for (position, zone) in zones.iter().enumerate() {
        let kind = kinds[position].as_str();
        if captured[position] || LAYOUT_ZONE_TYPES.contains(&kind) {
            continue;
        }
        not_evaluable.push(issue(
            "visual.zone",
            &format!("{page_name}::zone_{}", attr(zone, "id").unwrap_or("")),
            &format!("zona Tableau '{kind}' sin proyección visual compatible"),
        ));
    }
    output.has_controls = control_count > 0;
    Ok(output)
}

pub fn extract_plan(xml: &str, workbook_member: &str) -> Result<Value, &'static str> {
    let document = parse_document(xml)?;
    let root = document.root_element();
    let worksheet_elements = top_level_items(root, "worksheets", "worksheet");
    let dashboard_elements = top_level_items(root, "dashboards", "dashboard");
    let story_elements = top_level_items(root, "stories", "story");
    let captions: HashMap<String, String> = parameter_captions(root).into_iter().collect();
    let mut parameters = parameter_names(root);
    parameters.extend(set_names(root));
    let workbook = Workbook {
        parameters,
        metadata: metadata_by_field(root),
        display_values: parameter_display_values(root),
    };
    let forecast_names = forecast_worksheet_names(root);
    let mut worksheets: Vec<WorksheetFacts> = Vec::new();
    let mut worksheet_index: HashMap<String, usize> = HashMap::new();
    for worksheet in &worksheet_elements {
        let name = strip(attr_or(worksheet, &["name"]));
        if name.is_empty() {
            continue;
        }
        let facts = worksheet_facts(*worksheet, &workbook, forecast_names.contains(name));
        match worksheet_index.get(&facts.name) {
            Some(position) => worksheets[*position] = facts,
            None => {
                worksheet_index.insert(facts.name.clone(), worksheets.len());
                worksheets.push(facts);
            }
        }
    }
    let mut visuals: Vec<Value> = Vec::new();
    let mut pages: Vec<Value> = Vec::new();
    let mut placed: HashSet<String> = HashSet::new();
    let mut not_evaluable = vec![
        issue(
            "results.visuals[].marks_count",
            "workbook",
            "el XML TWB/TWBX no declara el conteo de marcas renderizadas",
        ),
        issue(
            "visual.effective_colors",
            "workbook",
            "el XML no determina la paleta efectiva después del render",
        ),
        issue(
            "visual.effective_fonts",
            "workbook",
            "el XML no determina las fuentes efectivas del sistema de render",
        ),
        issue(
            "plan.interactions",
            "workbook",
            "las acciones y controles Tableau no declaran siempre el alcance visual completo",
        ),
    ];
    for story in &story_elements {
        let scope = match attr_or(story, &["name"]) {
            "" => "story",
            value => value,
        };
        not_evaluable.push(issue(
            "page.story",
            scope,
            "los story points Tableau no están soportados por el contrato visual 1.0.0",
        ));
    }
    for dashboard in &dashboard_elements {
        let page_name = strip(attr_or(dashboard, &["name"])).to_owned();
        if page_name.is_empty() {
            continue;
        }
        let context = PageContext {
            page_name,
            worksheets: &worksheets,
            worksheet_index: &worksheet_index,
            captions: &captions,
        };
        let output = dashboard_page(*dashboard, &context, &mut not_evaluable)?;
        placed.extend(output.placed);
        pages.push(json!({
            "name": context.page_name,
            "page_id": context.page_name,
            "visuals_count": output.visuals.len(),
        }));
        visuals.extend(output.visuals);
        if output.has_controls {
            not_evaluable.push(issue(
                "control.target_visuals",
                &context.page_name,
                "las zonas declaran controles, pero no su alcance completo por worksheet",
            ));
        }
    }
    for facts in &worksheets {
        if placed.contains(&facts.name) {
            continue;
        }
        visuals.push(visual_json(
            &facts.name,
            &facts.kind,
            &facts.name,
            &facts.title,
            roles_json(&facts.roles),
            Value::Object(Map::new()),
        ));
        pages.push(json!({"name": facts.name, "page_id": facts.name, "visuals_count": 1}));
        not_evaluable.push(issue(
            "visual.geometry",
            &facts.name,
            "una worksheet sin dashboard no declara geometría de lienzo en el XML",
        ));
        push_facts_issues(&mut not_evaluable, facts, &facts.name);
    }
    let visual_count = visuals.len();
    Ok(json!({
        "schema_version": "1.0.0",
        "description": "Tableau origin visual oracle reference payload",
        "pages": pages,
        "visuals": visuals,
        "interactions": [],
        "metadata": {
            "oracle_source": "raw_twb_xml",
            "workbook_member": workbook_member,
            "source_counts": {
                "dashboards": dashboard_elements.len(),
                "worksheets": worksheet_elements.len(),
                "stories": story_elements.len(),
                "parameters": workbook.parameters.len(),
                "visuals": visual_count,
            },
            "not_evaluable": not_evaluable,
        },
    }))
}

pub fn captions_json(xml: &str) -> Result<Value, &'static str> {
    let document = parse_document(xml)?;
    let captions = parameter_captions(document.root_element());
    Ok(Value::Object(
        captions
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect(),
    ))
}
