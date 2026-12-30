use crate::{
    InputLimits, Result, ensure_contained, entries, is_contained_dir, is_contained_file, name,
    node, read_json,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::Path;

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn label(value: Option<&Value>, fallback: &str) -> Result<String> {
    match value.filter(|v| truthy(v)) {
        None => Ok(fallback.to_owned()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err("Non-string presentation labels are outside the Rust PBIP import".into()),
    }
}

fn object(value: Value) -> Result<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err("Non-object PBIR documents are outside the Rust PBIP import".into()),
    }
}

fn optional_object(path: &Path, root: &Path, limits: &InputLimits) -> Result<Map<String, Value>> {
    if is_contained_file(path, root)? {
        object(read_json(path, root, limits)?)
    } else {
        Ok(Map::new())
    }
}

fn payload(data: Map<String, Value>) -> Value {
    if data.is_empty() {
        Value::Null
    } else {
        Value::Object(data)
    }
}

fn filter_items(data: &Map<String, Value>) -> Vec<Value> {
    data.get("filterConfig")
        .and_then(Value::as_object)
        .and_then(|config| config.get("filters"))
        .and_then(Value::as_array)
        .or_else(|| data.get("filters").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default()
}

fn filter_nodes(data: &Map<String, Value>, report: &str, scope: &[&str]) -> Result<Vec<Value>> {
    filter_items(data)
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let map = item
                .as_object()
                .ok_or("Non-object filters are outside the Rust PBIP import")?;
            let display = map
                .get("displayName")
                .filter(|v| truthy(v))
                .or_else(|| map.get("name"));
            let label = label(display, &format!("filter_{index}"))?;
            let index = index.to_string();
            let path: Vec<&str> = ["report", report]
                .into_iter()
                .chain(scope.iter().copied())
                .chain(["filter", index.as_str()])
                .collect();
            node("filter", "filter", &label, &path, json!({}), item, vec![])
        })
        .collect()
}

fn report_theme_payload(
    report: &Path,
    root: &Path,
    limits: &InputLimits,
    data: &Map<String, Value>,
) -> Value {
    let Some(collection) = data.get("themeCollection") else {
        return Value::Null;
    };
    let static_dir = report.join("StaticResources");
    if is_contained_dir(&static_dir, root, false).ok() != Some(true) {
        return Value::Null;
    }
    let bounded = InputLimits {
        max_file_bytes: limits.max_file_bytes.min(16 * 1024 * 1024),
        ..*limits
    };
    dataviz_core_pbi_analyzers::theme::read_report_theme(
        collection,
        data.get("resourcePackages").unwrap_or(&Value::Null),
        true,
        |rel| {
            let path = static_dir.join(rel);
            is_contained_file(&path, root).ok().filter(|found| *found)?;
            read_json(&path, root, &bounded).ok()
        },
    )
    .map_or(Value::Null, |theme| json!({"pbix_theme":theme}))
}

#[test]
fn imported_text_keeps_pbir_caption_and_color() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("label");
    std::fs::create_dir(&folder).unwrap();
    let body = r##"{"visual":{"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":[{"textRuns":[{"value":"Label","textStyle":{"color":"#112233"}}]}]}}]}}}"##;
    std::fs::write(folder.join("visual.json"), body).unwrap();
    let node = visual(&folder, &root, "report", "page", &InputLimits::default()).unwrap();
    assert_eq!(node["name"], "Label");
    assert_eq!(node["raw_payload"]["pbix_style"]["text_color"], "#112233");
}

