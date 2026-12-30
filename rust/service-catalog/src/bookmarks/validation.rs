use std::collections::{BTreeMap, BTreeSet};

use dataviz_pycompat::strip as py_trim;
use serde_json::{Map, Number, Value};

use dataviz_service_core::ServiceResult;

use crate::bookmarks::models::{
    MAX_ANALYSIS_TREE_NODES, MAX_BOOKMARK_STATE_BYTES, MAX_BOOKMARK_STATE_ENTRIES,
    bookmark_validation_error, has_disallowed_control_chars,
};
use crate::bridges::{is_valid_prefixed_hex_id, number_is_integer_token};

const PROTOTYPE_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];
const ALLOWED_STATE_KEYS: [&str; 11] = [
    "schema_version",
    "target_page_id",
    "active_filters",
    "active_selections",
    "parameter_states",
    "active_drills",
    "slicer_values",
    "navigator_selections",
    "navigator_mark_selections",
    "analysis",
    "map_views",
];
const ALLOWED_FILTER_KEYS: [&str; 9] = [
    "filter_id",
    "name",
    "target_field",
    "target_entity",
    "operator",
    "values",
    "scope",
    "target_visual_ids",
    "is_interactive_slicer",
];
const ALLOWED_SELECTION_KEYS: [&str; 8] = [
    "selection_id",
    "source_visual_id",
    "target_field",
    "target_entity",
    "selected_values",
    "behavior",
    "mode",
    "is_cleared_on_deselect",
];
const ALLOWED_DRILL_KEYS: [&str; 7] = [
    "drill_id",
    "target_visual_id",
    "hierarchy_levels",
    "current_level_index",
    "allow_drill_down",
    "allow_drill_up",
    "drill_through_page_id",
];
const ALLOWED_NAV_MARK_KEYS: [&str; 2] = ["fieldRef", "value"];
const ALLOWED_MAP_MODES: [&str; 3] = ["polygons", "points", "heatmap"];
const ALLOWED_MAP_VIEW_KEYS: [&str; 7] = [
    "mode",
    "zoom",
    "centerLon",
    "center_lon",
    "centerLat",
    "center_lat",
    "clustering",
];
const ALLOWED_ANALYSIS_KEYS: [&str; 6] = ["path", "tree", "mode", "target", "question", "context"];
const ALLOWED_QA_CONTEXT_KEYS: [&str; 4] = ["measure", "group_by", "filters", "top"];
const ALLOWED_QA_REF_KEYS: [&str; 2] = ["name", "entity"];
const ALLOWED_QA_GROUP_BY_KEYS: [&str; 3] = ["name", "entity", "grain"];
const ALLOWED_QA_FILTER_KEYS: [&str; 3] = ["name", "entity", "values"];
const ALLOWED_QA_GRAINS: [&str; 3] = ["year", "quarter", "month"];
const ALLOWED_QA_DIRECTIONS: [&str; 2] = ["asc", "desc"];

pub(crate) fn clean_text(
    value: Option<&Value>,
    min_len: usize,
    max_len: usize,
    field: &str,
) -> ServiceResult<String> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(bookmark_validation_error(format!("Invalid {field}.")));
    };
    let stripped = py_trim(text);
    let len = stripped.chars().count();
    if !(min_len..=max_len).contains(&len) {
        return Err(bookmark_validation_error(format!(
            "Invalid {field} length."
        )));
    }
    if has_disallowed_control_chars(stripped, false) {
        return Err(bookmark_validation_error(format!(
            "Invalid control character in {field}."
        )));
    }
    Ok(stripped.to_owned())
}

pub(crate) fn clean_optional_description(
    description: Option<&str>,
) -> ServiceResult<Option<String>> {
    let Some(text) = description else {
        return Ok(None);
    };
    if py_trim(text).is_empty() {
        return Ok(None);
    }
    clean_text(Some(&Value::String(text.to_owned())), 1, 500, "description").map(Some)
}

pub(crate) fn validate_bookmark_id(bookmark_id: &str) -> ServiceResult<String> {
    if !is_valid_prefixed_hex_id(bookmark_id, "bm_", 32) {
        return Err(bookmark_validation_error("Invalid bookmark identifier."));
    }
    Ok(bookmark_id.to_owned())
}

