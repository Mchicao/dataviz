use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek};

use serde_json::{Map, Value, json};
use zip::ZipArchive;

use crate::archive::{parse_json_text, read_archive_json};
use crate::error::{MAX_JSON_BYTES, PbixModelError, PbixResult};
use crate::types::{POWER_BI_ORIGIN, SourceNode, stable_node_id};

fn pbir_source_entity(expr: &Value) -> Option<&str> {
    let map = expr.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let source = map.get("SourceRef")?.as_object()?;
    if source.len() != 1 {
        return None;
    }
    source
        .get("Entity")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn pbir_hierarchy_level(expr: &Value) -> PbixResult<Vec<String>> {
    let obj = expr
        .as_object()
        .filter(|m| m.len() == 2 && m.contains_key("Expression") && m.contains_key("Level"))
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let source_obj = obj["Expression"]
        .as_object()
        .filter(|m| m.len() == 1)
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let hier = source_obj
        .get("Hierarchy")
        .and_then(Value::as_object)
        .filter(|m| m.len() == 2 && m.contains_key("Expression") && m.contains_key("Hierarchy"))
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let name = hier["Hierarchy"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let level = obj["Level"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let owner = &hier["Expression"];
    if let Some(entity) = pbir_source_entity(owner) {
        return Ok(vec![entity.to_owned(), name.to_owned(), level.to_owned()]);
    }
    let variation = owner
        .as_object()
        .filter(|m| m.len() == 1)
        .and_then(|m| m.get("PropertyVariationSource"))
        .and_then(Value::as_object)
        .filter(|m| {
            m.len() == 3
                && m.contains_key("Expression")
                && m.contains_key("Name")
                && m.contains_key("Property")
        })
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let entity = pbir_source_entity(&variation["Expression"])
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let var_name = variation["Name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    let col = variation["Property"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
    Ok(vec![
        entity.to_owned(),
        col.to_owned(),
        var_name.to_owned(),
        name.to_owned(),
        level.to_owned(),
    ])
}

fn pbir_aggregate_name(code: u64) -> Option<&'static str> {
    match code {
        0 => Some("sum"),
        1 => Some("avg"),
        2 => Some("count_distinct"),
        3 => Some("min"),
        4 => Some("max"),
        5 => Some("count"),
        _ => None,
    }
}

type ModelFields = HashSet<(String, String)>;

fn pbir_projection_config(data: &Value, known: Option<&ModelFields>) -> PbixResult<Option<Value>> {
    let Some(visual) = data.get("visual").and_then(Value::as_object) else {
        return Ok(None);
    };
    let Some(state) = visual
        .get("query")
        .and_then(|q| q.get("queryState"))
        .and_then(Value::as_object)
    else {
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
            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
        let mut normalized = Vec::with_capacity(items.len());
        for item in items {
            let field = item
                .get("field")
                .and_then(Value::as_object)
                .filter(|m| m.len() == 1)
                .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
            let (kind, expression) = field
                .iter()
                .next()
                .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
            let (entity, name, op, level): (String, String, Option<&str>, Option<String>) =
                match kind.as_str() {
                    "Column" | "Measure" => {
                        let obj = expression
                            .as_object()
                            .filter(|m| {
                                m.len() == 2
                                    && m.contains_key("Expression")
                                    && m.contains_key("Property")
                            })
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let ent = pbir_source_entity(&obj["Expression"])
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let prop = obj["Property"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        (ent.to_owned(), prop.to_owned(), None, None)
                    }
                    "Aggregation" => {
                        let obj = expression
                            .as_object()
                            .filter(|m| {
                                m.len() == 2
                                    && m.contains_key("Expression")
                                    && m.contains_key("Function")
                            })
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let func = obj["Function"]
                            .as_u64()
                            .and_then(pbir_aggregate_name)
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let col = obj["Expression"]
                            .as_object()
                            .filter(|m| m.len() == 1)
                            .and_then(|m| m.get("Column"))
                            .and_then(Value::as_object)
                            .filter(|m| {
                                m.len() == 2
                                    && m.contains_key("Expression")
                                    && m.contains_key("Property")
                            })
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let ent = pbir_source_entity(&col["Expression"])
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let prop = col["Property"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        (ent.to_owned(), prop.to_owned(), Some(func), None)
                    }
                    "HierarchyLevel" => {
                        let key = pbir_hierarchy_level(expression)?;
                        let lvl = key.last().cloned();
                        (key[0].clone(), key[1].clone(), None, lvl)
                    }
                    "GroupRef" => {
                        let obj = expression
                            .as_object()
                            .filter(|m| {
                                m.len() == 3
                                    && m.contains_key("Expression")
                                    && m.contains_key("Property")
                                    && m.contains_key("GroupedColumns")
                            })
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let ent = pbir_source_entity(&obj["Expression"])
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let target = obj["Property"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let grouped = obj["GroupedColumns"]
                            .as_array()
                            .filter(|a| !a.is_empty())
                            .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                        let mut seen = HashSet::new();
                        for g in grouped {
                            let col = g
                                .as_object()
                                .filter(|m| m.len() == 1)
                                .and_then(|m| m.get("Column"))
                                .and_then(Value::as_object)
                                .filter(|m| {
                                    m.len() == 2
                                        && m.contains_key("Expression")
                                        && m.contains_key("Property")
                                })
                                .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                            if pbir_source_entity(&col["Expression"]) != Some(ent) {
                                return Err(PbixModelError::invalid("ValueError"));
                            }
                            let gname = col["Property"]
                                .as_str()
                                .filter(|s| !s.is_empty() && *s != target)
                                .ok_or_else(|| PbixModelError::invalid("ValueError"))?;
                            if !seen.insert(gname.to_owned()) {
                                return Err(PbixModelError::invalid("ValueError"));
                            }
                        }
                        (ent.to_owned(), target.to_owned(), None, None)
                    }
                    _ => return Err(PbixModelError::invalid("ValueError")),
                };
            if known.is_some_and(|fields| !fields.contains(&(entity.clone(), name.clone()))) {
                return Err(PbixModelError::invalid("ValueError"));
            }
            let escaped = entity.replace('\'', "''");
            let mut ref_obj = Map::new();
            ref_obj.insert(
                "queryRef".to_owned(),
                Value::String(format!("'{escaped}'[{name}]")),
            );
            if let Some(lvl) = level {
                ref_obj.insert("hierarchy_level".to_owned(), Value::String(lvl));
            }
            if let Some(agg) = op {
                ref_obj.insert("aggregation".to_owned(), Value::String(agg.to_owned()));
            }
            normalized.push(Value::Object(ref_obj));
        }
        projections.insert(role.clone(), Value::Array(normalized));
    }
    let visual_type = visual
        .get("visualType")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(Some(json!({
        "singleVisual": {
            "visualType": visual_type,
            "projections": projections,
        }
    })))
}

fn read_embedded_member<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    members: &HashMap<String, usize>,
    key: &str,
) -> PbixResult<Value> {
    let &idx = members
        .get(key)
        .ok_or_else(|| PbixModelError::invalid("Missing PBIX report layout"))?;
    let raw = read_archive_json(archive, idx)?;
    let stripped = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw);
    let text = std::str::from_utf8(stripped).map_err(|_| PbixModelError::invalid("ValueError"))?;
    let data = parse_json_text(text)?;
    if !data.is_object() {
        return Err(PbixModelError::invalid("Invalid PBIR report member"));
    }
    Ok(data)
}

fn read_identified<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    members: &HashMap<String, usize>,
    folders: &BTreeMap<String, String>,
) -> PbixResult<Vec<(String, String, Value)>> {
    let mut used = HashSet::new();
    let mut found = Vec::with_capacity(folders.len());
    for (folder, key) in folders {
        let data = read_embedded_member(archive, members, key)?;
        let id = data["name"]
            .as_str()
            .filter(|name| !name.is_empty() && !used.contains(*name))
            .unwrap_or(folder)
            .to_owned();
        if !used.insert(id.clone()) {
            return Err(PbixModelError::invalid("Duplicate PBIR report member"));
        }
        found.push((folder.clone(), id, data));
    }
    Ok(found)
}

fn is_navigator(node: &SourceNode) -> bool {
    node.attributes.get("visual_type").and_then(Value::as_str) == Some("bookmarkNavigator")
}

fn has_action(node: &SourceNode) -> bool {
    let visual = node.raw_payload.as_ref().map(|raw| &raw["visual"]);
    visual.is_some_and(|visual| {
        ["visualContainerObjects", "vcObjects"]
            .iter()
            .any(|objects| visual[*objects]["visualLink"].is_array())
    })
}

fn bookmark_tree<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    members: &HashMap<String, usize>,
) -> Value {
    let Ok(listing) = read_embedded_member(archive, members, "bookmarks/bookmarks.json") else {
        return Value::Null;
    };
    let mut seen = HashSet::new();
    let mut read = |id: &Value| {
        let name = id.as_str().unwrap_or_default();
        if !seen.insert(name.to_owned()) {
            return json!({"name": name});
        }
        let key = format!("bookmarks/{name}.bookmark.json");
        read_embedded_member(archive, members, &key).unwrap_or_else(|_| json!({"name": name}))
    };
    listing["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| match item["children"].as_array() {
            None => read(&item["name"]),
            Some(children) => json!({
                "name": item["name"],
                "displayName": item["displayName"],
                "children": children.iter().map(&mut read).collect::<Vec<_>>()
            }),
        })
        .collect()
}

fn add_actions<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    members: &HashMap<String, usize>,
    nodes: &mut [SourceNode],
) {
    if !nodes
        .iter()
        .flat_map(|page| &page.children)
        .any(|node| is_navigator(node) || has_action(node))
    {
        return;
    }
    let bookmarks = bookmark_tree(archive, members);
    let pages: Vec<Value> = nodes
        .iter()
        .filter(|page| page.attributes.contains_key("page_id"))
        .filter_map(|page| {
            let visuals: Vec<&Value> = page
                .children
                .iter()
                .filter_map(|visual| visual.raw_payload.as_ref())
                .collect();
            let raw = page.raw_payload.as_ref()?;
            Some(dataviz_core_pbi_analyzers::pbir_layout(raw, &visuals))
        })
        .collect();
    for page in nodes {
        let Some(page_id) = page.attributes.get("page_id").and_then(Value::as_str) else {
            continue;
        };
        for node in &mut page.children {
            let (navigates, acts) = (is_navigator(node), has_action(node));
            let Some(raw) = node.raw_payload.as_mut().filter(|raw| raw.is_object()) else {
                continue;
            };
            if navigates {
                raw["pbix_navigator"] = json!(dataviz_core_pbi_analyzers::pbir_navigator(
                    &raw["visual"],
                    &bookmarks,
                    &pages,
                    page_id
                ));
            }
            if acts
                && let Some(action) =
                    dataviz_core_pbi_analyzers::pbir_action(raw, &bookmarks, &pages, page_id)
            {
                raw["pbix_action"] = action;
            }
        }
    }
}

