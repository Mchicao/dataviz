use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};

use serde::Deserialize;
use serde_json::{Map, Value};
use zip::ZipArchive;

use crate::archive::read_archive_json;
use crate::error::MAX_JSON_BYTES;
use crate::types::SourceNode;

const FOLDER: &str = "report/customvisuals/";
const MAX_MANIFESTS: usize = 32;
const MAX_TOTAL_BYTES: u64 = 4 * MAX_JSON_BYTES as u64;
const MAX_DATA_ROLES: usize = 128;
const MAX_ROLE_TEXT_BYTES: usize = 256;
const ROLE_KINDS: [&str; 3] = ["Grouping", "Measure", "GroupingOrMeasure"];

#[derive(Deserialize)]
struct Manifest {
    capabilities: Capabilities,
}

#[derive(Deserialize)]
struct Capabilities {
    #[serde(rename = "dataRoles")]
    data_roles: Vec<Value>,
}

fn manifest_owner(path: &str) -> Option<&str> {
    let folder = path.get(..FOLDER.len())?;
    let mut parts = path[FOLDER.len()..].split('/');
    let (id, resources, file) = (parts.next()?, parts.next()?, parts.next()?);
    (folder.eq_ignore_ascii_case(FOLDER)
        && !id.is_empty()
        && resources.eq_ignore_ascii_case("resources")
        && file.to_ascii_lowercase().ends_with(".pbiviz.json")
        && parts.next().is_none())
    .then_some(id)
}

fn data_role(source: &Value) -> Option<Value> {
    let short = |key: &str| {
        source[key]
            .as_str()
            .filter(|text| !text.is_empty() && text.len() <= MAX_ROLE_TEXT_BYTES)
    };
    let mut role = Map::new();
    role.insert("name".to_owned(), short("name")?.into());
    if let Some(label) = short("displayName") {
        role.insert("displayName".to_owned(), label.into());
    }
    let kind = &source["kind"];
    if kind.as_u64().is_some_and(|kind| kind <= 2)
        || kind.as_str().is_some_and(|kind| ROLE_KINDS.contains(&kind))
    {
        role.insert("kind".to_owned(), kind.clone());
    }
    Some(Value::Object(role))
}

fn data_roles(raw: &[u8]) -> Option<Vec<Value>> {
    let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
    let manifest: Manifest = serde_json::from_slice(raw).ok()?;
    let roles: Vec<Value> = manifest
        .capabilities
        .data_roles
        .iter()
        .take(MAX_DATA_ROLES)
        .filter_map(data_role)
        .collect();
    (!roles.is_empty()).then_some(roles)
}

fn visual_types<'a>(node: &'a SourceNode, found: &mut HashSet<&'a str>) {
    if node.kind == "visual"
        && let Some(kind) = node.attributes.get("visual_type").and_then(Value::as_str)
    {
        found.insert(kind);
    }
    for child in &node.children {
        visual_types(child, found);
    }
}

fn attach(node: &mut SourceNode, roles: &HashMap<String, Vec<Value>>) {
    if node.kind == "visual"
        && let Some(found) = node
            .attributes
            .get("visual_type")
            .and_then(Value::as_str)
            .and_then(|kind| roles.get(kind))
        && let Some(raw) = node
            .raw_payload
            .get_or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
    {
        raw.insert("dataRoles".to_owned(), found.clone().into());
    }
    for child in &mut node.children {
        attach(child, roles);
    }
}

pub(crate) fn attach_data_roles<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root: &mut SourceNode,
) {
    let mut used = HashSet::new();
    visual_types(root, &mut used);
    let mut manifests = Vec::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(index) else {
            continue;
        };
        let Ok(name) = entry.name() else {
            continue;
        };
        let path = name.replace('\\', "/");
        let Some(owner) = manifest_owner(&path).filter(|owner| used.contains(owner)) else {
            continue;
        };
        if entry.size() > MAX_JSON_BYTES as u64 || entry.size() > MAX_TOTAL_BYTES - total {
            continue;
        }
        if manifests.len() == MAX_MANIFESTS {
            break;
        }
        total += entry.size();
        manifests.push((owner.to_owned(), index));
    }
    let mut roles = HashMap::new();
    for (owner, index) in manifests {
        if !roles.contains_key(&owner)
            && let Ok(raw) = read_archive_json(archive, index)
            && let Some(found) = data_roles(&raw)
        {
            roles.insert(owner, found);
        }
    }
    if !roles.is_empty() {
        attach(root, &roles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_manifest_of_the_visual_is_a_source_of_roles() {
        assert_eq!(
            manifest_owner("Report/CustomVisuals/gantt1/resources/gantt1.pbiviz.json"),
            Some("gantt1")
        );
        for path in [
            "Report/CustomVisuals/gantt1/package.json",
            "Report/CustomVisuals/gantt1/resources/deep/gantt1.pbiviz.json",
            "Report/CustomVisuals//resources/x.pbiviz.json",
            "Report/Other/gantt1/resources/gantt1.pbiviz.json",
            "é",
        ] {
            assert_eq!(manifest_owner(path), None);
        }
    }

    #[test]
    fn data_roles_keep_only_bounded_descriptions() {
        let manifest = json!({
            "content": {"js": "synthetic_marker"},
            "capabilities": {"dataRoles": [
                {"name": "task", "displayName": "Task", "kind": "Grouping", "extra": "synthetic_marker"},
                {"name": "size", "displayName": "x".repeat(300), "kind": 1},
                {"name": "odd", "kind": {"code": "synthetic_marker"}},
                {"name": "y".repeat(300)},
                "synthetic_marker",
            ]},
        });
        assert_eq!(
            data_roles(manifest.to_string().as_bytes()),
            Some(vec![
                json!({"name": "task", "displayName": "Task", "kind": "Grouping"}),
                json!({"name": "size", "kind": 1}),
                json!({"name": "odd"}),
            ])
        );
        let many: Vec<Value> = (0..200).map(|i| json!({"name": i.to_string()})).collect();
        let many = json!({"capabilities": {"dataRoles": many}}).to_string();
        assert_eq!(
            data_roles(many.as_bytes()).map(|roles| roles.len()),
            Some(MAX_DATA_ROLES)
        );
        for broken in [&b"{"[..], b"[]", br#"{"capabilities":{"dataRoles":7}}"#] {
            assert_eq!(data_roles(broken), None);
        }
    }
}
