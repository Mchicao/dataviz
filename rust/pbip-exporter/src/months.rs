use crate::along::{Metrics, is_alike, is_along};
use crate::colors::{taken_names, unused_name};
use crate::conversions::MONTH_NAME;
use crate::model::{
    DataBinding, Entity, Expression, Field, PresentationIR, SemanticModel, VisualPresentation,
    casefold_str,
};
use crate::pbir::{is_unreadable, role_family};
use crate::sorting::owned_field;
use serde_json::json;
use std::collections::HashSet;

fn is_month(field: &Field) -> bool {
    field.expression.as_ref().is_some_and(|formula| {
        formula.kind == "func"
            && formula.name == "month"
            && matches!(formula.children.as_slice(), [date] if date.kind == "field_ref"
                && field.name == format!("{} (month)", date.name))
    })
}

fn is_named(field: &Field) -> bool {
    field.expression.as_ref().is_some_and(|formula| {
        formula.name == "date_trunc"
            && matches!(formula.children.as_slice(), [_, unit] if unit.value == MONTH_NAME)
    })
}

pub(crate) fn numbered_month<'a>(entity: &'a Entity, field: &Field) -> Option<&'a Field> {
    let date = named_date(field)?;
    entity.fields.iter().find(|known| {
        is_month(known)
            && known
                .expression
                .as_ref()
                .is_some_and(|formula| is_alike(&formula.children[0], date))
    })
}

fn named_date(field: &Field) -> Option<&Expression> {
    is_named(field)
        .then(|| field.expression.as_ref()?.children.first())
        .flatten()
}

fn shown_field<'a>(
    model: &'a SemanticModel,
    binding: &DataBinding,
) -> Option<(&'a Entity, &'a Field)> {
    let is_plain = role_family(&binding.role) != "tooltip"
        && binding.aggregation.as_deref().is_none_or(str::is_empty);
    owned_field(model, &binding.field_name).filter(|_| is_plain)
}

pub(crate) fn shows_numbers(visual: &VisualPresentation, model: &SemanticModel) -> bool {
    visual
        .bindings
        .iter()
        .filter_map(|binding| shown_field(model, binding))
        .any(|(_, field)| is_month(field))
}

pub(crate) fn names_axis(visual: &VisualPresentation, model: &SemanticModel) -> bool {
    visual
        .bindings
        .iter()
        .filter(|binding| matches!(role_family(&binding.role), "x_axis" | "y_axis"))
        .filter_map(|binding| shown_field(model, binding))
        .any(|(_, field)| is_named(field))
}

fn reads_field<'a>(
    expression: &'a Expression,
    name: &str,
    metrics: &Metrics<'a>,
    visited: &mut HashSet<&'a str>,
) -> bool {
    let read = if is_along(expression) {
        &expression.children[..expression.children.len().min(1)]
    } else {
        &expression.children
    };
    (expression.kind == "field_ref" && expression.name == name)
        || (expression.kind == "measure_ref"
            && visited.insert(&expression.name)
            && metrics
                .get(expression.name.as_str())
                .is_some_and(|metric| reads_field(&metric.expression, name, metrics, visited)))
        || read
            .iter()
            .any(|child| reads_field(child, name, metrics, visited))
}

fn can_name(visual: &VisualPresentation, model: &SemanticModel, metrics: &Metrics<'_>) -> bool {
    let properties = &visual.properties;
    !is_unreadable(visual)
        && !matches!(visual.intent.as_str(), "slicer" | "slicer_filter")
        && !properties["series_colors"].is_object()
        && !properties["category_colors"].is_object()
        && visual
            .bindings
            .iter()
            .filter_map(|binding| shown_field(model, binding))
            .filter(|(_, field)| is_month(field))
            .all(|(entity, field)| {
                let date = field
                    .expression
                    .as_ref()
                    .map(|formula| &formula.children[0]);
                let is_date = date.is_some_and(|date| {
                    entity.fields.iter().any(|known| {
                        known.name == date.name
                            && matches!(known.data_type.as_str(), "date" | "datetime" | "timestamp")
                    })
                });
                is_date
                    && field.sort_by_column.is_empty()
                    && visual.bindings.iter().all(|binding| {
                        metrics
                            .get(binding.field_name.as_str())
                            .is_none_or(|metric| {
                                !reads_field(
                                    &metric.expression,
                                    &field.name,
                                    metrics,
                                    &mut HashSet::new(),
                                )
                            })
                    })
            })
}

fn named_month(
    model: &mut SemanticModel,
    table: &str,
    field: &Field,
    taken: &mut HashSet<String>,
) -> Option<String> {
    let entity = model.entities.iter_mut().find(|e| e.name == table)?;
    let date = field.expression.as_ref()?.children.first()?;
    let known = entity
        .fields
        .iter()
        .find(|known| named_date(known).is_some_and(|other| is_alike(other, date)));
    if let Some(known) = known {
        return Some(known.name.clone());
    }
    let mut name = format!("{} (month name)", date.name);
    if !taken.insert(casefold_str(&name)) {
        name = unused_name(&name, taken);
    }
    let column = serde_json::from_value(json!({
        "name": name,
        "data_type": "date",
        "expression": {"kind": "func", "name": "date_trunc", "children": [
            date,
            {"kind": "literal", "data_type": "string", "value": MONTH_NAME},
        ]},
    }));
    entity.fields.push(column.ok()?);
    Some(name)
}

pub(crate) fn name_months(model: &mut SemanticModel, view: &mut PresentationIR) {
    let mut taken = taken_names(model);
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        if !shows_numbers(visual, model) {
            continue;
        }
        let metrics: Metrics<'_> = model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
        if !can_name(visual, model, &metrics) {
            continue;
        }
        for binding in &mut visual.bindings {
            let is_plain = binding.aggregation.as_deref().is_none_or(str::is_empty);
            let Some((table, field)) = owned_field(model, &binding.field_name)
                .filter(|(_, field)| is_plain && is_month(field))
                .map(|(entity, field)| (entity.name.clone(), field.clone()))
            else {
                continue;
            };
            let Some(name) = named_month(model, &table, &field, &mut taken) else {
                continue;
            };
            binding
                .display_name
                .get_or_insert_with(|| field.name.clone());
            binding.field_name = format!("{table}.{name}");
            binding.format_string = None;
        }
    }
}