const DEFAULT_PAGE_SIZE: (u32, u32) = (1280, 720);
const DEFINITION_FOLDER: &str = "report/definition/";

pub(crate) fn read_embedded_report<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    report_name: &str,
) -> PbixResult<(SourceNode, usize)> {
    let mut members: HashMap<String, usize> = HashMap::new();
    let mut pages: BTreeMap<String, String> = BTreeMap::new();
    let mut visuals: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    let mut bookmarks: HashMap<String, usize> = HashMap::new();
    let mut bookmark_size = 0u64;
    let mut total_size = 0u64;

    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        let raw_path = entry
            .name()
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?
            .replace('\\', "/");
        let Some((folder, key)) = raw_path.split_at_checked(DEFINITION_FOLDER.len()) else {
            continue;
        };
        if key.is_empty() || !folder.eq_ignore_ascii_case(DEFINITION_FOLDER) {
            continue;
        }
        let key = key.to_owned();
        let parts: Vec<&str> = key.split('/').collect();
        match parts.as_slice() {
            ["report.json"] | ["pages", "pages.json"] => {}
            ["pages", page, "page.json"] => {
                pages.insert((*page).to_owned(), key.clone());
            }
            ["pages", page, "visuals", visual, "visual.json"] => {
                visuals
                    .entry((*page).to_owned())
                    .or_default()
                    .insert((*visual).to_owned(), key.clone());
            }
            ["bookmarks", _] => {
                bookmark_size = bookmark_size.saturating_add(entry.size());
                if bookmark_size <= MAX_JSON_BYTES as u64 {
                    bookmarks.insert(key, i);
                }
                continue;
            }
            _ => continue,
        }
        if members.insert(key, i).is_some() {
            return Err(PbixModelError::invalid("Duplicate PBIR report member"));
        }
        total_size = total_size
            .checked_add(entry.size())
            .filter(|&s| s <= MAX_JSON_BYTES as u64)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;
    }

    let metadata = match members.get("pages/pages.json") {
        Some(_) => read_embedded_member(archive, &members, "pages/pages.json")?,
        None => json!({}),
    };
    let undescribed: Vec<String> = visuals
        .keys()
        .filter(|folder| !pages.contains_key(*folder))
        .cloned()
        .collect();
    let mut pages = read_identified(archive, &members, &pages)?;
    pages.extend(undescribed.into_iter().map(|folder| {
        let (width, height) = DEFAULT_PAGE_SIZE;
        let page = json!({"width": width, "height": height});
        (folder.clone(), folder, page)
    }));
    if pages.is_empty() {
        return Err(PbixModelError::invalid("Missing or ambiguous PBIR pages"));
    }
    let listed: HashMap<&str, usize> = metadata["pageOrder"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .enumerate()
        .map(|(position, id)| (id, position))
        .collect();
    pages.sort_by_key(|(_, id, _)| listed.get(id.as_str()).copied().unwrap_or(usize::MAX));
    let order: Vec<&str> = pages.iter().map(|(_, id, _)| id.as_str()).collect();

    let mut report_children = vec![SourceNode {
        node_id: stable_node_id(POWER_BI_ORIGIN, &["report", report_name, "pages"]),
        kind: "unknown".to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        origin_tag: "pages_metadata".to_owned(),
        name: "pages.json".to_owned(),
        attributes: Map::from_iter([("page_order".to_owned(), json!(order))]),
        raw_payload: Some(metadata),
        children: Vec::new(),
    }];

    for (folder, page_id, page_data) in &pages {
        let mut page_children = Vec::new();
        if let Some(page_visuals) = visuals.get(folder) {
            for (_, vid, data) in read_identified(archive, &members, page_visuals)? {
                if let Some(obj) = data.as_object() {
                    if obj
                        .keys()
                        .any(|k| k.starts_with("pbix_") || k == "config" || k == "original_query")
                    {
                        return Err(PbixModelError::invalid("Reserved PBIR visual property"));
                    }
                    let has_visual = obj
                        .get("visual")
                        .or_else(|| obj.get("visualGroup"))
                        .is_some_and(Value::is_object);
                    let has_pos = obj.get("position").is_some_and(Value::is_object);
                    if !has_visual || !has_pos {
                        return Err(PbixModelError::invalid("Invalid PBIR visual"));
                    }
                }
                let visual_type = data
                    .get("visual")
                    .and_then(|v| v.get("visualType"))
                    .and_then(Value::as_str)
                    .or_else(|| data.get("visualGroup").map(|_| "visualGroup"))
                    .unwrap_or("")
                    .to_owned();
                let style = dataviz_core_pbi_analyzers::theme::text_style(&data["visual"]);
                let visual_name = if let Some(caption) =
                    dataviz_core_pbi_analyzers::visual_title(&data["visual"], &visual_type)
                        .filter(|s| !s.is_empty())
                {
                    caption
                } else if !visual_type.is_empty() {
                    visual_type.clone()
                } else if data.get("visualGroup").is_some() {
                    "visualGroup".to_owned()
                } else {
                    vid.clone()
                };
                let mut data = data;
                if !style.is_empty() {
                    data["pbix_style"] = Value::Object(style);
                }
                page_children.push(SourceNode {
                    node_id: stable_node_id(
                        POWER_BI_ORIGIN,
                        &["report", report_name, "page", page_id, "visual", &vid],
                    ),
                    kind: "visual".to_owned(),
                    origin_kind: POWER_BI_ORIGIN.to_owned(),
                    origin_tag: "visual".to_owned(),
                    name: visual_name,
                    attributes: Map::from_iter([
                        ("visual_id".to_owned(), Value::String(vid.clone())),
                        ("visual_type".to_owned(), Value::String(visual_type)),
                    ]),
                    raw_payload: Some(data),
                    children: Vec::new(),
                });
            }
        }
        let display_name = match page_data.get("displayName") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::String(_)) | None => page_id.clone(),
            Some(_) => return Err(PbixModelError::invalid("Invalid PBIR page title")),
        };
        let mut page_attrs = Map::new();
        page_attrs.insert("page_id".to_owned(), Value::String(page_id.clone()));
        page_attrs.insert(
            "width".to_owned(),
            page_data.get("width").cloned().unwrap_or(Value::Null),
        );
        page_attrs.insert(
            "height".to_owned(),
            page_data.get("height").cloned().unwrap_or(Value::Null),
        );
        report_children.push(SourceNode {
            node_id: stable_node_id(POWER_BI_ORIGIN, &["report", report_name, "page", page_id]),
            kind: "page".to_owned(),
            origin_kind: POWER_BI_ORIGIN.to_owned(),
            origin_tag: "page".to_owned(),
            name: display_name,
            attributes: page_attrs,
            raw_payload: Some(page_data.clone()),
            children: page_children,
        });
    }

    add_actions(archive, &bookmarks, &mut report_children);

    let report_data = match members.get("report.json") {
        Some(_) => read_embedded_member(archive, &members, "report.json")?,
        None => json!({}),
    };
    let mut final_children = vec![SourceNode {
        node_id: stable_node_id(POWER_BI_ORIGIN, &["report", report_name, "config"]),
        kind: "unknown".to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        origin_tag: "report_config".to_owned(),
        name: "report.json".to_owned(),
        attributes: Map::new(),
        raw_payload: Some(report_data),
        children: Vec::new(),
    }];
    final_children.extend(report_children);

    let report_node = SourceNode {
        node_id: stable_node_id(POWER_BI_ORIGIN, &["report", report_name]),
        kind: "datasource".to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        origin_tag: "report".to_owned(),
        name: report_name.to_owned(),
        attributes: Map::from_iter([("format".to_owned(), Value::String("pbir".to_owned()))]),
        raw_payload: None,
        children: final_children,
    };

    let doc_root = SourceNode {
        node_id: stable_node_id(POWER_BI_ORIGIN, &["pbix", report_name]),
        kind: "document".to_owned(),
        origin_kind: POWER_BI_ORIGIN.to_owned(),
        origin_tag: "pbix".to_owned(),
        name: report_name.to_owned(),
        attributes: Map::from_iter([
            ("format".to_owned(), Value::String("pbix".to_owned())),
            ("mode".to_owned(), Value::String("layout_only".to_owned())),
        ]),
        raw_payload: None,
        children: vec![report_node],
    };
    Ok((doc_root, members.len()))
}

