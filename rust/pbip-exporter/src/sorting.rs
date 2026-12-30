use crate::adapter::{contains_window, qualified_field, resolve_bindings};
use crate::along::is_aggregated;
use crate::colors::{taken_names, unused_name};
use crate::dax::{Fidelity, bracket_column, formula_to_dax};
use crate::model::{
    DataBinding, Dataset, Entity, Expression, Field, Metric, PresentationIR, SemanticModel,
    VisualPresentation, casefold_str, make_approx,
};
use crate::pbir::{is_cartesian, is_unreadable, visual_type_mapping};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

type Column = (String, String);

pub(crate) fn owned_field<'a>(
    model: &'a SemanticModel,
    name: &str,
) -> Option<(&'a Entity, &'a Field)> {
    qualified_field(model, name).or_else(|| {
        let mut owners = model
            .entities
            .iter()
            .filter_map(|entity| Some((entity, entity.fields.iter().find(|f| f.name == name)?)));
        owners.next().filter(|_| owners.next().is_none())
    })
}

fn has_one_order(dataset: &Dataset, field: &str, target: &str) -> bool {
    let place = |name: &str| dataset.columns.iter().position(|column| column == name);
    let (Some(shown), Some(order)) = (place(field), place(target)) else {
        return false;
    };
    let mut orders: HashMap<String, Value> = HashMap::new();
    let mut is_ordered = true;
    let read = dataset.each_row(Some(&[shown, order]), |row| {
        let (Some(text), Some(target)) = (row.get(shown), row.get(order)) else {
            is_ordered = false;
            return false;
        };
        let key = match text {
            Value::String(text) => casefold_str(text),
            value => value.to_string(),
        };
        is_ordered = orders.entry(key).or_insert_with(|| target.clone()) == target;
        is_ordered
    });
    read.is_ok() && is_ordered
}

fn returns_to(sorts: &BTreeMap<Column, String>, field: &Column, target: &str) -> bool {
    let mut next = target;
    loop {
        if next == field.1 {
            return true;
        }
        match sorts.get(&(field.0.clone(), next.to_owned())) {
            Some(found) => next = found,
            None => return false,
        }
    }
}

fn sort_column(
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
    is_power_bi: bool,
    shown: &str,
    order: &str,
) -> Option<(Column, String)> {
    if model.metrics.iter().any(|metric| metric.name == shown) {
        return None;
    }
    let (entity, field) = owned_field(model, shown)?;
    let target = match owned_field(model, order) {
        Some((owner, target)) if owner.name == entity.name => target,
        Some(_) => return None,
        None => entity.fields.iter().find(|field| field.name == order)?,
    };
    let is_calculated = field.expression.is_some() || target.expression.is_some();
    let is_ordered = field.name == target.name
        || if is_calculated {
            is_power_bi
        } else {
            has_one_order(datasets.get(&entity.name)?, &field.name, &target.name)
        };
    is_ordered.then(|| {
        (
            (entity.name.clone(), field.name.clone()),
            target.name.clone(),
        )
    })
}

pub(crate) fn declares_sorts(view: &PresentationIR) -> bool {
    view.pages
        .iter()
        .flat_map(|page| &page.visuals)
        .any(|visual| visual.properties["sort_by_columns"].is_object())
}

pub(crate) fn bind_sort_columns(
    model: &mut SemanticModel,
    datasets: &HashMap<String, Dataset>,
    view: &mut PresentationIR,
    surrogates: &HashMap<Column, String>,
) -> Vec<BTreeMap<String, String>> {
    let is_power_bi = view.metadata["origin"] == "power_bi";
    let mut found: HashMap<(String, String), Option<(Column, String)>> = HashMap::new();
    let mut sorts: BTreeMap<Column, String> = BTreeMap::new();
    let mut notes = Vec::new();
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let declared = &visual.properties["sort_by_columns"];
        let mut is_lost = false;
        for binding in &mut visual.bindings {
            if let Some(order) = declared[binding.binding_id.as_str()].as_str() {
                let shown = &binding.field_name;
                let column = found
                    .entry((shown.clone(), order.to_owned()))
                    .or_insert_with(|| sort_column(model, datasets, is_power_bi, shown, order));
                let is_kept = binding.aggregation.as_deref().unwrap_or("").is_empty()
                    && column.as_ref().is_some_and(|(field, target)| {
                        if field.1 == *target {
                            return true;
                        }
                        if let Some(earlier) = sorts.get(field) {
                            return earlier == target;
                        }
                        let is_new = !returns_to(&sorts, field, target);
                        if is_new {
                            sorts.insert(field.clone(), target.clone());
                        }
                        is_new
                    });
                is_lost |= !is_kept && binding.sort_order.is_some();
            }
            if is_lost {
                binding.sort_order = None;
            }
        }
        if is_lost && !is_unreadable(visual) {
            notes.push(make_approx(
                "hidden_sort",
                &visual.visual_id,
                "sorted by a field that cannot order its column in Power BI; exported without it",
            ));
        }
    }
    for entity in &mut model.entities {
        for ((table, name), target) in &sorts {
            if *table != entity.name {
                continue;
            }
            let helper = surrogates.get(&(table.clone(), name.clone()));
            for field in &mut entity.fields {
                if field.name == *name || Some(&field.name) == helper {
                    field.sort_by_column.clone_from(target);
                }
            }
        }
    }
    notes
}

