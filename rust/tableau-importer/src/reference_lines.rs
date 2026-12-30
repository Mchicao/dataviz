use roxmltree::Node;
use serde_json::{Value, json};

use crate::styles::clean_opaque_hex;
use crate::{MAX_LAYER_TEXT, Object, attr, child, elements, short_pills, tag};

const MAX_LINES: usize = 64;
const MAX_CONSTANT: usize = 64;
const COMPUTED: [&str; 7] = [
    "average", "constant", "max", "median", "min", "sum", "total",
];

pub(crate) fn is_target(line: Node<'_, '_>) -> bool {
    matches!(attr(line, "scope"), "" | "per-cell")
}

fn formats<'a>(table: Node<'a, 'a>, pane: Node<'a, 'a>, id: &'a str) -> Vec<(&'a str, &'a str)> {
    [table, pane]
        .into_iter()
        .filter_map(|node| child(node, "style"))
        .flat_map(elements)
        .filter(|n| tag(*n) == "style-rule" && attr(*n, "element") == "refline")
        .flat_map(elements)
        .filter(|n| {
            tag(*n) == "format" && matches!(attr(*n, "id"), own if own.is_empty() || own == id)
        })
        .map(|n| (attr(n, "attr"), attr(n, "value").trim()))
        .collect()
}

fn paint(line: &mut Object, formats: &[(&str, &str)]) {
    let last = |names: &[&str]| {
        formats
            .iter()
            .rev()
            .find(|(name, _)| names.contains(name))
            .map(|(_, value)| *value)
    };
    let stroke = last(&["stroke-color"]);
    let color = stroke.and_then(clean_opaque_hex);
    let is_hidden = (stroke.is_some_and(|raw| raw.starts_with('#')) && color.is_none())
        || last(&["line-visibility"]) == Some("off")
        || last(&["stroke-size"]) == Some("0");
    if is_hidden {
        line.insert("hidden".into(), json!(true));
    }
    if let Some(color) = color {
        line.insert("color".into(), json!(color));
    }
    if let Some(pattern @ ("dashed" | "dotted")) = last(&["line-pattern-only", "line-pattern"]) {
        line.insert("style".into(), json!(pattern));
    }
}

fn read_line(node: Node<'_, '_>, fields: &impl Fn(&str) -> Vec<String>) -> Object {
    let mut line = Object::new();
    let formula = attr(node, "formula").to_ascii_lowercase();
    let is_band = attr(node, "percentage-bands").eq_ignore_ascii_case("true")
        || elements(node).any(|n| tag(n) == "reference-line-value")
        || !COMPUTED.contains(&formula.as_str());
    for (key, is_told) in [
        ("boxplot", !attr(node, "boxplot-whisker-type").is_empty()),
        ("band", is_band),
        ("paired", !attr(node, "paired-id").is_empty()),
    ] {
        if is_told {
            line.insert(key.into(), json!(true));
        }
    }
    if !is_band {
        line.insert("formula".into(), json!(formula));
    }
    let scope = match attr(node, "scope") {
        "per-table" => "table",
        "per-pane" => "pane",
        _ => "cell",
    };
    line.insert("scope".into(), json!(scope));
    if let Some(axis) = short_pills(fields(attr(node, "axis-column"))).pop() {
        line.insert("axis".into(), json!(axis));
    }
    let value = attr(node, "value-column");
    if let Some(parameter) = value.strip_prefix("[Parameters].") {
        if parameter.len() <= MAX_LAYER_TEXT {
            line.insert("parameter".into(), json!(parameter));
        }
    } else if let Some(value) = short_pills(fields(value)).pop() {
        line.insert("value".into(), json!(value));
    }
    let constant = attr(node, "value").trim();
    if formula == "constant" && !constant.is_empty() && constant.len() <= MAX_CONSTANT {
        let number = constant.parse::<f64>().ok().filter(|n| n.is_finite());
        line.insert(
            "constant".into(),
            number.map_or_else(|| json!(constant), |number| json!(number)),
        );
    }
    let label = match attr(node, "label-type") {
        "automatic" if formula == "constant" => "<Value>",
        "automatic" | "computation" => "<Computation>",
        "value" => "<Value>",
        "custom" => attr(node, "label").trim(),
        _ => "",
    };
    if !label.is_empty() && label.len() <= MAX_LAYER_TEXT {
        line.insert("label".into(), json!(label));
    }
    line
}

pub(crate) fn read(table: Node<'_, '_>, fields: &impl Fn(&str) -> Vec<String>) -> Vec<Value> {
    child(table, "panes")
        .into_iter()
        .flat_map(elements)
        .flat_map(|pane| {
            elements(pane)
                .filter(|n| tag(*n) == "reference-line")
                .map(move |node| (pane, node))
        })
        .take(MAX_LINES + 1)
        .enumerate()
        .map(|(index, (pane, node))| {
            if index == MAX_LINES {
                return json!({});
            }
            let mut line = read_line(node, fields);
            paint(&mut line, &formats(table, pane, attr(node, "id")));
            Value::Object(line)
        })
        .collect()
}