#[test]
fn optional_theme_ignores_unreadable_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let report = root.join("Demo.Report");
    let folder = report.join("StaticResources/RegisteredResources");
    std::fs::create_dir_all(&folder).unwrap();
    let data = json!({"themeCollection":{"customTheme":{"name":"C.json","type":1}}});
    let limits = InputLimits {
        max_file_bytes: 64,
        ..InputLimits::default()
    };
    let read = || report_theme_payload(&report, &root, &limits, data.as_object().unwrap());
    for body in ["{".to_owned(), "x".repeat(65)] {
        std::fs::write(folder.join("C.json"), body).unwrap();
        assert_eq!(read(), Value::Null);
    }
    std::fs::write(folder.join("C.json"), r##"{"background":"#112233"}"##).unwrap();
    assert_eq!(read()["pbix_theme"]["colors"]["background"], "#112233");
}

pub(crate) fn report(report: &Path, root: &Path, limits: &InputLimits) -> Result<Value> {
    let report = ensure_contained(report, root, false)?;
    let report_name = name(&report)?;
    let definition = report.join("definition");
    if !is_contained_dir(&definition, root, false)? {
        return Err("PbixProj report layouts are outside the Rust PBIP import".into());
    }
    let mut nodes = Vec::new();
    let mut report_raw = Value::Null;
    let report_json = definition.join("report.json");
    if is_contained_file(&report_json, root)? {
        let data = object(read_json(&report_json, root, limits)?)?;
        report_raw = report_theme_payload(&report, root, limits, &data);
        let filters = filter_nodes(&data, report_name, &["report"])?;
        nodes.push(node(
            "unknown",
            "report_config",
            "report.json",
            &["report", report_name, "config"],
            json!({}),
            Value::Object(data),
            vec![],
        )?);
        nodes.extend(filters);
    }
    let pages_dir = definition.join("pages");
    if is_contained_dir(&pages_dir, root, false)? {
        let mut listed = Vec::new();
        let pages_json = pages_dir.join("pages.json");
        if is_contained_file(&pages_json, root)? {
            let data = object(read_json(&pages_json, root, limits)?)?;
            let order = match data.get("pageOrder") {
                None => json!([]),
                Some(order @ Value::Array(_)) => order.clone(),
                Some(_) => return Err("Non-array pageOrder is outside the Rust PBIP import".into()),
            };
            listed = order.as_array().cloned().unwrap_or_default();
            nodes.push(node(
                "unknown",
                "pages_metadata",
                "pages.json",
                &["report", report_name, "pages"],
                json!({"page_order":order}),
                Value::Object(data),
                vec![],
            )?);
        }
        let mut pages: Vec<_> = entries(&pages_dir, root, limits)?
            .into_iter()
            .filter(|p| p.is_dir())
            .collect();
        pages.sort_by_key(|page| {
            let id = page.file_name().and_then(|id| id.to_str());
            listed
                .iter()
                .position(|listed| listed.as_str() == id)
                .unwrap_or(listed.len())
        });
        for page in pages {
            nodes.push(page_node(&page, root, report_name, limits)?);
        }
    }
    add_actions(&mut nodes, &bookmarks(&definition, root, limits)?)?;
    node(
        "datasource",
        "report",
        report_name,
        &["report", report_name],
        json!({"format":"pbir"}),
        report_raw,
        nodes,
    )
}

const RESERVED_VISUAL_KEYS: [&str; 2] = ["config", "original_query"];

const MAX_BOOKMARK_DEPTH: usize = 8;

struct BookmarkReader<'a> {
    dir: &'a Path,
    root: &'a Path,
    limits: &'a InputLimits,
    read: HashSet<String>,
}

impl BookmarkReader<'_> {
    fn leaf(&mut self, name: &str) -> Value {
        let is_file =
            !name.is_empty() && !name.contains(['/', '\\']) && !matches!(name, "." | "..");
        if is_file && self.read.insert(name.to_owned()) {
            let path = self.dir.join(format!("{name}.bookmark.json"));
            if let Ok(found) = optional_object(&path, self.root, self.limits)
                && found.get("name").and_then(Value::as_str) == Some(name)
            {
                return Value::Object(found);
            }
        }
        json!({"name": name})
    }

    fn tree(&mut self, items: &[Value], depth: usize) -> Vec<Value> {
        if depth > MAX_BOOKMARK_DEPTH {
            return Vec::new();
        }
        items
            .iter()
            .map(|item| {
                let name = item.as_str().or(item["name"].as_str()).unwrap_or_default();
                match item["children"].as_array() {
                    None => self.leaf(name),
                    Some(children) => json!({
                        "name": name,
                        "displayName": item["displayName"],
                        "children": self.tree(children, depth + 1),
                    }),
                }
            })
            .collect()
    }
}