fn build_hierarchy_column_map(
    model_node: Option<&SourceNode>,
) -> HashMap<(String, String, String), Option<String>> {
    let mut resolved: HashMap<(String, String, String), Option<String>> = HashMap::new();
    let Some(model) = model_node else {
        return resolved;
    };
    for table in &model.children {
        if table.origin_tag != "table" {
            continue;
        }
        for hierarchy in &table.children {
            if hierarchy.origin_tag != "hierarchy" {
                continue;
            }
            let (Some(levels), Some(columns)) = (
                hierarchy.attributes.get("levels").and_then(Value::as_array),
                hierarchy
                    .attributes
                    .get("level_columns")
                    .and_then(Value::as_array),
            ) else {
                continue;
            };
            if levels.len() != columns.len() {
                continue;
            }
            for (lvl, col) in levels.iter().zip(columns.iter()) {
                let Some(lvl_name) = lvl.as_str() else {
                    continue;
                };
                let key = (
                    table.name.clone(),
                    hierarchy.name.clone(),
                    lvl_name.to_owned(),
                );
                let valid = col
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .filter(|_| !resolved.contains_key(&key))
                    .map(str::to_owned);
                resolved.insert(key, valid);
            }
        }
    }
    resolved
}

fn model_fields(model: &SourceNode) -> ModelFields {
    model
        .children
        .iter()
        .filter(|table| table.origin_tag == "table")
        .flat_map(|table| {
            table
                .children
                .iter()
                .map(|field| (table.name.clone(), field.name.clone()))
        })
        .collect()
}

