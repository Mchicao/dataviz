use crate::Result;
use serde_json::{Map, Value};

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
