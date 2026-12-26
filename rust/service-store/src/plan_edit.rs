use std::collections::{BTreeSet, HashMap, HashSet};

use dataviz_service_core::ServiceResult;
use serde_json::{Map, Value, json};

use crate::ir::CanonicalIr;
use crate::runtime_plan::compile_render_plan;

const BOUND: [&str; 3] = ["data_roles", "query", "forecast"];
const QUERY_LISTS: [&str; 4] = ["select", "group_by", "sort_by", "filters"];

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn by_name(values: &[Value]) -> HashMap<&str, &Value> {
    values
        .iter()
        .map(|value| (text(value, "name"), value))
        .collect()
}

fn walk<'a>(value: &'a Value, visit: &mut impl FnMut(&'a Value)) {
    visit(value);
    match value {
        Value::Array(values) => values.iter().for_each(|value| walk(value, visit)),
        Value::Object(object) => object.values().for_each(|value| walk(value, visit)),
        _ => {}
    }
}

struct ParameterUse {
    definitions: HashMap<(&'static str, String), Vec<Value>>,
    defaults: Map<String, Value>,
}

impl ParameterUse {
    fn of(model: &Value) -> Self {
        let fields = items(model, "entities")
            .iter()
            .flat_map(|entity| items(entity, "fields"));
        let mut definitions: HashMap<_, Vec<Value>> = HashMap::new();
        for (kind, item) in items(model, "metrics")
            .iter()
            .map(|metric| ("measure_ref", metric))
            .chain(fields.map(|field| ("field_ref", field)))
        {
            if item["expression"].is_object() {
                definitions
                    .entry((kind, text(item, "name").to_owned()))
                    .or_default()
                    .push(item["expression"].clone());
            }
        }
        let defaults = items(model, "parameters")
            .iter()
            .filter(|parameter| {
                parameter["is_set"] != true && !parameter["default_value"].is_null()
            })
            .map(|parameter| {
                (
                    text(parameter, "name").to_owned(),
                    parameter["default_value"].clone(),
                )
            })
            .collect();
        Self {
            definitions,
            defaults,
        }
    }

    fn defaults_for(&self, query: &Value) -> Map<String, Value> {
        let mut found = Map::new();
        let mut seen = HashSet::new();
        let mut pending = vec![query];
        while let Some(start) = pending.pop() {
            walk(start, &mut |value| {
                let name = text(value, "name");
                let kind = match value["kind"].as_str() {
                    Some("parameter_ref") => {
                        if let Some(default) = self.defaults.get(name) {
                            found.insert(name.to_owned(), default.clone());
                        }
                        return;
                    }
                    Some("measure_ref") => "measure_ref",
                    Some("field_ref") => "field_ref",
                    _ => return,
                };
                let key = (kind, name.to_owned());
                if let Some(expressions) = self.definitions.get(&key)
                    && seen.insert(key)
                {
                    pending.extend(expressions);
                }
            });
        }
        found
    }
}

pub fn declare_parameters(plan: &mut Value, model: &Value) {
    let parameters = ParameterUse::of(model);
    for visual in plan["visuals"].as_array_mut().into_iter().flatten() {
        if visual["query"].is_object() {
            let defaults = parameters.defaults_for(&visual["query"]);
            visual["query"]["parameters"] = defaults.into();
        }
    }
}

fn merged_keys(stored: &Value, base: &Value, edited: &Value) -> Map<String, Value> {
    let keys: BTreeSet<&String> = [stored, base, edited]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .collect();
    keys.into_iter()
        .filter_map(|key| {
            let (before, after) = (base.get(key), edited.get(key));
            let value = if before == after {
                stored.get(key)
            } else {
                after
            };
            value.map(|value| (key.clone(), value.clone()))
        })
        .collect()
}

fn same_meaning(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same_meaning(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    matches!(key.as_str(), "entity" | "data_type")
                        || right
                            .get(key)
                            .is_some_and(|other| same_meaning(value, other))
                })
        }
        _ => left == right,
    }
}

fn without(values: &[Value], removed: &[Value]) -> Vec<Value> {
    let mut left = values.to_vec();
    for value in removed {
        if let Some(index) = left.iter().position(|item| same_meaning(item, value)) {
            left.remove(index);
        }
    }
    left
}