fn take_visual_calculations(raw: &mut Value) -> Vec<String> {
    let mut names = Vec::new();
    let Some(query) = raw
        .get_mut("visual")
        .and_then(|visual| visual.get_mut("query"))
        .and_then(Value::as_object_mut)
    else {
        return names;
    };
    let buckets = query
        .get_mut("queryState")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|state| state.values_mut());
    for bucket in buckets {
        if let Some(items) = bucket.get_mut("projections").and_then(Value::as_array_mut) {
            items.retain(|item| {
                let calculation = &item["field"]["NativeVisualCalculation"];
                if calculation.is_object() {
                    names.push(calculation["Name"].as_str().unwrap_or_default().to_owned());
                }
                !calculation.is_object()
            });
        }
    }
    let sorted_by_one = query
        .get("sortDefinition")
        .and_then(|sort| sort.get("sort"))
        .and_then(Value::as_array)
        .is_some_and(|keys| {
            keys.iter()
                .any(|key| key["field"]["NativeVisualCalculation"].is_object())
        });
    if sorted_by_one && let Some(sort) = query.get_mut("sortDefinition") {
        *sort = Value::Null;
    }
    names
}

fn without_query(mut raw: Value) -> Value {
    let query = raw
        .get_mut("visual")
        .and_then(|visual| visual.get_mut("query"))
        .map(Value::take);
    if let Some(visual) = raw.as_object_mut() {
        visual.insert("pbix_bindings".to_owned(), json!([]));
        if let Some(query) = query {
            visual.insert("original_query".to_owned(), query);
        }
    }
    raw
}

