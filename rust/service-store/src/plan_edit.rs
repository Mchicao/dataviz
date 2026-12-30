use std::collections::{BTreeSet, HashMap, HashSet};

use dataviz_semantic_authoring::value::text;
use dataviz_service_core::ServiceResult;
use serde_json::{Map, Value, json};

use crate::ir::{CanonicalIr, items};
use crate::runtime_plan::{compile_render_plan, compile_unlabelled, label_roles};

const BOUND: [&str; 3] = ["data_roles", "query", "forecast"];
const COPIED_FROM: &str = "copied_from";
const QUERY_LISTS: [&str; 3] = ["select", "group_by", "filters"];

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

fn merged_sorts(
    query: &Map<String, Value>,
    stored: &Value,
    base: &Value,
    edited: &Value,
) -> Vec<Value> {
    let (before, after) = (items(base, "sort_by"), items(edited, "sort_by"));
    if before == after {
        return items(stored, "sort_by").to_vec();
    }
    let selected = query["select"].as_array().map_or(&[][..], Vec::as_slice);
    let mut sorts: Vec<Value> = after
        .iter()
        .map(|key| {
            let alias = items(edited, "select")
                .iter()
                .find(|item| item["expression"] == key["expression"])
                .map(|item| &item["alias"]);
            let mut key = key.clone();
            if let Some(item) = selected.iter().find(|item| Some(&item["alias"]) == alias) {
                key["expression"] = item["expression"].clone();
            }
            key
        })
        .collect();
    for key in without(items(stored, "sort_by"), before) {
        if !sorts
            .iter()
            .any(|other| same_meaning(&other["expression"], &key["expression"]))
        {
            sorts.push(key);
        }
    }
    sorts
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
    let sorts = merged_sorts(&query, stored, base, edited);
    query.insert("sort_by".to_owned(), sorts.into());
    Some(query.into())
}

fn follow_replaced_sorts(query: &mut Value, base: &Value, edited: &Value) {
    let shown = items(&edited["query"], "select");
    let gone = without(items(&base["query"], "select"), shown);
    let names = |visual: &Value, role: &str, item: &Value| {
        text(&visual["data_roles"], role)
            .split_once(':')
            .is_some_and(|(_, name)| name == text(item, "alias"))
    };
    let replacement = |expression: &Value| {
        let old = gone
            .iter()
            .find(|item| same_meaning(&item["expression"], expression))?;
        base["data_roles"]
            .as_object()?
            .keys()
            .filter(|role| names(base, role, old))
            .filter_map(|role| Some((role, shown.iter().find(|item| names(edited, role, item))?)))
            .max_by_key(|(role, _)| *role)
            .map(|(_, item)| item["expression"].clone())
    };
    let holds = |keys: &[Value], expression: &Value| {
        keys.iter()
            .any(|key| same_meaning(&key["expression"], expression))
    };
    let chosen = items(&edited["query"], "sort_by");
    let mut sorts: Vec<Value> = Vec::new();
    for key in items(query, "sort_by") {
        let mut key = key.clone();
        if !holds(chosen, &key["expression"])
            && let Some(expression) = replacement(&key["expression"])
        {
            if holds(&sorts, &expression) {
                continue;
            }
            key["expression"] = expression;
        }
        sorts.push(key);
    }
    query["sort_by"] = sorts.into();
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
    let mut query = merged_query(&stored["query"], &base["query"], &edited["query"])?;
    follow_replaced_sorts(&mut query, base, edited);
    Some((roles.into(), query))
}