fn merged_query(stored: &Value, base: &Value, edited: &Value) -> Option<Value> {
    if !(stored.is_object() && base.is_object() && edited.is_object())
        || base["from_datasource"] != edited["from_datasource"]
        || base["facts"] != edited["facts"]
    {
        return None;
    }
    let mut query = merged_keys(stored, base, edited);
    for key in QUERY_LISTS {
        let (before, after) = (items(base, key), items(edited, key));
        let mut list = without(items(stored, key), &without(before, after));
        for value in without(after, before) {
            if !list.iter().any(|item| same_meaning(item, &value)) {
                list.push(value);
            }
        }
        query.insert(key.to_owned(), list.into());
    }
    Some(query.into())
}

fn names(ir: &CanonicalIr) -> HashSet<(&'static str, String)> {
    let model = ir.semantic.to_value();
    let fields = items(&model, "entities")
        .iter()
        .flat_map(|entity| items(entity, "fields"))
        .map(|field| ("field_ref", field));
    fields
        .chain(
            items(&model, "metrics")
                .iter()
                .map(|metric| ("measure_ref", metric)),
        )
        .chain(
            items(&model, "parameters")
                .iter()
                .map(|parameter| ("parameter_ref", parameter)),
        )
        .map(|(kind, item)| (kind, text(item, "name").to_owned()))
        .collect()
}