fn bookmarks(definition: &Path, root: &Path, limits: &InputLimits) -> Result<Value> {
    let dir = definition.join("bookmarks");
    if !is_contained_dir(&dir, root, false)? {
        return Ok(Value::Null);
    }
    let listing = optional_object(&dir.join("bookmarks.json"), root, limits)?;
    let items = listing
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut reader = BookmarkReader {
        dir: &dir,
        root,
        limits,
        read: HashSet::new(),
    };
    Ok(Value::Array(reader.tree(items, 0)))
}

fn add_actions(nodes: &mut [Value], bookmarks: &Value) -> Result<()> {
    let is_page = |node: &Value| node["attributes"].get("page_id").is_some();
    let layouts: Vec<Value> = nodes
        .iter()
        .filter(|node| is_page(node))
        .map(|page| {
            let visuals: Vec<Value> = children(page)
                .filter(|node| node["kind"] == "visual")
                .map(|visual| {
                    let mut document = visual["raw_payload"].clone();
                    document["name"] = visual["attributes"]["visual_id"].clone();
                    document
                })
                .collect();
            let references: Vec<&Value> = visuals.iter().collect();
            dataviz_core_pbi_analyzers::pbir_layout(&page["raw_payload"], &references)
        })
        .collect();
    if layouts.is_empty() {
        return Ok(());
    }
    for page in nodes.iter_mut().filter(|node| is_page(node)) {
        let page_id = page["attributes"]["page_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        for visual in children_mut(page).filter(|node| node["kind"] == "visual") {
            let navigator = visual["attributes"]["visual_type"] == "bookmarkNavigator";
            let Some(source) = visual["raw_payload"].as_object() else {
                continue;
            };
            let link = source.get("visual").is_some_and(|visual| {
                visual["visualContainerObjects"]["visualLink"].is_array()
                    || visual["vcObjects"]["visualLink"].is_array()
            });
            if !navigator && !link {
                continue;
            }
            let mut document = Value::Object(source.clone());
            document["name"] = visual["attributes"]["visual_id"].clone();
            let navigations = navigator.then(|| {
                json!(dataviz_core_pbi_analyzers::pbir_navigator(
                    &document["visual"],
                    bookmarks,
                    &layouts,
                    &page_id
                ))
            });
            let action =
                dataviz_core_pbi_analyzers::pbir_action(&document, bookmarks, &layouts, &page_id);
            let raw = visual["raw_payload"].as_object_mut().unwrap();
            if let Some(navigations) = navigations {
                raw.insert("pbix_navigator".into(), navigations);
            }
            if let Some(action) = action {
                raw.insert("pbix_action".into(), action);
            }
        }
    }
    Ok(())
}

fn children(node: &Value) -> impl Iterator<Item = &Value> {
    node["children"].as_array().into_iter().flatten()
}

fn children_mut(node: &mut Value) -> impl Iterator<Item = &mut Value> {
    node["children"].as_array_mut().into_iter().flatten()
}

fn page_node(page: &Path, root: &Path, report: &str, limits: &InputLimits) -> Result<Value> {
    let id = name(page)?;
    let data = optional_object(&page.join("page.json"), root, limits)?;
    let label = label(data.get("displayName"), id)?;
    let mut children = Vec::new();
    let visuals = page.join("visuals");
    if is_contained_dir(&visuals, root, false)? {
        for vdir in entries(&visuals, root, limits)?
            .into_iter()
            .filter(|p| p.is_dir())
        {
            children.push(visual(&vdir, root, report, id, limits)?);
        }
    }
    children.extend(filter_nodes(&data, report, &["page", id])?);
    let attributes = json!({"page_id":id,"width":data.get("width").cloned().unwrap_or(Value::Null),
        "height":data.get("height").cloned().unwrap_or(Value::Null)});
    node(
        "page",
        "page",
        &label,
        &["report", report, "page", id],
        attributes,
        payload(data),
        children,
    )
}