fn merged_formats(
    visual: &Map<String, Value>,
    stored: &Value,
    base: &Value,
    edited: &Value,
) -> Map<String, Value> {
    let empty = Map::new();
    let roles = edited["data_roles"].as_object().unwrap_or(&empty);
    let saved = |reference: &str| {
        roles
            .iter()
            .find(|(_, other)| *other == reference)
            .and_then(|(role, _)| visual.get("data_roles")?.get(role)?.as_str())
            .unwrap_or(reference)
            .to_owned()
    };
    let before = base["role_formats"].as_object().unwrap_or(&empty);
    let after = edited["role_formats"].as_object().unwrap_or(&empty);
    let mut formats = stored["role_formats"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let shared = base["format_string"] != edited["format_string"];
    for (reference, format) in before {
        if !after.contains_key(reference) && edited["format_string"] != *format {
            formats.remove(&saved(reference));
        }
    }
    if shared && after.is_empty() {
        for reference in roles.values().filter_map(Value::as_str) {
            let measured = items(&edited["query"], "select").iter().any(|item| {
                reference.split_once(':').map(|(_, name)| name) == item["alias"].as_str()
                    && item["expression"]["kind"] != "field_ref"
            });
            if measured || reference.starts_with("measure:") {
                formats.remove(&saved(reference));
            }
        }
    }
    for (reference, format) in after {
        let key = saved(reference);
        if before.get(reference) != Some(format) || (shared && !formats.contains_key(&key)) {
            formats.insert(key, format.clone());
        }
    }
    formats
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
    if ["format_string", "role_formats"]
        .iter()
        .any(|key| base[*key] != edited[*key])
    {
        let formats = merged_formats(&visual, stored, base, edited);
        if formats.is_empty() {
            visual.remove("role_formats");
        } else {
            visual.insert("role_formats".to_owned(), formats.into());
        }
    }
    visual.into()
}

struct Copies<'a> {
    made: Vec<(&'a str, &'a str)>,
    pages: HashMap<&'a str, &'a str>,
}

impl<'a> Copies<'a> {
    fn of(
        base_ir: &CanonicalIr,
        edited_ir: &'a CanonicalIr,
        inherits: impl Fn(&str) -> bool,
    ) -> Self {
        let known: HashSet<&str> = items(&base_ir.presentation, "pages")
            .iter()
            .flat_map(|page| items(page, "visuals"))
            .map(|visual| text(visual, "visual_id"))
            .collect();
        let mut copies = Self {
            made: Vec::new(),
            pages: HashMap::new(),
        };
        for page in items(&edited_ir.presentation, "pages") {
            for visual in items(page, "visuals") {
                let name = text(visual, "visual_id");
                let source = text(&visual["properties"], COPIED_FROM);
                copies.pages.insert(name, text(page, "page_id"));
                if !known.contains(name) && inherits(source) {
                    copies.made.push((name, source));
                }
            }
        }
        copies
    }

    fn source_of<'b>(&'b self, name: &'b str) -> &'b str {
        self.made
            .iter()
            .find(|(copy, _)| *copy == name)
            .map_or(name, |(_, source)| *source)
    }

    fn end<'b>(&'b self, (copy, source): (&'b str, &'b str), place: &'b str) -> &'b str {
        if place == source {
            return copy;
        }
        self.made
            .iter()
            .find(|(name, of)| *of == place && self.pages.get(name) == self.pages.get(copy))
            .map_or(place, |(name, _)| *name)
    }

    fn origin_of<'b>(&self, rule: &Value, rules: &'b [Value]) -> Option<&'b Value> {
        let (from, to) = (text(rule, "source"), text(rule, "target"));
        let (source, target) = (self.source_of(from), self.source_of(to));
        if (source, target) == (from, to) {
            return None;
        }
        rules.iter().find(|other| {
            other["kind"] == rule["kind"]
                && other["data_role"] == rule["data_role"]
                && text(other, "source") == source
                && text(other, "target") == target
        })
    }

    fn of_rule(&self, rule: &Value) -> Vec<Value> {
        let (source, target) = (text(rule, "source"), text(rule, "target"));
        let mut rules = Vec::new();
        for made in &self.made {
            if made.1 != source && made.1 != target {
                continue;
            }
            let (from, to) = (self.end(*made, source), self.end(*made, target));
            let home = self.pages.get(made.0);
            let origin = self.pages.get(made.1);
            let place = self.pages.get(from);
            if self.pages.get(to).is_some_and(|page| Some(page) != home)
                || (place.is_some() && place != home && place == origin)
            {
                continue;
            }
            let mut copied = rule.clone();
            copied["name"] = json!(format!("{}::{from}->{to}", text(rule, "name")));
            copied["source"] = json!(from);
            copied["target"] = json!(to);
            rules.push(copied);
        }
        rules
    }
}

