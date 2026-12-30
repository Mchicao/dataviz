use crate::adapter::qualified_field;
use crate::dax::{Fidelity, formula_to_dax, with_default_entity};
use crate::model::{
    ExportError, Expression, MAX_EXPR_VISITS, Metric, PresentationIR, SemanticModel, casefold_str,
};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

type Metrics<'a> = HashMap<&'a str, &'a Metric>;

fn nodes(expression: &Expression) -> usize {
    1 + expression.children.iter().map(nodes).sum::<usize>()
}

fn is_row_level(expression: &Expression) -> bool {
    !matches!(
        expression.kind.as_str(),
        "agg" | "lod" | "window" | "modify" | "measure_ref"
    ) && expression.children.iter().all(is_row_level)
}

fn row_value(metric: &Metric) -> Option<&Expression> {
    let expression = &metric.expression;
    let is_simple = expression.kind == "agg"
        && matches!(
            expression.name.as_str(),
            "sum" | "avg" | "min" | "max" | "median"
        );
    match expression.children.as_slice() {
        [value] if is_simple && is_row_level(value) => Some(value),
        _ => None,
    }
}

fn repeats_its_measure(expression: &Expression, metrics: &Metrics<'_>) -> bool {
    match expression.children.as_slice() {
        [operand] if operand.kind == "measure_ref" => metrics
            .get(operand.name.as_str())
            .is_some_and(|metric| metric.expression.name == expression.name),
        _ => false,
    }
}

fn read_rows(
    expression: &mut Expression,
    metrics: &Metrics<'_>,
    is_in_row: bool,
    budget: &mut usize,
) -> Result<bool, ExportError> {
    let is_in_row = match expression.kind.as_str() {
        "agg" if repeats_its_measure(expression, metrics) => return Ok(false),
        "agg" => true,
        "lod" | "window" | "modify" => false,
        _ => is_in_row,
    };
    if is_in_row
        && expression.kind == "measure_ref"
        && let Some(metric) = metrics.get(expression.name.as_str())
        && let Some(value) = row_value(metric)
    {
        *budget = budget
            .checked_sub(nodes(value))
            .ok_or_else(|| ExportError::bounds("expression size budget exceeded"))?;
        *expression = with_default_entity(value, &metric.entity);
        return Ok(true);
    }
    let mut is_changed = false;
    for child in &mut expression.children {
        is_changed |= read_rows(child, metrics, is_in_row, budget)?;
    }
    Ok(is_changed)
}

pub(crate) fn with_row_values(
    model: &SemanticModel,
) -> Result<Cow<'_, SemanticModel>, ExportError> {
    let metrics: Metrics<'_> = model
        .metrics
        .iter()
        .map(|metric| (metric.name.as_str(), metric))
        .collect();
    let mut exported = Cow::Borrowed(model);
    for (place, metric) in model.metrics.iter().enumerate() {
        let mut expression = metric.expression.clone();
        let mut budget = MAX_EXPR_VISITS;
        if read_rows(&mut expression, &metrics, false, &mut budget)? {
            exported.to_mut().metrics[place].expression = expression;
        }
    }
    for (owner, entity) in model.entities.iter().enumerate() {
        for (place, field) in entity.fields.iter().enumerate() {
            let Some(mut expression) = field.expression.clone() else {
                continue;
            };
            let mut budget = MAX_EXPR_VISITS;
            if read_rows(&mut expression, &metrics, true, &mut budget)? {
                exported.to_mut().entities[owner].fields[place].expression = Some(expression);
            }
        }
    }
    Ok(exported)
}

fn aggregated_with(metric: &Metric, function: &str) -> Option<Metric> {
    let current = &metric.expression;
    let operand = match row_value(metric) {
        Some(value) if value.kind != "field_ref" && current.name != function => value,
        None if current.kind == "lod" && current.name == "include" => current,
        _ => return None,
    };
    let mut expression = current.clone();
    expression.kind = "agg".to_owned();
    expression.name = function.to_owned();
    expression.children = vec![operand.clone()];
    let (_, notes) = formula_to_dax(&expression, &metric.entity, "").ok()?;
    (notes.fidelity != Fidelity::Blank).then(|| Metric {
        expression,
        ..metric.clone()
    })
}

