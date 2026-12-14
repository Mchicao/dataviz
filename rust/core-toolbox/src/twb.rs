use crate::args::{Failure, Outcome, exact_keys, object, text};
use crate::py;
use crate::xml::{attr, children, descendants, parse};
use roxmltree::{Node, NodeId};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const WELL_KNOWN: [(&str, &str); 7] = [
    (XML_NAMESPACE, "xml"),
    ("http://www.w3.org/1999/xhtml", "html"),
    ("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "rdf"),
    ("http://schemas.xmlsoap.org/wsdl/", "wsdl"),
    ("http://www.w3.org/2001/XMLSchema", "xs"),
    ("http://www.w3.org/2001/XMLSchema-instance", "xsi"),
    ("http://purl.org/dc/elements/1.1/", "dc"),
];

struct Namespaces<'a> {
    prefixes: HashMap<&'a str, String>,
    declared: Vec<(&'a str, String)>,
}

impl<'a> Namespaces<'a> {
    fn register(&mut self, uri: &'a str) {
        if self.prefixes.contains_key(uri) || uri == XML_NAMESPACE {
            return;
        }
        let prefix = WELL_KNOWN
            .iter()
            .find(|(known, _)| *known == uri)
            .map_or_else(
                || format!("ns{}", self.prefixes.len()),
                |(_, p)| (*p).to_owned(),
            );
        self.prefixes.insert(uri, prefix.clone());
        self.declared.push((uri, prefix));
    }

    fn qualify(&self, uri: Option<&str>, name: &str) -> String {
        match uri {
            None => name.to_owned(),
            Some(XML_NAMESPACE) => format!("xml:{name}"),
            Some(uri) => format!(
                "{}:{name}",
                self.prefixes.get(uri).map_or("", String::as_str)
            ),
        }
    }
}

fn collect_namespaces<'a>(root: Node<'a, '_>) -> Namespaces<'a> {
    let mut namespaces = Namespaces {
        prefixes: HashMap::new(),
        declared: Vec::new(),
    };
    for node in root.descendants().filter(Node::is_element) {
        if let Some(uri) = node.tag_name().namespace() {
            namespaces.register(uri);
        }
        for attribute in node.attributes() {
            if let Some(uri) = attribute.namespace() {
                namespaces.register(uri);
            }
        }
    }
    namespaces
        .declared
        .sort_by(|left, right| left.1.cmp(&right.1));
    namespaces
}

fn escape_cdata(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn escape_attrib(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#09;"),
            _ => out.push(c),
        }
    }
}

fn write_attribute(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    escape_attrib(value, out);
    out.push('"');
}

enum Step<'a, 'input> {
    Open(Node<'a, 'input>),
    Close(String),
}

fn has_content(node: Node) -> bool {
    node.children().any(|child| {
        child.is_element() || (child.is_text() && !child.text().unwrap_or_default().is_empty())
    })
}

fn serialize(root: Node, namespaces: &Namespaces, hide: &HashSet<NodeId>, out: &mut String) {
    let mut stack = vec![Step::Open(root)];
    while let Some(step) = stack.pop() {
        let node = match step {
            Step::Close(tag) => {
                out.push_str("</");
                out.push_str(&tag);
                out.push('>');
                continue;
            }
            Step::Open(node) => node,
        };
        if node.is_text() {
            escape_cdata(node.text().unwrap_or_default(), out);
            continue;
        }
        let tag = namespaces.qualify(node.tag_name().namespace(), node.tag_name().name());
        out.push('<');
        out.push_str(&tag);
        if node.id() == root.id() {
            for (uri, prefix) in &namespaces.declared {
                write_attribute(out, &format!("xmlns:{prefix}"), uri);
            }
        }
        let hidden = hide.contains(&node.id());
        let mut wrote_hidden = false;
        for attribute in node.attributes() {
            let name = namespaces.qualify(attribute.namespace(), attribute.name());
            let replaced =
                hidden && attribute.namespace().is_none() && attribute.name() == "hidden";
            wrote_hidden |= replaced;
            write_attribute(
                out,
                &name,
                if replaced { "true" } else { attribute.value() },
            );
        }
        if hidden && !wrote_hidden {
            write_attribute(out, "hidden", "true");
        }
        if !has_content(node) {
            out.push_str(" />");
            continue;
        }
        out.push('>');
        stack.push(Step::Close(tag));
        let content: Vec<Node> = node
            .children()
            .filter(|child| child.is_element() || child.is_text())
            .collect();
        stack.extend(content.into_iter().rev().map(Step::Open));
    }
}

fn hidden_targets(columns: Option<&Value>) -> Result<Option<HashSet<String>>, Failure> {
    let Some(value) = columns.filter(|value| py::truthy(value)) else {
        return Ok(None);
    };
    let items = value.as_array().ok_or("bad_unused_columns")?;
    let mut targets = HashSet::new();
    for item in items {
        let name = item.as_str().ok_or("bad_unused_columns")?;
        targets.insert(py::strip(&name.replace(['[', ']'], "")).to_owned());
    }
    Ok(Some(targets))
}

fn columns_to_hide(root: Node, unused: &Map<String, Value>) -> Result<HashSet<NodeId>, Failure> {
    let mut hide = HashSet::new();
    for datasources in descendants(root, "datasources") {
        for datasource in children(datasources, "datasource") {
            let name = attr(datasource, "name").unwrap_or("");
            let caption = attr(datasource, "caption").unwrap_or(name);
            let targets = match hidden_targets(unused.get(caption))? {
                Some(targets) => targets,
                None => match hidden_targets(unused.get(name))? {
                    Some(targets) => targets,
                    None => continue,
                },
            };
            for column in children(datasource, "column") {
                let Some(column_name) = attr(column, "name").filter(|name| !name.is_empty()) else {
                    continue;
                };
                let clean = column_name.replace(['[', ']'], "");
                if targets.contains(py::strip(&clean)) && attr(column, "hidden") != Some("true") {
                    hide.insert(column.id());
                }
            }
        }
    }
    Ok(hide)
}

pub fn optimize(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["content", "unused_columns"])?;
    let unused = object(args, "unused_columns")?;
    let document = parse(text(args, "content")?)?;
    let root = document.root_element();
    let hide = columns_to_hide(root, unused)?;
    let namespaces = collect_namespaces(root);
    let mut out = String::from("<?xml version='1.0' encoding='utf-8' ?>\n");
    serialize(root, &namespaces, &hide, &mut out);
    Ok(Value::String(out))
}