fn contains_forbidden_token(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    for needle in [
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "api_key",
        "api-key",
        "apikey",
        "authorization",
        "bearer",
        "credential",
        "dsn",
    ] {
        if lower.contains(needle) {
            return true;
        }
    }
    false
}

fn reject_forbidden_key(key: &str) -> ServiceResult<()> {
    if PROTOTYPE_KEYS.contains(&key) || contains_forbidden_token(key) {
        return Err(bookmark_validation_error(
            "Forbidden key in bookmark state.",
        ));
    }
    Ok(())
}

fn check_allowed_keys(obj: &Map<String, Value>, allowed: &[&str], msg: &str) -> ServiceResult<()> {
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(bookmark_validation_error(msg));
    }
    Ok(())
}

fn is_safe_scalar(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(number) => {
            if number_is_integer_token(number) {
                number.as_str().parse::<i64>().is_ok()
            } else {
                number.as_str().parse::<f64>().is_ok_and(f64::is_finite)
            }
        }
        Value::String(text) => {
            text.chars().count() <= 1000 && !has_disallowed_control_chars(text, true)
        }
        Value::Array(_) | Value::Object(_) => false,
    }
}

fn clean_state_key(key: &str, max_len: usize) -> ServiceResult<String> {
    let len = key.chars().count();
    if !(1..=max_len).contains(&len) || has_disallowed_control_chars(key, false) {
        return Err(bookmark_validation_error("Invalid key in bookmark state."));
    }
    reject_forbidden_key(key)?;
    Ok(key.to_owned())
}

fn clean_state_string(
    value: Option<&Value>,
    min_len: usize,
    max_len: usize,
    check_forbidden: bool,
    allow_whitespace_controls: bool,
) -> ServiceResult<String> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(bookmark_validation_error(
            "Invalid string in bookmark state.",
        ));
    };
    let len = text.chars().count();
    if !(min_len..=max_len).contains(&len)
        || has_disallowed_control_chars(text, allow_whitespace_controls)
    {
        return Err(bookmark_validation_error(
            "Invalid string in bookmark state.",
        ));
    }
    if check_forbidden {
        reject_forbidden_key(text)?;
    }
    Ok(text.to_owned())
}

fn exact_nonneg_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) if number_is_integer_token(n) => {
            n.as_str().parse::<i64>().ok().filter(|v| *v >= 0)
        }
        _ => None,
    }
}

fn finite_number_as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_str().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn f64_to_json_value(value: f64) -> ServiceResult<Value> {
    let text = dataviz_pycompat::float_repr(value);
    let number: Number = serde_json::from_str(&text)
        .map_err(|_| bookmark_validation_error("Bookmark state cannot be encoded as JSON."))?;
    Ok(Value::Number(number))
}

fn validate_scalar_dict(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => {
            return Err(bookmark_validation_error(
                "Invalid string map in bookmark state.",
            ));
        }
    };
    let mut result = Map::new();
    for (key, value) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let clean_val = clean_state_string(Some(value), 0, 500, false, true)?;
        result.insert(clean_key, Value::String(clean_val));
    }
    Ok(Value::Object(result))
}

fn validate_parameters(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid parameter_states.")),
    };
    let mut result = Map::new();
    for (key, value) in obj {
        let clean_key = clean_state_key(key, 200)?;
        if is_safe_scalar(value) {
            result.insert(clean_key, value.clone());
        } else if let Value::Array(items) = value
            && items.len() <= 128
            && items.iter().all(is_safe_scalar)
        {
            result.insert(clean_key, Value::Array(items.clone()));
        } else {
            return Err(bookmark_validation_error("Invalid parameter value."));
        }
    }
    Ok(Value::Object(result))
}