pub(crate) struct BoundReport {
    pub root: SourceNode,
    pub visual_calculations: Vec<String>,
}

pub(crate) fn bind_embedded_report(
    mut root: SourceNode,
    model_node: Option<&SourceNode>,
) -> PbixResult<BoundReport> {
    let mut visual_calculations = Vec::new();
    if root.children.first().map(|c| c.origin_tag.as_str()) != Some("report") {
        return Ok(BoundReport {
            root,
            visual_calculations,
        });
    }
    let levels = build_hierarchy_column_map(model_node);
    let known = model_node.map(model_fields);

    fn bind_node(
        mut node: SourceNode,
        levels: &HashMap<(String, String, String), Option<String>>,
        known: Option<&ModelFields>,
        calculations: &mut Vec<String>,
    ) -> PbixResult<SourceNode> {
        if node.kind != "visual" {
            let mut new_children = Vec::with_capacity(node.children.len());
            for child in node.children {
                new_children.push(bind_node(child, levels, known, calculations)?);
            }
            node.children = new_children;
            return Ok(node);
        }
        let mut raw = node
            .raw_payload
            .take()
            .unwrap_or_else(|| Value::Object(Map::new()));
        calculations.append(&mut take_visual_calculations(&mut raw));
        node.raw_payload = Some(match bind_visual(raw.clone(), levels, known) {
            Ok(bound) => bound,
            Err(_) => without_query(raw),
        });
        Ok(node)
    }

    fn bind_visual(
        mut raw: Value,
        levels: &HashMap<(String, String, String), Option<String>>,
        known: Option<&ModelFields>,
    ) -> PbixResult<Value> {
        let original_query = raw.get("visual").and_then(|v| v.get("query")).cloned();
        let mut changed = false;
        if let Some(query_state) = raw
            .get_mut("visual")
            .and_then(|v| v.get_mut("query"))
            .and_then(|q| q.get_mut("queryState"))
            .and_then(Value::as_object_mut)
        {
            for bucket in query_state.values_mut() {
                let Some(projections) = bucket.get_mut("projections").and_then(Value::as_array_mut)
                else {
                    continue;
                };
                for item in projections {
                    let Some(agg) = item
                        .get_mut("field")
                        .and_then(|f| f.get_mut("Aggregation"))
                        .and_then(Value::as_object_mut)
                    else {
                        continue;
                    };
                    let Some(arg) = agg.get("Expression").and_then(Value::as_object) else {
                        continue;
                    };
                    if arg.len() != 1 || !arg.contains_key("HierarchyLevel") {
                        continue;
                    }
                    let key = pbir_hierarchy_level(&arg["HierarchyLevel"])?;
                    let resolved = if key.len() == 3 {
                        levels
                            .get(&(key[0].clone(), key[1].clone(), key[2].clone()))
                            .and_then(Clone::clone)
                    } else {
                        None
                    };
                    let col_name = resolved.ok_or_else(|| {
                        PbixModelError::invalid("Unresolved PBIR hierarchy aggregate")
                    })?;
                    agg.insert(
                        "Expression".to_owned(),
                        json!({
                            "Column": {
                                "Expression": {"SourceRef": {"Entity": key[0]}},
                                "Property": col_name,
                            }
                        }),
                    );
                    changed = true;
                }
            }
        }
        if changed
            && let Some(orig) = original_query
            && let Some(obj) = raw.as_object_mut()
        {
            obj.insert("original_query".to_owned(), orig);
        }
        if let Some(config) = pbir_projection_config(&raw, known)?
            && let Some(obj) = raw.as_object_mut()
        {
            obj.insert("config".to_owned(), config);
        }
        Ok(raw)
    }

    root.children = root
        .children
        .into_iter()
        .map(|c| bind_node(c, &levels, known.as_ref(), &mut visual_calculations))
        .collect::<PbixResult<Vec<_>>>()?;
    Ok(BoundReport {
        root,
        visual_calculations,
    })
}