fn exact_keys(value: &Value, keys: &[&str]) -> Option<Map<String, Value>> {
    value
        .as_object()
        .filter(|map| map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)))
        .cloned()
}

fn source_entity(expression: &Value) -> Option<String> {
    exact_keys(expression, &["SourceRef"])
        .and_then(|map| exact_keys(&map["SourceRef"], &["Entity"]))
        .and_then(|source| source["Entity"].as_str().map(str::to_owned))
        .filter(|entity| !entity.is_empty())
}

pub(crate) fn group_ref(expression: &Value) -> Result<(String, String, Vec<String>)> {
    let group = exact_keys(expression, &["Expression", "Property", "GroupedColumns"])
        .ok_or("Unsupported PBIR projection: GroupRef shape")?;
    let entity = source_entity(&group["Expression"]);
    let target = group["Property"].as_str().filter(|name| !name.is_empty());
    let (Some(entity), Some(target)) = (entity, target) else {
        return Err("Unsupported PBIR projection: GroupRef identity".into());
    };
    let grouped = group["GroupedColumns"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("Unsupported PBIR projection: GroupRef grouped columns")?;
    let mut dependencies: Vec<String> = Vec::new();
    for item in grouped {
        let column = exact_keys(item, &["Column"])
            .and_then(|item| exact_keys(&item["Column"], &["Expression", "Property"]))
            .filter(|column| source_entity(&column["Expression"]).as_ref() == Some(&entity));
        let name = column
            .as_ref()
            .and_then(|column| column["Property"].as_str())
            .filter(|name| !name.is_empty() && *name != target)
            .filter(|name| !dependencies.iter().any(|seen| seen == name))
            .ok_or("Unsupported PBIR projection: GroupRef grouped column")?;
        dependencies.push(name.to_owned());
    }
    Ok((entity, target.to_owned(), dependencies))
}

pub(crate) const NUMERIC_AGGREGATES: [&str; 2] = ["sum", "avg"];

pub(crate) fn aggregation(expression: &Value) -> Result<(String, String, &'static str)> {
    let aggregation = exact_keys(expression, &["Expression", "Function"])
        .ok_or("Unsupported PBIR projection: Aggregation shape")?;
    let operation = aggregation["Function"]
        .as_u64()
        .and_then(|code| usize::try_from(code).ok())
        .and_then(|code| {
            ["sum", "avg", "count_distinct", "min", "max", "count"]
                .get(code)
                .copied()
        });
    let column = exact_keys(&aggregation["Expression"], &["Column"])
        .and_then(|argument| exact_keys(&argument["Column"], &["Expression", "Property"]));
    let (Some(operation), Some(column)) = (operation, column) else {
        return Err("Unsupported PBIR projection: Aggregation function or argument".into());
    };
    let entity = source_entity(&column["Expression"]);
    let property = column["Property"].as_str().filter(|name| !name.is_empty());
    let (Some(entity), Some(property)) = (entity, property) else {
        return Err("Unsupported PBIR projection identity".into());
    };
    Ok((entity, property.to_owned(), operation))
}

pub fn hierarchy_level(expression: &Value) -> Result<Vec<String>> {
    let projection = exact_keys(expression, &["Expression", "Level"])
        .ok_or("Unsupported PBIR projection: HierarchyLevel shape")?;
    let hierarchy = exact_keys(&projection["Expression"], &["Hierarchy"])
        .and_then(|source| exact_keys(&source["Hierarchy"], &["Expression", "Hierarchy"]))
        .ok_or("Unsupported PBIR projection: HierarchyLevel source")?;
    let name = hierarchy["Hierarchy"]
        .as_str()
        .filter(|name| !name.is_empty());
    let level = projection["Level"]
        .as_str()
        .filter(|level| !level.is_empty());
    let (Some(name), Some(level)) = (name, level) else {
        return Err("Unsupported PBIR projection identity".into());
    };
    if let Some(entity) = source_entity(&hierarchy["Expression"]) {
        return Ok(vec![entity, name.to_owned(), level.to_owned()]);
    }
    let variation = exact_keys(&hierarchy["Expression"], &["PropertyVariationSource"])
        .and_then(|owner| {
            exact_keys(
                &owner["PropertyVariationSource"],
                &["Expression", "Name", "Property"],
            )
        })
        .ok_or("Unsupported PBIR projection identity")?;
    let entity = source_entity(&variation["Expression"]);
    let label = variation["Name"].as_str().filter(|label| !label.is_empty());
    let column = variation["Property"]
        .as_str()
        .filter(|column| !column.is_empty());
    let (Some(entity), Some(label), Some(column)) = (entity, label, column) else {
        return Err("Unsupported PBIR projection identity".into());
    };
    Ok(vec![
        entity,
        column.to_owned(),
        label.to_owned(),
        name.to_owned(),
        level.to_owned(),
    ])
}

pub(crate) fn projection_config(data: &Map<String, Value>) -> Result<Option<Value>> {
    let Some(Value::Object(visual)) = data.get("visual") else {
        return Ok(None);
    };
    let Some(Value::Object(state)) = visual.get("query").and_then(|q| q.get("queryState")) else {
        return Ok(None);
    };
    if state.is_empty() {
        return Ok(None);
    }
    let mut projections = Map::new();
    for (role, bucket) in state {
        let items = bucket
            .get("projections")
            .and_then(Value::as_array)
            .filter(|_| bucket.is_object())
            .ok_or("Unsupported PBIR projection bucket")?;
        let mut normalized = Vec::new();
        for item in items {
            let field = item
                .get("field")
                .and_then(Value::as_object)
                .filter(|field| item.is_object() && field.len() == 1)
                .ok_or("Unsupported PBIR projection field")?;
            let (kind, expression) = field
                .iter()
                .next()
                .ok_or("Unsupported PBIR projection field")?;
            if kind == "GroupRef" {
                let (entity, property, _) = group_ref(expression)?;
                normalized.push(
                    json!({"queryRef": format!("'{}'[{property}]", entity.replace('\'', "''"))}),
                );
                continue;
            }
            if kind == "HierarchyLevel" {
                let key = hierarchy_level(expression)?;
                normalized.push(json!({
                    "queryRef": format!("'{}'[{}]", key[0].replace('\'', "''"), key[1]),
                    "hierarchy_level": key[key.len() - 1],
                }));
                continue;
            }
            if kind == "Aggregation" {
                let (entity, property, operation) = aggregation(expression)?;
                normalized.push(json!({
                    "queryRef": format!("'{}'[{property}]", entity.replace('\'', "''")),
                    "aggregation": operation,
                }));
                continue;
            }
            if !matches!(kind.as_str(), "Column" | "Measure") || !expression.is_object() {
                return Err(
                    "Unsupported PBIR projection expression; requires Column, Measure, GroupRef, Aggregation or HierarchyLevel"
                        .into(),
                );
            }
            let expression = exact_keys(expression, &["Expression", "Property"])
                .ok_or("Unsupported PBIR projection identity")?;
            let entity = source_entity(&expression["Expression"]);
            let property = expression
                .get("Property")
                .and_then(Value::as_str)
                .filter(|property| !property.is_empty());
            let (Some(entity), Some(property)) = (entity, property) else {
                return Err("Unsupported PBIR projection identity".into());
            };
            normalized
                .push(json!({"queryRef": format!("'{}'[{property}]", entity.replace('\'', "''"))}));
        }
        projections.insert(role.clone(), Value::Array(normalized));
    }
    let visual_type = visual.get("visualType").cloned().unwrap_or(json!(""));
    Ok(Some(
        json!({"singleVisual": {"visualType": visual_type, "projections": projections}}),
    ))
}

fn selection_nodes(
    data: &Map<String, Value>,
    report: &str,
    page: &str,
    id: &str,
) -> Result<Vec<Value>> {
    let general = data
        .get("visual")
        .and_then(|visual| visual["objects"]["general"].as_array());
    general
        .into_iter()
        .flatten()
        .map(|entry| &entry["properties"]["filter"])
        .filter(|saved| {
            saved["filter"]["Where"]
                .as_array()
                .is_some_and(|clauses| !clauses.is_empty())
        })
        .enumerate()
        .map(|(index, saved)| {
            let index = index.to_string();
            let path = [
                "report",
                report,
                "page",
                page,
                "visual",
                id,
                "selection",
                &index,
            ];
            node(
                "filter",
                "filter",
                &format!("selection_{index}"),
                &path,
                json!({}),
                json!({"filter": saved["filter"], "selection": true}),
                vec![],
            )
        })
        .collect()
}

fn visual(
    vdir: &Path,
    root: &Path,
    report: &str,
    page: &str,
    limits: &InputLimits,
) -> Result<Value> {
    let id = name(vdir)?;
    let mut data = optional_object(&vdir.join("visual.json"), root, limits)?;
    if data
        .keys()
        .any(|key| key.starts_with("pbix_") || RESERVED_VISUAL_KEYS.contains(&key.as_str()))
    {
        return Err("Reserved PBIR visual property".into());
    }
    if let Some(config) = projection_config(&data)? {
        data.insert("config".into(), config);
    }
    let visual_type = match data.get("visual") {
        Some(Value::Object(visual)) => match visual.get("visualType") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => return Err("Non-string visualType is outside the Rust PBIP import".into()),
        },
        _ if data.contains_key("visualGroup") => "visualGroup".to_owned(),
        _ => String::new(),
    };
    let single = data.get("visual").unwrap_or(&Value::Null);
    let title = dataviz_core_pbi_analyzers::visual_title(single, &visual_type).unwrap_or_default();
    let style = dataviz_core_pbi_analyzers::theme::text_style(single);
    if !style.is_empty() {
        data.insert("pbix_style".into(), Value::Object(style));
    }
    let label = [title.as_str(), visual_type.as_str(), id]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or(id)
        .to_owned();
    let mut filters = filter_nodes(&data, report, &["page", page, "visual", id])?;
    if matches!(visual_type.as_str(), "slicer" | "advancedSlicerVisual") {
        filters.extend(selection_nodes(&data, report, page, id)?);
    }
    node(
        "visual",
        "visual",
        &label,
        &["report", report, "page", page, "visual", id],
        json!({"visual_id":id,"visual_type":visual_type}),
        payload(data),
        filters,
    )
}

