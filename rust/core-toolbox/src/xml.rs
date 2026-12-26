use crate::args::{Failure, raise};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::json;

const NODES_LIMIT: u32 = 16_000_000;

pub fn parse(content: &str) -> Result<Document<'_>, Failure> {
    let options = ParsingOptions {
        allow_dtd: true,
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(content, options)
        .map_err(|error| raise("xml_parse", json!({"message": error.to_string()})))?;
    let prolog = &content[..document.root_element().range().start];
    if prolog.contains("ATTLIST") || prolog.contains('%') {
        return Err(Failure::Reject("dtd_attribute_defaults"));
    }
    Ok(document)
}

pub fn is_named(node: Node, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

pub fn descendants<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> + 'a {
    node.descendants()
        .skip(1)
        .filter(move |candidate| is_named(*candidate, name))
}

pub fn children<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> + 'a {
    node.children()
        .filter(move |candidate| is_named(*candidate, name))
}

pub fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.namespace().is_none() && attribute.name() == name)
        .map(|attribute| attribute.value())
}

pub fn has_child_elements(node: Node) -> bool {
    node.children().any(|child| child.is_element())
}

pub fn leading_text(node: Node) -> String {
    let mut text = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            text.push_str(child.text().unwrap_or_default());
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaced_attributes_do_not_replace_plain_ones() {
        let document =
            parse(r#"<a xmlns:user="u" user:name="wrong" user:caption="wrong" name="right"/>"#)
                .unwrap_or_else(|_| panic!("valid XML"));
        let node = document.root_element();
        assert_eq!(attr(node, "name"), Some("right"));
        assert_eq!(attr(node, "caption"), None);
    }
}