fn validate_filters(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid active_filters.")),
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let Some(entry) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid filter entry."));
        };
        check_allowed_keys(entry, &ALLOWED_FILTER_KEYS, "Invalid filter entry.")?;
        let filter_id = clean_state_string(entry.get("filter_id"), 1, 200, true, false)?;
        let target_field = clean_state_string(entry.get("target_field"), 1, 200, true, false)?;
        let operator = clean_state_string(entry.get("operator"), 1, 64, false, false)?;
        let mut clean_filter = Map::new();
        clean_filter.insert("filter_id".to_owned(), Value::String(filter_id));
        clean_filter.insert("target_field".to_owned(), Value::String(target_field));
        clean_filter.insert("operator".to_owned(), Value::String(operator));
        if let Some(name) = entry.get("name") {
            clean_filter.insert(
                "name".to_owned(),
                Value::String(clean_state_string(Some(name), 0, 200, false, false)?),
            );
        }
        if let Some(target_entity) = entry.get("target_entity") {
            clean_filter.insert(
                "target_entity".to_owned(),
                Value::String(clean_state_string(
                    Some(target_entity),
                    0,
                    200,
                    true,
                    false,
                )?),
            );
        }
        if let Some(scope) = entry.get("scope") {
            clean_filter.insert(
                "scope".to_owned(),
                Value::String(clean_state_string(Some(scope), 1, 64, false, false)?),
            );
        }
        if let Some(flag) = entry.get("is_interactive_slicer") {
            let Some(flag_bool) = flag.as_bool() else {
                return Err(bookmark_validation_error("Invalid filter flag."));
            };
            clean_filter.insert("is_interactive_slicer".to_owned(), Value::Bool(flag_bool));
        }
        if let Some(visual_ids) = entry.get("target_visual_ids") {
            let Some(items) = visual_ids.as_array().filter(|a| a.len() <= 128) else {
                return Err(bookmark_validation_error(
                    "Invalid filter target_visual_ids.",
                ));
            };
            let mut cleaned = Vec::with_capacity(items.len());
            for vid in items {
                cleaned.push(Value::String(clean_state_string(
                    Some(vid),
                    1,
                    200,
                    false,
                    false,
                )?));
            }
            clean_filter.insert("target_visual_ids".to_owned(), Value::Array(cleaned));
        }
        if let Some(values) = entry.get("values") {
            let Some(items) = values
                .as_array()
                .filter(|a| a.len() <= 128 && a.iter().all(is_safe_scalar))
            else {
                return Err(bookmark_validation_error("Invalid filter values."));
            };
            clean_filter.insert("values".to_owned(), Value::Array(items.clone()));
        }
        result.insert(clean_key, Value::Object(clean_filter));
    }
    Ok(Value::Object(result))
}

fn validate_selections(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid active_selections.")),
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        if is_safe_scalar(item) {
            result.insert(clean_key, item.clone());
            continue;
        }
        let Some(entry) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid selection value."));
        };
        check_allowed_keys(entry, &ALLOWED_SELECTION_KEYS, "Invalid selection value.")?;
        let selection_id = clean_state_string(entry.get("selection_id"), 1, 200, false, false)?;
        let source_visual_id =
            clean_state_string(entry.get("source_visual_id"), 1, 200, false, false)?;
        let target_field = clean_state_string(entry.get("target_field"), 1, 200, true, false)?;
        let Some(selected_values) = entry
            .get("selected_values")
            .and_then(Value::as_array)
            .filter(|a| a.len() <= 128 && a.iter().all(is_safe_scalar))
        else {
            return Err(bookmark_validation_error(
                "Invalid active selection object.",
            ));
        };
        let mut clean_sel = Map::new();
        clean_sel.insert("selection_id".to_owned(), Value::String(selection_id));
        clean_sel.insert(
            "source_visual_id".to_owned(),
            Value::String(source_visual_id),
        );
        clean_sel.insert("target_field".to_owned(), Value::String(target_field));
        if let Some(target_entity) = entry.get("target_entity") {
            clean_sel.insert(
                "target_entity".to_owned(),
                Value::String(clean_state_string(
                    Some(target_entity),
                    0,
                    200,
                    true,
                    false,
                )?),
            );
        }
        clean_sel.insert(
            "selected_values".to_owned(),
            Value::Array(selected_values.clone()),
        );
        if let Some(behavior) = entry.get("behavior") {
            clean_sel.insert(
                "behavior".to_owned(),
                Value::String(clean_state_string(Some(behavior), 1, 64, false, false)?),
            );
        }
        if let Some(mode) = entry.get("mode") {
            clean_sel.insert(
                "mode".to_owned(),
                Value::String(clean_state_string(Some(mode), 1, 64, false, false)?),
            );
        }
        if let Some(flag) = entry.get("is_cleared_on_deselect") {
            let Some(flag_bool) = flag.as_bool() else {
                return Err(bookmark_validation_error("Invalid active selection flag."));
            };
            clean_sel.insert("is_cleared_on_deselect".to_owned(), Value::Bool(flag_bool));
        }
        result.insert(clean_key, Value::Object(clean_sel));
    }
    Ok(Value::Object(result))
}