#[test]
fn a_group_without_a_title_is_named_as_a_group() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("a1b2");
    std::fs::create_dir(&folder).unwrap();
    let group =
        json!({"name": "a1b2", "position": {"x": 0}, "visualGroup": {"displayName": "Group 1"}});
    std::fs::write(folder.join("visual.json"), group.to_string()).unwrap();
    let node = visual(&folder, &root, "Demo.Report", "p1", &InputLimits::default()).unwrap();
    assert_eq!(node["name"], "visualGroup");
    assert_eq!(
        node["attributes"],
        json!({"visual_id": "a1b2", "visual_type": "visualGroup"})
    );
}

#[cfg(test)]
fn pbir_report_with_bookmarks(root: &Path, button: &str) -> Result<Value> {
    let folder = root.join("Demo.Report");
    let write = |relative: &str, body: &str| {
        let path = folder.join("definition").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write("report.json", "{}");
    write("pages/pages.json", r#"{"pageOrder":["p1"]}"#);
    write(
        "pages/p1/page.json",
        r#"{"name":"p1","displayName":"Home"}"#,
    );
    write(
        "pages/p1/visuals/card/visual.json",
        r#"{"name":"card","position":{},"visual":{"visualType":"card","objects":{}}}"#,
    );
    write(
        "pages/p1/visuals/nav/visual.json",
        r#"{"name":"nav","position":{},"visual":{"visualType":"bookmarkNavigator","objects":{"bookmarks":[{"properties":{"bookmarkGroup":{"expr":{"Literal":{"Value":"'g'"}}}}}]}}}"#,
    );
    write("pages/p1/visuals/button/visual.json", button);
    write(
        "bookmarks/bookmarks.json",
        r#"{"items":[{"name":"g","displayName":"G","children":["go"]},{"name":"other"}]}"#,
    );
    write(
        "bookmarks/go.bookmark.json",
        r#"{"name":"go","displayName":"Hide card","explorationState":{"activeSection":"p1","sections":{"p1":{"visualContainers":{"card":{"singleVisual":{"visualType":"card","objects":{},"display":{"mode":"hidden"}}}}}}}}"#,
    );
    report(&folder, root, &InputLimits::default())
}

#[test]
fn a_pbir_report_lowers_the_links_and_navigators_that_open_bookmarks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let button = r#"{"name":"button","position":{},"visual":{"visualType":"actionButton","objects":{},"visualContainerObjects":{"visualLink":[{"properties":{"show":{"expr":{"Literal":{"Value":"true"}}},"type":{"expr":{"Literal":{"Value":"'Bookmark'"}}},"bookmark":{"expr":{"Literal":{"Value":"'go'"}}}}}]}}}"#;
    let node = pbir_report_with_bookmarks(&root, button).unwrap();
    let page = children(&node).find(|node| node["kind"] == "page").unwrap();
    let visual = |id: &str| {
        children(page)
            .find(|node| node["attributes"]["visual_id"] == id)
            .unwrap()["raw_payload"]
            .clone()
    };
    let expected = json!({"kind":"bookmark","target_page":"p1","fields":[],"reason":null,
        "visibility":{"shown":[],"hidden":["card"]},"resets_data":true});
    assert_eq!(visual("button")["pbix_action"], expected);
    let mut labeled = expected.clone();
    labeled["label"] = json!("Hide card");
    assert_eq!(visual("nav")["pbix_navigator"], json!([labeled]));
    assert!(visual("card").get("pbix_action").is_none());
}

#[test]
fn each_bookmark_file_is_read_once_and_a_missing_one_keeps_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("bookmarks");
    std::fs::create_dir_all(&folder).unwrap();
    for (name, body) in [
        (
            "bookmarks",
            r#"{"items":[{"name":"a"},{"name":"a"},{"name":"g","children":["a","gone","bad"]}]}"#,
        ),
        ("a.bookmark", r#"{"name":"a","displayName":"First"}"#),
        ("bad.bookmark", r#"{"name":"other"}"#),
    ] {
        std::fs::write(folder.join(format!("{name}.json")), body).unwrap();
    }
    assert_eq!(
        bookmarks(&root, &root, &InputLimits::default()).unwrap(),
        json!([
            {"name": "a", "displayName": "First"},
            {"name": "a"},
            {"name": "g", "displayName": null, "children": [{"name": "a"}, {"name": "gone"}, {"name": "bad"}]},
        ])
    );
}

#[test]
fn a_visual_document_cannot_supply_a_lowered_action() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let button = r#"{"name":"button","position":{},"pbix_action":{"kind":"back"},"visual":{"visualType":"actionButton","objects":{}}}"#;
    let error = pbir_report_with_bookmarks(&root, button).unwrap_err();
    assert_eq!(error.to_string(), "Reserved PBIR visual property");
}