fn call_pbi_analyzer(op: &str, payload: Value) -> PbixResult<Value> {
    let request = json!({
        "protocol": dataviz_core_pbi_analyzers::PROTOCOL,
        "op": op,
        "payload": payload,
    });
    let encoded = serde_json::to_vec(&request)
        .map_err(|_| PbixModelError::invalid("invalid_analyzer_request"))?;
    if encoded.len() > dataviz_core_pbi_analyzers::MAX_REQUEST_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    let response = dataviz_core_pbi_analyzers::process(&encoded);
    if response.get("protocol").and_then(Value::as_str)
        != Some(dataviz_core_pbi_analyzers::PROTOCOL)
    {
        return Err(PbixModelError::failed("protocol"));
    }
    match response.get("status").and_then(Value::as_str) {
        Some("ok") => response
            .get("result")
            .cloned()
            .ok_or_else(|| PbixModelError::failed("protocol")),
        Some("rejected") => {
            let reason = response
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("invalid_payload");
            if reason == "budget_exceeded" {
                Err(PbixModelError::budget("output_limit"))
            } else {
                Err(PbixModelError::invalid(reason))
            }
        }
        Some("error") => {
            let message = response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ValueError");
            Err(PbixModelError::invalid(message))
        }
        _ => Err(PbixModelError::failed("protocol")),
    }
}

