use crate::adapter::metric_home;
use crate::model::{Metric, SemanticModel, VisualPresentation};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const FORMATTING: &str = "native_formatting";
const RULE_CARDS: [&str; 4] = ["values", "rowHeaders", "columnFormatting", "dataPoint"];

fn shape_of(visual_type: &str) -> &str {
    match visual_type {
        "barChart" | "clusteredBarChart" | "hundredPercentStackedBarChart" => "bar",
        "columnChart" | "clusteredColumnChart" | "hundredPercentStackedColumnChart" => "column",
        "lineClusteredColumnComboChart" | "lineStackedColumnComboChart" => "combo",
        "areaChart" | "stackedAreaChart" | "hundredPercentStackedAreaChart" => "area",
        "tableEx" | "table" => "table",
        "pivotTable" | "matrix" => "matrix",
        other => other,
    }
}

fn category(card: &str) -> &'static str {
    if RULE_CARDS.contains(&card) {
        "formatting"
    } else {
        "analytics_line"
    }
}

pub(crate) struct Fields<'a> {
    pub model: &'a SemanticModel,
    pub measure_home: String,
    pub case_surrogates: &'a HashMap<(String, String), String>,
}

impl Fields<'_> {
    fn measure(&self, table: &str, name: &str) -> Option<(String, String)> {
        let metrics = &self.model.metrics;
        let is_named = |metric: &&Metric| metric.name == name;
        let metric = metrics
            .iter()
            .find(|metric| is_named(metric) && metric.entity == table)
            .or_else(|| metrics.iter().find(is_named))?;
        let home = metric_home(metric, self.model, &self.measure_home);
        Some((home, name.to_owned()))
    }

    fn column(&self, table: &str, name: &str) -> Option<(String, String)> {
        let entity = self.model.entities.iter().find(|e| e.name == table)?;
        entity.fields.iter().find(|field| field.name == name)?;
        let key = (table.to_owned(), name.to_owned());
        let name = self.case_surrogates.get(&key).cloned().unwrap_or(key.1);
        Some((key.0, name))
    }

    fn restored(&self, value: &Value, shown: &[(Value, Value)]) -> Option<Value> {
        let map = match value {
            Value::Object(map) => map,
            Value::Array(items) => {
                return items
                    .iter()
                    .map(|item| self.restored(item, shown))
                    .collect();
            }
            scalar => return Some(scalar.clone()),
        };
        if let Some(shown_field) = map.get("SelectRef") {
            let reference = self.reference(&shown_field["Field"], shown)?;
            return Some(json!({"SelectRef": {"ExpressionName": reference}}));
        }
        for kind in ["Measure", "Column"] {
            let Some(field) = map.get(kind) else { continue };
            let table = field["Expression"]["SourceRef"]["Entity"].as_str()?;
            let name = field["Property"].as_str()?;
            let (table, name) = if kind == "Measure" {
                self.measure(table, name)?
            } else {
                self.column(table, name)?
            };
            return Some(json!({kind: {
                "Expression": {"SourceRef": {"Entity": table}},
                "Property": name,
            }}));
        }
        if map.contains_key("SourceRef") || map.contains_key("HierarchyLevel") {
            return None;
        }
        map.iter()
            .map(|(key, value)| Some((key.clone(), self.restored(value, shown)?)))
            .collect::<Option<Map<_, _>>>()
            .map(Value::Object)
    }

    fn reference(&self, field: &Value, shown: &[(Value, Value)]) -> Option<Value> {
        let field = self.restored(field, shown)?;
        shown
            .iter()
            .find(|(known, _)| *known == field)
            .map(|(_, reference)| reference.clone())
    }

    fn selector(&self, selector: &Value, shown: &[(Value, Value)]) -> Option<Value> {
        let mut selector = selector.clone();
        let field = selector.as_object_mut()?.remove("field");
        let mut selector = self.restored(&selector, shown)?;
        if let Some(field) = field {
            selector["metadata"] = self.reference(&field, shown)?;
        }
        Some(selector)
    }
}

pub(crate) fn is_wildcard(entry: &Value) -> bool {
    entry["selector"]["data"].as_array().is_some_and(|data| {
        data.iter()
            .any(|item| item.get("dataViewWildcard").is_some())
    })
}

pub(crate) fn write_formatting(
    document: &mut Value,
    visual: &VisualPresentation,
    fields: &Fields,
) -> Vec<&'static str> {
    let Some(entries) = visual.properties[FORMATTING].as_array() else {
        return Vec::new();
    };
    let native = visual.properties["pbir_visual_type"]
        .as_str()
        .unwrap_or_default();
    let visual_type = document["visual"]["visualType"]
        .as_str()
        .unwrap_or_default();
    let is_same = shape_of(native) == shape_of(visual_type);
    let shown: Vec<(Value, Value)> = document["visual"]["query"]["queryState"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(|role| role["projections"].as_array())
        .flatten()
        .map(|item| (item["field"].clone(), item["queryRef"].clone()))
        .collect();
    let mut lost = Vec::new();
    let mut written: Map<String, Value> = Map::new();
    for entry in entries {
        let Some(card) = entry["card"].as_str() else {
            continue;
        };
        let selector = entry
            .get("selector")
            .map(|selector| fields.selector(selector, &shown));
        let mut properties = Map::new();
        let mut is_whole = is_same && selector != Some(None);
        if is_whole {
            for (name, value) in entry["properties"].as_object().into_iter().flatten() {
                match fields.restored(value, &shown) {
                    Some(value) => {
                        properties.insert(name.clone(), value);
                    }
                    None => is_whole = false,
                }
            }
        }
        if !is_whole {
            lost.push(category(card));
        }
        let is_line = category(card) == "analytics_line";
        if properties.is_empty() || (is_line && !is_whole) {
            continue;
        }
        let mut item = json!({"properties": properties});
        if let Some(Some(selector)) = selector {
            item["selector"] = selector;
        }
        if let Value::Array(items) = written.entry(card).or_insert_with(|| json!([])) {
            items.push(item);
        }
    }
    let objects = &mut document["visual"]["objects"];
    for (card, value) in written {
        let mut items = match objects[&card].take() {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        let Value::Array(added) = value else { continue };
        if added.iter().any(is_wildcard) {
            items.retain(|item| !is_wildcard(item));
        }
        let is_numbered = !items.is_empty() && card.ends_with("ReferenceLine");
        items.extend(added);
        if is_numbered {
            for (index, item) in items.iter_mut().enumerate() {
                item["selector"]["id"] = json!((index + 1).to_string());
            }
        }
        objects[&card] = items.into();
    }
    lost.sort_unstable();
    lost.dedup();
    lost
}