fn sorted_name(expression: &Expression) -> Option<(&str, bool)> {
    match expression.kind.as_str() {
        "measure_ref" => Some((&expression.name, true)),
        "field_ref" => Some((&expression.name, false)),
        _ => expression.children.iter().find_map(sorted_name),
    }
}

fn sort_measure(
    model: &SemanticModel,
    shown: &[String],
    expression: &Expression,
) -> Option<Metric> {
    if shown.is_empty() || !is_aggregated(expression) || contains_window(expression) {
        return None;
    }
    let (name, is_measure) = sorted_name(expression)?;
    let entity = if is_measure {
        &model.metrics.iter().find(|m| m.name == name)?.entity
    } else {
        &owned_field(model, name)?.0.name
    };
    let (dax, notes) = formula_to_dax(expression, entity, "").ok()?;
    if dax == "BLANK()" || notes.fidelity != Fidelity::Exact {
        return None;
    }
    let is_empty: Vec<String> = shown
        .iter()
        .map(|name| format!("ISBLANK({})", bracket_column(name)))
        .collect();
    Some(Metric {
        window_axis: String::new(),
        written: Some(Ok(format!("IF({}, BLANK(), {dax})", is_empty.join(" && ")))),
        name: format!("{name} order"),
        expression: expression.clone(),
        entity: entity.clone(),
        data_type: "decimal".into(),
        format_string: String::new(),
        description: String::new(),
        hidden: true,
    })
}

fn sort_measures(
    model: &SemanticModel,
    visual: &VisualPresentation,
    surrogates: &HashMap<Column, String>,
) -> Vec<(Metric, String)> {
    let hidden = visual.properties["hidden_sorts"].as_array();
    let Some(hidden) = hidden.filter(|_| !is_unreadable(visual)) else {
        return Vec::new();
    };
    let (bindings, _) = resolve_bindings(&visual.bindings, model, surrogates);
    let is_chart =
        visual_type_mapping(visual, &bindings).is_some_and(|(kind, _)| is_cartesian(kind));
    let columns = bindings.iter().filter(|b| b.kind == "column").count();
    let is_sorted = bindings.iter().any(|b| b.sort_order.is_some());
    if !is_chart || (is_sorted && columns < 2) {
        return Vec::new();
    }
    let mut shown: Vec<String> = Vec::new();
    for binding in bindings.iter().filter(|b| b.kind == "measure") {
        if !shown.contains(&binding.name) {
            shown.push(binding.name.clone());
        }
    }
    hidden
        .iter()
        .map_while(|sort| {
            let expression = serde_json::from_value(sort["expression"].clone()).ok()?;
            let metric = sort_measure(model, &shown, &expression)?;
            Some((metric, sort["direction"].as_str()?.to_owned()))
        })
        .collect()
}

pub(crate) fn has_hidden_sorts(view: &PresentationIR) -> bool {
    view.pages
        .iter()
        .flat_map(|page| &page.visuals)
        .any(|visual| visual.properties["hidden_sorts"].is_array())
}

pub(crate) fn write_hidden_sorts(
    model: &mut SemanticModel,
    view: &mut PresentationIR,
    surrogates: &HashMap<Column, String>,
) {
    let mut taken = taken_names(model);
    let mut known: HashMap<String, String> = HashMap::new();
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        for (mut metric, direction) in sort_measures(model, visual, surrogates) {
            let dax = metric
                .written
                .clone()
                .and_then(Result::ok)
                .unwrap_or_default();
            let name = match known.get(&dax) {
                Some(name) => name.clone(),
                None => {
                    if !taken.insert(casefold_str(&metric.name)) {
                        metric.name = unused_name(&metric.name, &mut taken);
                    }
                    let name = metric.name.clone();
                    model.metrics.push(metric);
                    known.insert(dax, name.clone());
                    name
                }
            };
            visual.bindings.push(DataBinding {
                binding_id: format!("{}::order_{}", visual.visual_id, visual.bindings.len()),
                field_name: name,
                role: "tooltip".into(),
                aggregation: None,
                format_string: None,
                display_name: None,
                sort_order: Some(direction),
                position: visual.bindings.len(),
            });
        }
    }
}

pub(crate) fn loses_sort(document: &Value, visual: &VisualPresentation) -> bool {
    let Some(hidden) = visual.properties["hidden_sorts"].as_array() else {
        return false;
    };
    let written = document["visual"]["query"]["sortDefinition"]["sort"].as_array();
    let prefix = format!("{}::order_", visual.visual_id);
    let kept = visual
        .bindings
        .iter()
        .filter(|binding| binding.binding_id.starts_with(&prefix))
        .filter(|binding| {
            written
                .into_iter()
                .flatten()
                .any(|sort| sort["field"]["Measure"]["Property"] == json!(binding.field_name))
        })
        .count();
    hidden.is_empty() || kept < hidden.len()
}