fn validate_drills(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid active_drills.")),
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let Some(entry) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid drill entry."));
        };
        check_allowed_keys(entry, &ALLOWED_DRILL_KEYS, "Invalid drill entry.")?;
        let drill_id = clean_state_string(entry.get("drill_id"), 1, 200, false, false)?;
        let target_visual_id =
            clean_state_string(entry.get("target_visual_id"), 1, 200, false, false)?;
        let Some(levels) = entry
            .get("hierarchy_levels")
            .and_then(Value::as_array)
            .filter(|a| a.len() <= 32)
        else {
            return Err(bookmark_validation_error("Invalid drill state."));
        };
        let Some(level_index) = entry.get("current_level_index").and_then(exact_nonneg_i64) else {
            return Err(bookmark_validation_error("Invalid drill state."));
        };
        let mut clean_levels = Vec::with_capacity(levels.len());
        for level in levels {
            clean_levels.push(Value::String(clean_state_string(
                Some(level),
                1,
                200,
                true,
                false,
            )?));
        }
        if !clean_levels.is_empty() {
            if level_index as usize >= clean_levels.len() {
                return Err(bookmark_validation_error("Invalid drill level index."));
            }
        } else if level_index != 0 {
            return Err(bookmark_validation_error("Invalid drill level index."));
        }
        let mut clean_drill = Map::new();
        clean_drill.insert("drill_id".to_owned(), Value::String(drill_id));
        clean_drill.insert(
            "target_visual_id".to_owned(),
            Value::String(target_visual_id),
        );
        clean_drill.insert("hierarchy_levels".to_owned(), Value::Array(clean_levels));
        clean_drill.insert(
            "current_level_index".to_owned(),
            Value::Number(Number::from(level_index)),
        );
        if let Some(flag) = entry.get("allow_drill_down") {
            let Some(b) = flag.as_bool() else {
                return Err(bookmark_validation_error("Invalid drill flag."));
            };
            clean_drill.insert("allow_drill_down".to_owned(), Value::Bool(b));
        }
        if let Some(flag) = entry.get("allow_drill_up") {
            let Some(b) = flag.as_bool() else {
                return Err(bookmark_validation_error("Invalid drill flag."));
            };
            clean_drill.insert("allow_drill_up".to_owned(), Value::Bool(b));
        }
        if let Some(page_id) = entry.get("drill_through_page_id") {
            if page_id.is_null() {
                clean_drill.insert("drill_through_page_id".to_owned(), Value::Null);
            } else {
                clean_drill.insert(
                    "drill_through_page_id".to_owned(),
                    Value::String(clean_state_string(Some(page_id), 1, 200, false, false)?),
                );
            }
        }
        result.insert(clean_key, Value::Object(clean_drill));
    }
    Ok(Value::Object(result))
}

fn validate_nav_marks(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => {
            return Err(bookmark_validation_error(
                "Invalid navigator_mark_selections.",
            ));
        }
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let Some(entry) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid navigator mark."));
        };
        check_allowed_keys(entry, &ALLOWED_NAV_MARK_KEYS, "Invalid navigator mark.")?;
        let field_ref = clean_state_string(entry.get("fieldRef"), 1, 200, true, false)?;
        let value = entry
            .get("value")
            .ok_or_else(|| bookmark_validation_error("Invalid navigator mark payload."))?;
        if !matches!(value, Value::String(_) | Value::Number(_)) || !is_safe_scalar(value) {
            return Err(bookmark_validation_error("Invalid navigator mark payload."));
        }
        let mut mark = Map::new();
        mark.insert("fieldRef".to_owned(), Value::String(field_ref));
        mark.insert("value".to_owned(), value.clone());
        result.insert(clean_key, Value::Object(mark));
    }
    Ok(Value::Object(result))
}