fn distinct_values(
    model: &SemanticModel,
    source: &str,
    surrogates: &HashMap<(String, String), String>,
) -> Option<Metric> {
    let counted = |name: &str, table: &str, mut value: Expression| {
        if value.kind == "field_ref" {
            if value.entity.is_empty() {
                value.entity = table.to_owned();
            }
            let column = (value.entity.clone(), value.name.clone());
            if let Some(surrogate) = surrogates.get(&column) {
                value.name.clone_from(surrogate);
            }
        }
        serde_json::from_value::<Metric>(json!({
            "name": name, "entity": table, "data_type": "integer",
            "expression": {"kind": "agg", "name": "count_distinct", "children": [value]},
        }))
        .ok()
    };
    if let Some(metric) = model.metrics.iter().find(|metric| metric.name == source) {
        let expression = &metric.expression;
        return match expression.children.as_slice() {
            [value]
                if expression.kind == "agg"
                    && expression.name != "count_distinct"
                    && is_row_level(value) =>
            {
                counted(&metric.name, &metric.entity, value.clone())
            }
            _ => None,
        };
    }
    if model.parameters.iter().any(|known| known.name == source) {
        return None;
    }
    let (entity, field) = qualified_field(model, source).or_else(|| {
        model.entities.iter().find_map(|entity| {
            let field = entity.fields.iter().find(|field| field.name == source)?;
            Some((entity, field))
        })
    })?;
    let value = json!({"kind": "field_ref", "name": field.name, "data_type": field.data_type});
    counted(
        &field.name,
        &entity.name,
        serde_json::from_value(value).ok()?,
    )
}

pub(crate) fn bind_aggregates(
    model: &mut SemanticModel,
    view: &mut PresentationIR,
    surrogates: &HashMap<(String, String), String>,
) {
    let places: HashMap<String, usize> = model
        .metrics
        .iter()
        .enumerate()
        .map(|(place, metric)| (metric.name.clone(), place))
        .collect();
    let mut taken: HashSet<String> = model
        .entities
        .iter()
        .flat_map(|entity| &entity.fields)
        .map(|field| &field.name)
        .chain(model.metrics.iter().map(|metric| &metric.name))
        .map(|name| casefold_str(name))
        .collect();
    let mut written: HashMap<(usize, String), Option<String>> = HashMap::new();
    let mut counted: HashMap<(String, Option<String>), String> = HashMap::new();
    for binding in view
        .pages
        .iter_mut()
        .flat_map(|page| &mut page.visuals)
        .flat_map(|visual| &mut visual.bindings)
    {
        let Some(function) = binding.aggregation.clone() else {
            continue;
        };
        if function == "count_distinct" {
            let Some(mut metric) = distinct_values(model, &binding.field_name, surrogates) else {
                continue;
            };
            let shown = metric.name.clone();
            let read = serde_json::to_string(&metric.expression).ok();
            let name = counted.entry((shown.clone(), read)).or_insert_with(|| {
                metric.name = format!("{shown} ({function})");
                while !taken.insert(casefold_str(&metric.name)) {
                    metric.name.push('_');
                }
                let name = metric.name.clone();
                model.metrics.push(metric);
                name
            });
            if binding.display_name.as_deref().is_none_or(str::is_empty) {
                binding.display_name = Some(shown);
            }
            binding.field_name.clone_from(name);
            binding.aggregation = None;
            continue;
        }
        let Some(place) = places.get(&binding.field_name).copied() else {
            continue;
        };
        if !matches!(
            function.as_str(),
            "sum" | "avg" | "min" | "max" | "median" | "count"
        ) {
            continue;
        }
        let name = written.entry((place, function.clone())).or_insert_with(|| {
            let mut metric = aggregated_with(&model.metrics[place], &function)?;
            metric.name = format!("{} ({function})", metric.name);
            while !taken.insert(casefold_str(&metric.name)) {
                metric.name.push('_');
            }
            let name = metric.name.clone();
            model.metrics.push(metric);
            Some(name)
        });
        if let Some(name) = name {
            if binding.display_name.as_deref().is_none_or(str::is_empty) {
                binding.display_name = Some(binding.field_name.clone());
            }
            binding.field_name.clone_from(name);
            binding.aggregation = None;
        }
    }
}
