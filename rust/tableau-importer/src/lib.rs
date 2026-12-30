use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_pycompat::strip_brackets;
use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod accumulated;
mod along;
mod reference_lines;
mod selection;
mod sets;
mod shares;
mod styles;

use along::{Along, Calculations, Kind, Spec};
use selection::{CONDITION_FILTER, MIXED_FILTER, Selection};
use shares::{Share, View};

pub const PROTOCOL: &str = "dataviz.tableau_import.v1";
pub const MAX_XML_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = MAX_XML_BYTES * 6 + 65536;
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;
const MAX_NODES: u32 = 4_000_000;
const MAX_DEPTH: usize = 64;
const MAX_SCALAR_BYTES: usize = 1024 * 1024;
const MAX_VISITS: usize = 40_000_000;
const LINK_TAG: &str = "datasource-relationship";
type Result<T> = std::result::Result<T, &'static str>;
type Object = Map<String, Value>;

fn elements<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(Node::is_element)
}

fn is_relation_tag(name: &str) -> bool {
    name == "relation" || name.ends_with("...relation")
}

fn tag<'a>(n: Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn attribute<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.namespace().is_none() && attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn attr<'a>(n: Node<'a, '_>, key: &str) -> &'a str {
    attribute(n, key).unwrap_or("")
}

fn nested_index(parent: &str, position: usize) -> String {
    parent
        .parse::<usize>()
        .ok()
        .and_then(|parent| parent.checked_mul(100)?.checked_add(position))
        .map_or_else(
            || format!("{parent}{position:02}"),
            |index| index.to_string(),
        )
}

fn first<'a>(n: Node<'a, '_>, keys: &[&str], fallback: &'a str) -> &'a str {
    keys.iter()
        .map(|key| attr(n, key))
        .find(|value| !value.is_empty())
        .unwrap_or(fallback)
}

fn text(n: Node<'_, '_>) -> String {
    n.children()
        .take_while(|child| !child.is_element())
        .filter(Node::is_text)
        .filter_map(|child| child.text())
        .collect()
}

fn manual_order(sort: Node<'_, '_>) -> Vec<String> {
    let listed: Vec<String> = child(sort, "dictionary")
        .into_iter()
        .flat_map(elements)
        .filter(|n| tag(*n) == "bucket")
        .map(|n| text_of(n).to_owned())
        .collect();
    let is_short = |value: &String| value.len() <= MAX_LAYER_TEXT;
    if listed.len() > MAX_ORDER || !listed.iter().all(is_short) {
        return Vec::new();
    }
    listed
}

fn spoken(run: &str) -> &str {
    match run.strip_prefix('\u{c6}') {
        Some(rest) if rest.starts_with(char::is_whitespace) => rest,
        _ => run,
    }
}

fn text_of<'a>(n: Node<'a, '_>) -> &'a str {
    n.text().unwrap_or("").trim()
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    elements(n)
        .find(|node| tag(*node) == name && node.tag_name().namespace().is_none())
        .or_else(|| elements(n).find(|node| tag(*node) == name))
}

fn declared_week_start(datasource: Node<'_, '_>) -> Option<&'static str> {
    let start = attr(child(datasource, "date-options")?, "start-of-week");
    WEEKDAYS
        .into_iter()
        .find(|day| start.eq_ignore_ascii_case(day))
}

fn direct_text(n: Node<'_, '_>, name: &str) -> String {
    let plain = elements(n)
        .find(|node| tag(*node) == name && node.tag_name().namespace().is_none())
        .map(text)
        .unwrap_or_default();
    if !plain.is_empty() {
        return plain.to_owned();
    }
    elements(n)
        .find(|node| tag(*node) == name)
        .map(text)
        .unwrap_or_default()
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}

fn id(path: &[&str]) -> Result<String> {
    if path.iter().any(|segment| segment.is_empty()) {
        return Err("invalid_identity");
    }
    let mut digest = Sha256::new();
    digest.update(b"tableau");
    for segment in path {
        digest.update(b"\x1f");
        digest.update(segment.as_bytes());
    }
    Ok(format!("sn_{:x}", digest.finalize())[..19].to_owned())
}

fn pystr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(number) if number.is_f64() => {
            let rendered = format!("{:?}", number.as_f64().unwrap_or_default());
            match rendered.split_once('e') {
                Some((mantissa, exponent)) => match exponent.parse::<i32>() {
                    Ok(exponent) => format!("{mantissa}e{exponent:+03}"),
                    Err(_) => rendered,
                },
                None => rendered,
            }
        }
        _ => v.to_string(),
    }
}

const DATE_PARTS: [(&str, &str, &str, &str); 15] = [
    ("yr", "year", "Year of", "YEAR({})"),
    ("qr", "quarter", "Quarter of", "QUARTER({})"),
    ("mn", "month", "Month of", "MONTH({})"),
    ("dy", "day", "Day of", "DAY({})"),
    ("hr", "hour", "Hour of", "DATEPART('hour', {})"),
    ("mi", "minute", "Minute of", "DATEPART('minute', {})"),
    ("sc", "second", "Second of", "DATEPART('second', {})"),
    ("tyr", "year start", "Year of", "DATETRUNC('year', {})"),
    (
        "tqr",
        "quarter start",
        "Quarter of",
        "DATETRUNC('quarter', {})",
    ),
    ("tmn", "month start", "Month of", "DATETRUNC('month', {})"),
    ("my", "month start", "Month of", "DATETRUNC('month', {})"),
    (
        "twk",
        "week start",
        "Week of",
        "DATETRUNC('week', {}, '<start>')",
    ),
    ("tdy", "date", "Day of", "DATETRUNC('day', {})"),
    ("mdy", "date", "Day of", "DATETRUNC('day', {})"),
    ("md", "date", "Day of", "DATETRUNC('day', {})"),
];
const WEEKDAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];
const AGGREGATED_FILTER: &str = "filters on an aggregated value are not applied";
const JOINED_FILTER: &str = "filters that combine the members of several fields in other ways than all of them are not applied";
const EMPTY_VALUES_FILTER: &str =
    "filters that keep or drop the empty values of this kind of field are not applied";
const TABLE_OWNER: &str = "[__tableau_internal_object_id__].[";
const UNREAD_ROW_COUNT: &str = "COUNT_ROWS()";
const AGGREGATES: [&str; 16] = [
    "attr", "avg", "cnt", "cntd", "count", "ctd", "max", "med", "median", "min", "std", "stp",
    "sum", "usr", "var", "vrp",
];
const READ_CHANNELS: [&str; 9] = [
    "color",
    "detail",
    "geometry",
    "label",
    "lod",
    "path",
    "size",
    "text",
    "wedge-size",
];
const MAX_LAYERS: usize = 64;
const MAX_LAYER_PILLS: usize = 64;
const MAX_LAYER_TEXT: usize = 1024;
const MAX_ORDER: usize = 40;

const ACTION_TAGS: [(&str, &str); 4] = [
    ("action", ""),
    ("edit-group-action", "set"),
    ("edit-parameter-action", "parameter"),
    ("nav-action", "navigation"),
];

fn plain_tag<'a>(n: Node<'a, '_>) -> &'a str {
    let name = tag(n);
    name.strip_prefix("_.fcp.")
        .and_then(|name| name.split_once("..."))
        .map_or(name, |(_, name)| name)
}

fn is_table_column(n: Node<'_, '_>) -> bool {
    plain_tag(n) == "column" && attr(n, "datatype") == "table" && !attr(n, "name").is_empty()
}

fn is_counted(table: Node<'_, '_>) -> bool {
    let name = strip_brackets(attr(table, "name"));
    let id = name.rsplit_once('_').map_or(name, |(_, id)| id);
    let text = table.document().input_text();
    text.contains(&format!("{id}:")) || text.contains(&format!("{id}])"))
}

fn is_dimension_pill(pill: &str) -> bool {
    let pill = pill.rsplit_once("].[").map_or(pill, |(_, pill)| pill);
    pill.split_once(':')
        .is_some_and(|(prefix, _)| !prefix.is_empty() && !AGGREGATES.contains(&prefix))
}

fn short_pills(pills: Vec<String>) -> Vec<String> {
    pills
        .into_iter()
        .filter(|pill| pill.len() <= MAX_LAYER_TEXT)
        .take(MAX_LAYER_PILLS)
        .collect()
}

fn is_virtual_pill(pill: &str) -> bool {
    pill.starts_with(':')
        || pill.ends_with("(generated)")
        || ["Measure Values", "Multiple Values"].contains(&pill)
}

struct Blend<'a> {
    primary: &'a str,
    sources: Vec<&'a str>,
}

#[derive(Default)]
struct Windows<'a> {
    names: HashMap<String, String>,
    positions: HashMap<(&'a str, &'a str), usize>,
    hidden: HashSet<(&'a str, &'a str)>,
}

fn is_bin_number(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && text.bytes().any(|byte| (b'1'..=b'9').contains(&byte))
        && text.matches('.').count() < 2
}

fn bin_formula(calc: Node<'_, '_>) -> Option<String> {
    let field = attr(calc, "formula");
    if attr(calc, "class") != "bin" || !field.starts_with('[') {
        return None;
    }
    let size = [attr(calc, "size"), attr(calc, "size-parameter")]
        .into_iter()
        .find(|size| is_bin_number(size) || size.starts_with('['))?;
    let peg = attr(calc, "peg");
    Some(if is_bin_number(peg.trim_start_matches('-')) {
        format!("FLOOR(({field} - ({peg})) / {size}) * {size} + ({peg})")
    } else {
        format!("FLOOR({field} / {size}) * {size}")
    })
}

impl<'a> Windows<'a> {
    fn read(root: Node<'a, '_>) -> Self {
        let mut windows = Self::default();
        for (position, window) in child(root, "windows")
            .into_iter()
            .flat_map(elements)
            .enumerate()
        {
            let key = (attr(window, "class"), attr(window, "name"));
            if attr(window, "hidden").eq_ignore_ascii_case("true") {
                windows.hidden.insert(key);
            }
            if let Some(id) = child(window, "simple-id") {
                windows
                    .names
                    .insert(attr(id, "uuid").to_uppercase(), key.1.to_owned());
            }
            windows.positions.entry(key).or_insert(position);
        }
        windows
    }

    fn arrange(&self, class: &str, mut pages: Vec<Value>) -> Vec<Value> {
        pages.sort_by_key(|page| {
            let key = (class, page["name"].as_str().unwrap_or(""));
            self.positions.get(&key).copied().unwrap_or(usize::MAX)
        });
        for page in &mut pages {
            if self
                .hidden
                .contains(&(class, page["name"].as_str().unwrap_or("")))
            {
                page["attributes"]["hidden_window"] = json!(true);
            }
        }
        pages
    }
}

fn filter_literal(value: Value) -> Value {
    if value == "%null%" {
        return Value::Null;
    }
    let Some(date) = value
        .as_str()
        .and_then(|text| text.strip_prefix('#')?.strip_suffix('#'))
    else {
        return value;
    };
    json!(date.strip_suffix(" 00:00:00").unwrap_or(date))
}

fn dated_member(prefix: &str, value: Value) -> Value {
    let packed = match (
        prefix,
        value.as_u64().filter(|number| *number < 100_000_000),
    ) {
        ("my", Some(month)) => month * 100 + 1,
        ("mdy", Some(day)) => day,
        _ => return value,
    };
    let (year, month, day) = (packed / 10_000, packed / 100 % 100, packed % 100);
    let is_date =
        (1_000..10_000).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day);
    if is_date {
        json!(format!("{year}-{month:02}-{day:02}"))
    } else {
        value
    }
}

fn joined_levels<'a, 'i>(n: Node<'a, 'i>) -> Option<Vec<Node<'a, 'i>>> {
    let only = |n: Node<'a, 'i>| {
        let mut parts = elements(n).filter(|n| tag(*n) == "groupfilter");
        parts.next().filter(|_| parts.next().is_none())
    };
    let mut root = only(n);
    while let Some(at) = root.filter(|n| attr(*n, "function") == "reorder-dimensionality") {
        root = only(at);
    }
    let root = root.filter(|n| attr(*n, "function") == "crossjoin")?;
    let mut levels = HashSet::new();
    let mut parts = Vec::new();
    for part in elements(root) {
        let mut found = HashSet::new();
        let mut has_members = false;
        let mut has_all = false;
        for n in part.descendants().filter(Node::is_element) {
            let function = attr(n, "function");
            if function == "union" && attr(n, "level").is_empty() {
                continue;
            }
            if attr(n, "level").is_empty() || !["member", "level-members"].contains(&function) {
                return None;
            }
            found.insert(attr(n, "level"));
            has_members |= function == "member";
            has_all |= function == "level-members";
        }
        let level = found.iter().next().filter(|_| found.len() == 1)?;
        if !levels.insert(*level) || (has_members && has_all) {
            return None;
        }
        if has_members {
            parts.push(part);
        }
    }
    let is_exclusive = n.descendants().any(|n| {
        n.attributes()
            .any(|a| a.name() == "ui-enumeration" && a.value().eq_ignore_ascii_case("exclusive"))
    });
    (!is_exclusive).then_some(parts)
}

fn empty_values_formula(
    name: &str,
    column: &Value,
    choice: &str,
    operator: &Value,
    values: &Value,
) -> Option<String> {
    let property = |key: &str| column[key].as_str().unwrap_or("").to_lowercase();
    let datatype = property("datatype");
    let is_number = matches!(datatype.as_str(), "integer" | "real");
    if property("role") == "measure" && (!is_number || property("aggregation").starts_with("count"))
    {
        return None;
    }
    let empty = format!("ISNULL([{name}])");
    match choice {
        "null" => return Some(empty),
        "non-null" => return Some(format!("NOT {empty}")),
        _ => {}
    }
    let shown = if is_number {
        format!("[{name}]")
    } else if datatype == "date" {
        format!("(YEAR([{name}]) * 10000 + MONTH([{name}]) * 100 + DAY([{name}]))")
    } else {
        return None;
    };
    let bounds = values
        .as_array()?
        .iter()
        .map(|value| {
            if is_number {
                let number = value.as_number()?.to_string();
                return (!number.contains(['e', 'E'])).then_some(number);
            }
            let digits = value.as_str()?.replace('-', "");
            let is_day = value.as_str()?.len() == 10
                && digits.len() == 8
                && digits.bytes().all(|byte| byte.is_ascii_digit());
            is_day.then_some(digits)
        })
        .collect::<Option<Vec<_>>>()?;
    let range = match (operator.as_str()?, bounds.as_slice()) {
        ("between", [low, high]) => format!("({shown} >= {low} AND {shown} <= {high})"),
        ("gte", [low]) => format!("{shown} >= {low}"),
        ("lte", [high]) => format!("{shown} <= {high}"),
        _ => return None,
    };
    Some(format!("{empty} OR {range}"))
}

struct Parser {
    window_names: RefCell<HashMap<String, String>>,
    date_fields: RefCell<BTreeSet<(String, usize)>>,
    datetime_columns: RefCell<HashMap<String, bool>>,
    shares: RefCell<BTreeMap<String, Share>>,
    alongs: RefCell<BTreeMap<String, Along>>,
    table_function: Regex,
    attribute_call: Regex,
    unrecognized: RefCell<BTreeSet<String>>,
    date_pill: Regex,
    pill_prefix: Regex,
    visits: Cell<usize>,
    output: Cell<usize>,
    fields: Regex,
    qualified: Regex,
    wildcard: Regex,
    wildcard_any: Regex,
    not: Regex,
    security: Regex,
    unescape: Regex,
    integer: Regex,
    float: Regex,
}