fn validate_analysis_tree(raw_tree: &Value) -> ServiceResult<Value> {
    let Some(items) = raw_tree
        .as_array()
        .filter(|a| a.len() <= MAX_ANALYSIS_TREE_NODES)
    else {
        return Err(bookmark_validation_error("Invalid analysis tree."));
    };
    let mut nodes = Vec::with_capacity(items.len());
    let mut by_key: BTreeMap<String, Option<String>> = BTreeMap::new();
    for raw_node in items {
        let Some(entry) = raw_node.as_object() else {
            return Err(bookmark_validation_error("Invalid analysis tree node."));
        };
        check_allowed_keys(
            entry,
            &["key", "alias", "value", "parent"],
            "Unexpected analysis tree node key.",
        )?;
        let node_key = clean_state_string(entry.get("key"), 1, 120, true, false)?;
        let alias = clean_state_string(entry.get("alias"), 1, 200, true, false)?;
        if by_key.contains_key(&node_key) {
            return Err(bookmark_validation_error(
                "Duplicate analysis tree node key.",
            ));
        }
        let parent = match entry.get("parent") {
            Some(Value::Null) | None => None,
            Some(value) => Some(clean_state_string(Some(value), 1, 120, false, false)?),
        };
        let mut clean_node = Map::new();
        clean_node.insert("key".to_owned(), Value::String(node_key.clone()));
        clean_node.insert("alias".to_owned(), Value::String(alias));
        if let Some(value) = entry.get("value") {
            if !is_safe_scalar(value) {
                return Err(bookmark_validation_error(
                    "Invalid analysis tree node value.",
                ));
            }
            clean_node.insert("value".to_owned(), value.clone());
        }
        if let Some(parent_key) = parent.as_ref() {
            clean_node.insert("parent".to_owned(), Value::String(parent_key.clone()));
        }
        by_key.insert(node_key, parent);
        nodes.push(Value::Object(clean_node));
    }

    for (node_key, parent) in &by_key {
        if let Some(parent_key) = parent.as_ref()
            && !by_key.contains_key(parent_key)
        {
            return Err(bookmark_validation_error(
                "Analysis tree references unknown parent.",
            ));
        }
        let mut visited = BTreeSet::new();
        visited.insert(node_key.as_str());
        let mut cursor = parent.as_deref();
        while let Some(current) = cursor {
            if !visited.insert(current) {
                return Err(bookmark_validation_error("Analysis tree contains a cycle."));
            }
            cursor = by_key.get(current).and_then(Option::as_deref);
        }
    }
    Ok(Value::Array(nodes))
}

fn validate_analysis_ref(
    raw_ref: &Value,
    allowed_keys: &[&str],
) -> ServiceResult<(String, String)> {
    let Some(entry) = raw_ref.as_object() else {
        return Err(bookmark_validation_error(
            "Invalid analysis field reference.",
        ));
    };
    check_allowed_keys(entry, allowed_keys, "Invalid analysis field reference.")?;
    let name = clean_state_string(entry.get("name"), 1, 256, true, false)?;
    let entity = clean_state_string(entry.get("entity"), 0, 256, true, false)?;
    Ok((entity, name))
}

