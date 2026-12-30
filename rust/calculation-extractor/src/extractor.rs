use crate::entities::{ENTITIES, INVALID_CHARREFS, INVALID_CODEPOINTS};
use dataviz_pycompat::is_space as is_python_space;
use regex::{Captures, Regex};
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

pub const MAX_XML_NODES: usize = 2_000_000;
pub const MAX_XML_DEPTH: usize = 256;
const MAX_DECIMAL_DIGITS: usize = 4300;
const CODEPOINT_CEILING: u32 = 0x11_0000;

static LOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{[\s\x1c-\x1f]*(?:FIXED|INCLUDE|EXCLUDE)(?:[^\p{L}\p{N}_]|\z)").unwrap()
});
static COLUMN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").unwrap());
static PARAMETER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[Parameters\]\.\[([^\]]+)\]").unwrap());
static CHARREF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\f <&#;]{1,32};?)").unwrap()
});

const TABLE_CALC_KEYWORDS: &[&str] = &[
    "RUNNING_", "WINDOW_", "INDEX()", "FIRST()", "LAST()", "LOOKUP(",
];
const CONDITIONAL_KEYWORDS: &[&str] = &["IF ", "IIF(", "CASE ", "WHEN ", "ELSEIF", "THEN "];
const AGGREGATION_KEYWORDS: &[&str] = &[
    "SUM(", "AVG(", "COUNT(", "MIN(", "MAX(", "MEDIAN(", "COUNTD(",
];
const DATE_KEYWORDS: &[&str] = &[
    "DATEDIFF(",
    "DATEPART(",
    "DATEADD(",
    "DATETRUNC(",
    "TODAY()",
    "NOW()",
];
const STRING_KEYWORDS: &[&str] = &[
    "CONTAINS(",
    "LEFT(",
    "RIGHT(",
    "MID(",
    "LEN(",
    "UPPER(",
    "LOWER(",
    "TRIM(",
    "SPLIT(",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalculationType {
    Simple,
    Conditional,
    Aggregation,
    Date,
    String,
    Lod,
    TableCalc,
    Bin,
    Parameter,
    Unknown,
}

impl CalculationType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Conditional => "conditional",
            Self::Aggregation => "aggregation",
            Self::Date => "date",
            Self::String => "string",
            Self::Lod => "lod",
            Self::TableCalc => "table_calc",
            Self::Bin => "bin",
            Self::Parameter => "parameter",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "simple" => Some(Self::Simple),
            "conditional" => Some(Self::Conditional),
            "aggregation" => Some(Self::Aggregation),
            "date" => Some(Self::Date),
            "string" => Some(Self::String),
            "lod" => Some(Self::Lod),
            "table_calc" => Some(Self::TableCalc),
            "bin" => Some(Self::Bin),
            "parameter" => Some(Self::Parameter),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    fn base_score(self) -> i64 {
        match self {
            Self::Simple => 1,
            Self::String => 2,
            Self::Date | Self::Aggregation | Self::Bin => 3,
            Self::Conditional => 4,
            Self::Lod => 7,
            Self::TableCalc => 8,
            Self::Parameter | Self::Unknown => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalculatedField {
    pub name: String,
    pub caption: String,
    pub formula: String,
    pub datatype: String,
    pub calc_type: CalculationType,
    pub referenced_columns: Vec<String>,
    pub is_used: bool,
    pub complexity_score: i64,
    pub source_datasource: Option<String>,
    pub used_by_worksheets: Vec<String>,
    pub referenced_parameters: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterInfo {
    pub name: String,
    pub caption: String,
    pub datatype: String,
    pub default_value: Option<String>,
    pub allowable_values: Vec<String>,
    pub min_value: Option<String>,
    pub max_value: Option<String>,
    pub source_datasource: Option<String>,
    pub used_by_worksheets: Vec<String>,
    pub referenced_by: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderedUsage {
    entries: Vec<(String, Vec<String>)>,
    index: HashMap<String, usize>,
}

impl OrderedUsage {
    pub fn insert(&mut self, key: &str, values: Vec<String>) {
        match self.index.get(key) {
            Some(position) => self.entries[*position].1 = values,
            None => {
                self.index.insert(key.to_owned(), self.entries.len());
                self.entries.push((key.to_owned(), values));
            }
        }
    }

    fn push(&mut self, key: &str, value: String) {
        match self.index.get(key) {
            Some(position) => self.entries[*position].1.push(value),
            None => {
                self.index.insert(key.to_owned(), self.entries.len());
                self.entries.push((key.to_owned(), vec![value]));
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Vec<String>)> {
        self.entries.iter().map(|(key, values)| (key, values))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbookCalculations {
    pub file_path: String,
    pub calculated_fields: Vec<CalculatedField>,
    pub parameters: Vec<ParameterInfo>,
    pub worksheet_field_usage: OrderedUsage,
    pub unresolved_worksheet_fields: OrderedUsage,
    pub parameter_filter_usage: OrderedUsage,
}

impl WorkbookCalculations {
    pub fn new(file_path: &str) -> Self {
        Self {
            file_path: file_path.to_owned(),
            calculated_fields: Vec::new(),
            parameters: Vec::new(),
            worksheet_field_usage: OrderedUsage::default(),
            unresolved_worksheet_fields: OrderedUsage::default(),
            parameter_filter_usage: OrderedUsage::default(),
        }
    }

    fn count_of(&self, calc_type: CalculationType) -> usize {
        self.calculated_fields
            .iter()
            .filter(|calculation| calculation.calc_type == calc_type)
            .count()
    }
}

fn contains_any(haystack: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|keyword| haystack.contains(keyword))
}

fn strip_formula_literals(formula: &str) -> String {
    let bytes = formula.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut seg_start = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let quote = b;
            let mut j = i + 1;
            let mut closed = None;
            while j < len {
                if bytes[j] == b'\\' && j + 1 < len {
                    j += 2;
                    continue;
                }
                if bytes[j] == quote {
                    if j + 1 < len && bytes[j + 1] == quote {
                        j += 2;
                        continue;
                    }
                    closed = Some(j + 1);
                    break;
                }
                j += 1;
            }
            if let Some(end) = closed {
                out.push_str(&formula[seg_start..i]);
                out.push(' ');
                i = end;
                seg_start = i;
            } else {
                i += 1;
            }
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            out.push_str(&formula[seg_start..i]);
            let mut j = i + 2;
            while j < len && bytes[j] != b'\n' && bytes[j] != b'\r' {
                j += 1;
            }
            i = j;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    if seg_start < len {
        out.push_str(&formula[seg_start..]);
    }
    out
}

pub fn classify_calculation(formula: &str) -> CalculationType {
    let stripped = strip_formula_literals(formula);
    let upper = dataviz_pycompat::py_upper(&stripped);
    if LOD_RE.is_match(&upper) {
        CalculationType::Lod
    } else if contains_any(&upper, TABLE_CALC_KEYWORDS) {
        CalculationType::TableCalc
    } else if contains_any(&upper, CONDITIONAL_KEYWORDS) {
        CalculationType::Conditional
    } else if contains_any(&upper, AGGREGATION_KEYWORDS) {
        CalculationType::Aggregation
    } else if contains_any(&upper, DATE_KEYWORDS) {
        CalculationType::Date
    } else if contains_any(&upper, STRING_KEYWORDS) {
        CalculationType::String
    } else {
        CalculationType::Simple
    }
}

fn sorted_captures(pattern: &Regex, text: &str) -> Vec<String> {
    let unique: BTreeSet<&str> = pattern
        .captures_iter(text)
        .filter_map(|captures| captures.get(1).map(|found| found.as_str()))
        .collect();
    unique.into_iter().map(str::to_owned).collect()
}

pub fn extract_referenced_columns(formula: &str) -> Vec<String> {
    let stripped = strip_formula_literals(formula);
    sorted_captures(&COLUMN_RE, &stripped)
}

pub fn extract_referenced_parameters(text: &str) -> Vec<String> {
    let stripped = strip_formula_literals(text);
    sorted_captures(&PARAMETER_RE, &stripped)
}

pub fn calculate_complexity(formula: &str, calc_type: CalculationType) -> i64 {
    let mut score = calc_type.base_score();
    let length = formula.chars().count();
    if length > 500 {
        score += 2;
    } else if length > 200 {
        score += 1;
    }
    let nested = formula.matches('(').count();
    if nested > 10 {
        score += 2;
    } else if nested > 5 {
        score += 1;
    }
    if dataviz_pycompat::py_upper(formula)
        .matches("ELSEIF")
        .count()
        > 5
    {
        score += 1;
    }
    score.min(10)
}

fn lookup_entity(name: &str) -> Option<&'static str> {
    ENTITIES
        .binary_search_by(|(key, _)| (*key).cmp(name))
        .ok()
        .map(|position| ENTITIES[position].1)
}

fn numeric_charref(body: &str) -> Result<String, &'static str> {
    let (digits, radix) = match body[1..].strip_prefix(['x', 'X']) {
        Some(hex) => (hex, 16),
        None => (&body[1..], 10),
    };
    let digits = digits.trim_end_matches(';');
    if radix == 10 && digits.len() > MAX_DECIMAL_DIGITS {
        return Err("charref_digit_budget");
    }
    let mut value = 0u32;
    for digit in digits.chars().filter_map(|ch| ch.to_digit(radix)) {
        value = value
            .saturating_mul(radix)
            .saturating_add(digit)
            .min(CODEPOINT_CEILING);
    }
    if let Ok(position) = INVALID_CHARREFS.binary_search_by_key(&value, |(key, _)| *key) {
        let mapped = INVALID_CHARREFS[position].1;
        return Ok(char::from_u32(mapped).unwrap_or('\u{fffd}').to_string());
    }
    if (0xd800..=0xdfff).contains(&value) || value > 0x10_ffff {
        return Ok("\u{fffd}".to_owned());
    }
    if INVALID_CODEPOINTS.binary_search(&value).is_ok() {
        return Ok(String::new());
    }
    Ok(char::from_u32(value).unwrap_or('\u{fffd}').to_string())
}

fn named_charref(body: &str) -> String {
    if let Some(found) = lookup_entity(body) {
        return found.to_owned();
    }
    let offsets: Vec<usize> = body.char_indices().map(|(offset, _)| offset).collect();
    for prefix_chars in (2..offsets.len()).rev() {
        let split = offsets[prefix_chars];
        if let Some(found) = lookup_entity(&body[..split]) {
            return format!("{found}{}", &body[split..]);
        }
    }
    format!("&{body}")
}

pub fn decode_formula(formula: &str) -> Result<String, &'static str> {
    let mut rejection = None;
    let unescaped = CHARREF_RE.replace_all(formula, |captures: &Captures| {
        let body = &captures[1];
        if body.starts_with('#') {
            numeric_charref(body).unwrap_or_else(|reason| {
                rejection = Some(reason);
                String::new()
            })
        } else {
            named_charref(body)
        }
    });
    if let Some(reason) = rejection {
        return Err(reason);
    }
    Ok(unescaped.replace("\r\n", "\n").replace('\r', "\n"))
}

fn attribute<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.namespace().is_none() && attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn xml_tag_matches(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn descendants_named<'a, 'input>(
    scope: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    scope
        .descendants()
        .skip(1)
        .filter(move |node| xml_tag_matches(*node, name))
}

fn children_named<'a, 'input>(
    scope: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    scope
        .children()
        .filter(move |node| xml_tag_matches(*node, name))
}

fn element_text_before_child(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text()
            && let Some(text) = child.text()
        {
            out.push_str(text);
        }
    }
    out
}

fn normalize_worksheet_field(raw_field: &str) -> String {
    let mut field = raw_field
        .trim_matches(is_python_space)
        .trim_matches(['[', ']']);
    if field.contains(':') {
        let parts: Vec<&str> = field.split(':').collect();
        if parts.len() >= 3 {
            field = parts[1];
        }
    }
    field.trim_matches(['[', ']']).to_owned()
}

fn sorted_unique(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn extract_parameter_filter_usage(root: Node<'_, '_>) -> OrderedUsage {
    let mut usage = OrderedUsage::default();
    for groupfilter in descendants_named(root, "groupfilter") {
        let text = groupfilter
            .attributes()
            .map(|attribute| attribute.value())
            .collect::<Vec<_>>()
            .join(" ");
        let label = format!(
            "groupfilter:{}",
            attribute(groupfilter, "function").unwrap_or("unknown")
        );
        for parameter_name in extract_referenced_parameters(&text) {
            usage.push(&parameter_name, label.clone());
        }
    }
    let mut normalized = OrderedUsage::default();
    for (name, labels) in usage.iter() {
        normalized.insert(name, sorted_unique(labels.clone()));
    }
    normalized
}

struct WorksheetUsageData {
    field_usage: OrderedUsage,
    qualified_usage: HashMap<String, BTreeSet<(String, String)>>,
    unqualified_usage: HashMap<String, BTreeSet<String>>,
    worksheet_datasources: HashMap<String, BTreeSet<String>>,
}

fn extract_worksheet_field_usage(root: Node<'_, '_>) -> WorksheetUsageData {
    let mut datasource_names: HashSet<&str> = HashSet::new();
    let mut caption_counts: HashMap<&str, usize> = HashMap::new();
    let mut datasource_pairs: Vec<(&str, Option<&str>)> = Vec::new();
    for container in descendants_named(root, "datasources") {
        for datasource in children_named(container, "datasource") {
            let name = attribute(datasource, "name").filter(|value| !value.is_empty());
            let caption = attribute(datasource, "caption").filter(|value| !value.is_empty());
            if let Some(ds_name) = name {
                datasource_names.insert(ds_name);
                if let Some(ds_caption) = caption {
                    datasource_names.insert(ds_caption);
                    *caption_counts.entry(ds_caption).or_insert(0) += 1;
                }
                datasource_pairs.push((ds_name, caption));
            } else if let Some(ds_caption) = caption {
                datasource_names.insert(ds_caption);
            }
        }
    }
    let mut datasource_aliases: HashMap<&str, &str> = HashMap::new();
    for &(ds_name, ds_caption) in &datasource_pairs {
        if let Some(caption) = ds_caption
            && caption_counts.get(caption) == Some(&1)
        {
            datasource_aliases.insert(caption, ds_name);
        }
    }
    for &(ds_name, _) in &datasource_pairs {
        datasource_aliases.insert(ds_name, ds_name);
    }

    let mut usage = OrderedUsage::default();
    let mut qualified_usage: HashMap<String, BTreeSet<(String, String)>> = HashMap::new();
    let mut unqualified_usage: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut worksheet_datasources: HashMap<String, BTreeSet<String>> = HashMap::new();

    for worksheet in descendants_named(root, "worksheet") {
        let worksheet_name = attribute(worksheet, "name").unwrap_or("");
        let mut fields: BTreeSet<String> = BTreeSet::new();
        let mut qualified: BTreeSet<(String, String)> = BTreeSet::new();
        let mut unqualified: BTreeSet<String> = BTreeSet::new();
        let mut ws_sources: BTreeSet<String> = BTreeSet::new();

        for container in descendants_named(worksheet, "datasources") {
            for ds in children_named(container, "datasource") {
                if let Some(raw_ds) = attribute(ds, "name").filter(|value| !value.is_empty()) {
                    let resolved = datasource_aliases.get(raw_ds).copied().unwrap_or(raw_ds);
                    if !resolved.contains("Parameters") {
                        ws_sources.insert(resolved.to_owned());
                    }
                }
            }
        }

        for dependencies in descendants_named(worksheet, "datasource-dependencies") {
            let dep_source = attribute(dependencies, "datasource")
                .filter(|value| !value.is_empty())
                .map(|raw_ds| datasource_aliases.get(raw_ds).copied().unwrap_or(raw_ds));
            if let Some(ds) = dep_source
                && !ds.contains("Parameters")
            {
                ws_sources.insert(ds.to_owned());
            }
            for column in children_named(dependencies, "column") {
                if let Some(name) = attribute(column, "name").filter(|name| !name.is_empty()) {
                    let normalized = normalize_worksheet_field(name);
                    if !normalized.is_empty() {
                        fields.insert(normalized.clone());
                        if let Some(ds) = dep_source {
                            qualified.insert((ds.to_owned(), normalized));
                        } else {
                            unqualified.insert(normalized);
                        }
                    }
                }
            }
        }

        let mut fragments: Vec<String> = Vec::new();
        for element in worksheet.descendants().filter(Node::is_element) {
            let dependency_column = xml_tag_matches(element, "column")
                && element
                    .parent()
                    .is_some_and(|parent| xml_tag_matches(parent, "datasource-dependencies"));
            fragments.extend(
                element
                    .attributes()
                    .filter(|attr| {
                        !(dependency_column && attr.namespace().is_none() && attr.name() == "name")
                    })
                    .map(|attribute| attribute.value())
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
            );
            let text = element_text_before_child(element);
            if !text.is_empty() {
                fragments.push(text);
            }
        }

        let joined = fragments.join(" ");
        let joined_bytes = joined.as_bytes();
        let mut pos = 0usize;
        while pos < joined_bytes.len() {
            let Some(rel_start) = joined[pos..].find('[') else {
                break;
            };
            let start = pos + rel_start;
            let Some(rel_end) = joined[start + 1..].find(']') else {
                break;
            };
            let end = start + 1 + rel_end;
            let first_raw = &joined[start + 1..end];
            if first_raw.is_empty() {
                pos = start + 1;
                continue;
            }
            if end + 2 < joined_bytes.len()
                && joined_bytes[end + 1] == b'.'
                && joined_bytes[end + 2] == b'['
                && let Some(rel_second_end) = joined[end + 3..].find(']')
            {
                let second_end = end + 3 + rel_second_end;
                let second_raw = &joined[end + 3..second_end];
                if !second_raw.is_empty()
                    && let Some(&resolved_ds) = datasource_aliases.get(first_raw)
                {
                    let normalized = normalize_worksheet_field(second_raw);
                    if !normalized.is_empty() && !datasource_names.contains(normalized.as_str()) {
                        fields.insert(normalized.clone());
                        qualified.insert((resolved_ds.to_owned(), normalized));
                        if !resolved_ds.contains("Parameters") {
                            ws_sources.insert(resolved_ds.to_owned());
                        }
                    }
                    pos = second_end + 1;
                    continue;
                }
            }
            let normalized = normalize_worksheet_field(first_raw);
            if !normalized.is_empty() && !datasource_names.contains(normalized.as_str()) {
                fields.insert(normalized.clone());
                unqualified.insert(normalized);
            }
            pos = end + 1;
        }

        usage.insert(
            worksheet_name,
            fields
                .into_iter()
                .filter(|field| !field.is_empty())
                .collect(),
        );
        qualified_usage.insert(worksheet_name.to_owned(), qualified);
        unqualified_usage.insert(worksheet_name.to_owned(), unqualified);
        worksheet_datasources.insert(worksheet_name.to_owned(), ws_sources);
    }

    WorksheetUsageData {
        field_usage: usage,
        qualified_usage,
        unqualified_usage,
        worksheet_datasources,
    }
}

fn assign_worksheet_usage(result: &mut WorkbookCalculations, usage_data: &WorksheetUsageData) {
    let mut calc_by_source: HashMap<(String, String), usize> = HashMap::new();
    let mut calcs_by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, calculation) in result.calculated_fields.iter().enumerate() {
        let ds = calculation.source_datasource.clone().unwrap_or_default();
        calc_by_source.insert((ds, calculation.name.clone()), position);
        calcs_by_name
            .entry(calculation.name.clone())
            .or_default()
            .push(position);
    }
    let parameter_index: HashMap<String, usize> = result
        .parameters
        .iter()
        .enumerate()
        .map(|(position, parameter)| (parameter.name.clone(), position))
        .collect();

    for calculation in &result.calculated_fields {
        for parameter_name in &calculation.referenced_parameters {
            if let Some(position) = parameter_index.get(parameter_name) {
                result.parameters[*position]
                    .referenced_by
                    .push(format!("calculation:{}", calculation.name));
            }
        }
    }
    for (parameter_name, references) in result.parameter_filter_usage.iter() {
        if let Some(position) = parameter_index.get(parameter_name) {
            result.parameters[*position]
                .referenced_by
                .extend(references.iter().cloned());
        }
    }

    let mut unresolved = OrderedUsage::default();
    for (worksheet_name, fields) in result.worksheet_field_usage.iter() {
        let mut resolved_fields: HashSet<String> = HashSet::new();

        if let Some(qualified) = usage_data.qualified_usage.get(worksheet_name) {
            for (ds, field_name) in qualified {
                if let Some(&position) = calc_by_source.get(&(ds.clone(), field_name.clone())) {
                    result.calculated_fields[position]
                        .used_by_worksheets
                        .push(worksheet_name.clone());
                    resolved_fields.insert(field_name.clone());
                } else if let Some(&position) = parameter_index.get(field_name) {
                    result.parameters[position]
                        .used_by_worksheets
                        .push(worksheet_name.clone());
                    resolved_fields.insert(field_name.clone());
                }
            }
        }

        if let Some(unqualified) = usage_data.unqualified_usage.get(worksheet_name) {
            let ws_sources = usage_data.worksheet_datasources.get(worksheet_name);
            for field_name in unqualified {
                if resolved_fields.contains(field_name) {
                    continue;
                }
                if let Some(positions) = calcs_by_name.get(field_name) {
                    if positions.len() == 1 {
                        result.calculated_fields[positions[0]]
                            .used_by_worksheets
                            .push(worksheet_name.clone());
                        resolved_fields.insert(field_name.clone());
                    } else if let Some(sources) = ws_sources {
                        let mut matched = false;
                        for &position in positions {
                            let calc_ds = result.calculated_fields[position]
                                .source_datasource
                                .as_deref()
                                .unwrap_or("");
                            if sources.contains(calc_ds) {
                                result.calculated_fields[position]
                                    .used_by_worksheets
                                    .push(worksheet_name.clone());
                                matched = true;
                            }
                        }
                        if matched {
                            resolved_fields.insert(field_name.clone());
                        }
                    }
                } else if let Some(&position) = parameter_index.get(field_name) {
                    result.parameters[position]
                        .used_by_worksheets
                        .push(worksheet_name.clone());
                    resolved_fields.insert(field_name.clone());
                }
            }
        }

        let missing: Vec<String> = fields
            .iter()
            .filter(|field| {
                !resolved_fields.contains(field.as_str())
                    && !parameter_index.contains_key(field.as_str())
                    && (field.starts_with("Calculation_")
                        || field.starts_with("Latitude")
                        || field.starts_with("Longitude")
                        || field.as_str() == "Multiple Values")
            })
            .cloned()
            .collect();
        if !missing.is_empty() {
            unresolved.insert(worksheet_name, missing);
        }
    }

    for calculation in &mut result.calculated_fields {
        calculation.used_by_worksheets =
            sorted_unique(std::mem::take(&mut calculation.used_by_worksheets));
        calculation.is_used = !calculation.used_by_worksheets.is_empty();
    }
    for parameter in &mut result.parameters {
        parameter.used_by_worksheets =
            sorted_unique(std::mem::take(&mut parameter.used_by_worksheets));
        parameter.referenced_by = sorted_unique(std::mem::take(&mut parameter.referenced_by));
    }
    result.unresolved_worksheet_fields = unresolved;
}

fn parse_parameter(
    column: Node<'_, '_>,
    datasource_name: &str,
    seen: &mut HashSet<String>,
) -> Option<ParameterInfo> {
    let name = attribute(column, "name")
        .unwrap_or("")
        .trim_matches(['[', ']']);
    if name.is_empty() || !seen.insert(name.to_owned()) {
        return None;
    }
    let calculation = children_named(column, "calculation").next();
    let default_value = calculation.map(|node| {
        attribute(node, "formula")
            .unwrap_or("")
            .trim_matches(['\'', '"'])
            .to_owned()
    });
    let range = children_named(column, "range").next();
    let mut allowable_values = Vec::new();
    if let Some(members) = children_named(column, "members").next() {
        for member in children_named(members, "member") {
            let value = attribute(member, "value").unwrap_or("");
            if !value.is_empty() {
                allowable_values.push(value.trim_matches(['\'', '"']).to_owned());
            }
        }
    }
    Some(ParameterInfo {
        name: name.to_owned(),
        caption: attribute(column, "caption").unwrap_or(name).to_owned(),
        datatype: attribute(column, "datatype").unwrap_or("string").to_owned(),
        default_value,
        allowable_values,
        min_value: range
            .and_then(|node| attribute(node, "min"))
            .map(str::to_owned),
        max_value: range
            .and_then(|node| attribute(node, "max"))
            .map(str::to_owned),
        source_datasource: Some(datasource_name.to_owned()),
        used_by_worksheets: Vec::new(),
        referenced_by: Vec::new(),
    })
}

fn parse_calculation(
    column: Node<'_, '_>,
    datasource_name: &str,
    seen: &mut HashSet<(String, String)>,
) -> Result<Option<CalculatedField>, &'static str> {
    if attribute(column, "param-domain-type").is_some_and(|value| !value.is_empty()) {
        return Ok(None);
    }
    let Some(calculation) = children_named(column, "calculation").next() else {
        return Ok(None);
    };
    let raw_formula = attribute(calculation, "formula").unwrap_or("");
    if raw_formula.is_empty() {
        return Ok(None);
    }
    let name = attribute(column, "name")
        .unwrap_or("")
        .trim_matches(['[', ']']);
    if !seen.insert((datasource_name.to_owned(), name.to_owned())) {
        return Ok(None);
    }
    let formula = decode_formula(raw_formula)?;
    let calc_type = if attribute(calculation, "class") == Some("bin") {
        CalculationType::Bin
    } else {
        classify_calculation(&formula)
    };
    let mut parameter_refs = extract_referenced_parameters(&formula);
    for raw_parameter in attribute(calculation, "size-parameter")
        .unwrap_or("")
        .split(',')
    {
        parameter_refs.extend(extract_referenced_parameters(raw_parameter));
    }
    Ok(Some(CalculatedField {
        name: name.to_owned(),
        caption: attribute(column, "caption").unwrap_or(name).to_owned(),
        datatype: attribute(column, "datatype").unwrap_or("string").to_owned(),
        calc_type,
        referenced_columns: extract_referenced_columns(&formula),
        is_used: false,
        complexity_score: calculate_complexity(&formula, calc_type),
        source_datasource: Some(datasource_name.to_owned()),
        used_by_worksheets: Vec::new(),
        referenced_parameters: sorted_unique(parameter_refs),
        formula,
    }))
}

fn check_depth(document: &Document<'_>) -> Result<(), &'static str> {
    let mut pending = vec![(document.root(), 1usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_XML_DEPTH {
            return Err("xml_depth_budget");
        }
        for child in node.children() {
            pending.push((child, depth + 1));
        }
    }
    Ok(())
}

pub fn extract_calculations(
    file_path: &str,
    xml: &str,
) -> Result<WorkbookCalculations, &'static str> {
    let document = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES as u32,
            entity_resolver: None,
        },
    )
    .map_err(|err| match err {
        roxmltree::Error::NodesLimitReached => "xml_node_budget",
        _ => "invalid_xml",
    })?;
    check_depth(&document)?;

    let root = document.root_element();
    let mut result = WorkbookCalculations::new(file_path);
    let usage_data = extract_worksheet_field_usage(root);
    result.worksheet_field_usage = usage_data.field_usage.clone();
    result.parameter_filter_usage = extract_parameter_filter_usage(root);
    let mut seen_calculations = HashSet::new();
    let mut seen_parameters = HashSet::new();

    for container in descendants_named(root, "datasources") {
        for datasource in children_named(container, "datasource") {
            let datasource_name = attribute(datasource, "name").unwrap_or("");
            if datasource_name.contains("Parameters") {
                for column in descendants_named(datasource, "column") {
                    if let Some(parameter) =
                        parse_parameter(column, datasource_name, &mut seen_parameters)
                    {
                        result.parameters.push(parameter);
                    }
                }
                continue;
            }
            for column in descendants_named(datasource, "column") {
                if let Some(calculation) =
                    parse_calculation(column, datasource_name, &mut seen_calculations)?
                {
                    result.calculated_fields.push(calculation);
                }
            }
        }
    }

    assign_worksheet_usage(&mut result, &usage_data);
    result
        .calculated_fields
        .sort_by_key(|calculation| std::cmp::Reverse(calculation.complexity_score));
    Ok(result)
}

fn formula_preview(formula: &str) -> String {
    if formula.chars().count() <= 80 {
        formula.to_owned()
    } else {
        let head: String = formula.chars().take(77).collect();
        format!("{head}...")
    }
}

fn join_first(values: &[String], limit: usize) -> String {
    values
        .iter()
        .take(limit)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn generate_calculation_report(analysis: &WorkbookCalculations) -> String {
    let mut lines = Vec::new();
    let heavy = "=".repeat(60);
    let light = "-".repeat(40);
    lines.push(heavy.clone());
    lines.push("ANÁLISIS DE CAMPOS CALCULADOS - BI Bridge Studio".to_owned());
    lines.push(heavy);
    lines.push(format!("Archivo: {}", analysis.file_path));
    lines.push(format!(
        "Total Calculados: {}",
        analysis.calculated_fields.len()
    ));
    lines.push(format!(
        "  - Condicionales (IF/CASE): {}",
        analysis.count_of(CalculationType::Conditional)
    ));
    lines.push(format!(
        "  - LOD (FIXED/INCLUDE): {}",
        analysis.count_of(CalculationType::Lod)
    ));
    lines.push(format!(
        "  - Table Calcs: {}",
        analysis.count_of(CalculationType::TableCalc)
    ));
    lines.push(format!("Parámetros: {}", analysis.parameters.len()));
    lines.push(String::new());
    lines.push(light.clone());
    lines.push("TOP 10 MÁS COMPLEJOS (priorizar migración):".to_owned());
    lines.push(light.clone());

    let mut ranked: Vec<&CalculatedField> = analysis.calculated_fields.iter().collect();
    ranked.sort_by_key(|calculation| std::cmp::Reverse(calculation.complexity_score));

    for calculation in ranked.into_iter().take(10) {
        lines.push(format!("\n📊 {}", calculation.caption));
        lines.push(format!(
            "   Tipo: {} | Complejidad: {}/10",
            calculation.calc_type.as_str(),
            calculation.complexity_score
        ));
        lines.push(format!(
            "   Fórmula: {}",
            formula_preview(&calculation.formula)
        ));
        if !calculation.referenced_columns.is_empty() {
            lines.push(format!(
                "   Referencias: {}",
                join_first(&calculation.referenced_columns, 5)
            ));
        }
    }

    if !analysis.parameters.is_empty() {
        lines.push(format!("\n{light}"));
        lines.push("PARÁMETROS:".to_owned());
        lines.push(light);
        for parameter in &analysis.parameters {
            lines.push(format!("\n🎛️ {}", parameter.caption));
            lines.push(format!("   Tipo: {}", parameter.datatype));
            if let Some(default_value) = &parameter.default_value
                && !default_value.is_empty()
            {
                lines.push(format!("   Default: {default_value}"));
            }
            if !parameter.allowable_values.is_empty() {
                lines.push(format!(
                    "   Valores: {}...",
                    join_first(&parameter.allowable_values, 5)
                ));
            }
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaced_attributes_do_not_replace_plain_ones() {
        let document = Document::parse(
            r#"<column xmlns:user="u" user:name="wrong" user:caption="wrong" name="right"/>"#,
        )
        .unwrap();
        let node = document.root_element();
        assert_eq!(attribute(node, "name"), Some("right"));
        assert_eq!(attribute(node, "caption"), None);
    }

    #[test]
    fn same_named_calculations_across_datasources_keep_formulas_and_sheet_attribution() {
        let xml = concat!(
            r#"<workbook><datasources>"#,
            r#"<datasource name="ds_a" caption="Sales">"#,
            r#"<column name="[Calculation_1]" caption="Margin A" datatype="real">"#,
            r#"<calculation formula="SUM([Sales])"/>"#,
            r#"</column>"#,
            r#"</datasource>"#,
            r#"<datasource name="ds_b" caption="Finance">"#,
            r#"<column name="[Calculation_1]" caption="Margin B" datatype="real">"#,
            r#"<calculation formula="AVG([Profit])"/>"#,
            r#"</column>"#,
            r#"</datasource>"#,
            r#"</datasources><worksheets>"#,
            r#"<worksheet name="SheetA">"#,
            r#"<datasources><datasource name="ds_a"/><datasource name="ds_b"/></datasources>"#,
            r#"<datasource-dependencies datasource="ds_a"><column name="[Calculation_1]"/></datasource-dependencies>"#,
            r#"</worksheet>"#,
            r#"<worksheet name="SheetB">"#,
            r#"<datasources><datasource name="ds_a"/><datasource name="ds_b"/></datasources>"#,
            r#"<rows>[Calculation_1]</rows>"#,
            r#"<t ref="[ds_b].[sum:Calculation_1:qk]"/>"#,
            r#"</worksheet>"#,
            r#"</worksheets></workbook>"#,
        );
        let analysis = extract_calculations("multi.twb", xml).unwrap();
        assert_eq!(analysis.calculated_fields.len(), 2);
        let calc_a = analysis
            .calculated_fields
            .iter()
            .find(|c| c.source_datasource.as_deref() == Some("ds_a"))
            .unwrap();
        let calc_b = analysis
            .calculated_fields
            .iter()
            .find(|c| c.source_datasource.as_deref() == Some("ds_b"))
            .unwrap();
        assert_eq!(calc_a.formula, "SUM([Sales])");
        assert_eq!(calc_a.used_by_worksheets, vec!["SheetA"]);
        assert!(calc_a.is_used);
        assert_eq!(calc_b.formula, "AVG([Profit])");
        assert_eq!(calc_b.used_by_worksheets, vec!["SheetB"]);
        assert!(calc_b.is_used);
    }

    #[test]
    fn report_ranks_highest_complexity_past_position_ten_and_preserves_ties() {
        let mut analysis = WorkbookCalculations::new("unsorted.twb");
        for i in 0..10 {
            analysis.calculated_fields.push(CalculatedField {
                name: format!("c{i}"),
                caption: format!("Low {i}"),
                formula: "[A]".to_owned(),
                datatype: "real".to_owned(),
                calc_type: CalculationType::Simple,
                referenced_columns: Vec::new(),
                is_used: false,
                complexity_score: 2,
                source_datasource: None,
                used_by_worksheets: Vec::new(),
                referenced_parameters: Vec::new(),
            });
        }
        analysis.calculated_fields.push(CalculatedField {
            name: "c10".to_owned(),
            caption: "Peak First".to_owned(),
            formula: "WINDOW_SUM(SUM([A]))".to_owned(),
            datatype: "real".to_owned(),
            calc_type: CalculationType::TableCalc,
            referenced_columns: Vec::new(),
            is_used: false,
            complexity_score: 10,
            source_datasource: None,
            used_by_worksheets: Vec::new(),
            referenced_parameters: Vec::new(),
        });
        analysis.calculated_fields.push(CalculatedField {
            name: "c11".to_owned(),
            caption: "Peak Second".to_owned(),
            formula: "WINDOW_AVG(SUM([A]))".to_owned(),
            datatype: "real".to_owned(),
            calc_type: CalculationType::TableCalc,
            referenced_columns: Vec::new(),
            is_used: false,
            complexity_score: 10,
            source_datasource: None,
            used_by_worksheets: Vec::new(),
            referenced_parameters: Vec::new(),
        });
        let report = generate_calculation_report(&analysis);
        let pos_first = report.find("📊 Peak First").unwrap();
        let pos_second = report.find("📊 Peak Second").unwrap();
        let pos_low0 = report.find("📊 Low 0").unwrap();
        assert!(pos_first < pos_second);
        assert!(pos_second < pos_low0);
        assert!(!report.contains("📊 Low 8"));
        assert!(!report.contains("📊 Low 9"));
    }

    #[test]
    fn quoted_literals_and_comments_do_not_trigger_dependencies_or_classification() {
        assert_eq!(
            classify_calculation("'SUM([Ghost])'"),
            CalculationType::Simple
        );
        assert_eq!(
            classify_calculation(r#""IF [Fake] THEN 1 END""#),
            CalculationType::Simple
        );
        assert_eq!(
            classify_calculation("// WINDOW_SUM([Ghost])\n[Real] + 1"),
            CalculationType::Simple
        );
        assert!(extract_referenced_columns("'SUM([Ghost])'").is_empty());
        assert_eq!(
            extract_referenced_columns("'It''s [Ghost]' + [Real]"),
            vec!["Real"]
        );
        assert!(extract_referenced_parameters("'[Parameters].[Ghost]'").is_empty());
        assert_eq!(
            extract_referenced_parameters("'[Parameters].[Ghost]' + [Parameters].[Real]"),
            vec!["Real"]
        );
    }
}