impl Parser {
    fn new() -> Result<Self> {
        let re = |pattern| Regex::new(pattern).map_err(|_| "internal");
        Ok(Self {
            window_names: RefCell::default(),
            date_fields: RefCell::default(),
            datetime_columns: RefCell::default(),
            shares: RefCell::default(),
            alongs: RefCell::default(),
            table_function: re(
                r"(?i)\b(RUNNING_[A-Z]+|WINDOW_[A-Z]+|RANK(?:_[A-Z]+)?|LOOKUP|INDEX|SIZE|FIRST|LAST|TOTAL|PREVIOUS_VALUE|(?:SCRIPT|MODEL)_[A-Z_]+)\s*\(",
            )?,
            attribute_call: re(r"(?i)\bATTR\s*\(\s*\[([^\[\]]+)\]\s*\)")?,
            unrecognized: RefCell::default(),
            date_pill: re(
                r"\[(yr|qr|mn|dy|hr|mi|sc|tyr|tqr|tmn|my|twk|tdy|mdy|md):([^\[\]]+?):((?:nk|ok|qk)(?::\d+)?)\]",
            )?,
            pill_prefix: re(r"\[([A-Za-z]+):[^\[\]]+:(?:nk|ok|qk)(?::\d+)?\]\z")?,
            visits: Cell::new(0),
            output: Cell::new(0),
            fields: re(r"(?:\[[^\]]+\]\.)?\[((?:[^\]]|\]\])+)\]")?,
            qualified: re(r"\[([^\]]+)\]\.\[((?:[^\]]|\]\])+)\]")?,
            wildcard: re(
                r#"(?is)\A(CONTAINS|STARTSWITH|ENDSWITH)\s*\(\s*(?:STR\s*\(\s*\[[^\]]+\]\s*\)|\[[^\]]+\])\s*,\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')\s*\)\z"#,
            )?,
            wildcard_any: re(r"(?i)\b(CONTAINS|STARTSWITH|ENDSWITH)\s*\(")?,
            not: re(r"(?i)^\s*NOT\s+")?,
            security: re(
                r"(?i)\b(?:ISCURRENTUSER|ISMEMBEROF|USERNAME|FULLNAME|USERDOMAIN|USERATTRIBUTE)\s*\(",
            )?,
            unescape: re(r#"\\(['"\\])"#)?,
            integer: re(r"\A[+-]?[0-9](?:_?[0-9])*\z")?,
            float: re(
                r"(?i)\A[+-]?(?:(?:[0-9](?:_?[0-9])*)?(?:\.(?:[0-9](?:_?[0-9])*)?)|[0-9](?:_?[0-9])*)(?:e[+-]?[0-9](?:_?[0-9])*)?\z",
            )?,
        })
    }

    fn charge(&self, bytes: usize) -> Result<()> {
        let next = self.output.get().saturating_add(bytes);
        if next > MAX_OUTPUT_BYTES {
            return Err("output_limit");
        }
        self.output.set(next);
        Ok(())
    }

    fn walk<'a, 'i>(&self, n: Node<'a, 'i>) -> Result<Vec<Node<'a, 'i>>> {
        let mut result = Vec::new();
        for node in n.descendants() {
            let count = self.visits.get() + 1;
            if count > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(count);
            if node.is_element() {
                result.push(node);
            }
        }
        Ok(result)
    }

    fn attrs(&self, n: Node<'_, '_>) -> Result<Object> {
        let mut attrs = Object::new();
        for a in n.attributes() {
            self.charge(
                32 + 6 * (a.name().len() + a.namespace().unwrap_or("").len() + a.value().len()),
            )?;
            let key = match a.namespace() {
                Some(ns) => format!("{{{ns}}}{}", a.name()),
                None => a.name().to_owned(),
            };
            attrs.insert(key, json!(a.value()));
        }
        Ok(attrs)
    }

    fn known_structure(
        &self,
        root: Node<'_, '_>,
        allowed: &[&str],
        retained: &[&str],
    ) -> Result<()> {
        let mut pending = vec![root];
        while let Some(n) = pending.pop() {
            let visits = self.visits.get() + 1;
            if visits > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(visits);
            if retained.contains(&tag(n)) {
                continue;
            }
            if !allowed.contains(&tag(n)) {
                self.unrecognized
                    .borrow_mut()
                    .insert(format!("{}/{}", tag(root), tag(n)));
                continue;
            }
            pending.extend(elements(n));
        }
        Ok(())
    }

    fn raw(&self, n: Node<'_, '_>) -> Result<Value> {
        self.charge(64 + 6 * (tag(n).len() + text(n).len()))?;
        let mut raw = Object::new();
        raw.insert("tag".into(), json!(tag(n)));
        let attrs = self.attrs(n)?;
        if !attrs.is_empty() {
            raw.insert("attrib".into(), attrs.into());
        }
        if !text(n).trim().is_empty() {
            raw.insert("text".into(), json!(text(n).trim()));
        }
        let children = elements(n)
            .map(|c| self.raw(c))
            .collect::<Result<Vec<_>>>()?;
        if !children.is_empty() {
            raw.insert("children".into(), children.into());
        }
        Ok(raw.into())
    }

    fn node(
        &self,
        path: &[&str],
        classification: (&str, &str),
        name: &str,
        attrs: Object,
        raw: Value,
        children: Vec<Value>,
    ) -> Result<Value> {
        let (kind, origin_tag) = classification;
        self.charge(256 + 6 * (name.len() + origin_tag.len()))?;
        Ok(
            json!({"node_id": id(path)?, "kind": kind, "origin_kind": "tableau", "origin_tag": origin_tag, "name": name, "attributes": attrs, "raw_payload": raw, "children": children}),
        )
    }

    fn unknown(&self, n: Node<'_, '_>, owner: &str, name: &str, index: usize) -> Result<Value> {
        self.node(
            &[owner, name, tag(n), &index.to_string()],
            ("unknown", tag(n)),
            tag(n),
            self.attrs(n)?,
            self.raw(n)?,
            vec![],
        )
    }

    fn dated(&self, reference: &str, with_year: bool) -> String {
        self.date_pill
            .replace_all(reference, |pill: &regex::Captures<'_>| {
                let part = DATE_PARTS.iter().position(|part| part.0 == &pill[1]);
                match part.filter(|_| with_year || &pill[1] != "yr") {
                    Some(part) => {
                        let name = format!("{} ({})", &pill[2], DATE_PARTS[part].1);
                        if matches!(&pill[1], "hr" | "mi" | "sc") {
                            let columns = self.datetime_columns.borrow();
                            if columns.get(&pill[2]) != Some(&true) || columns.contains_key(&name) {
                                return pill[0].to_owned();
                            }
                        }
                        self.date_fields
                            .borrow_mut()
                            .insert((pill[2].to_owned(), part));
                        format!("[none:{name}:{}]", &pill[3])
                    }
                    None => pill[0].to_owned(),
                }
            })
            .into_owned()
    }

    fn share_columns(&self, datasource: &str, columns: &[Value]) -> Result<Vec<Value>> {
        let find = |name: &str| {
            columns.iter().find(|column| {
                column["name"]
                    .as_str()
                    .is_some_and(|column| strip_brackets(column) == name)
            })
        };
        let mut derived = Vec::new();
        for (name, share) in self.shares.borrow().iter() {
            let Some(source) = find(&share.base) else {
                continue;
            };
            if find(name).is_some() || share.over.iter().any(|field| find(field).is_none()) {
                continue;
            }
            let title = source["attributes"]["caption"]
                .as_str()
                .filter(|title| !title.is_empty())
                .unwrap_or(&share.base);
            let name = format!("[{name}]");
            let attrs = json!({
                "caption": share.caption(title),
                "datatype": "real",
                "default-format": "p0.00%",
                "formula": share.formula(),
                "name": name,
                "role": "measure",
                "type": "quantitative",
            });
            derived.push(self.node(
                &["datasource", datasource, "share", &name],
                ("calculation", "calculation"),
                &name,
                attrs.as_object().cloned().ok_or("internal")?,
                Value::Null,
                vec![],
            )?);
        }
        Ok(derived)
    }