fn validate_analysis_context(raw_context: &Value) -> ServiceResult<Value> {
    let Some(entry) = raw_context.as_object() else {
        return Err(bookmark_validation_error(
            "Invalid analysis question context.",
        ));
    };
    check_allowed_keys(
        entry,
        &ALLOWED_QA_CONTEXT_KEYS,
        "Invalid analysis question context.",
    )?;
    let (Some(raw_measure), Some(raw_group_by), Some(raw_filters)) = (
        entry.get("measure"),
        entry.get("group_by"),
        entry.get("filters"),
    ) else {
        return Err(bookmark_validation_error(
            "Missing required keys in analysis question context.",
        ));
    };
    let (measure_entity, measure_name) = validate_analysis_ref(raw_measure, &ALLOWED_QA_REF_KEYS)?;
    let mut measure = Map::new();
    measure.insert("entity".to_owned(), Value::String(measure_entity));
    measure.insert("name".to_owned(), Value::String(measure_name));

    let Some(group_items) = raw_group_by.as_array().filter(|a| a.len() <= 2) else {
        return Err(bookmark_validation_error(
            "Invalid analysis context group_by.",
        ));
    };
    let mut clean_group_by = Vec::with_capacity(group_items.len());
    for item in group_items {
        let (entity, name) = validate_analysis_ref(item, &ALLOWED_QA_GROUP_BY_KEYS)?;
        let grain = match item.as_object().and_then(|o| o.get("grain")) {
            Some(Value::Null) | None => Value::Null,
            Some(Value::String(g)) if ALLOWED_QA_GRAINS.contains(&g.as_str()) => {
                Value::String(g.clone())
            }
            _ => {
                return Err(bookmark_validation_error(
                    "Invalid analysis context group_by grain.",
                ));
            }
        };
        let mut group = Map::new();
        group.insert("entity".to_owned(), Value::String(entity));
        group.insert("name".to_owned(), Value::String(name));
        group.insert("grain".to_owned(), grain);
        clean_group_by.push(Value::Object(group));
    }

    let Some(filter_items) = raw_filters.as_array().filter(|a| a.len() <= 16) else {
        return Err(bookmark_validation_error(
            "Invalid analysis context filters.",
        ));
    };
    let mut clean_filters = Vec::with_capacity(filter_items.len());
    for item in filter_items {
        let (entity, name) = validate_analysis_ref(item, &ALLOWED_QA_FILTER_KEYS)?;
        let Some(values) = item
            .as_object()
            .and_then(|o| o.get("values"))
            .and_then(Value::as_array)
            .filter(|a| (1..=500).contains(&a.len()) && a.iter().all(is_safe_scalar))
        else {
            return Err(bookmark_validation_error(
                "Invalid analysis context filter values.",
            ));
        };
        let mut filter = Map::new();
        filter.insert("entity".to_owned(), Value::String(entity));
        filter.insert("name".to_owned(), Value::String(name));
        filter.insert("values".to_owned(), Value::Array(values.clone()));
        clean_filters.push(Value::Object(filter));
    }

    let clean_top = match entry.get("top") {
        Some(Value::Null) | None => Value::Null,
        Some(Value::Object(top_obj)) => {
            check_allowed_keys(
                top_obj,
                &["count", "direction"],
                "Invalid analysis context top.",
            )?;
            let count = top_obj
                .get("count")
                .and_then(exact_nonneg_i64)
                .filter(|v| (1..=1000).contains(v));
            let direction = top_obj
                .get("direction")
                .and_then(Value::as_str)
                .filter(|d| ALLOWED_QA_DIRECTIONS.contains(d));
            let (Some(count), Some(direction)) = (count, direction) else {
                return Err(bookmark_validation_error(
                    "Invalid analysis context top parameters.",
                ));
            };
            let mut top = Map::new();
            top.insert("count".to_owned(), Value::Number(Number::from(count)));
            top.insert("direction".to_owned(), Value::String(direction.to_owned()));
            Value::Object(top)
        }
        _ => return Err(bookmark_validation_error("Invalid analysis context top.")),
    };

    let mut context = Map::new();
    context.insert("measure".to_owned(), Value::Object(measure));
    context.insert("group_by".to_owned(), Value::Array(clean_group_by));
    context.insert("filters".to_owned(), Value::Array(clean_filters));
    context.insert("top".to_owned(), clean_top);
    Ok(Value::Object(context))
}

