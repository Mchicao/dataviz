use roxmltree::Node;

pub(crate) fn attr<'a>(node: Node<'a, '_>, name: &str) -> &'a str {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map_or("", |attribute| attribute.value())
}

pub(crate) fn children<'a, 'i>(
    node: Node<'a, 'i>,
    tag: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |child| child.has_tag_name(tag))
}

pub(crate) fn child_text<'a>(node: Node<'a, '_>, tag: &'static str) -> &'a str {
    children(node, tag)
        .next()
        .and_then(|child| child.text())
        .unwrap_or_default()
        .trim()
}

pub(crate) fn datasource_name<'a>(node: Node<'a, '_>) -> &'a str {
    match attr(node, "name") {
        "" => attr(node, "caption"),
        name => name,
    }
}

pub(crate) fn bare(name: &str) -> &str {
    name.strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
        .unwrap_or(name)
}

pub(crate) fn brackets(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find('[') {
        rest = &rest[start + 1..];
        let mut name = String::new();
        loop {
            let Some(end) = rest.find(']') else {
                return found;
            };
            name.push_str(&rest[..end]);
            rest = &rest[end + 1..];
            if !rest.starts_with(']') {
                break;
            }
            name.push(']');
            rest = &rest[1..];
        }
        found.push(name);
    }
    found
}