fn uses(query: &Value, removed: &HashSet<(&'static str, String)>) -> bool {
    let mut found = false;
    walk(query, &mut |value| {
        found |= removed
            .iter()
            .any(|(kind, name)| value["kind"] == *kind && text(value, "name") == name);
    });
    found
}

fn merged_binding(stored: &Value, base: &Value, edited: &Value) -> Option<(Value, Value)> {
    let taken = |key: &String| {
        stored["data_roles"].get(key).is_some() && base["data_roles"].get(key).is_none()
    };
    if !stored["forecast"].is_null() || edited["data_roles"].as_object()?.keys().any(taken) {
        return None;
    }
    let roles = merged_keys(
        &stored["data_roles"],
        &base["data_roles"],
        &edited["data_roles"],
    );
    let query = merged_query(&stored["query"], &base["query"], &edited["query"])?;
    Some((roles.into(), query))
}

fn merged_visual(
    stored: &Value,
    base: &Value,
    edited: &Value,
    removed: &HashSet<(&'static str, String)>,
) -> Value {
    let same_kind = base["kind"] == edited["kind"];
    let same_roles = base["data_roles"] == edited["data_roles"];
    let mut visual = merged_keys(stored, base, edited);
    if !same_kind || !same_roles {
        visual.retain(|key, _| {
            matches!(
                key.as_str(),
                "blended_sources" | "liveness_policy" | "role_formats" | "role_labels"
            ) || base.get(key).is_some()
                || edited.get(key).is_some()
        });
    }
    let untouched = same_roles
        && base["query"] == edited["query"]
        && (same_kind || stored["forecast"].is_null());
    let usable = !uses(&stored["query"], removed);
    if !(usable && untouched) {
        let merged = usable
            .then(|| merged_binding(stored, base, edited))
            .flatten();
        for key in BOUND {
            match edited.get(key) {
                Some(value) => visual.insert(key.to_owned(), value.clone()),
                None => visual.remove(key),
            };
        }
        if let Some((roles, query)) = merged {
            visual.insert("data_roles".to_owned(), roles);
            visual.insert("query".to_owned(), query);
        }
    } else {
        for key in BOUND {
            if let Some(value) = stored.get(key) {
                visual.insert(key.to_owned(), value.clone());
            }
        }
    }
    visual.into()
}

fn slicer_rules(ir: &CanonicalIr, plan: &Value) -> Vec<Value> {
    let visuals = by_name(items(plan, "visuals"));
    items(&ir.interaction, "pages")
        .iter()
        .flat_map(|page| items(page, "filters"))
        .filter(|condition| condition["is_interactive_slicer"] == true)
        .flat_map(|condition| {
            let source = text(condition, "filter_id");
            let role = visuals
                .get(source)
                .map(|slicer| &slicer["data_roles"])
                .map(|roles| {
                    let field = roles.get("filter_target").or_else(|| roles.get("value"));
                    field.and_then(Value::as_str).unwrap_or("")
                });
            items(condition, "target_visual_ids")
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|target| {
                    Some(json!({
                        "name": format!("{source}->{target}"),
                        "source": source,
                        "target": target,
                        "kind": "filter",
                        "data_role": role?,
                        "values": condition["values"],
                    }))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn rules(ir: &CanonicalIr, plan: &Value) -> Vec<Value> {
    let mut rules = slicer_rules(ir, plan);
    rules.extend_from_slice(items(plan, "interactions"));
    rules
}

fn places<'a>(ir: &'a CanonicalIr, plan: &'a Value) -> HashSet<&'a str> {
    let pages = items(&ir.presentation, "pages")
        .iter()
        .map(|page| text(page, "page_id"));
    items(plan, "visuals")
        .iter()
        .map(|visual| text(visual, "name"))
        .chain(pages)
        .collect()
}

fn merged_rules(
    stored: &Value,
    (base_ir, base): (&CanonicalIr, &Value),
    (edited_ir, edited): (&CanonicalIr, &Value),
) -> Vec<Value> {
    let (before, after) = (rules(base_ir, base), rules(edited_ir, edited));
    let (before, new) = (by_name(&before), by_name(&after));
    let saved = by_name(items(stored, "interactions"));
    let (known, present) = (places(base_ir, base), places(edited_ir, edited));
    let gone = |rule: &Value| {
        ["source", "target"].iter().any(|end| {
            let place = text(rule, end);
            known.contains(place) && !present.contains(place)
        })
    };
    let mut result: Vec<Value> = items(stored, "interactions")
        .iter()
        .filter(|rule| !gone(rule))
        .filter_map(|rule| {
            let name = text(rule, "name");
            match (before.get(name), new.get(name)) {
                (Some(before), Some(after)) => Some(merged_keys(rule, before, after).into()),
                (Some(_), None) => None,
                _ => Some(rule.clone()),
            }
        })
        .collect();
    result.extend(
        after
            .iter()
            .filter(|rule| {
                let name = text(rule, "name");
                !saved.contains_key(name) && !before.contains_key(name) && !gone(rule)
            })
            .cloned(),
    );
    result
}

pub fn recompile_render_plan(
    base_ir: &CanonicalIr,
    stored: Option<&Value>,
    edited_ir: &CanonicalIr,
) -> ServiceResult<Value> {
    let edited = compile_render_plan(edited_ir)?;
    let Some(stored) = stored.filter(|plan| plan["visuals"].is_array()) else {
        return Ok(edited);
    };
    let Ok(base) = compile_render_plan(base_ir) else {
        return Ok(edited);
    };
    let kept = names(edited_ir);
    let removed: HashSet<_> = names(base_ir)
        .into_iter()
        .filter(|name| !kept.contains(name))
        .collect();
    let (saved, before) = (
        by_name(items(stored, "visuals")),
        by_name(items(&base, "visuals")),
    );
    let visuals: Vec<Value> = items(&edited, "visuals")
        .iter()
        .map(|visual| {
            let name = text(visual, "name");
            match (saved.get(name), before.get(name)) {
                (Some(stored), Some(base)) => merged_visual(stored, base, visual, &removed),
                _ => visual.clone(),
            }
        })
        .collect();
    let interactions = merged_rules(stored, (base_ir, &base), (edited_ir, &edited));
    let mut plan = edited;
    if let Some(metadata) = stored["metadata"].as_object() {
        if !plan["metadata"].is_object() {
            plan["metadata"] = json!({});
        }
        for (key, value) in metadata {
            if plan["metadata"].get(key).is_none() && key != "diagnostics" {
                plan["metadata"][key.as_str()] = value.clone();
            }
        }
    }
    plan["visuals"] = visuals.into();
    plan["interactions"] = interactions.into();
    declare_parameters(&mut plan, &edited_ir.semantic.to_value());
    Ok(plan)
}

#[cfg(test)]
mod tests;