fn with_source_filters(base: &Value, copy: &Value) -> Value {
    let (before, after) = (
        items(&base["query"], "filters"),
        items(&copy["query"], "filters"),
    );
    let covers = |all: &[Value], some: &[Value]| {
        some.iter()
            .all(|value| all.iter().any(|other| same_meaning(value, other)))
    };
    let mut copy = copy.clone();
    if before != after && covers(before, after) && covers(after, before) {
        copy["query"]["filters"] = before.into();
    }
    copy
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

fn with_compiled_names(rules: &[Value], compiled: &HashMap<&str, &Value>) -> Vec<Value> {
    rules
        .iter()
        .map(|rule| {
            let role = text(rule, "data_role");
            let name = format!("{}::cross->{}", text(rule, "source"), text(rule, "target"));
            let is_default = !compiled.contains_key(text(rule, "name"))
                && (role.is_empty() || role.starts_with("field:"))
                && compiled.get(name.as_str()).is_some_and(|other| {
                    ["kind", "source", "target"]
                        .iter()
                        .all(|key| other[key] == rule[key])
                });
            let mut rule = rule.clone();
            if is_default {
                rule["name"] = json!(name);
            }
            rule
        })
        .collect()
}

fn merged_rules(
    stored: &Value,
    (base_ir, base): (&CanonicalIr, &Value),
    (edited_ir, edited): (&CanonicalIr, &Value),
    copies: &Copies<'_>,
) -> Vec<Value> {
    let (compiled, after) = (rules(base_ir, base), rules(edited_ir, edited));
    let (before, new) = (by_name(&compiled), by_name(&after));
    let stored = with_compiled_names(items(stored, "interactions"), &before);
    let saved = by_name(&stored);
    let (known, present) = (places(base_ir, base), places(edited_ir, edited));
    let gone = |rule: &Value| {
        ["source", "target"].iter().any(|end| {
            let place = text(rule, end);
            known.contains(place) && !present.contains(place)
        })
    };
    let mut result: Vec<Value> = stored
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
    let repeated = |rules: &[Value], rule: &Value| {
        rules.iter().any(|other| {
            ["kind", "source", "target", "data_role"]
                .iter()
                .all(|key| other[key] == rule[key])
        })
    };
    for rule in &after {
        let name = text(rule, "name");
        if saved.contains_key(name) || before.contains_key(name) || gone(rule) {
            continue;
        }
        let Some(base) = copies.origin_of(rule, &compiled) else {
            result.push(rule.clone());
            continue;
        };
        if let Some(stored) = saved.get(text(base, "name")) {
            let copied = merged_keys(stored, base, rule).into();
            if !repeated(&result, &copied) {
                result.push(copied);
            }
        }
    }
    for rule in &stored {
        if before.contains_key(text(rule, "name")) {
            continue;
        }
        for copied in copies.of_rule(rule) {
            if !gone(&copied) && !repeated(&result, &copied) {
                result.push(copied);
            }
        }
    }
    result
}

pub fn recompile_render_plan(
    base_ir: &CanonicalIr,
    stored: Option<&Value>,
    edited_ir: &CanonicalIr,
) -> ServiceResult<Value> {
    let Some(stored) = stored.filter(|plan| plan["visuals"].is_array()) else {
        return compile_render_plan(edited_ir);
    };
    let Ok(base) = compile_unlabelled(base_ir) else {
        return compile_render_plan(edited_ir);
    };
    let edited = compile_unlabelled(edited_ir)?;
    let kept = names(edited_ir);
    let removed: HashSet<_> = names(base_ir)
        .into_iter()
        .filter(|name| !kept.contains(name))
        .collect();
    let (saved, before) = (
        by_name(items(stored, "visuals")),
        by_name(items(&base, "visuals")),
    );
    let copies = Copies::of(base_ir, edited_ir, |source| {
        saved.contains_key(source) && before.contains_key(source)
    });
    let visuals: Vec<Value> = items(&edited, "visuals")
        .iter()
        .map(|visual| {
            let name = text(visual, "name");
            let source = copies.source_of(name);
            match (saved.get(source), before.get(source)) {
                (Some(stored), Some(base)) if source != name => {
                    merged_visual(stored, base, &with_source_filters(base, visual), &removed)
                }
                (Some(stored), Some(base)) => merged_visual(stored, base, visual, &removed),
                _ => visual.clone(),
            }
        })
        .collect();
    let interactions = merged_rules(stored, (base_ir, &base), (edited_ir, &edited), &copies);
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
    label_roles(&mut plan, edited_ir, Some(base_ir));
    declare_parameters(&mut plan, &edited_ir.semantic.to_value());
    Ok(plan)
}

#[cfg(test)]
mod tests;
