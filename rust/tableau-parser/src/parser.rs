use std::collections::{HashMap, HashSet};

use roxmltree::Node;
use serde_json::{Value, json};

const TOOLTIP_PREFIXES: [&str; 4] = ["tooltip", "Tooltip", "__", "TOOLTIP"];

fn is_named(node: Node, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|item| item.namespace().is_none() && item.name() == name)
        .map(|item| item.value())
}

fn filled_attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    attr(node, name).filter(|text| !text.is_empty())
}

fn descendants<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Vec<Node<'a, 'i>> {
    node.descendants()
        .skip(1)
        .filter(|item| is_named(*item, name))
        .collect()
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Vec<Node<'a, 'i>> {
    node.children()
        .filter(|item| is_named(*item, name))
        .collect()
}

fn is_worksheet_zone(zone: Node) -> bool {
    if matches!(
        attr(zone, "type-v2"),
        Some("filter" | "paramctrl" | "legend" | "title")
    ) {
        return false;
    }
    matches!(attr(zone, "type"), None | Some("worksheet"))
}

fn is_drawn(worksheet: Node) -> bool {
    worksheet
        .descendants()
        .skip(1)
        .any(|item| is_named(item, "mark") || is_named(item, "visualization"))
}

pub fn workbook_ir(root: Node) -> Value {
    let windows = descendants(root, "windows")
        .into_iter()
        .flat_map(|windows| children(windows, "window"));
    let mut order: HashMap<&str, usize> = HashMap::new();
    for (index, window) in windows.enumerate() {
        if attr(window, "class") == Some("dashboard")
            && let Some(name) = filled_attr(window, "name")
        {
            order.insert(name, index);
        }
    }
    let mut used: HashSet<&str> = HashSet::new();
    let mut dashboards: Vec<&str> = Vec::new();
    for dashboard in descendants(root, "dashboard") {
        let Some(zones) = children(dashboard, "zones").into_iter().next() else {
            continue;
        };
        for zone in descendants(zones, "zone") {
            if is_worksheet_zone(zone) {
                used.extend(attr(zone, "name"));
            }
        }
        dashboards.push(filled_attr(dashboard, "name").unwrap_or("Dashboard Sin Nombre"));
    }
    dashboards.sort_by_key(|name| order.get(name).copied().unwrap_or(order.len()));
    let worksheets = descendants(root, "worksheet");
    let drawn: HashSet<&str> = worksheets
        .iter()
        .filter(|sheet| is_drawn(**sheet))
        .filter_map(|sheet| filled_attr(*sheet, "name"))
        .collect();
    let standalone: Vec<&str> = worksheets
        .iter()
        .filter(|sheet| attr(**sheet, "hidden") != Some("true"))
        .filter_map(|sheet| filled_attr(*sheet, "name"))
        .filter(|name| {
            drawn.contains(name)
                && !used.contains(name)
                && !TOOLTIP_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    let dashboards: Vec<Value> = dashboards
        .into_iter()
        .map(|name| json!({"name": name}))
        .collect();
    json!({"dashboards": dashboards, "standalone": standalone})
}