    fn along_columns(&self, datasource: &str, columns: &[Value]) -> Result<Vec<Value>> {
        let find = |name: &str| {
            columns.iter().find(|column| {
                column["name"]
                    .as_str()
                    .is_some_and(|column| strip_brackets(column) == name)
            })
        };
        let mut derived = Vec::new();
        for (name, along) in self.alongs.borrow().iter() {
            let Some(source) = find(&along.base) else {
                continue;
            };
            if find(name).is_some() || along.fields.iter().any(|field| find(field).is_none()) {
                continue;
            }
            let given = |key: &str| {
                source["attributes"][key]
                    .as_str()
                    .filter(|text| !text.is_empty())
            };
            let title = given("caption").unwrap_or(&along.base);
            let is_calculation = along.kind == Kind::Calculation;
            let copied = |key: &str, usual: &'static str| {
                given(key)
                    .filter(|_| is_calculation)
                    .unwrap_or(usual)
                    .to_owned()
            };
            let format = match along.kind {
                Kind::Percent => "p0.00%",
                Kind::Place => "",
                Kind::Value | Kind::Calculation => given("default-format").unwrap_or(""),
            };
            let name = format!("[{name}]");
            let mut attrs = Object::new();
            attrs.insert(
                "caption".into(),
                json!(format!("{}{title}", along.operation)),
            );
            attrs.insert("datatype".into(), json!(copied("datatype", "real")));
            if !format.is_empty() {
                attrs.insert("default-format".into(), json!(format));
            }
            attrs.insert("formula".into(), json!(along.formula));
            attrs.insert("name".into(), json!(name));
            attrs.insert("role".into(), json!("measure"));
            attrs.insert("type".into(), json!(copied("type", "quantitative")));
            derived.push(self.node(
                &["datasource", datasource, "along", &name],
                ("calculation", "calculation"),
                &name,
                attrs,
                Value::Null,
                vec![],
            )?);
        }
        Ok(derived)
    }

    fn row_count(&self, n: Node<'_, '_>, datasource: &str) -> Result<Value> {
        let mut attrs = self.attrs(n)?;
        let name = attr(n, "name");
        let caption = first(n, &["caption"], strip_brackets(name));
        attrs.insert("caption".into(), json!(format!("Count of {caption}")));
        attrs.insert("counted_table".into(), json!(caption));
        attrs.insert("datatype".into(), json!("integer"));
        attrs.insert("role".into(), json!("measure"));
        attrs.insert("type".into(), json!("quantitative"));
        let is_only = n
            .parent()
            .into_iter()
            .flat_map(elements)
            .filter(|n| is_table_column(*n))
            .all(|other| attr(other, "name") == name);
        let formula = if is_only { "1" } else { UNREAD_ROW_COUNT };
        attrs.insert("formula".into(), json!(formula));
        self.node(
            &["datasource", datasource, "row count", name],
            ("calculation", "calculation"),
            name,
            attrs,
            Value::Null,
            vec![],
        )
    }

    fn date_columns(
        &self,
        datasource: &str,
        week_start: &str,
        columns: &[Value],
    ) -> Result<Vec<Value>> {
        let mut derived = Vec::new();
        let mut names = HashSet::new();
        for (base, part) in self.date_fields.borrow().iter() {
            let (_, label, caption, formula) = DATE_PARTS[*part];
            let name = format!("[{base} ({label})]");
            let is_named = |column: &&Value, name: &str| {
                column["name"]
                    .as_str()
                    .is_some_and(|column| strip_brackets(column) == strip_brackets(name))
            };
            let Some(source) = columns.iter().find(|column| is_named(column, base)) else {
                continue;
            };
            if columns.iter().any(|column| is_named(&column, &name)) || !names.insert(name.clone())
            {
                continue;
            }
            let title = source["attributes"]["caption"]
                .as_str()
                .filter(|title| !title.is_empty())
                .unwrap_or(base);
            let datatype = if formula.starts_with("DATETRUNC") {
                "date"
            } else {
                "integer"
            };
            let formula = formula
                .replace("{}", &format!("[{base}]"))
                .replace("<start>", week_start);
            let attrs = json!({
                "caption": format!("{caption} {title}"),
                "datatype": datatype,
                "formula": formula,
                "name": name,
                "role": "dimension",
                "type": "ordinal",
            });
            derived.push(self.node(
                &["datasource", datasource, "date part", &name],
                ("calculation", "calculation"),
                &name,
                attrs.as_object().cloned().ok_or("internal")?,
                Value::Null,
                vec![],
            )?);
        }
        Ok(derived)
    }

    fn choose_empty_values(&self, children: &mut [Value]) -> Result<()> {
        let clean = |name: &str| strip_brackets(name).to_owned();
        let mut columns: HashMap<(String, String), Value> = HashMap::new();
        for datasource in children.iter().filter(|n| n["kind"] == "datasource") {
            let owner = datasource["name"].as_str().unwrap_or("");
            for column in datasource["children"].as_array().into_iter().flatten() {
                if matches!(column["kind"].as_str(), Some("field" | "calculation")) {
                    let name = clean(column["name"].as_str().unwrap_or(""));
                    columns.insert((owner.to_owned(), name), column["attributes"].clone());
                }
            }
        }
        let mut derived: Vec<(String, String, Value)> = Vec::new();
        let filters = children
            .iter_mut()
            .filter(|n| n["kind"] == "page")
            .filter_map(|page| page["children"].as_array_mut())
            .flatten()
            .filter(|n| n["kind"] == "filter");
        for filter in filters {
            let Some(attrs) = filter["attributes"].as_object_mut() else {
                continue;
            };
            let Some(choice) = attrs.remove("empty_values") else {
                continue;
            };
            let choice = choice.as_str().unwrap_or("").to_owned();
            let operator = attrs.remove("operator").unwrap_or_default();
            let values = attrs.remove("values").unwrap_or_default();
            attrs.remove("filter_kind");
            let source = filter["name"].as_str().unwrap_or("").to_owned();
            let target = self.qualified.captures(&source).and_then(|found| {
                let (_, pill) = found[2].split_once(':')?;
                let (name, _) = pill.rsplit_once(':')?;
                Some((found[1].to_owned(), name.to_owned()))
            });
            let formula = target.as_ref().and_then(|target| {
                let column = columns.get(target)?;
                empty_values_formula(&target.1, column, &choice, &operator, &values)
            });
            let (Some((datasource, base)), Some(formula)) = (target, formula) else {
                filter["attributes"]["manual_reason"] = json!(EMPTY_VALUES_FILTER);
                continue;
            };
            let known = derived
                .iter()
                .find(|(owner, _, column)| {
                    *owner == datasource && column["attributes"]["formula"] == formula.as_str()
                })
                .map(|(_, name, _)| name.clone());
            let name = if let Some(name) = known {
                name
            } else {
                let label = match choice.as_str() {
                    "null" => "empty",
                    "non-null" => "not empty",
                    _ => "range or empty",
                };
                let mut name = format!("{base} ({label})");
                let mut index = 1;
                while columns.contains_key(&(datasource.clone(), name.clone())) {
                    index += 1;
                    name = format!("{base} ({label} {index})");
                }
                let title = columns[&(datasource.clone(), base.clone())]["caption"]
                    .as_str()
                    .filter(|title| !title.is_empty())
                    .unwrap_or(&base);
                let attrs = json!({
                    "caption": format!("{title} ({label})"),
                    "datatype": "boolean",
                    "formula": formula,
                    "name": format!("[{name}]"),
                    "role": "dimension",
                    "type": "nominal",
                });
                let column = self.node(
                    &["datasource", &datasource, "empty values", &name],
                    ("calculation", "calculation"),
                    &format!("[{name}]"),
                    attrs.as_object().cloned().ok_or("internal")?,
                    Value::Null,
                    vec![],
                )?;
                columns.insert((datasource.clone(), name.clone()), attrs);
                derived.push((datasource.clone(), name.clone(), column));
                name
            };
            filter["name"] = json!(format!("[{datasource}].[none:{name}:nk]"));
            filter["attributes"]["operator"] = json!("eq");
            filter["attributes"]["values"] = json!([true]);
        }
        for datasource in children.iter_mut().filter(|n| n["kind"] == "datasource") {
            let owner = datasource["name"].as_str().unwrap_or("").to_owned();
            if let Some(list) = datasource["children"].as_array_mut() {
                list.extend(
                    derived
                        .iter()
                        .filter(|(name, _, _)| *name == owner)
                        .map(|(_, _, column)| column.clone()),
                );
            }
        }
        Ok(())
    }

    fn refs(&self, s: &str) -> Vec<String> {
        unique(self.fields.captures_iter(s).map(|c| c[1].to_owned()))
    }

    fn owned_refs(&self, s: &str, blend: Option<&Blend<'_>>) -> Vec<String> {
        let Some(blend) = blend else {
            return self.refs(s);
        };
        unique(self.fields.captures_iter(s).map(|c| {
            let owner = c[0]
                .rsplit_once("].[")
                .map_or("", |(owner, _)| owner.trim_start_matches('['));
            let is_secondary = owner != blend.primary && blend.sources.contains(&owner);
            if is_secondary && !is_virtual_pill(&c[1]) {
                c[0].to_owned()
            } else {
                c[1].to_owned()
            }
        }))
    }

    fn placed<'a>(&self, table: Node<'a, '_>) -> Result<Vec<&'a str>> {
        let mut placed = Vec::new();
        for shelf in ["rows", "cols"] {
            placed.extend(child(table, shelf).map(text_of));
        }
        for n in self.walk(table)? {
            if n.parent().is_some_and(|parent| tag(parent) == "encodings") {
                placed.push(first(n, &["column", "field"], ""));
            }
        }
        Ok(placed)
    }

    fn blend<'a>(&self, table: Node<'a, '_>) -> Result<Option<Blend<'a>>> {
        let Some(view) = child(table, "view") else {
            return Ok(None);
        };
        let used: Vec<&str> = elements(view)
            .filter(|n| tag(*n) == "datasource-dependencies")
            .map(|n| attr(n, "datasource"))
            .filter(|name| !["", "Parameters"].contains(name))
            .collect();
        let mut sources: Vec<&str> = Vec::new();
        let listed = child(view, "datasources").into_iter().flat_map(elements);
        for name in listed.map(|n| attr(n, "name")).chain(used.iter().copied()) {
            if used.contains(&name) && !sources.contains(&name) {
                sources.push(name);
            }
        }
        if sources.len() < 2 {
            return Ok(None);
        }
        let placed = self.placed(table)?;
        let owns = |source: &str| {
            let owner = format!("[{source}].[");
            placed.iter().any(|pills| {
                self.fields
                    .captures_iter(pills)
                    .any(|c| c[0].starts_with(&owner) && !is_virtual_pill(&c[1]))
            })
        };
        let primary = sources.iter().copied().find(|source| owns(source));
        Ok(Some(Blend {
            primary: primary.unwrap_or(sources[0]),
            sources,
        }))
    }

    fn unplaced_links(&self, table: Node<'_, '_>, blend: &Blend<'_>) -> Result<Vec<String>> {
        let mut known: HashSet<&str> = HashSet::new();
        for pills in self.placed(table)? {
            known.extend(self.fields.find_iter(pills).map(|found| found.as_str()));
        }
        for n in self.walk(table)? {
            let is_slice = n.parent().is_some_and(|parent| tag(parent) == "slices");
            if tag(n) == "filter" {
                known.insert(attr(n, "column"));
            } else if is_slice {
                known.insert(text_of(n));
            } else if tag(n).contains("sort") {
                known.extend(n.attributes().map(|a| a.value()));
            }
        }
        let mut unplaced = Vec::new();
        for source in child(table, "view")
            .into_iter()
            .flat_map(elements)
            .filter(|n| tag(*n) == "datasource-dependencies")
        {
            let owner = attr(source, "datasource");
            if owner == blend.primary || !blend.sources.contains(&owner) {
                continue;
            }
            for n in elements(source).filter(|n| tag(*n) == "column-instance") {
                let pill = format!("[{owner}].{}", attr(n, "name"));
                if is_dimension_pill(&pill)
                    && attr(n, "type") != "quantitative"
                    && !known.contains(pill.as_str())
                {
                    unplaced.push(self.dated(&pill, false));
                }
            }
        }
        Ok(unique(unplaced))
    }

    fn blend_links(&self, all: &[Node<'_, '_>]) -> Vec<Value> {
        let mut links: Vec<Value> = Vec::new();
        for n in all.iter().filter(|n| tag(**n) == LINK_TAG) {
            let fields: Vec<Value> = n
                .descendants()
                .filter(|map| tag(*map) == "map" && !attr(*map, "key").is_empty())
                .map(|map| {
                    let [left, right] =
                        ["key", "value"].map(|key| self.dated(attr(map, key), false));
                    json!([left, right])
                })
                .collect();
            let link = json!({
                "source": attr(*n, "source"),
                "target": attr(*n, "target"),
                "fields": fields,
            });
            if !fields.is_empty() && !links.contains(&link) {
                links.push(link);
            }
        }
        links
    }

    fn link_columns(
        &self,
        all: &[Node<'_, '_>],
        children: &[Value],
        source: &str,
    ) -> Result<Vec<Value>> {
        let primaries: HashSet<&str> = children
            .iter()
            .filter(|page| {
                page["attributes"]["datasources"]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|name| name == source))
            })
            .filter_map(|page| page["attributes"]["blend"]["primary"].as_str())
            .filter(|primary| *primary != source)
            .collect();
        if primaries.is_empty() {
            return Ok(Vec::new());
        }
        let named = |c: &Value| strip_brackets(c["name"].as_str().unwrap_or("")).to_owned();
        let titled = |c: &Value| match c["attributes"]["caption"].as_str().unwrap_or("").trim() {
            "" => named(c),
            caption => caption.to_owned(),
        };
        let columns_of = |is_wanted: &dyn Fn(&str) -> bool| -> Vec<&Value> {
            children
                .iter()
                .filter(|ds| {
                    ds["kind"] == "datasource" && ds["name"].as_str().is_some_and(is_wanted)
                })
                .flat_map(|ds| ds["children"].as_array().into_iter().flatten())
                .filter(|c| matches!(c["kind"].as_str(), Some("field" | "calculation")))
                .collect()
        };
        let shared: HashSet<String> = columns_of(&|name| primaries.contains(name))
            .into_iter()
            .filter(|c| {
                let role = c["attributes"]["role"].as_str().unwrap_or("");
                !role.eq_ignore_ascii_case("measure")
            })
            .map(titled)
            .collect();
        let known: HashSet<String> = columns_of(&|name| name == source)
            .into_iter()
            .flat_map(|c| [named(c), titled(c)])
            .collect();
        let owner = format!("[{source}].[");
        let mapped: HashSet<&str> = all
            .iter()
            .filter(|n| tag(**n) == "map" && n.ancestors().any(|n| tag(n) == LINK_TAG))
            .flat_map(|n| [attr(*n, "key"), attr(*n, "value")])
            .filter_map(|pill| pill.strip_prefix(owner.as_str())?.strip_suffix(']'))
            .filter_map(|pill| pill.split_once(':')?.1.rsplit_once(':'))
            .map(|(name, _)| name)
            .collect();
        let mut added: HashSet<&str> = HashSet::new();
        let mut columns = Vec::new();
        for n in all.iter().filter(|n| {
            tag(**n) == "metadata-record"
                && attr(**n, "class") == "column"
                && n.ancestors()
                    .find(|n| tag(*n) == "datasource")
                    .is_some_and(|ds| attr(ds, "name") == source)
        }) {
            let name = child(*n, "local-name").map_or("", |at| strip_brackets(text_of(at)));
            let datatype = child(*n, "local-type").map_or("", text_of);
            let is_shared = shared.contains(name)
                && ["string", "boolean", "date", "datetime"].contains(&datatype);
            let is_linked = is_shared || mapped.contains(name);
            if name.is_empty() || !is_linked || known.contains(name) || !added.insert(name) {
                continue;
            }
            let column = format!("[{name}]");
            let attrs = json!({"datatype": datatype, "name": column, "role": "dimension", "type": "nominal"});
            columns.push(self.node(
                &["datasource", source, "link", name],
                ("field", "column"),
                &column,
                attrs.as_object().cloned().unwrap_or_default(),
                Value::Null,
                vec![],
            )?);
        }
        Ok(columns)
    }

    fn literal(&self, s: &str) -> Result<Value> {
        let v = s.trim();
        if v.starts_with('"') && v.ends_with('"') {
            return Ok(serde_json::from_str(v).unwrap_or_else(|_| {
                json!(
                    v.get(1..v.len().saturating_sub(1))
                        .unwrap_or("")
                        .replace("\\\"", "\"")
                        .replace("\\'", "'")
                )
            }));
        }
        if v.starts_with('\'') && v.ends_with('\'') {
            return Ok(json!(self.unescape.replace_all(
                v.get(1..v.len().saturating_sub(1)).unwrap_or(""),
                "$1"
            )));
        }
        if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
            return Ok(json!(v.eq_ignore_ascii_case("true")));
        }
        let normalized = v.replace('_', "");
        if normalized.len() > 4300 && (self.integer.is_match(v) || self.float.is_match(v)) {
            return Err("unsupported_literal");
        }
        if v.contains(['.', 'e', 'E']) && self.float.is_match(v) {
            if let Ok(number) = normalized.parse::<f64>() {
                if !number.is_finite() {
                    return Err("unsupported_literal");
                }
                return Ok(json!(number));
            }
        } else if self.integer.is_match(v) {
            if let Ok(number) = normalized.parse::<i64>() {
                return Ok(json!(number));
            }
            let digits = normalized
                .trim_start_matches(['+', '-'])
                .trim_start_matches('0');
            let canonical = format!(
                "{}{}",
                if normalized.starts_with('-') { "-" } else { "" },
                if digits.is_empty() { "0" } else { digits }
            );
            return serde_json::from_str(&canonical).map_err(|_| "unsupported_literal");
        } else if v
            .chars()
            .any(|c| dataviz_pycompat::py_isnumeric(c) && !c.is_ascii())
            && v.chars().all(|c| {
                dataviz_pycompat::py_isnumeric(c) || ['+', '-', '_', '.', 'e', 'E'].contains(&c)
            })
        {
            return Err("unsupported_literal");
        }
        Ok(json!(v))
    }

    fn packaged(&self, n: Node<'_, '_>) -> Result<Vec<String>> {
        let mut values = Vec::new();
        for c in self.walk(n)? {
            if tag(c) != "connection" {
                continue;
            }
            for key in ["dbname", "filename"] {
                let value = attr(c, key).replace('\\', "/").trim().to_owned();
                let drive = value.as_bytes().get(1) == Some(&b':')
                    && value
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic)
                    && value.as_bytes().get(2) == Some(&b'/');
                let suffix = value
                    .rsplit('/')
                    .find(|part| !part.is_empty() && *part != ".")
                    .unwrap_or("")
                    .rsplit_once('.')
                    .filter(|(stem, _)| !stem.is_empty())
                    .map(|(_, suffix)| suffix.to_lowercase());
                if !value.is_empty()
                    && !value.starts_with('/')
                    && !drive
                    && !value.split('/').any(|p| p == "..")
                    && suffix
                        .as_deref()
                        .is_some_and(|s| ["csv", "hyper", "xls", "xlsx"].contains(&s))
                {
                    values.push(value);
                }
            }
        }
        Ok(unique(values))
    }

    fn extract_files(&self, datasource: Node<'_, '_>, packaged: &[String]) -> Result<Vec<String>> {
        let is_hyper = |file: &String| file.to_lowercase().ends_with(".hyper");
        if packaged.iter().filter(|file| is_hyper(file)).count() < 2 {
            return Ok(Vec::new());
        }
        let extracts: Vec<_> = elements(datasource)
            .filter(|n| tag(*n) == "extract" && attr(*n, "enabled").eq_ignore_ascii_case("true"))
            .collect();
        let origins = if extracts.is_empty() {
            elements(datasource)
                .filter(|n| tag(*n) == "connection")
                .collect()
        } else {
            extracts
        };
        let mut files = Vec::new();
        for origin in origins {
            files.extend(self.packaged(origin)?.into_iter().filter(is_hyper));
        }
        Ok(unique(files))
    }

    fn recorded_columns(connection: Node<'_, '_>) -> Object {
        let is_collection = elements(connection).any(|n| {
            is_relation_tag(tag(n))
                && attr(n, "type") == "collection"
                && elements(n).filter(|n| is_relation_tag(tag(*n))).count() > 1
        });
        let mut columns = Object::new();
        if !is_collection {
            return columns;
        }
        let records = elements(connection)
            .filter(|n| tag(*n) == "metadata-records")
            .flat_map(elements)
            .filter(|n| tag(*n) == "metadata-record" && attr(*n, "class") == "column");
        for record in records {
            let [name, table, column] = ["local-name", "parent-name", "remote-name"]
                .map(|part| direct_text(record, part).trim().to_owned());
            let logical = strip_brackets(&name);
            if logical.is_empty() || !table.starts_with('[') || column.is_empty() {
                continue;
            }
            let source = json!(format!("{table}.[{}]", column.replace(']', "]]")));
            if columns.get(logical).is_some_and(|old| *old != source) {
                return Object::new();
            }
            columns.insert(logical.to_owned(), source);
        }
        columns
    }

    fn bindings(&self, n: Node<'_, '_>) -> Result<Object> {
        let mut bindings = Object::new();
        for extract in elements(n).filter(|n| tag(*n) == "extract") {
            for connection in elements(extract).filter(|n| tag(*n) == "connection") {
                let mut columns = Object::new();
                for cols in elements(connection).filter(|n| tag(*n) == "cols") {
                    for mapping in elements(cols).filter(|n| tag(*n) == "map") {
                        let key = attr(mapping, "key");
                        let value = attr(mapping, "value");
                        if key.is_empty() || value.is_empty() {
                            continue;
                        }
                        let logical = strip_brackets(key);
                        if columns.get(logical).is_some_and(|old| old != value) {
                            return Err("conflicting_bindings");
                        }
                        columns.insert(logical.into(), json!(value));
                    }
                }
                if columns.is_empty() {
                    columns = Self::recorded_columns(connection);
                }
                if !columns.is_empty() {
                    for member in self.packaged(connection)? {
                        if bindings
                            .get(&member)
                            .is_some_and(|old| old != &json!(columns))
                        {
                            return Err("conflicting_bindings");
                        }
                        self.charge(serde_json::to_vec(&columns).map_err(|_| "internal")?.len())?;
                        bindings.insert(member, json!(columns));
                    }
                }
            }
        }
        Ok(bindings)
    }

    fn root_relations<'a, 'i>(&self, n: Node<'a, 'i>) -> Result<Vec<Node<'a, 'i>>> {
        let mut roots = Vec::new();
        let mut stack: Vec<Node<'a, 'i>> = elements(n).collect();
        stack.reverse();
        while let Some(current) = stack.pop() {
            let count = self.visits.get() + 1;
            if count > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(count);
            if is_relation_tag(tag(current)) {
                roots.push(current);
                continue;
            }
            let children: Vec<_> = elements(current).collect();
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        Ok(roots)
    }

    fn relation_spec(&self, n: Node<'_, '_>) -> Result<Option<(Value, usize)>> {
        if !is_relation_tag(tag(n)) {
            return Ok(None);
        }
        self.charge(128)?;
        let relation_type = attr(n, "type");
        if relation_type == "table" {
            let name = strip_brackets(first(n, &["name", "table"], ""));
            return Ok((!name.is_empty()).then(|| (json!({"kind": "table", "name": name}), 1)));
        }
        if !matches!(relation_type, "" | "join") {
            return Ok(None);
        }
        let relations: Vec<_> = elements(n).filter(|n| is_relation_tag(tag(*n))).collect();
        if relations.len() != 2 {
            return Ok(None);
        }
        let Some(expression) = elements(n)
            .find(|n| tag(*n) == "clause")
            .and_then(|c| elements(c).next())
        else {
            return Ok(None);
        };
        if tag(expression) != "expression" || attr(expression, "op") != "=" {
            return Ok(None);
        }
        let operands: Vec<_> = elements(expression).collect();
        if operands.len() != 2
            || operands
                .iter()
                .any(|operand| tag(*operand) != "expression" || elements(*operand).next().is_some())
        {
            return Ok(None);
        }
        let refs: Vec<_> = operands
            .iter()
            .map(|n| {
                self.qualified
                    .captures(attr(*n, "op"))
                    .filter(|c| c.get(0).is_some_and(|m| m.as_str() == attr(*n, "op")))
            })
            .collect();
        let (Some(lref), Some(rref)) = (&refs[0], &refs[1]) else {
            return Ok(None);
        };
        let (Some((left, lc)), Some((right, rc))) = (
            self.relation_spec(relations[0])?,
            self.relation_spec(relations[1])?,
        ) else {
            return Ok(None);
        };
        Ok(Some((
            json!({"kind":"join", "join": dataviz_pycompat::py_lower(attribute(n, "join").unwrap_or("inner")), "left":left,"right":right,"left_table":&lref[1],"left_field":&lref[2],"right_table":&rref[1],"right_field":&rref[2]}),
            lc + rc,
        )))
    }

    fn relation(&self, n: Node<'_, '_>, ds: &str, idx: &str) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "connection",
                "relation",
                "named-connections",
                "named-connection",
                "metadata-records",
                "metadata-record",
                "attribute",
                "attributes",
                "aggregation",
                "approx-count",
                "clause",
                "collation",
                "cols",
                "column",
                "columns",
                "contains-null",
                "expression",
                "family",
                "local-name",
                "local-type",
                "map",
                "object-id",
                "ordinal",
                "padded-semantics",
                "parent-name",
                "precision",
                "refresh",
                "refresh-event",
                "remote-alias",
                "remote-name",
                "remote-type",
                "scale",
                "width",
                "_.fcp.ObjectModelEncapsulateLegacy.false...relation",
                "_.fcp.ObjectModelEncapsulateLegacy.true...relation",
                "_.fcp.ObjectModelEncapsulateLegacy.true...object-id",
            ],
            &[],
        )?;
        let fallback = format!("rel_{idx}");
        let name = first(n, &["name", "table"], &fallback);
        let mut children = Vec::new();
        for (i, c) in elements(n)
            .filter(|n| ["relation", "connection"].contains(&tag(*n)))
            .enumerate()
        {
            children.push(self.relation(c, ds, &nested_index(idx, i + 1))?);
        }
        let mut attrs = self.attrs(n)?;
        if !text(n).trim().is_empty() {
            attrs.insert("text".into(), json!(text(n).trim()));
        }
        self.node(
            &["datasource", ds, "relation", name, idx],
            ("relationship", "relation"),
            name,
            attrs,
            Value::Null,
            children,
        )
    }

    fn parse_table_calc(&self, tc: Node<'_, '_>) -> Result<Value> {
        let mut order_fields = Vec::new();
        let mut addressing_fields = Vec::new();
        for n in self.walk(tc)? {
            let t = tag(n);
            if t == "order" {
                if let Some(last) = self.refs(attr(n, "field")).pop() {
                    order_fields.push(last);
                }
            } else if t == "addressing" {
                for field in elements(n) {
                    if tag(field) == "field" {
                        let value = text(field);
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            addressing_fields.push(trimmed.to_owned());
                        }
                    }
                }
            }
        }
        let mut spec = Object::new();
        spec.insert("ordering_type".into(), json!(attr(tc, "ordering-type")));
        spec.insert("order_fields".into(), json!(order_fields));
        for (xml_key, out_key) in [
            ("ordering-field", "ordering_field"),
            ("field", "field"),
            ("type", "type"),
            ("at-the-level", "at_the_level"),
            ("restarting-every", "restarting_every"),
            ("sort-field", "sort_field"),
            ("sort-order", "sort_order"),
        ] {
            let value = attr(tc, xml_key).trim();
            if !value.is_empty() {
                spec.insert(out_key.into(), json!(value));
            }
        }
        if !addressing_fields.is_empty() {
            spec.insert("addressing_fields".into(), json!(addressing_fields));
        }
        Ok(spec.into())
    }

    fn worksheet_table_calcs(&self, view: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut specs = Vec::new();
        for dep in elements(view) {
            if tag(dep) != "datasource-dependencies" {
                continue;
            }
            let ds_name = attr(dep, "datasource");
            for child_node in elements(dep) {
                if tag(child_node) != "column-instance" {
                    continue;
                }
                let mut tcs = Vec::new();
                for tc in elements(child_node) {
                    if tag(tc) == "table-calc" {
                        tcs.push(self.parse_table_calc(tc)?);
                    }
                }
                if tcs.is_empty() {
                    continue;
                }
                specs.push(json!({
                    "datasource": ds_name,
                    "instance": attr(child_node, "name"),
                    "column": attr(child_node, "column"),
                    "derivation": attr(child_node, "derivation"),
                    "table_calcs": tcs,
                }));
            }
        }
        Ok(specs)
    }

    fn worksheet_layer(
        &self,
        pane: Node<'_, '_>,
        fields: &impl Fn(&str) -> Vec<String>,
    ) -> Result<Object> {
        let mut layer = Object::new();
        let mark = child(pane, "mark").map_or("automatic", |n| attr(n, "class"));
        if mark.len() <= MAX_LAYER_TEXT {
            layer.insert("mark".into(), json!(mark));
        }
        let axis = first(pane, &["y-axis-name", "x-axis-name"], "");
        if let Some(axis) = short_pills(fields(axis)).first() {
            layer.insert("axis".into(), json!(axis));
        }
        let mut encodings = Object::new();
        for channel in child(pane, "encodings").into_iter().flat_map(elements) {
            let name = dataviz_pycompat::py_lower(tag(channel));
            if !READ_CHANNELS.contains(&name.as_str()) {
                continue;
            }
            let entry = encodings.entry(name).or_insert_with(|| json!([]));
            if let Some(pills) = entry.as_array_mut() {
                let room = MAX_LAYER_PILLS - pills.len();
                let found = short_pills(fields(first(channel, &["column", "field"], "")));
                pills.extend(found.into_iter().take(room).map(Value::from));
            }
        }
        if !encodings.is_empty() {
            layer.insert("encodings".into(), encodings.into());
        }
        let is_apart = child(pane, "view")
            .and_then(|view| child(view, "breakdown"))
            .is_some_and(|n| attr(n, "value").eq_ignore_ascii_case("off"));
        if is_apart {
            layer.insert("apart".into(), json!(true));
        }
        for line in elements(pane).filter(|n| tag(*n) == "reference-line") {
            if !attr(line, "boxplot-whisker-type").is_empty() {
                layer.insert("boxplot".into(), json!(true));
            }
            let target = short_pills(fields(attr(line, "value-column")));
            let measured = short_pills(fields(attr(line, "axis-column")));
            if let ([target], [measured]) = (target.as_slice(), measured.as_slice())
                && target != measured
                && reference_lines::is_target(line)
            {
                layer.insert("target".into(), json!(target));
            }
        }
        let extension = elements(pane)
            .find(|n| tag(*n) == "add-in" || tag(*n).ends_with("...add-in"))
            .map(|n| attr(n, "add-in-id"))
            .filter(|id| id.len() <= MAX_LAYER_TEXT);
        if let Some(extension) = extension {
            layer.insert("extension".into(), json!(extension));
        }
        Ok(layer)
    }

    fn worksheet_layers(
        &self,
        table: Node<'_, '_>,
        fields: &impl Fn(&str) -> Vec<String>,
    ) -> Result<Object> {
        let mut result = Object::new();
        let panes: Vec<_> = child(table, "panes")
            .into_iter()
            .flat_map(elements)
            .collect();
        if panes.len() > MAX_LAYERS {
            return Ok(result);
        }
        let layers = panes
            .iter()
            .map(|pane| self.worksheet_layer(*pane, fields))
            .collect::<Result<Vec<_>>>()?;
        let is_notable = |layer: &Object| {
            ["apart", "boxplot", "target", "extension"]
                .iter()
                .any(|key| layer.contains_key(*key))
        };
        if layers.len() > 1 || layers.iter().any(is_notable) {
            result.insert("layers".into(), json!(layers));
        }
        let folded: Vec<_> = child(table, "style")
            .into_iter()
            .flat_map(elements)
            .flat_map(elements)
            .filter(|n| {
                tag(*n) == "encoding"
                    && attr(*n, "attr") == "space"
                    && attr(*n, "fold").eq_ignore_ascii_case("true")
            })
            .collect();
        if !folded.is_empty() {
            result.insert("dual".into(), json!(true));
        }
        let is_synchronized =
            |n: &Node<'_, '_>| attr(*n, "synchronized").eq_ignore_ascii_case("true");
        if !folded.is_empty() && folded.iter().all(is_synchronized) {
            result.insert("synchronized".into(), json!(true));
        }
        let used: Vec<_> = child(table, "view")
            .into_iter()
            .flat_map(elements)
            .filter(|n| tag(*n) == "datasource-dependencies")
            .flat_map(elements)
            .collect();
        let bins: Vec<String> = used
            .iter()
            .filter(|n| {
                tag(**n) == "column"
                    && child(**n, "calculation").is_some_and(|calc| attr(calc, "class") == "bin")
            })
            .filter_map(|n| short_pills(self.refs(attr(*n, "name"))).pop())
            .take(MAX_LAYERS)
            .collect();
        if !bins.is_empty() {
            result.insert("bins".into(), json!(bins));
        }
        let shares: Vec<Value> = used
            .iter()
            .copied()
            .filter(|n| tag(*n) == "column-instance")
            .filter_map(|n| {
                let calc =
                    child(n, "table-calc").filter(|calc| attr(*calc, "type") == "PctTotal")?;
                let pill = short_pills(fields(attr(n, "name"))).pop()?;
                let field = short_pills(fields(attr(calc, "ordering-field"))).pop()?;
                Some(json!({"pill": pill, "field": field}))
            })
            .take(MAX_LAYERS)
            .collect();
        if !shares.is_empty() {
            result.insert("shares".into(), shares.into());
        }
        Ok(result)
    }

    fn share_measures(&self, view: Node<'_, '_>, placed: &View) -> Vec<Value> {
        elements(view)
            .filter(|n| tag(*n) == "datasource-dependencies")
            .flat_map(elements)
            .filter(|n| tag(*n) == "column-instance")
            .filter_map(|n| {
                let mut calcs = elements(n).filter(|n| tag(*n) == "table-calc");
                let calc = calcs.next().filter(|_| calcs.next().is_none())?;
                let is_plain = attr(calc, "type") == "PctTotal"
                    && elements(calc).next().is_none()
                    && calc
                        .attributes()
                        .all(|a| ["type", "ordering-type", "ordering-field"].contains(&a.name()));
                if !is_plain {
                    return None;
                }
                let pill = self.refs(attr(n, "name")).pop()?;
                let field = self
                    .refs(&self.dated(attr(calc, "ordering-field"), false))
                    .pop();
                let share =
                    Share::read(&pill, attr(calc, "ordering-type"), field.as_deref(), placed)?;
                let name = share.name();
                let total = json!({"pill": pill, "measure": name});
                self.shares.borrow_mut().insert(name, share);
                Some(total)
            })
            .take(MAX_LAYERS)
            .collect()
    }

    fn table_calculation(&self, calc: Node<'_, '_>) -> Spec {
        const READ: [&str; 11] = [
            "aggregation",
            "diff-options",
            "field",
            "from",
            "level-address",
            "level-break",
            "ordering-field",
            "ordering-type",
            "rank-options",
            "to",
            "type",
        ];
        let read = |text: &str| self.refs(&self.dated(text, false)).pop();
        let mut spec = Spec {
            is_plain: true,
            ..Spec::default()
        };
        for found in calc.attributes() {
            let name = found.name();
            if ["level-address", "level-break", "ordering-field"].contains(&name) {
                if let Some(field) = read(found.value()) {
                    spec.attributes.insert(name.to_owned(), field);
                }
            } else if READ.contains(&name) || name == "window-options" {
                spec.attributes
                    .insert(name.to_owned(), found.value().to_owned());
            } else {
                spec.is_plain = false;
            }
        }
        for n in elements(calc) {
            match tag(n) {
                "order" => spec.order.extend(read(attr(n, "field"))),
                "address" => spec.offset = child(n, "value").map(text),
                _ => spec.is_plain = false,
            }
        }
        spec
    }

    fn along_measures(
        &self,
        table: Node<'_, '_>,
        view: Node<'_, '_>,
        placed: &View,
        (shown, filtered): (&HashSet<String>, &HashSet<String>),
    ) -> Result<Vec<Value>> {
        let used: Vec<_> = elements(view)
            .filter(|n| tag(*n) == "datasource-dependencies")
            .flat_map(elements)
            .collect();
        let mut formulas = BTreeMap::new();
        for column in used.iter().filter(|n| tag(**n) == "column") {
            let formula = child(*column, "calculation").map_or("", |calc| attr(calc, "formula"));
            if let Some(name) = self.refs(attr(*column, "name")).pop()
                && !formula.is_empty()
            {
                formulas.insert(name, formula.to_owned());
            }
        }
        let calculations = Calculations {
            formulas,
            functions: &self.table_function,
            attributes: &self.attribute_call,
        };
        let mut filled = BTreeSet::new();
        for range in elements(table).filter(|n| tag(*n) == "show-full-range") {
            filled.extend(elements(range).filter_map(|n| self.refs(text_of(n)).pop()));
        }
        let mut found = Vec::new();
        for n in used.iter().filter(|n| tag(**n) == "column-instance") {
            let specs: Vec<Spec> = elements(*n)
                .filter(|n| tag(*n) == "table-calc")
                .map(|calc| self.table_calculation(calc))
                .collect();
            let Some(pill) = self.refs(attr(*n, "name")).pop().filter(|pill| {
                !specs.is_empty() && (shown.contains(pill) || filtered.contains(pill))
            }) else {
                continue;
            };
            if found.len() == MAX_LAYERS {
                break;
            }
            let is_filter = filtered.contains(&pill);
            match Along::read(&pill, &specs, placed, &filled, &calculations, is_filter) {
                Ok(None) => {}
                Err(reason) => found.push(json!({"pill": pill, "reason": reason})),
                Ok(Some(along)) => {
                    let mut alongs = self.alongs.borrow_mut();
                    let first = format!("{} ({})", along.base, along.label);
                    let mut name = first.clone();
                    let mut index = 1;
                    while alongs.get(&name).is_some_and(|known| *known != along) {
                        index += 1;
                        name = format!("{first} {index}");
                    }
                    found.push(json!({"pill": pill, "measure": name}));
                    alongs.insert(name, along);
                }
            }
        }
        Ok(found)
    }

    fn placed_view(attrs: &Object, encodings: &[(String, Vec<String>)]) -> View {
        let texts = |key: &str| -> Vec<String> {
            attrs
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|pill| pill.as_str().map(str::to_owned))
                .collect()
        };
        let mut marks = texts("unread_pills");
        marks.extend(encodings.iter().flat_map(|(_, pills)| pills.clone()));
        View {
            rows: texts("rows"),
            columns: texts("columns"),
            marks,
        }
    }

    fn worksheet_sorts(&self, all: &[Node<'_, '_>]) -> Vec<Value> {
        let mut sorts: Vec<Value> = Vec::new();
        for &elem in all {
            match tag(elem) {
                "computed-sort" => sorts.push(json!({
                    "kind": "computed",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                    "using": attr(elem, "using"),
                })),
                "shelf-sort-v2" | "shelf-sort" => sorts.push(json!({
                    "kind": "shelf",
                    "column": first(elem, &["dimension-to-sort", "column"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["measure-to-sort-by", "using"], ""),
                    "shelf": attr(elem, "shelf"),
                })),
                "single-value-per-nest-shelf-sort" => sorts.push(json!({
                    "kind": "single_value_per_nest",
                    "column": first(elem, &["dimension-to-sort", "column"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["measure-to-sort-by", "using"], ""),
                    "shelf": attr(elem, "shelf"),
                })),
                "alphabetic-sort" => sorts.push(json!({
                    "kind": "alphabetic",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                })),
                "manual-sort" => sorts.push(json!({
                    "kind": "manual",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                    "values": manual_order(elem),
                })),
                "sort" => sorts.push(json!({
                    "kind": "sort",
                    "column": first(elem, &["column", "dimension-to-sort"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["using", "measure-to-sort-by"], ""),
                })),
                _ => {}
            }
        }
        for sort in &mut sorts {
            for key in ["column", "using"] {
                if let Some(reference) = sort[key].as_str() {
                    sort[key] = json!(self.dated(reference, false));
                }
            }
        }
        sorts
    }

    fn worksheet_formats(&self, all: &[Node<'_, '_>]) -> Vec<Value> {
        all.iter()
            .filter(|n| {
                tag(**n) == "format"
                    && attr(**n, "attr") == "text-format"
                    && !attr(**n, "field").is_empty()
                    && n.parent()
                        .is_some_and(|rule| attr(rule, "element") == "cell")
            })
            .map(|n| json!({"field": attr(*n, "field"), "format": attr(*n, "value")}))
            .collect()
    }

    fn aliases(&self, n: Node<'_, '_>) -> Result<Vec<Value>> {
        child(n, "aliases")
            .into_iter()
            .flat_map(elements)
            .filter(|alias| {
                tag(*alias) == "alias" && !["", "%null%"].contains(&attr(*alias, "key"))
            })
            .map(|alias| {
                Ok(json!([
                    self.literal(attr(alias, "key"))?,
                    attr(alias, "value")
                ]))
            })
            .collect()
    }

    fn column(&self, n: Node<'_, '_>, ds: &str, idx: usize) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "column",
                "addressing",
                "alias",
                "aliases",
                "bin",
                "calculation",
                "field",
                "member",
                "members",
                "order",
                "range",
                "table-calc",
                "value",
            ],
            &[],
        )?;
        let fallback = format!("col_{idx}");
        let name = first(n, &["name", "caption"], &fallback);
        let calc = child(n, "calculation");
        let (kind, origin) =
            if !attr(n, "param-domain-type").is_empty() || ds.to_lowercase() == "parameters" {
                ("parameter", "parameter")
            } else if calc.is_some() || attribute(n, "formula").is_some() {
                ("calculation", "calculation")
            } else {
                ("field", "column")
            };
        let mut attrs = self.attrs(n)?;
        if kind != "parameter" {
            let aliases = self.aliases(n)?;
            if !aliases.is_empty() {
                attrs.insert("aliases".into(), aliases.into());
            }
        }
        if kind == "parameter" {
            let options: Vec<Value> = child(n, "members")
                .into_iter()
                .flat_map(elements)
                .filter(|member| tag(*member) == "member")
                .map(|member| json!({"value": attr(member, "value"), "label": attr(member, "alias")}))
                .collect();
            if !options.is_empty() {
                attrs.insert("options".into(), options.into());
            }
            if let Some(range) = child(n, "range") {
                attrs.insert(
                    "range".into(),
                    json!({
                        "min": attr(range, "min"),
                        "max": attr(range, "max"),
                        "step": attr(range, "granularity"),
                    }),
                );
            }
        }
        if let Some(calc) = calc {
            attrs.insert("calculation".into(), self.attrs(calc)?.into());
            let locale = attr(n.document().root_element(), "locale");
            if !locale.is_empty() && attr(calc, "formula").to_ascii_lowercase().contains("date") {
                attrs.insert("workbook_locale".into(), json!(locale));
            }
            if let Some(formula) = bin_formula(calc) {
                attrs.insert("formula".into(), json!(formula));
            } else if !attr(calc, "formula").is_empty() {
                attrs.insert("formula".into(), json!(attr(calc, "formula")));
            }
            if let Some(tc) = elements(calc).find(|n| tag(*n) == "table-calc") {
                let parsed = self.parse_table_calc(tc)?;
                let mut basic = Object::new();
                if let Some(obj) = parsed.as_object() {
                    basic.insert(
                        "ordering_type".into(),
                        obj.get("ordering_type")
                            .cloned()
                            .unwrap_or_else(|| json!("")),
                    );
                    basic.insert(
                        "order_fields".into(),
                        obj.get("order_fields")
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    );
                    let has_extra = obj.len() > 2;
                    attrs.insert("table_calc".into(), basic.into());
                    if has_extra {
                        attrs.insert("table_calc_spec".into(), parsed);
                    }
                }
            }
            if attr(calc, "class") == "categorical-bin" {
                let mut mapping = Object::new();
                for bin in elements(calc).filter(|n| tag(*n) == "bin") {
                    let target = self.literal(attr(bin, "value"))?;
                    for value in
                        elements(bin).filter(|n| tag(*n) == "value" && !text(*n).is_empty())
                    {
                        mapping.insert(pystr(&self.literal(&text(value))?), target.clone());
                    }
                }
                if let Some(source) = self.refs(attr(calc, "column")).pop() {
                    attrs.insert("group_source".into(), json!(source));
                    attrs.insert("group_mapping".into(), mapping.into());
                }
            }
        }
        self.node(
            &["datasource", ds, origin, name, &idx.to_string()],
            (kind, origin),
            name,
            attrs,
            Value::Null,
            vec![],
        )
    }

    fn conditional_set(&self, n: Node<'_, '_>) -> Option<String> {
        let [filter] = elements(n).collect::<Vec<_>>()[..] else {
            return None;
        };
        let group =
            |node, function: &str| tag(node) == "groupfilter" && attr(node, "function") == function;
        if !group(filter, "filter") {
            return None;
        }
        let expression = attr(filter, "expression");
        let (amount, threshold) = expression
            .strip_prefix("SUM(")?
            .split_once(") > [Parameters].")?;
        for field in [amount, threshold] {
            if !field.starts_with('[')
                || field.contains("].[")
                || self.fields.find(field)?.as_str() != field
            {
                return None;
            }
        }
        let [domain] = elements(filter).collect::<Vec<_>>()[..] else {
            return None;
        };
        let (all, excluded) = if group(domain, "except") {
            let [all, union] = elements(domain).collect::<Vec<_>>()[..] else {
                return None;
            };
            if !group(union, "union") {
                return None;
            }
            (all, elements(union).collect::<Vec<_>>())
        } else {
            (domain, vec![])
        };
        if !group(all, "level-members") || elements(all).next().is_some() || excluded.len() > 16 {
            return None;
        }
        let level = attr(all, "level");
        let key = level.strip_prefix("[none:")?.strip_suffix(":nk]")?;
        if key.is_empty() || key.contains(['[', ']']) {
            return None;
        }
        let mut formula = format!("IFNULL({{ FIXED [{key}] : {expression} }}, FALSE)");
        for member in excluded {
            if !group(member, "member")
                || attr(member, "level") != level
                || elements(member).next().is_some()
            {
                return None;
            }
            let value = attr(member, "member");
            if value == "%null%" {
                formula.push_str(&format!(" AND NOT ISNULL([{key}])"));
            } else {
                let text = value.strip_prefix('"')?.strip_suffix('"')?;
                if text.contains(['"', '\\']) {
                    return None;
                }
                formula.push_str(&format!(" AND (ISNULL([{key}]) OR [{key}] <> {value})"));
            }
        }
        Some(formula)
    }

    fn set(&self, n: Node<'_, '_>, ds: &str, idx: usize) -> Result<Value> {
        let fallback = format!("set_{idx}");
        let name = first(n, &["name", "caption"], &fallback);
        let mut target = String::new();
        let mut members = Vec::new();
        let mut security = Vec::new();
        for g in self
            .walk(n)?
            .into_iter()
            .filter(|n| tag(*n) == "groupfilter")
        {
            if target.is_empty() && !attr(g, "level").is_empty() {
                target = self.refs(attr(g, "level")).pop().unwrap_or_default();
            }
            let member = attr(g, "member");
            if !member.is_empty() {
                if target.is_empty() {
                    target = self.refs(member).pop().unwrap_or_default();
                }
                if attr(g, "function") != "empty-level" {
                    members.push(match member {
                        "%null%" => Value::Null,
                        _ => self.literal(member)?,
                    });
                }
            }
            let expression = attr(g, "expression");
            if !expression.is_empty() && self.security.is_match(expression) {
                security.push(expression);
            }
        }
        let mut attrs = self.attrs(n)?;
        attrs.insert("set_target".into(), json!(target));
        attrs.insert("default_members".into(), members.into());
        let identity = n
            .attributes()
            .find(|a| a.name() == "ui-builder")
            .is_some_and(|a| a.value().eq_ignore_ascii_case("identity-set"));
        if identity || !security.is_empty() {
            attrs.insert("security_policy".into(), json!(true));
            attrs.insert("security_kind".into(), json!("tableau_identity_set"));
            attrs.insert("security_expressions".into(), json!(security));
            attrs.insert("requires_manual_review".into(), json!(true));
        } else if let Some(formula) = self.conditional_set(n) {
            self.charge(256 + 6 * formula.len())?;
            attrs.insert("role".into(), json!("dimension"));
            attrs.insert("datatype".into(), json!("boolean"));
            attrs.insert("formula".into(), json!(formula));
            return self.node(
                &["datasource", ds, "set", name],
                ("calculation", "calculation"),
                name,
                attrs,
                self.raw(n)?,
                vec![],
            );
        }
        self.node(
            &["datasource", ds, "set", name],
            ("parameter", "set"),
            name,
            attrs,
            self.raw(n)?,
            vec![],
        )
    }

    fn datasources(&self, container: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, ds) in elements(container).enumerate() {
            if tag(ds) != "datasource" {
                return Err("unsupported_structure");
            }
            let fallback = format!("ds_{idx}");
            let name = first(ds, &["name", "caption"], &fallback);
            let mut children = Vec::new();
            let mut drill_paths = Vec::new();
            let mut count = 0;
            let mut counted = HashSet::new();
            for c in elements(ds) {
                if tag(c) == "drill-paths" {
                    self.known_structure(c, &["drill-paths", "drill-path", "field"], &[])?;
                    for path in elements(c).filter(|n| tag(*n) == "drill-path") {
                        let levels = elements(path)
                            .filter(|n| tag(*n) == "field" && !text(*n).is_empty())
                            .filter_map(|n| self.refs(text(n).trim()).pop())
                            .collect::<Vec<_>>();
                        if levels.len() >= 2 {
                            drill_paths.push(json!({"name":attr(path,"name"),"levels":levels}));
                        }
                    }
                    continue;
                }
                count += 1;
                if is_table_column(c) {
                    if counted.insert(attr(c, "name")) && is_counted(c) {
                        children.push(self.row_count(c, name)?);
                    }
                    continue;
                }
                if tag(c) == "filter" {
                    children.extend(self.filters(c, name, "datasource", count)?);
                    continue;
                }
                children.push(match tag(c) {
                    "relation" | "connection" => self.relation(c, name, &count.to_string())?,
                    "column" => self.column(c, name, count)?,
                    "group" => self.set(c, name, count)?,
                    _ => self.unknown(c, "datasource", name, count)?,
                });
                if tag(c) == "group" {
                    children.extend(self.set_values(c, name)?);
                }
            }
            let mut attrs = self.attrs(ds)?;
            if let Some(start) = declared_week_start(ds) {
                attrs.insert("week_start".into(), json!(start));
            }
            if !drill_paths.is_empty() {
                attrs.insert("drill_paths".into(), drill_paths.into());
            }
            if let Some(style_node) = child(ds, "style") {
                let color_encodings = styles::color_encodings(style_node);
                if !color_encodings.is_empty() {
                    attrs.insert("color_encodings".into(), Value::Array(color_encodings));
                }
            }
            let packaged = self.packaged(ds)?;
            let extract_files = self.extract_files(ds, &packaged)?;
            if !extract_files.is_empty() {
                attrs.insert("extract_files".into(), json!(extract_files));
            }
            if !packaged.is_empty() {
                attrs.insert("packaged_files".into(), json!(packaged));
            }
            let bindings = self.bindings(ds)?;
            if !bindings.is_empty() {
                attrs.insert("extract_column_bindings".into(), bindings.into());
            }
            let roots = self.root_relations(ds)?;
            if !roots.is_empty() {
                let mut best = None;
                for n in &roots {
                    if let Some((spec, leaves)) = self.relation_spec(*n)?
                        && best.as_ref().is_none_or(|(_, count)| leaves > *count)
                    {
                        best = Some((spec, leaves));
                    }
                }
                if let Some((spec, _)) = best {
                    attrs.insert("federation".into(), spec);
                } else {
                    attrs.insert("federation".into(), json!({"kind": "unsupported"}));
                }
            }
            nodes.push(self.node(
                &["datasource", name],
                ("datasource", "datasource"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn filters(
        &self,
        n: Node<'_, '_>,
        owner: &str,
        owner_type: &str,
        idx: usize,
    ) -> Result<Vec<Value>> {
        let parts = joined_levels(n).unwrap_or_default();
        if parts.is_empty() {
            return Ok(vec![self.filter(n, None, owner, owner_type, idx)?]);
        }
        parts
            .into_iter()
            .map(|part| self.filter(n, Some(part), owner, owner_type, idx))
            .collect()
    }

    fn filter<'a, 'i>(
        &self,
        n: Node<'a, 'i>,
        part: Option<Node<'a, 'i>>,
        owner: &str,
        owner_type: &str,
        idx: usize,
    ) -> Result<Value> {
        let fallback = format!("filter_{idx}");
        let mut source = first(n, &["column", "name"], &fallback).to_owned();
        let mut attrs = self.attrs(n)?;
        let all = self.walk(part.unwrap_or(n))?;
        if let Some(level) = part.and_then(|_| {
            all.iter()
                .map(|n| attr(*n, "level"))
                .find(|level| !level.is_empty())
        }) {
            let datasource = source.rfind("].[").map_or("", |end| &source[..end + 2]);
            source = format!("{datasource}{level}");
            attrs.insert("column".into(), json!(source));
        }
        let source = source.as_str();
        let dated = self.dated(source, true);
        let name = dated.as_str();
        let prefix = self.pill_prefix.captures(source);
        let prefix = prefix.as_ref().map_or("none", |pill| &pill[1]);
        let is_aggregated = prefix != "none" && !DATE_PARTS.iter().any(|part| part.0 == prefix);
        let range = all.iter().find(|n| tag(**n) == "range");
        let is_quantitative = attr(n, "class").eq_ignore_ascii_case("quantitative");
        let is_relative = first(n, &["class", "filter_type"], "")
            .eq_ignore_ascii_case("relative-date")
            || [
                "first-period",
                "last-period",
                "period-type",
                "period-type-v2",
            ]
            .iter()
            .any(|k| attribute(n, k).is_some());
        let selection = match self.selection(n, part, prefix)? {
            Selection::All => Selection::All,
            _ if is_quantitative || is_relative || range.is_some() => {
                Selection::Unread(MIXED_FILTER)
            }
            found => found,
        };
        match selection {
            Selection::All => {
                let included = first(n, &["included-values"], "in-range");
                let bound = |keys: [&str; 2]| {
                    range
                        .and_then(|range| keys.iter().find_map(|key| attribute(*range, key)))
                        .map(str::to_owned)
                        .or_else(|| child(n, keys[1]).map(text))
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
                };
                let lower = bound(["from", "min"]);
                let upper = bound(["to", "max"]);
                let included = if is_quantitative
                    && !is_relative
                    && included == "in-range"
                    && lower.is_none()
                    && upper.is_none()
                {
                    "non-null"
                } else {
                    included
                };
                if is_quantitative && is_aggregated && included == "non-null" {
                    attrs.insert("operator".into(), json!("is_not_null"));
                    attrs.insert("values".into(), json!([]));
                    attrs.insert("filter_kind".into(), json!("aggregate"));
                } else if is_quantitative
                    && is_aggregated
                    && !["in-range", "all"].contains(&included)
                {
                    attrs.insert("manual_reason".into(), json!(AGGREGATED_FILTER));
                } else if is_quantitative && is_aggregated && included == "all" {
                    attrs.insert("filter_kind".into(), json!("aggregate"));
                } else if (range.is_some() || is_quantitative)
                    && (!is_quantitative || included != "all")
                {
                    let op = match (&lower, &upper) {
                        (Some(_), Some(_)) => "between",
                        (Some(_), None) => "gte",
                        (None, Some(_)) => "lte",
                        _ => "",
                    };
                    if !op.is_empty() {
                        attrs.insert("operator".into(), json!(op));
                        attrs.insert(
                            "values".into(),
                            lower
                                .into_iter()
                                .chain(upper)
                                .map(|value| self.literal(&value).map(filter_literal))
                                .collect::<Result<Vec<_>>>()?
                                .into(),
                        );
                        attrs.insert(
                            "filter_kind".into(),
                            json!(if is_aggregated { "aggregate" } else { "range" }),
                        );
                    }
                    let chooses_empty = match included {
                        "in-range-or-null" => !op.is_empty(),
                        "non-null" | "null" => true,
                        _ => false,
                    };
                    if is_quantitative && chooses_empty {
                        attrs.insert("empty_values".into(), json!(included));
                    }
                }
                if is_relative {
                    attrs.insert("filter_kind".into(), json!("relative_date"));
                    attrs.insert("relative_date".into(),json!({"first_period":attribute(n, "first-period"),"last_period":attribute(n, "last-period"),"period":attribute(n, "period-type-v2").or_else(|| attribute(n, "period-type"))}));
                    attrs.insert(
                        "manual_reason".into(),
                        json!("relative-date execution pending"),
                    );
                }
            }
            Selection::Members(members) => {
                let op = match (members.is_excluded, members.values.len() == 1) {
                    (true, true) => "ne",
                    (true, false) => "not_in",
                    (false, true) => "eq",
                    (false, false) => "in",
                };
                attrs.insert("operator".into(), json!(op));
                attrs.insert("values".into(), members.values.into());
            }
            Selection::Range(low, high) => {
                attrs.insert("operator".into(), json!("between"));
                attrs.insert("values".into(), json!([low, high]));
                attrs.insert(
                    "filter_kind".into(),
                    json!(if is_aggregated { "aggregate" } else { "range" }),
                );
            }
            Selection::Top(top) => {
                let order = self
                    .walk(top)?
                    .into_iter()
                    .find(|n| tag(*n) == "groupfilter" && attr(*n, "function") == "order");
                let order_attr = |key| {
                    order
                        .map(|o| attribute(o, key).unwrap_or("None"))
                        .unwrap_or("")
                };
                attrs.insert("filter_kind".into(), json!("top_n"));
                attrs.insert(
                    "top_n".into(),
                    json!({
                        "end": dataviz_pycompat::py_lower(first(top, &["end"], "top")),
                        "count": self.literal(attr(top, "count"))?,
                        "units": dataviz_pycompat::py_lower(first(top, &["units"], "records")),
                        "direction": dataviz_pycompat::py_lower(order_attr("direction")),
                        "expression": order_attr("expression"),
                    }),
                );
                attrs.insert("manual_reason".into(), json!("top_n execution pending"));
            }
            Selection::Condition(expression) => {
                let mut value = expression.trim();
                let negated = self.not.is_match(value);
                if negated {
                    value = self
                        .not
                        .find(value)
                        .map(|m| &value[m.end()..])
                        .unwrap_or(value);
                }
                if value.starts_with('(') && value.ends_with(')') {
                    value = value[1..value.len() - 1].trim();
                }
                if let Some(captures) = self.wildcard.captures(value) {
                    let operator = match captures[1].to_uppercase().as_str() {
                        "CONTAINS" => "contains",
                        "STARTSWITH" => "starts_with",
                        _ => "ends_with",
                    };
                    attrs.insert(
                        "operator".into(),
                        json!(if negated {
                            format!("not_{operator}")
                        } else {
                            operator.into()
                        }),
                    );
                    attrs.insert(
                        "values".into(),
                        json!([pystr(&self.literal(&captures[2])?)]),
                    );
                    attrs.insert("filter_kind".into(), json!("wildcard"));
                } else if self.wildcard_any.is_match(expression) {
                    attrs.insert("filter_kind".into(), json!("wildcard"));
                    attrs.insert(
                        "manual_reason".into(),
                        json!("text filters whose pattern cannot be read are not applied"),
                    );
                } else {
                    attrs.insert("manual_reason".into(), json!(CONDITION_FILTER));
                }
            }
            Selection::Unread(reason) => {
                if owner_type != "datasource" || reason == JOINED_FILTER {
                    attrs.insert("manual_reason".into(), json!(reason));
                }
            }
        }
        self.node(
            &[owner_type, owner, "filter", name, &idx.to_string()],
            ("filter", "filter"),
            name,
            attrs,
            self.raw(n)?,
            vec![],
        )
    }

    fn forecast(&self, n: Node<'_, '_>, ws: &str, table: Node<'_, '_>) -> Result<Value> {
        let columns = direct_text(table, "cols").to_lowercase();
        let period = [
            ("mn:", "month"),
            ("qr:", "quarter"),
            ("wk:", "week"),
            ("dy:", "day"),
            ("yr:", "year"),
        ]
        .into_iter()
        .find(|(token, _)| columns.contains(token))
        .map(|(_, period)| period)
        .unwrap_or("month");
        let confidence = attribute(n, "band-confidence-level")
            .unwrap_or("95")
            .parse::<f64>()
            .map_err(|_| "invalid_numeric")?;
        if !confidence.is_finite() {
            return Err("invalid_numeric");
        }
        let ignore_last = attribute(n, "ignore-last")
            .unwrap_or("0")
            .parse::<i64>()
            .map_err(|_| "invalid_numeric")?;
        let attrs = json!({"enabled":attr(n,"enabled").eq_ignore_ascii_case("true"),"confidence_level":confidence,"fill_missing":attr(n,"fill-type") == "fill-missing","ignore_last":ignore_last,"model_family":attribute(n, "model-type").unwrap_or("auto"),"range":attribute(n, "range-type").unwrap_or("auto"),"prediction_intervals":attr(n,"show-prediction-bands").eq_ignore_ascii_case("true"),"aggregate_before_fit":attr(n,"auto-forecast-agg").eq_ignore_ascii_case("true"),"period":period});
        self.node(
            &["worksheet", ws, "forecast"],
            ("forecast", "forecast-specification"),
            "forecast",
            attrs.as_object().cloned().ok_or("internal")?,
            self.raw(n)?,
            vec![],
        )
    }

    fn worksheets(
        &self,
        container: Node<'_, '_>,
        shared_filters: &[Node<'_, '_>],
    ) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, ws) in elements(container).enumerate() {
            if tag(ws) != "worksheet" {
                return Err("unsupported_structure");
            }
            let fallback = format!("sheet_{idx}");
            let name = first(ws, &["name"], &fallback);
            let mut attrs = self.attrs(ws)?;
            let mut title = name.to_owned();
            let mut title_runs = Vec::new();
            let page = child(ws, "table")
                .and_then(|table| child(table, "pages"))
                .and_then(|pages| child(pages, "column"))
                .map(text_of)
                .filter(|page| page.len() <= MAX_LAYER_TEXT)
                .unwrap_or("");
            for n in self.walk(ws)?.into_iter().filter(|n| tag(*n) == "title") {
                let mut joined = String::new();
                let has_runs = n.descendants().any(|child| tag(child) == "run");
                for t in n.descendants().filter(Node::is_text) {
                    let is_run = t.parent().is_some_and(|parent| tag(parent) == "run");
                    if has_runs && !is_run {
                        continue;
                    }
                    let part = spoken(t.text().unwrap_or(""));
                    if joined.len().saturating_add(part.len()) > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                    joined.push_str(part);
                }
                if !joined.trim().is_empty() {
                    let trimmed = joined.trim();
                    let matches = trimmed.matches("<Sheet Name>").count();
                    let expanded = matches
                        .checked_mul(name.len())
                        .and_then(|replacement| {
                            (trimmed.len() - matches * "<Sheet Name>".len())
                                .checked_add(replacement)
                        })
                        .ok_or("scalar_limit")?;
                    if expanded > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                    title = trimmed.replace("<Sheet Name>", name);
                    if title.contains("<Page Name>") {
                        title = title.replacen("<Page Name>", page, MAX_LAYERS);
                    }
                    if let Some(formatted) = child(n, "formatted-text") {
                        title_runs = styles::formatted_runs(formatted);
                        styles::expand_runs(&mut title_runs, name, page);
                    }
                    break;
                }
            }
            attrs.insert("title".into(), json!(title));
            if !title_runs.is_empty() {
                attrs.insert("title_runs".into(), Value::Array(title_runs));
            }
            let mut children = Vec::new();
            let mut count = 0;
            let mut encodings: Vec<(String, Vec<String>)> = Vec::new();
            let mut listed_measures: Vec<String> = Vec::new();
            if let Some(table) = child(ws, "table") {
                self.known_structure(
                    table,
                    &[
                        "table",
                        "view",
                        "addressing",
                        "aggregation",
                        "alias",
                        "aliases",
                        "alphabetic-sort",
                        "bin",
                        "breakdown",
                        "bucket",
                        "calculation",
                        "color",
                        "color-palette",
                        "cols",
                        "column",
                        "column-instance",
                        "column-mapping",
                        "computed-sort",
                        "datasource",
                        "datasource-dependencies",
                        "datasource-relationship",
                        "datasource-relationships",
                        "datasources",
                        "dictionary",
                        "dimension",
                        "dimensions-to-sort",
                        "encoding",
                        "encodings",
                        "field",
                        "filter",
                        "forecast-specification",
                        "format",
                        "formatted-text",
                        "groupfilter",
                        "manual-sort",
                        "map",
                        "mapsource",
                        "mapsources",
                        "max",
                        "min",
                        "order",
                        "pane",
                        "panes",
                        "rows",
                        "run",
                        "shelf-sort",
                        "shelf-sort-v2",
                        "shelf-sorts",
                        "single-value-per-nest-shelf-sort",
                        "single-value-per-nest-shelf-sorts",
                        "slices",
                        "sort",
                        "sort-filter",
                        "sort-filter-info",
                        "style",
                        "style-rule",
                        "table-calc",
                        "value",
                    ],
                    &["pane", "filter", "forecast-specification"],
                )?;
                let forecast = child(table, "forecast-specification");
                if let Some(f) = forecast {
                    children.push(self.forecast(f, name, table)?);
                }
                let is_forecast =
                    forecast.is_some_and(|node| attr(node, "enabled").eq_ignore_ascii_case("true"));
                let blend = self.blend(table)?;
                if let Some(blend) = &blend {
                    attrs.insert(
                        "blend".into(),
                        json!({
                            "primary": blend.primary,
                            "unplaced": self.unplaced_links(table, blend)?,
                        }),
                    );
                }
                let fields = |reference: &str| {
                    if is_forecast {
                        self.owned_refs(reference, blend.as_ref())
                    } else {
                        self.owned_refs(&self.dated(reference, false), blend.as_ref())
                    }
                };
                if let Some(panes) = child(table, "panes") {
                    let mut unread = Vec::new();
                    let mut details = HashSet::new();
                    for (pidx, pane) in elements(panes).enumerate() {
                        count += 1;
                        let mark = child(pane, "mark")
                            .map(|n| attr(n, "class"))
                            .unwrap_or_else(|| {
                                attribute(pane, "mark-class").unwrap_or("automatic")
                            });
                        children.push(self.node(
                            &[
                                "worksheet",
                                name,
                                "mark",
                                &pidx.to_string(),
                                &count.to_string(),
                            ],
                            ("visual", "mark"),
                            if mark.is_empty() { "automatic" } else { mark },
                            self.attrs(pane)?,
                            self.raw(pane)?,
                            vec![],
                        )?);
                        let mut detail = BTreeSet::new();
                        for n in self.walk(pane)? {
                            let channel = dataviz_pycompat::py_lower(tag(n));
                            let is_read = READ_CHANNELS.contains(&channel.as_str());
                            if n.parent().is_some_and(|parent| tag(parent) == "encodings") {
                                let pill = first(n, &["column", "field"], "");
                                let pills = if is_read {
                                    fields(pill)
                                } else {
                                    self.owned_refs(pill, blend.as_ref())
                                };
                                detail.extend(
                                    pills.iter().filter(|pill| is_dimension_pill(pill)).cloned(),
                                );
                                if !is_read {
                                    unread.extend(pills);
                                }
                            }
                            if is_read {
                                let fields = fields(first(n, &["column", "field"], ""));
                                if !fields.is_empty() {
                                    if let Some((_, existing)) =
                                        encodings.iter_mut().find(|(k, _)| k == &channel)
                                    {
                                        existing.extend(fields);
                                    } else {
                                        encodings.push((channel, fields));
                                    }
                                }
                            }
                        }
                        details.insert(detail);
                    }
                    if !unread.is_empty() {
                        attrs.insert("unread_pills".into(), json!(unique(unread)));
                    }
                    if details.len() > 1 {
                        attrs.insert("mixed_detail".into(), json!(true));
                    }
                }
                let pages: Vec<String> = child(table, "pages")
                    .into_iter()
                    .flat_map(elements)
                    .filter(|n| tag(*n) == "column")
                    .flat_map(|n| fields(text_of(n)))
                    .collect();
                if !pages.is_empty() {
                    encodings.push(("pages".into(), pages));
                }
                let mut layers = self.worksheet_layers(table, &fields)?;
                let lines = reference_lines::read(table, &fields);
                if !lines.is_empty() {
                    attrs.insert("reference_lines".into(), lines.into());
                }
                if let Some(view) = child(table, "view") {
                    let dependencies = unique(
                        elements(view)
                            .filter(|n| {
                                tag(*n) == "datasource-dependencies"
                                    && !attr(*n, "datasource").is_empty()
                            })
                            .map(|n| attr(n, "datasource").to_owned()),
                    );
                    if !dependencies.is_empty() {
                        attrs.insert("datasources".into(), json!(dependencies));
                    }
                    listed_measures.extend(
                        elements(view)
                            .filter(|n| tag(*n) == "datasource-dependencies")
                            .flat_map(|source| {
                                elements(source)
                                    .filter(|n| {
                                        tag(*n) == "column-instance"
                                            && attr(*n, "type") == "quantitative"
                                    })
                                    .map(move |n| {
                                        format!(
                                            "[{}].{}",
                                            attr(source, "datasource"),
                                            attr(n, "name")
                                        )
                                    })
                            }),
                    );
                    if child(view, "aggregation")
                        .is_some_and(|n| attr(n, "value").eq_ignore_ascii_case("false"))
                    {
                        attrs.insert("disaggregated".into(), json!(true));
                    }
                    let ws_table_calcs = self.worksheet_table_calcs(view)?;
                    if !ws_table_calcs.is_empty() {
                        attrs.insert("table_calcs".into(), json!(ws_table_calcs));
                    }
                }
                let all = self.walk(table)?;
                let ws_sorts = self.worksheet_sorts(&all);
                if !ws_sorts.is_empty() {
                    attrs.insert("sorts".into(), json!(ws_sorts));
                }
                let ws_formats = self.worksheet_formats(&all);
                if !ws_formats.is_empty() {
                    attrs.insert("formats".into(), json!(ws_formats));
                }
                let mut style = child(table, "style")
                    .map(styles::style_rules)
                    .unwrap_or_default();
                styles::merge_panes(table, &mut style);
                if !style.is_empty() {
                    attrs.insert("style".into(), Value::Object(style));
                }
                for shelf in ["rows", "cols"] {
                    if let Some(s) = all
                        .iter()
                        .rev()
                        .find(|n| tag(**n).to_lowercase() == shelf && !text(**n).trim().is_empty())
                    {
                        count += 1;
                        let mut sa = Object::new();
                        sa.insert("text".into(), json!(text(*s).trim()));
                        sa.extend(self.attrs(*s)?);
                        attrs.insert(
                            if shelf == "cols" { "columns" } else { "rows" }.into(),
                            json!(fields(text(*s).trim())),
                        );
                        children.push(self.node(
                            &["worksheet", name, "shelf", shelf, &count.to_string()],
                            ("layout_zone", "shelf"),
                            shelf,
                            sa,
                            Value::Null,
                            vec![],
                        )?);
                    }
                }
                if !is_forecast
                    && blend.is_none()
                    && !attrs.contains_key("mixed_detail")
                    && let Some(view) = child(table, "view")
                {
                    let placed = Self::placed_view(&attrs, &encodings);
                    let totals = self.share_measures(view, &placed);
                    let mut shown: HashSet<String> = [&placed.rows, &placed.columns, &placed.marks]
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect();
                    let filtered: HashSet<String> = all
                        .iter()
                        .filter(|n| tag(**n) == "filter")
                        .filter_map(|n| self.refs(attr(*n, "column")).pop())
                        .collect();
                    shown.extend(
                        listed_measures
                            .iter()
                            .filter(|_| {
                                shown.iter().any(|pill| {
                                    ["Multiple Values", "Measure Values"]
                                        .contains(&pill.trim_start_matches(':'))
                                })
                            })
                            .filter_map(|pill| self.refs(pill).pop())
                            .collect::<Vec<_>>(),
                    );
                    for total in &totals {
                        shown.remove(total["pill"].as_str().unwrap_or(""));
                    }
                    let along = self.along_measures(table, view, &placed, (&shown, &filtered))?;
                    if !totals.is_empty() {
                        layers.insert("totals".into(), totals.into());
                    }
                    if !along.is_empty() {
                        layers.insert("along".into(), along.into());
                    }
                }
                if !layers.is_empty() {
                    attrs.insert("panes".into(), layers.into());
                }
                let own_filters: Vec<_> = all
                    .iter()
                    .copied()
                    .filter(|n| tag(*n) == "filter")
                    .collect();
                let slices: Vec<String> = all
                    .iter()
                    .filter(|n| {
                        tag(**n) == "column"
                            && n.parent().is_some_and(|parent| tag(parent) == "slices")
                    })
                    .map(|n| text(*n).trim().to_owned())
                    .collect();
                let inherited = shared_filters.iter().copied().filter(|filter| {
                    let column = attr(*filter, "column");
                    slices.iter().any(|slice| slice == column)
                        && own_filters.iter().all(|own| attr(*own, "column") != column)
                });
                for f in own_filters.iter().copied().chain(inherited) {
                    count += 1;
                    children.extend(self.filters(f, name, "worksheet", count)?);
                }
            }
            let shows_values = ["rows", "columns"]
                .iter()
                .filter_map(|shelf| attrs.get(*shelf)?.as_array())
                .flatten()
                .filter_map(Value::as_str)
                .chain(
                    encodings
                        .iter()
                        .flat_map(|(_, fields)| fields)
                        .map(String::as_str),
                )
                .any(|field| {
                    matches!(
                        field.trim_start_matches(':'),
                        "Multiple Values" | "Measure Values"
                    )
                });
            if shows_values {
                attrs.insert("measure_values".into(), json!(unique(listed_measures)));
            }
            if !encodings.is_empty() {
                let encoding: Object = encodings
                    .into_iter()
                    .map(|(k, v)| (k, json!(unique(v))))
                    .collect();
                attrs.insert("encodings".into(), encoding.into());
            }
            for n in elements(ws).filter(|n| tag(*n) != "table") {
                count += 1;
                if tag(n) == "filter" {
                    children.extend(self.filters(n, name, "worksheet", count)?);
                } else {
                    children.push(self.unknown(n, "worksheet", name, count)?);
                }
            }
            nodes.push(self.node(
                &["worksheet", name],
                ("page", "worksheet"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn zone_attrs(&self, n: Node<'_, '_>) -> Result<Object> {
        let mut attrs = self.attrs(n)?;
        for key in ["type", "type-v2"] {
            let variant = n.attributes().find(|attribute| {
                attribute.namespace().is_none()
                    && attribute
                        .name()
                        .strip_prefix("_.fcp.")
                        .and_then(|name| name.split_once("..."))
                        .is_some_and(|(_, name)| name == key)
            });
            if let Some(variant) = variant {
                attrs.entry(key).or_insert_with(|| json!(variant.value()));
            }
        }
        let points = child(n, "flipboard")
            .and_then(|board| child(board, "story-points"))
            .into_iter()
            .flat_map(elements)
            .filter(|n| tag(*n) == "story-point")
            .map(|point| {
                let changes = child(point, "capturedDeltas");
                let has_changes = changes.is_some_and(|changes| {
                    changes.descendants().any(|n| {
                        n.is_element()
                            && !["capturedDeltas", "worksheet", "selection-collection"]
                                .contains(&tag(n))
                    })
                });
                json!({
                    "id": attr(point, "id"),
                    "caption": attr(point, "caption").trim(),
                    "sheet": attr(point, "captured-sheet"),
                    "has_changes": has_changes,
                })
            })
            .collect::<Vec<_>>();
        if !points.is_empty() {
            attrs.insert("story_points".into(), points.into());
        }
        if let Some(button) = child(n, "button") {
            let action = attr(button, "action").trim();
            let window = action
                .strip_prefix("tabdoc:goto-sheet")
                .map(|target| target.trim().trim_start_matches("window-id="));
            let names = self.window_names.borrow();
            let sheet = window.and_then(|id| names.get(&id.trim_matches('"').to_uppercase()));
            let label = child(button, "button-visual-state").and_then(|state| {
                ["caption", "tooltip-text"]
                    .into_iter()
                    .filter_map(|name| child(state, name))
                    .map(|n| text(n).trim().to_owned())
                    .find(|label| !label.is_empty())
            });
            self.charge(
                64 + 6 * (sheet.map_or(0, String::len) + label.as_ref().map_or(0, String::len)),
            )?;
            attrs.insert(
                "button".into(),
                json!({"opens_sheet": window.is_some(), "sheet": sheet, "label": label}),
            );
        }
        if let Some(zs) = styles::zone_style(n) {
            attrs.insert("zone_style".into(), Value::Object(zs));
        }
        if let Some(formatted) = child(n, "formatted-text") {
            let content: String = self
                .walk(formatted)?
                .into_iter()
                .filter(|node| tag(*node) == "run")
                .map(|node| spoken(&text(node)).to_owned())
                .collect();
            if content.len() > MAX_SCALAR_BYTES {
                return Err("scalar_limit");
            }
            attrs.insert(
                "text_content".into(),
                json!(content.replace("\r\n", "\n").replace('\u{fffc}', "").trim()),
            );
            let runs = styles::formatted_runs(formatted);
            if !runs.is_empty() {
                attrs.insert("text_runs".into(), Value::Array(runs));
            }
        }
        Ok(attrs)
    }

    fn zone(&self, n: Node<'_, '_>, db: &str, key: &str) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "zone",
                "add-in",
                "button",
                "button-caption-font-style",
                "button-visual-state",
                "caption",
                "capturedDeltas",
                "column",
                "dashboard",
                "datasource",
                "flipboard",
                "format",
                "formatted-text",
                "image-path",
                "instance-settings",
                "layout-cache",
                "run",
                "selection-collection",
                "setting",
                "story-point",
                "story-points",
                "toggle-action",
                "tooltip-text",
                "type-settings",
                "worksheet",
                "zone-style",
            ],
            &[],
        )?;
        let zone_id = first(n, &["id"], key);
        let name = first(n, &["name", "type"], zone_id);
        let children = elements(n)
            .enumerate()
            .filter(|(_, n)| tag(*n) == "zone")
            .map(|(i, n)| self.zone(n, db, &format!("{key}_{i}")))
            .collect::<Result<Vec<_>>>()?;
        self.node(
            &["dashboard", db, "zone", zone_id, key],
            ("layout_zone", "zone"),
            name,
            self.zone_attrs(n)?,
            Value::Null,
            children,
        )
    }

    fn controls(&self, n: &Value, controls: &mut Vec<Value>) -> Result<()> {
        if n["kind"] == "layout_zone" {
            let attrs = n["attributes"].as_object().ok_or("internal")?;
            let get = |keys: &[&str]| {
                keys.iter()
                    .filter_map(|key| attrs.get(*key).and_then(Value::as_str))
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_owned()
            };
            let kind = get(&["type", "type-v2"]).to_lowercase();
            if ["filter", "paramctrl", "parameter", "quickfilter"].contains(&kind.as_str()) {
                let raw = self.dated(&get(&["param", "field", "name"]), true);
                let target = self.refs(&raw).pop().unwrap_or_else(|| raw.trim().into());
                if !target.is_empty() {
                    let float = |keys: &[&str]| -> Result<f64> {
                        let value = keys
                            .iter()
                            .find_map(|key| attrs.get(*key).and_then(Value::as_str))
                            .unwrap_or("");
                        let v = if value.is_empty() {
                            0.0
                        } else {
                            value.parse::<f64>().map_err(|_| "invalid_numeric")?
                        };
                        if !v.is_finite() {
                            return Err("invalid_numeric");
                        }
                        Ok(v)
                    };
                    let z = get(&["z_order"]);
                    let z = if z.is_empty() {
                        0
                    } else {
                        z.parse::<i64>().map_err(|_| "invalid_numeric")?
                    };
                    let mut control = Object::new();
                    let key = if ["paramctrl", "parameter"].contains(&kind.as_str()) {
                        "parameter"
                    } else {
                        "field"
                    };
                    control.insert(key.into(), json!(target));
                    let title = get(&["title", "text_content"]);
                    control.insert(
                        "title".into(),
                        json!(if title.is_empty() { target } else { title }),
                    );
                    control.insert("type".into(), json!(kind));
                    control.insert("layout".into(),json!({"x":float(&["x"])?,"y":float(&["y"])?,"width":float(&["w","width"])?,"height":float(&["h","height"])?,"z_index":z,"layout_mode":if get(&["floating"]).is_empty() { "tiled" } else { "floating" }}));
                    if key == "field"
                        && let Some(q) = self.qualified.captures(&raw)
                    {
                        control.insert("datasource".into(), json!(q[1].trim()));
                    }
                    for key in ["zone_style", "text_runs"] {
                        if let Some(value) = attrs.get(key) {
                            control.insert(key.into(), value.clone());
                        }
                    }
                    let mode = get(&["mode"]);
                    if !mode.is_empty() {
                        control.insert("mode".into(), json!(mode.to_ascii_lowercase()));
                    }
                    controls.push(control.into());
                }
            }
        }
        for child in n["children"].as_array().ok_or("internal")? {
            self.controls(child, controls)?;
        }
        Ok(())
    }

    fn navigators(&self, db: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut configs = Vec::new();
        for n in self.walk(db)?.into_iter().filter(|n| tag(*n) == "add-in") {
            let identity = n
                .attributes()
                .map(|a| a.value().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            if !identity.contains("hierarchynavigator") && !identity.contains("hierarchy-navigator")
            {
                continue;
            }
            let instance = attr(n, "instance-id");
            if !instance.is_empty() && seen.contains(instance) {
                continue;
            }
            let raw = self
                .walk(n)?
                .into_iter()
                .find(|n| tag(*n) == "setting" && attr(*n, "key") == "data")
                .map(|n| attr(n, "value"))
                .unwrap_or("");
            let Ok(config) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if !config.is_object() {
                continue;
            }
            if !instance.is_empty() {
                seen.insert(instance);
            }
            let mut record = json!({"instance_id":instance,"config":config});
            if let Some(parent) = n.parent().filter(|p| tag(*p) == "zone") {
                let geometry = self.attrs(parent)?;
                if !geometry.is_empty() {
                    record["geometry"] = geometry.into();
                }
            }
            configs.push(record);
        }
        Ok(configs)
    }

    fn dashboards(&self, container: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, db) in elements(container).enumerate() {
            if tag(db) != "dashboard" {
                return Err("unsupported_structure");
            }
            let fallback = format!("dash_{idx}");
            let name = first(db, &["name"], &fallback);
            let mut count = 0;
            let mut children = Vec::new();
            for n in elements(db) {
                match tag(n) {
                    "zones" => {
                        for (i, z) in elements(n).enumerate() {
                            count += 1;
                            children.push(self.zone(z, name, &format!("z_{i}_{count}"))?);
                        }
                    }
                    "actions" => children.extend(self.actions(n, name, "dashboard")?),
                    _ => {
                        count += 1;
                        children.push(self.unknown(n, "dashboard", name, count)?);
                    }
                }
            }
            let mut attrs = self.attrs(db)?;
            let mut controls = Vec::new();
            for n in &children {
                self.controls(n, &mut controls)?;
            }
            if !controls.is_empty() {
                attrs.insert("controls".into(), controls.into());
            }
            if let Some(size) = child(db, "size") {
                attrs.insert(
                    "size".into(),
                    json!({
                        "width": first(size, &["maxwidth", "minwidth"], "0"),
                        "height": first(size, &["maxheight", "minheight"], "0"),
                    }),
                );
            }
            let nav = self.navigators(db)?;
            if !nav.is_empty() {
                attrs.insert("hierarchy_navigators".into(), nav.into());
            }
            if let Some(formatted) = child(db, "layout-options")
                .and_then(|options| child(options, "title"))
                .and_then(|title| child(title, "formatted-text"))
            {
                let mut runs = styles::formatted_runs(formatted);
                if !runs.is_empty() {
                    styles::expand_runs(&mut runs, name, "");
                    attrs.insert("title_runs".into(), runs.into());
                }
            }
            let mut style = child(db, "style")
                .map(styles::style_rules)
                .unwrap_or_default();
            if let Some(color) = styles::root_background(db) {
                style
                    .entry("dashboard")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .expect("dashboard style")
                    .entry("background_color")
                    .or_insert(color);
            }
            if !style.is_empty() {
                attrs.insert("style".into(), Value::Object(style));
            }
            nodes.push(self.node(
                &["dashboard", name],
                ("page", "dashboard"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn actions(
        &self,
        container: Node<'_, '_>,
        owner: &str,
        owner_type: &str,
    ) -> Result<Vec<Value>> {
        self.known_structure(
            container,
            &[
                "actions",
                "datasources",
                "datasource",
                "datasource-dependencies",
                "column",
                "edit-group-action",
                "edit-parameter-action",
                "nav-action",
                "exclude-sheet",
                "activation",
                "agg-type",
                "param",
                "params",
                "source",
                "_.fcp.GroupActionAddRemove.true...add-or-remove-marks",
                "_.fcp.ParameterActionClearSelection.true...clear-option",
            ],
            &["action"],
        )?;
        let mut nodes = Vec::new();
        let actions = elements(container).filter_map(|n| {
            let (_, kind) = ACTION_TAGS.iter().find(|(name, _)| *name == tag(n))?;
            Some((n, *kind))
        });
        for (i, (n, kind)) in actions.enumerate() {
            let fallback = format!("action_{i}");
            let name = first(n, &["name"], &fallback);
            let mut attrs = self.attrs(n)?;
            if !kind.is_empty() {
                attrs.insert("action_kind".into(), json!(kind));
            }
            for c in elements(n) {
                match plain_tag(c) {
                    "activation" => {
                        attrs.insert("activation".into(), json!(attr(c, "type")));
                        if let Some(clear) = attribute(c, "auto-clear") {
                            attrs.insert(
                                "auto_clear".into(),
                                json!(clear.eq_ignore_ascii_case("true")),
                            );
                        }
                    }
                    "source" => {
                        attrs.insert("source_dashboard".into(), json!(attr(c, "dashboard")));
                        attrs.insert(
                            "source_worksheet".into(),
                            json!(attribute(c, "worksheet").unwrap_or(attr(c, "sheet"))),
                        );
                        let excluded: Vec<_> = elements(c)
                            .filter(|n| tag(*n) == "exclude-sheet")
                            .map(|n| attr(n, "name"))
                            .collect();
                        if !excluded.is_empty() {
                            attrs.insert("source_excluded".into(), json!(excluded));
                        }
                    }
                    "params" if kind == "navigation" => {
                        let names = self.window_names.borrow();
                        let values: Vec<_> = elements(c)
                            .map(|p| {
                                let value = attr(p, "value");
                                names
                                    .get(&value.to_uppercase())
                                    .map_or(value, String::as_str)
                            })
                            .collect();
                        attrs.insert("navigation_targets".into(), json!(values));
                    }
                    "params" => {
                        for p in elements(c)
                            .filter(|n| tag(*n) == "param" && !attr(*n, "name").is_empty())
                        {
                            attrs.insert(
                                format!("param_{}", attr(p, "name").replace('-', "_")),
                                json!(attr(p, "value")),
                            );
                        }
                    }
                    "agg-type" => {
                        attrs.insert("aggregation".into(), json!(attr(c, "type")));
                    }
                    "clear-option" => {
                        attrs.insert("clear_option".into(), json!(attr(c, "type")));
                        attrs.insert("clear_value".into(), json!(attr(c, "value")));
                    }
                    "add-or-remove-marks" => {
                        attrs.insert("set_mode".into(), json!(attr(c, "value")));
                    }
                    "command" => {
                        attrs.insert("command".into(), json!(attr(c, "command")));
                        for p in elements(c)
                            .filter(|n| tag(*n) == "param" && !attr(*n, "name").is_empty())
                        {
                            attrs.insert(
                                format!("command_{}", attr(p, "name").replace('-', "_")),
                                json!(attr(p, "value")),
                            );
                        }
                    }
                    "link" => {
                        attrs.insert("target_url".into(), json!(attr(c, "expression")));
                        if attr(c, "url-escape").eq_ignore_ascii_case("true") {
                            attrs.insert("url_escape".into(), json!(true));
                        }
                    }
                    _ => {}
                }
            }
            nodes.push(self.node(
                &[owner_type, owner, "action", name, &i.to_string()],
                ("unknown", "action"),
                name,
                attrs,
                self.raw(n)?,
                vec![],
            )?);
        }
        Ok(nodes)
    }

    fn workbook(&self, root: Node<'_, '_>, name: &str) -> Result<Value> {
        let all = self.walk(root)?;
        for &node in &all {
            if tag(node) == "column" && !attr(node, "name").is_empty() {
                let field = strip_brackets(attr(node, "name"));
                let datetime = attr(node, "datatype") == "datetime";
                self.datetime_columns
                    .borrow_mut()
                    .entry(field.to_owned())
                    .and_modify(|valid| *valid &= datetime)
                    .or_insert(datetime);
            }
        }
        let mut children = Vec::new();
        let mut count = 0;
        let windows = Windows::read(root);
        self.window_names.replace(windows.names.clone());
        let shared_filters: Vec<_> = child(root, "shared-views")
            .into_iter()
            .flat_map(elements)
            .flat_map(elements)
            .filter(|n| tag(*n) == "filter")
            .collect();
        for n in elements(root) {
            match tag(n) {
                "datasources" => children.extend(self.datasources(n)?),
                "worksheets" => children
                    .extend(windows.arrange("worksheet", self.worksheets(n, &shared_filters)?)),
                "dashboards" => {
                    children.extend(windows.arrange("dashboard", self.dashboards(n)?));
                }
                "actions" => children.extend(self.actions(n, name, "workbook")?),
                "datasource-relationships" => self.known_structure(
                    n,
                    &[
                        "datasource-relationships",
                        "datasource-relationship",
                        "column-mapping",
                        "map",
                    ],
                    &[],
                )?,
                _ => {
                    count += 1;
                    children.push(self.unknown(n, "workbook", name, count)?);
                }
            }
        }
        let mut dependencies: HashMap<&str, Vec<Node<'_, '_>>> = HashMap::new();
        let blend_links = self.blend_links(&all);
        for n in all
            .iter()
            .copied()
            .filter(|n| tag(*n) == "datasource-dependencies" && !attr(*n, "datasource").is_empty())
        {
            dependencies
                .entry(attr(n, "datasource"))
                .or_default()
                .extend(elements(n).filter(|n| tag(*n) == "column"));
        }
        for ds in &mut children {
            if ds["kind"] != "datasource" {
                continue;
            }
            let dsname = ds["name"].as_str().ok_or("internal")?.to_owned();
            let columns = dependencies
                .get(dsname.as_str())
                .map_or(&[][..], Vec::as_slice);
            let list = ds["children"].as_array_mut().ok_or("internal")?;
            let mut existing = list
                .iter()
                .filter(|c| {
                    matches!(
                        c["kind"].as_str(),
                        Some("field" | "calculation" | "parameter")
                    )
                })
                .filter_map(|c| c["name"].as_str().map(str::to_owned))
                .collect::<HashSet<_>>();
            for (i, n) in columns.iter().enumerate() {
                let col = first(*n, &["name", "caption"], "");
                if !col.is_empty() && existing.insert(col.to_owned()) {
                    list.push(self.column(*n, &dsname, 100_000 + i)?);
                }
            }
        }
        for index in 0..children.len() {
            if children[index]["kind"] != "datasource" {
                continue;
            }
            let dsname = children[index]["name"]
                .as_str()
                .ok_or("internal")?
                .to_owned();
            let linked = self.link_columns(&all, &children, &dsname)?;
            let week_start = children[index]["attributes"]["week_start"]
                .as_str()
                .unwrap_or("sunday")
                .to_owned();
            let list = children[index]["children"]
                .as_array_mut()
                .ok_or("internal")?;
            list.extend(linked);
            let derived = self.date_columns(&dsname, &week_start, list)?;
            list.extend(derived);
            let shares = self.share_columns(&dsname, list)?;
            list.extend(shares);
            let alongs = self.along_columns(&dsname, list)?;
            list.extend(alongs);
        }
        self.choose_empty_values(&mut children)?;
        sets::read_set_values(&mut children);
        let mut attrs = Object::new();
        attrs.insert("version".into(), json!(attr(root, "version")));
        attrs.insert("attrib".into(), self.attrs(root)?.into());
        if !blend_links.is_empty() {
            attrs.insert("blend_links".into(), blend_links.into());
        }
        let style = child(root, "style")
            .map(styles::style_rules)
            .unwrap_or_default();
        if !style.is_empty() {
            attrs.insert("style".into(), Value::Object(style));
        }
        let palettes = child(root, "preferences").map_or_else(Vec::new, styles::palettes);
        if !palettes.is_empty() {
            attrs.insert("palettes".into(), palettes.into());
        }
        let unrecognized = self.unrecognized.borrow();
        if !unrecognized.is_empty() {
            attrs.insert("unrecognized_elements".into(), json!(*unrecognized));
        }
        self.node(
            &["workbook", name],
            ("document", "workbook"),
            name,
            attrs,
            Value::Null,
            children,
        )
    }
}

pub fn import_request(input: &[u8]) -> Result<Value> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("input_limit");
    }
    let request: Value = serde_json::from_slice(input).map_err(|_| "invalid_request")?;
    let object = request.as_object().ok_or("invalid_request")?;
    if object.len() != 5 || request["protocol"] != PROTOCOL {
        return Err("invalid_request");
    }
    let xml = request["xml"].as_str().ok_or("invalid_request")?;
    let name = request["source_name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or("invalid_request")?;
    let workbook = request["workbook_name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or("invalid_request")?;
    let provenance = request["provenance"].as_object().ok_or("invalid_request")?;
    if provenance.len() != 5
        || provenance.get("schema_version").and_then(Value::as_str) != Some("1.0")
        || provenance.get("hash_algorithm").and_then(Value::as_str) != Some("sha256")
        || provenance.get("origin").and_then(Value::as_str) != Some("tableau")
    {
        return Err("invalid_request");
    }
    let hash = provenance
        .get("artifact_hash")
        .and_then(Value::as_str)
        .ok_or("invalid_request")?;
    let path = provenance
        .get("artifact_path")
        .and_then(Value::as_str)
        .ok_or("invalid_request")?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || path.is_empty()
        || path.len() > 16384
        || path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|p| p == ".." || p.is_empty())
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err("invalid_request");
    }
    if xml.len() > MAX_XML_BYTES {
        return Err("input_limit");
    }
    preflight(xml)?;
    let xml = xml
        .replace(&format!("{TABLE_OWNER}cnt:"), "[usr:")
        .replace(TABLE_OWNER, "[");
    let doc = Document::parse_with_options(
        &xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            entity_resolver: None,
        },
    )
    .map_err(|error| match error {
        roxmltree::Error::NodesLimitReached => "node_limit",
        _ => "invalid_xml",
    })?;
    let mut pending = vec![(doc.root(), 1)];
    while let Some((n, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            return Err("depth_limit");
        }
        if n.attributes().any(|a| {
            (matches!(a.name(), "ui-builder" | "ui-enumeration")
                || (tag(n) == "filter" && a.name() == "class"))
                && !a.value().is_ascii()
        }) {
            return Err("unsupported_structure");
        }
        if n.is_element() && text(n).len() > MAX_SCALAR_BYTES {
            return Err("scalar_limit");
        }
        if n.text().is_some_and(|s| s.len() > MAX_SCALAR_BYTES)
            || n.attributes()
                .any(|a| a.value().len() > MAX_SCALAR_BYTES || a.name().len() > MAX_SCALAR_BYTES)
        {
            return Err("scalar_limit");
        }
        pending.extend(n.children().map(|c| (c, depth + 1)));
    }
    let parser = Parser::new()?;
    let root = parser.workbook(doc.root_element(), workbook)?;
    let mut ids = HashSet::new();
    let mut pending = vec![&root];
    while let Some(n) = pending.pop() {
        if !ids.insert(n["node_id"].as_str().ok_or("internal")?) {
            return Err("duplicate_identity");
        }
        pending.extend(n["children"].as_array().ok_or("internal")?);
    }
    Ok(
        json!({"schema_version":"2.0.0","origin_kind":"tableau","root":root,"provenance":provenance,"metadata":{"source_name":name}}),
    )
}

fn preflight(xml: &str) -> Result<()> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(xml);
    let mut depth = 1usize;
    let mut nodes = 0u32;
    let mut attributes = 0usize;
    loop {
        let event = reader.read_event().map_err(|_| "invalid_xml")?;
        nodes += 1;
        if nodes > MAX_NODES * 2 {
            return Err("node_limit");
        }
        match event {
            Event::Start(ref element) | Event::Empty(ref element) => {
                if depth + 1 > MAX_DEPTH {
                    return Err("depth_limit");
                }
                if element.name().as_ref().len() > MAX_SCALAR_BYTES {
                    return Err("scalar_limit");
                }
                let mut element_attributes = 0usize;
                for a in element.attributes().with_checks(false) {
                    element_attributes += 1;
                    attributes += 1;
                    if element_attributes > 1024 || attributes > 8_000_000 {
                        return Err("attribute_limit");
                    }
                    let a = a.map_err(|_| "invalid_xml")?;
                    if a.value.len() > MAX_SCALAR_BYTES || a.key.as_ref().len() > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                }
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                }
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or("invalid_xml")?,
            Event::DocType(_) => return Err("unsafe_xml"),
            Event::Decl(declaration) => {
                if let Some(encoding) = declaration.encoding() {
                    let encoding = encoding.map_err(|_| "invalid_xml")?;
                    if !encoding.eq_ignore_ascii_case(b"utf-8")
                        && !encoding.eq_ignore_ascii_case(b"utf8")
                    {
                        return Err("unsupported_encoding");
                    }
                }
            }
            Event::Text(t) if t.len() > MAX_SCALAR_BYTES => return Err("scalar_limit"),
            Event::CData(t) if t.len() > MAX_SCALAR_BYTES => return Err("scalar_limit"),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_indexes_keep_growing_after_the_integer_range() {
        assert_eq!(nested_index("1", 2), "102");
        assert_eq!(nested_index("1", 100), "200");
        let mut index = "1".to_owned();
        for _ in 0..30 {
            index = nested_index(&index, 1);
        }
        assert_eq!(index, format!("1{}", "01".repeat(30)));
    }

    #[test]
    fn conditional_sets_use_the_member_grain_and_keep_exclusions() {
        let parser = Parser::new().unwrap();
        let xml = r#"<group name='[Large]'><groupfilter function='filter' expression='SUM([n]) &gt; [Parameters].[limit]'><groupfilter function='except'><groupfilter function='level-members' level='[none:id:nk]'/><groupfilter function='union'><groupfilter function='member' level='[none:id:nk]' member='&quot;x&quot;'/><groupfilter function='member' level='[none:id:nk]' member='%null%'/></groupfilter></groupfilter></groupfilter></group>"#;
        let document = Document::parse(xml).unwrap();
        let set = parser.set(document.root_element(), "fact", 0).unwrap();
        assert_eq!(set["kind"], "calculation");
        assert_eq!(
            set["attributes"]["formula"],
            r#"IFNULL({ FIXED [id] : SUM([n]) > [Parameters].[limit] }, FALSE) AND (ISNULL([id]) OR [id] <> "x") AND NOT ISNULL([id])"#
        );
        let other = xml.replace("union", "intersect");
        let document = Document::parse(&other).unwrap();
        assert!(parser.conditional_set(document.root_element()).is_none());
    }

    #[test]
    fn names_with_escaped_brackets_are_read_whole() {
        let parser = Parser::new().unwrap();
        for (text, expected) in [
            ("[Parameters].[[IN]] Deals]", vec!["[IN]] Deals"]),
            ("[a]+[ds].[b [USD]]]", vec!["a", "b [USD]]"]),
            ("[a][b]", vec!["a", "b"]),
        ] {
            assert_eq!(parser.refs(text), expected, "{text}");
        }
    }

    #[test]
    fn namespaced_attributes_do_not_replace_plain_ones() {
        let document = Document::parse(
            r#"<a xmlns:user="u" user:name="wrong" user:caption="wrong" name="right"/>"#,
        )
        .unwrap();
        let node = document.root_element();
        assert_eq!(attr(node, "name"), "right");
        assert_eq!(first(node, &["caption"], "fallback"), "fallback");
    }
}
