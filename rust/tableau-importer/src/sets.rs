use std::collections::{BTreeSet, HashSet};

use roxmltree::Node;
use serde_json::{Value, json};

use super::{Object, Parser, Result, attr, elements, tag};

const VALUES: &str = " (In/Out)";

struct SetPill {
    source: String,
    name: String,
    has_values: bool,
}

fn inner(name: &str) -> Option<&str> {
    name.strip_prefix('[')?.strip_suffix(']')
}

fn lists_members<'a>(n: Node<'a, '_>, levels: &mut BTreeSet<&'a str>) -> bool {
    if tag(n) != "groupfilter" || !attr(n, "expression").is_empty() {
        return false;
    }
    let is_leaf = elements(n).next().is_none();
    match attr(n, "function") {
        "member" => {
            levels.insert(attr(n, "level"));
            is_leaf && !attr(n, "member").is_empty()
        }
        "empty-level" => {
            levels.insert(match attr(n, "level") {
                "" => attr(n, "member"),
                level => level,
            });
            is_leaf
        }
        "union" => !is_leaf && elements(n).all(|part| lists_members(part, levels)),
        _ => false,
    }
}

fn is_whole_level(n: Node<'_, '_>) -> bool {
    tag(n) == "groupfilter"
        && attr(n, "function") == "level-members"
        && elements(n).next().is_none()
}

fn has_fixed_members(set: Node<'_, '_>) -> bool {
    let is_identity = set
        .attributes()
        .any(|a| a.name() == "ui-builder" && a.value().eq_ignore_ascii_case("identity-set"));
    let [rule] = elements(set).collect::<Vec<_>>()[..] else {
        return false;
    };
    let mut levels = BTreeSet::new();
    let is_listed = if tag(rule) == "groupfilter" && attr(rule, "function") == "except" {
        let parts: Vec<_> = elements(rule).collect();
        match parts.as_slice() {
            [all, listed @ ..] if !listed.is_empty() => {
                levels.insert(attr(*all, "level"));
                is_whole_level(*all) && listed.iter().all(|part| lists_members(*part, &mut levels))
            }
            _ => false,
        }
    } else if is_whole_level(rule) {
        levels.insert(attr(rule, "level"));
        true
    } else {
        lists_members(rule, &mut levels)
    };
    let is_plain =
        |level: &&str| !level.is_empty() && (level.starts_with("[none:") || !level.contains(':'));
    !is_identity && is_listed && levels.len() == 1 && levels.iter().all(is_plain)
}

fn is_shown(set: Node<'_, '_>, name: &str) -> bool {
    name.contains(['&', '<', '>', '"', '\''])
        || set.document().input_text().contains(&format!("io:{name}:"))
}

impl Parser {
    pub(super) fn set_values(&self, set: Node<'_, '_>, datasource: &str) -> Result<Option<Value>> {
        let name = attr(set, "name");
        let Some(shown) = inner(name).filter(|shown| is_shown(set, shown)) else {
            return Ok(None);
        };
        if !has_fixed_members(set) {
            return Ok(None);
        }
        let caption = match attr(set, "caption") {
            "" => shown,
            caption => caption,
        };
        let values = format!("[{shown}{VALUES}]");
        self.charge(256 + 6 * (name.len() + caption.len()))?;
        let mut attrs = Object::new();
        for (key, value) in [
            ("caption", format!("In/Out({caption})")),
            ("datatype", "boolean".to_owned()),
            ("formula", name.to_owned()),
            ("name", values.clone()),
            ("role", "dimension".to_owned()),
            ("type", "nominal".to_owned()),
        ] {
            attrs.insert(key.to_owned(), json!(value));
        }
        self.node(
            &["datasource", datasource, "set values", name],
            ("calculation", "calculation"),
            &values,
            attrs,
            Value::Null,
            vec![],
        )
        .map(Some)
    }
}

fn set_pills(children: &[Value]) -> Vec<SetPill> {
    let mut found = Vec::new();
    for datasource in children
        .iter()
        .filter(|child| child["kind"] == "datasource")
    {
        let columns = datasource["children"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let names: HashSet<&str> = columns
            .iter()
            .filter_map(|column| column["name"].as_str())
            .collect();
        for set in columns
            .iter()
            .filter(|column| column["attributes"].get("set_target").is_some())
        {
            if let Some(name) = set["name"].as_str().and_then(inner) {
                found.push(SetPill {
                    source: datasource["name"].as_str().unwrap_or_default().to_owned(),
                    name: name.to_owned(),
                    has_values: names.contains(format!("[{name}{VALUES}]").as_str()),
                });
            }
        }
    }
    found
}

fn read_text(text: &mut String, pills: &[SetPill], scope: Option<&str>) {
    if !text.contains("io:") {
        return;
    }
    let is_near = |pill: &SetPill| scope.is_none_or(|source| source == pill.source);
    for pill in pills.iter().filter(|pill| pill.has_values) {
        let SetPill { source, name, .. } = pill;
        *text = text.replace(
            &format!("[{source}].[io:{name}:"),
            &format!("[{source}].[io:{name}{VALUES}:"),
        );
        let is_clear = is_near(pill)
            && pills
                .iter()
                .all(|other| other.name != *name || other.has_values || !is_near(other));
        for open in ["", "["] {
            if is_clear && text.starts_with(&format!("{open}io:{name}:")) {
                text.insert_str(open.len() + "io:".len() + name.len(), VALUES);
            }
        }
    }
}

fn read_value(value: &mut Value, pills: &[SetPill], scope: Option<&str>) {
    match value {
        Value::String(text) => read_text(text, pills, scope),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| read_value(item, pills, scope)),
        Value::Object(items) => items
            .values_mut()
            .for_each(|item| read_value(item, pills, scope)),
        _ => {}
    }
}

fn read_node(node: &mut Value, pills: &[SetPill], scope: Option<&str>) {
    for key in ["name", "attributes"] {
        read_value(&mut node[key], pills, scope);
    }
    for child in node["children"].as_array_mut().into_iter().flatten() {
        read_node(child, pills, scope);
    }
}

pub(super) fn read_set_values(children: &mut [Value]) {
    let pills = set_pills(children);
    if !pills.iter().any(|pill| pill.has_values) {
        return;
    }
    for node in children
        .iter_mut()
        .filter(|child| child["kind"] != "datasource")
    {
        let sources: Vec<&str> = node["attributes"]["datasources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|source| *source != "Parameters")
            .collect();
        let scope = match sources[..] {
            [source] => Some(source.to_owned()),
            _ => None,
        };
        read_node(node, &pills, scope.as_deref());
    }
}