fn validate_analysis(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= MAX_BOOKMARK_STATE_ENTRIES => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid analysis state.")),
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let Some(state) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid analysis entry."));
        };
        check_allowed_keys(
            state,
            &ALLOWED_ANALYSIS_KEYS,
            "Unexpected key in analysis entry.",
        )?;
        let mut clean_entry = Map::new();
        if let Some(raw_path) = state.get("path") {
            let Some(steps) = raw_path
                .as_array()
                .filter(|a| a.len() <= MAX_ANALYSIS_TREE_NODES)
            else {
                return Err(bookmark_validation_error("Invalid analysis path."));
            };
            let mut clean_path = Vec::with_capacity(steps.len());
            for step in steps {
                let Some(step_obj) = step.as_object() else {
                    return Err(bookmark_validation_error("Invalid analysis path step."));
                };
                check_allowed_keys(step_obj, &["alias", "value"], "Invalid analysis path step.")?;
                let alias = clean_state_string(step_obj.get("alias"), 1, 200, true, false)?;
                let mut clean_step = Map::new();
                clean_step.insert("alias".to_owned(), Value::String(alias));
                if let Some(value) = step_obj.get("value") {
                    if !is_safe_scalar(value) {
                        return Err(bookmark_validation_error("Invalid analysis path value."));
                    }
                    clean_step.insert("value".to_owned(), value.clone());
                }
                clean_path.push(Value::Object(clean_step));
            }
            clean_entry.insert("path".to_owned(), Value::Array(clean_path));
        }
        if let Some(raw_tree) = state.get("tree") {
            clean_entry.insert("tree".to_owned(), validate_analysis_tree(raw_tree)?);
        }
        if let Some(mode) = state.get("mode") {
            let Some(mode_str) = mode.as_str().filter(|m| matches!(*m, "high" | "low")) else {
                return Err(bookmark_validation_error("Invalid analysis mode."));
            };
            clean_entry.insert("mode".to_owned(), Value::String(mode_str.to_owned()));
        }
        if let Some(target) = state.get("target") {
            clean_entry.insert(
                "target".to_owned(),
                Value::String(clean_state_string(Some(target), 0, 1024, false, false)?),
            );
        }
        if let Some(question) = state.get("question") {
            clean_entry.insert(
                "question".to_owned(),
                Value::String(clean_state_string(Some(question), 0, 500, false, true)?),
            );
        }
        if let Some(context) = state.get("context") {
            clean_entry.insert("context".to_owned(), validate_analysis_context(context)?);
        }
        if !clean_entry.is_empty() {
            result.insert(clean_key, Value::Object(clean_entry));
        }
    }
    Ok(Value::Object(result))
}

fn validate_map_views(raw: Option<&Value>) -> ServiceResult<Value> {
    let obj = match raw {
        Some(Value::Object(map)) if map.len() <= 32 => map,
        None => return Ok(Value::Object(Map::new())),
        _ => return Err(bookmark_validation_error("Invalid map_views.")),
    };
    let mut result = Map::new();
    for (key, item) in obj {
        let clean_key = clean_state_key(key, 200)?;
        let Some(view) = item.as_object() else {
            return Err(bookmark_validation_error("Invalid map view entry."));
        };
        check_allowed_keys(view, &ALLOWED_MAP_VIEW_KEYS, "Invalid map view entry.")?;
        if (view.contains_key("centerLon") && view.contains_key("center_lon"))
            || (view.contains_key("centerLat") && view.contains_key("center_lat"))
        {
            return Err(bookmark_validation_error(
                "Duplicate map center coordinates.",
            ));
        }
        let mode = view
            .get("mode")
            .and_then(Value::as_str)
            .filter(|m| ALLOWED_MAP_MODES.contains(m));
        let zoom = view.get("zoom").and_then(finite_number_as_f64);
        let center_lon = view
            .get("centerLon")
            .or_else(|| view.get("center_lon"))
            .and_then(finite_number_as_f64);
        let center_lat = view
            .get("centerLat")
            .or_else(|| view.get("center_lat"))
            .and_then(finite_number_as_f64);
        let clustering = match view.get("clustering") {
            None => Some(false),
            Some(v) => v.as_bool(),
        };
        let (Some(mode), Some(zoom), Some(center_lon), Some(center_lat), Some(clustering)) =
            (mode, zoom, center_lon, center_lat, clustering)
        else {
            return Err(bookmark_validation_error("Invalid map view parameters."));
        };
        if !(1.0..=16.0).contains(&zoom)
            || !(-180.0..=180.0).contains(&center_lon)
            || !(-90.0..=90.0).contains(&center_lat)
        {
            return Err(bookmark_validation_error("Invalid map view parameters."));
        }
        let mut clean_view = Map::new();
        clean_view.insert("mode".to_owned(), Value::String(mode.to_owned()));
        clean_view.insert("zoom".to_owned(), f64_to_json_value(zoom)?);
        clean_view.insert("centerLon".to_owned(), f64_to_json_value(center_lon)?);
        clean_view.insert("centerLat".to_owned(), f64_to_json_value(center_lat)?);
        clean_view.insert("clustering".to_owned(), Value::Bool(clustering));
        result.insert(clean_key, Value::Object(clean_view));
    }
    Ok(Value::Object(result))
}

