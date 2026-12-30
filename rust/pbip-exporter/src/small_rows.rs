use crate::model::{DataBinding, Dataset, PresentationIR, SemanticModel, casefold_str};
use crate::panels::{is_measure, metric_names, source_role};
use crate::pbir::{is_unreadable, role_family};
use crate::sorting::owned_field;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const SMALL_ROWS: &str = "small_rows";
pub(crate) const ROW_VALUES: &str = "row_values";
pub(crate) const LOST_VALUES: &str = "lost_row_values";
pub(crate) const LOST_ORDER: &str = "lost_row_order";
const MAX_ROWS: usize = 36;
const UNKNOWN_ROWS: usize = 4;
const ROW_HEIGHT: f64 = 75.0;
const FRAME_HEIGHT: f64 = 90.0;

pub(crate) fn has_row_values(view: &PresentationIR) -> bool {
    view.pages
        .iter()
        .flat_map(|page| &page.visuals)
        .any(|visual| visual.properties[ROW_VALUES].is_array())
}

pub(crate) fn move_row_values(view: &mut PresentationIR) {
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let Some(roles) = visual.properties[ROW_VALUES].as_array().cloned() else {
            continue;
        };
        let moved: Vec<bool> = visual
            .bindings
            .iter()
            .map(|binding| {
                roles
                    .iter()
                    .any(|role| role == source_role(visual, binding))
            })
            .collect();
        for (binding, _) in visual
            .bindings
            .iter_mut()
            .zip(&moved)
            .filter(|(_, is_moved)| **is_moved)
        {
            "tooltip".clone_into(&mut binding.role);
        }
        if moved.contains(&true) {
            visual.properties[LOST_VALUES] = json!(true);
        }
    }
}

fn members(
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
    rows: &[&DataBinding],
) -> Option<usize> {
    let mut table = "";
    let mut names = Vec::new();
    for binding in rows {
        let (entity, field) = owned_field(model, &binding.field_name)?;
        if field.expression.is_some() || (!table.is_empty() && table != entity.name) {
            return None;
        }
        table = &entity.name;
        names.push(field.name.as_str());
    }
    let dataset = datasets.get(table)?;
    let places: Vec<usize> = names
        .iter()
        .map(|name| dataset.columns.iter().position(|column| column == name))
        .collect::<Option<_>>()?;
    let mut found = HashSet::new();
    let read = dataset.each_row(Some(&places), |row| {
        let shown: Vec<Value> = places
            .iter()
            .map(|place| match row.get(*place) {
                Some(Value::String(text)) => casefold_str(text).into(),
                value => value.cloned().unwrap_or(Value::Null),
            })
            .collect();
        found.insert(Value::Array(shown).to_string());
        found.len() < MAX_ROWS
    });
    (read.is_ok() && !found.is_empty()).then_some(found.len())
}

pub(crate) fn write_small_rows(
    view: &mut PresentationIR,
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
) {
    let metrics = metric_names(model);
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let is_drawn = matches!(
            visual.intent.as_str(),
            "area" | "column" | "combo" | "line" | "stacked_area" | "stacked_column"
        );
        if !is_drawn || is_unreadable(visual) {
            continue;
        }
        let of_kind = |is_value: bool, family: &str| -> Vec<&DataBinding> {
            let bindings = visual.bindings.iter();
            bindings
                .filter(|binding| {
                    role_family(&binding.role) == family
                        && is_measure(binding, &metrics) == is_value
                })
                .collect()
        };
        let rows = of_kind(false, "y_axis");
        let values = of_kind(true, "y_axis");
        if rows.is_empty() || values.is_empty() || of_kind(false, "x_axis").is_empty() {
            continue;
        }
        let place = ((visual.geometry.height - FRAME_HEIGHT) / ROW_HEIGHT).floor();
        let place = (place.max(1.0) as usize).min(MAX_ROWS);
        let count = members(model, datasets, &rows).unwrap_or(UNKNOWN_ROWS);
        let is_sorted = visual
            .bindings
            .iter()
            .any(|binding| is_measure(binding, &metrics) && binding.sort_order.is_some());
        let range =
            |binding: &DataBinding| &visual.properties["axis_ranges"][source_role(visual, binding)];
        let is_independent = values.iter().any(|b| range(b)["independent"] == true);
        let is_hidden = values.iter().all(|b| range(b)["show"] == false);
        let shown = visual.properties["axes"]["value"]["show"].clone();
        if !visual.properties.is_object() {
            visual.properties = json!({});
        }
        visual.properties[SMALL_ROWS] = json!(place.min(count));
        if is_sorted {
            visual.properties[LOST_ORDER] = json!(true);
        }
        if is_independent {
            visual.properties["axes"]["value"]["independent"] = json!(true);
        }
        if is_hidden && shown.is_null() {
            visual.properties["axes"]["value"]["show"] = json!(false);
        }
    }
}