pub(crate) fn project_legacy_layout(name: &str, layout_json: &str) -> PbixResult<SourceNode> {
    let result = call_pbi_analyzer(
        "pbix_report_layout",
        json!({
            "name": name,
            "layout_json": layout_json,
        }),
    )?;
    serde_json::from_value(result)
        .map_err(|_| PbixModelError::invalid("Missing projected report layout"))
}

pub(crate) fn build_tom_model_node(stem: &str, model: Value) -> PbixResult<SourceNode> {
    let node = dataviz_service_migration::pbit::tom_model_node(model, "pbix", stem)
        .map_err(|_| PbixModelError::invalid("ValueError"))?;
    serde_json::from_value(node.to_value()).map_err(|_| PbixModelError::invalid("ValueError"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(state: Value) -> SourceNode {
        let visual = SourceNode {
            node_id: "v".into(),
            kind: "visual".into(),
            origin_kind: POWER_BI_ORIGIN.into(),
            origin_tag: "visual".into(),
            name: "lineChart".into(),
            attributes: Map::new(),
            raw_payload: Some(json!({"visual": {"visualType": "lineChart", "query": {
                "queryState": state,
                "sortDefinition": {"sort": [{"field": {"NativeVisualCalculation": {"Name": "Average"}}}]},
            }}})),
            children: Vec::new(),
        };
        let parent = |id: &str, tag: &str, child: SourceNode| SourceNode {
            node_id: id.into(),
            kind: "unknown".into(),
            origin_tag: tag.into(),
            raw_payload: None,
            children: vec![child],
            ..visual.clone()
        };
        parent("root", "pbix", parent("report", "report", visual.clone()))
    }

    #[test]
    fn a_bookmark_navigator_carries_the_bookmarks_of_its_group() {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, content) in [
            ("report.json", "{}"),
            ("pages/pages.json", r#"{"pageOrder":["p1"]}"#),
            ("pages/p1/page.json", r#"{"name":"p1"}"#),
            (
                "pages/p1/visuals/note/visual.json",
                r##"{"name":"note","position":{},"visual":{"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":[{"textRuns":[{"value":"Label","textStyle":{"color":"#112233"}}]}]}}]}}}"##,
            ),
            (
                "bookmarks/bookmarks.json",
                r#"{"items":[{"name":"g","displayName":"G","children":["a","gone"]},{"name":"b"}]}"#,
            ),
            (
                "bookmarks/a.bookmark.json",
                r#"{"name":"a","displayName":"Hide card","options":{"applyOnlyToTargetVisuals":true,"targetVisualNames":["card"]},"explorationState":{"activeSection":"p1","sections":{"p1":{"visualContainers":{"card":{"singleVisual":{"visualType":"card","objects":{},"display":{"mode":"hidden"}}}}}}}}"#,
            ),
            (
                "pages/p1/visuals/push/visual.json",
                r#"{"name":"push","position":{},"visual":{"visualType":"actionButton","objects":{},"visualContainerObjects":{"visualLink":[{"properties":{"show":{"expr":{"Literal":{"Value":"true"}}},"type":{"expr":{"Literal":{"Value":"'Bookmark'"}}},"bookmark":{"expr":{"Literal":{"Value":"'a'"}}}}}]}}}"#,
            ),
            (
                "pages/p1/visuals/nav/visual.json",
                r#"{"name":"nav","position":{},"visual":{"visualType":"bookmarkNavigator","objects":{"bookmarks":[{"properties":{"bookmarkGroup":{"expr":{"Literal":{"Value":"'g'"}}}}}]}}}"#,
            ),
        ] {
            writer
                .start_file(
                    format!("Report/definition/{name}"),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            std::io::Write::write_all(&mut writer, content.as_bytes()).unwrap();
        }
        for ignored in ["Report/definition\u{e9}/a.json", "Report/definition/"] {
            writer
                .start_file(ignored, zip::write::SimpleFileOptions::default())
                .unwrap();
        }
        let mut archive = ZipArchive::new(writer.finish().unwrap()).unwrap();
        let (root, _) = read_embedded_report(&mut archive, "sample").unwrap();
        let note = &root.children[0].children[2].children[1];
        assert_eq!(note.name, "Label");
        assert_eq!(
            note.raw_payload.as_ref().unwrap()["pbix_style"]["text_color"],
            "#112233"
        );
        let raw = root.children[0].children[2].children[0]
            .raw_payload
            .as_ref()
            .unwrap();
        let expected: Value = serde_json::from_str(
            r#"[{"kind":"bookmark","target_page":"p1","fields":[],"reason":null,"visibility":{"shown":[],"hidden":["card"]},"resets_data":true,"reset_visuals":["card"],"label":"Hide card"},{"kind":"bookmark","target_page":null,"fields":[],"reason":"bookmark state is not supported","label":"gone"}]"#,
        )
        .unwrap();
        assert_eq!(raw["pbix_navigator"], expected);
        let push = root.children[0].children[2].children[2]
            .raw_payload
            .as_ref()
            .unwrap();
        let mut linked = expected[0].clone();
        linked.as_object_mut().unwrap().shift_remove("label");
        assert_eq!(push["pbix_action"], linked);
        assert!(
            note.raw_payload
                .as_ref()
                .unwrap()
                .get("pbix_action")
                .is_none()
        );
    }

    #[test]
    fn an_unreadable_field_only_affects_its_visual() {
        let model = json!({"tables": [{
            "name": "Sales",
            "columns": [{"name": "Region", "dataType": "string"}],
            "measures": [{"name": "Total", "expression": "1"}],
        }]});
        let model = build_tom_model_node("source", model).unwrap();
        let field = |kind: &str, entity: &str, name: &str| json!({"field": {kind: {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}}});
        let payload = |state: Value| {
            let bound = bind_embedded_report(report(state), Some(&model)).unwrap();
            let raw = bound.root.children[0].children[0]
                .raw_payload
                .clone()
                .unwrap();
            (raw, bound.visual_calculations)
        };

        let calculation = json!({"field": {"NativeVisualCalculation": {
            "Language": "dax", "Expression": "MOVINGAVERAGE([Total], 3)", "Name": "Average",
        }}});
        let (raw, names) = payload(
            json!({"Y": {"projections": [field("Measure", "Sales", "Total"), calculation]}}),
        );
        assert_eq!(names, ["Average"]);
        assert_eq!(
            raw["config"]["singleVisual"]["projections"],
            json!({"Y": [{"queryRef": "'Sales'[Total]"}]})
        );
        assert!(raw["visual"]["query"]["sortDefinition"].is_null());
        assert!(raw.get("pbix_bindings").is_none());

        for state in [
            json!({"Y": {"projections": [field("Column", "Time", "Calculation")]}}),
            json!({"Y": {"projections": [{"field": {"Unknown": {}}}]}}),
            json!({"Y": {}}),
        ] {
            let (raw, names) = payload(state.clone());
            assert!(names.is_empty());
            assert_eq!(raw["pbix_bindings"], json!([]));
            assert!(raw["visual"]["query"].is_null());
            assert_eq!(raw["original_query"]["queryState"], state);
            assert!(raw.get("config").is_none());
        }
    }

    #[test]
    fn model_node_keeps_columns_measures_and_relationships() {
        let model = json!({
            "tables": [{
                "name": "Sales",
                "columns": [
                    {"name": "Amount", "dataType": "double"},
                    {"name": "Region", "dataType": "string"},
                ],
                "measures": [{"name": "Total", "expression": "SUM(Sales[Amount])"}],
                "hierarchies": [{
                    "name": "Geo",
                    "levels": [{"name": "Area", "column": "Region"}],
                }],
            }],
            "relationships": [{
                "fromTable": "Sales", "fromColumn": "Region",
                "toTable": "Regions", "toColumn": "Region",
            }],
        });
        let node = build_tom_model_node("source", model).unwrap();
        let tags = |nodes: &[SourceNode]| {
            nodes
                .iter()
                .map(|node| (node.origin_tag.clone(), node.name.clone()))
                .collect::<Vec<_>>()
        };
        let pair = |tag: &str, name: &str| (tag.to_owned(), name.to_owned());
        assert_eq!(
            tags(&node.children),
            [
                pair("table", "Sales"),
                pair("relationship", "Sales_Regions_0")
            ]
        );
        assert_eq!(
            tags(&node.children[0].children),
            [
                pair("column", "Amount"),
                pair("column", "Region"),
                pair("measure", "Total"),
                pair("hierarchy", "Geo"),
            ]
        );
        let levels = build_hierarchy_column_map(Some(&node));
        let key = ("Sales".to_owned(), "Geo".to_owned(), "Area".to_owned());
        assert_eq!(levels[&key].as_deref(), Some("Region"));
    }
}