fn json_encoded_len(value: &Value) -> ServiceResult<usize> {
    let mut out = String::new();
    encode_compact(value, &mut out)?;
    Ok(out.len())
}

fn encode_compact(value: &Value, out: &mut String) -> ServiceResult<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if number_is_integer_token(number) {
                out.push_str(number.as_str());
            } else {
                let parsed: f64 = number.as_str().parse().map_err(|_| {
                    bookmark_validation_error("Bookmark state cannot be encoded as JSON.")
                })?;
                if !parsed.is_finite() {
                    return Err(bookmark_validation_error(
                        "Bookmark state cannot be encoded as JSON.",
                    ));
                }
                out.push_str(&dataviz_pycompat::float_repr(parsed));
            }
        }
        Value::String(text) => {
            let escaped = serde_json::to_string(text).map_err(|_| {
                bookmark_validation_error("Bookmark state cannot be encoded as JSON.")
            })?;
            out.push_str(&escaped);
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                encode_compact(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let escaped = serde_json::to_string(k).map_err(|_| {
                    bookmark_validation_error("Bookmark state cannot be encoded as JSON.")
                })?;
                out.push_str(&escaped);
                out.push(':');
                encode_compact(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

pub fn validate_bookmark_state(
    raw_state: &Map<String, Value>,
) -> ServiceResult<Map<String, Value>> {
    check_allowed_keys(
        raw_state,
        &ALLOWED_STATE_KEYS,
        "Unexpected keys in bookmark state.",
    )?;
    let target_page_id = clean_text(raw_state.get("target_page_id"), 1, 200, "target_page_id")?;
    let default_schema = Value::String("1.0.0".to_owned());
    let schema_version = clean_text(
        raw_state.get("schema_version").or(Some(&default_schema)),
        1,
        32,
        "schema_version",
    )?;
    let mut validated = Map::new();
    validated.insert("schema_version".to_owned(), Value::String(schema_version));
    validated.insert("target_page_id".to_owned(), Value::String(target_page_id));
    validated.insert(
        "active_filters".to_owned(),
        validate_filters(raw_state.get("active_filters"))?,
    );
    validated.insert(
        "active_selections".to_owned(),
        validate_selections(raw_state.get("active_selections"))?,
    );
    validated.insert(
        "parameter_states".to_owned(),
        validate_parameters(raw_state.get("parameter_states"))?,
    );
    validated.insert(
        "active_drills".to_owned(),
        validate_drills(raw_state.get("active_drills"))?,
    );
    validated.insert(
        "slicer_values".to_owned(),
        validate_scalar_dict(raw_state.get("slicer_values"))?,
    );
    validated.insert(
        "navigator_selections".to_owned(),
        validate_scalar_dict(raw_state.get("navigator_selections"))?,
    );
    validated.insert(
        "navigator_mark_selections".to_owned(),
        validate_nav_marks(raw_state.get("navigator_mark_selections"))?,
    );
    validated.insert(
        "analysis".to_owned(),
        validate_analysis(raw_state.get("analysis"))?,
    );
    validated.insert(
        "map_views".to_owned(),
        validate_map_views(raw_state.get("map_views"))?,
    );
    let encoded_len = json_encoded_len(&Value::Object(validated.clone()))?;
    if encoded_len > MAX_BOOKMARK_STATE_BYTES {
        return Err(bookmark_validation_error(
            "Bookmark state exceeds maximum size.",
        ));
    }
    Ok(validated)
}
