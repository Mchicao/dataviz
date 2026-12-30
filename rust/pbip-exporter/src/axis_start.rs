use crate::along::Metrics;
use crate::axis_numbers::{AxisNumber, axis_number};
use crate::model::{
    DataBinding, Dataset, Expression, PresentationIR, SemanticModel, VisualPresentation,
};
use crate::months::{names_axis, shows_numbers};
use crate::panels::{is_measure, source_role};
use crate::pbir::{custom_layers, is_unreadable, role_family};
use crate::sorting::owned_field;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const LOST_START: &str = "lost_axis_start";
pub(crate) const EXACT_LABELS: &str = "exact_labels";
pub(crate) const LOST_MONTHS: &str = "lost_month_names";
pub(crate) const LOST_FORMAT: &str = "lost_axis_format";
const AVERAGE_DECIMALS: usize = 3;
const MAX_DEPTH: usize = 32;

struct Signs<'a> {
    model: &'a SemanticModel,
    metrics: Metrics<'a>,
    datasets: &'a HashMap<String, Dataset>,
    columns: HashMap<(&'a str, &'a str), bool>,
}

fn is_positive(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Number(number) => number.as_f64().is_some_and(|number| number >= 0.0),
        Value::String(text) => text.parse::<f64>().is_ok_and(|number| number >= 0.0),
        _ => false,
    }
}

fn reads_positive(dataset: &Dataset, name: &str) -> bool {
    let Some(index) = dataset.columns.iter().position(|column| column == name) else {
        return false;
    };
    let mut has_values = false;
    let mut is_kept = true;
    let read = dataset.each_row(Some(&[index]), |row| {
        let value = row.get(index).unwrap_or(&Value::Null);
        has_values |= !value.is_null();
        is_kept = is_positive(value);
        is_kept
    });
    read.is_ok() && has_values && is_kept
}

impl Signs<'_> {
    fn field(&mut self, name: &str, entity: &str, depth: usize) -> bool {
        let model = self.model;
        let known = model
            .entities
            .iter()
            .find(|known| known.name == entity)
            .and_then(|known| Some((known, known.fields.iter().find(|f| f.name == name)?)));
        let Some((entity, field)) = known.or_else(|| owned_field(model, name)) else {
            return false;
        };
        if let Some(formula) = &field.expression {
            return self.never_negative(formula, &entity.name, depth + 1);
        }
        if !matches!(field.data_type.as_str(), "integer" | "decimal") {
            return false;
        }
        let datasets = self.datasets;
        *self
            .columns
            .entry((entity.name.as_str(), field.name.as_str()))
            .or_insert_with(|| {
                datasets
                    .get(&entity.name)
                    .is_some_and(|dataset| reads_positive(dataset, &field.name))
            })
    }

    fn never_negative(&mut self, expression: &Expression, entity: &str, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let name = expression.name.as_str();
        let owner = if expression.entity.is_empty() {
            entity
        } else {
            &expression.entity
        };
        let children = &expression.children;
        let read = match expression.kind.as_str() {
            "literal" => return is_positive(&expression.value),
            "field_ref" => return self.field(name, owner, depth),
            "measure_ref" => {
                let Some(metric) = self.metrics.get(name).copied() else {
                    return false;
                };
                return self.never_negative(&metric.expression, &metric.entity, depth + 1);
            }
            "agg" if name.starts_with("count") => return true,
            "agg" if matches!(name, "sum" | "avg" | "min" | "max" | "median") => children.get(..1),
            "lod" => children.get(..1),
            "window" => {
                let op = expression.op.split(':').next().unwrap_or("");
                match if op.is_empty() { name } else { op } {
                    "count" | "index" | "last" | "rank" | "size" => return true,
                    "along" | "avg" | "lookup" | "max" | "median" | "min" | "product" | "sum"
                    | "total" => children.get(..1),
                    _ => None,
                }
            }
            "binary" if matches!(expression.op.as_str(), "add" | "mul" | "div") => {
                Some(children.as_slice())
            }
            "conditional" => children.get(1..),
            "func" => match name {
                "abs" | "sqrt" => return true,
                "coalesce" => Some(children.as_slice()),
                "ceiling" | "floor" | "round" => children.get(..1),
                _ => None,
            },
            _ => None,
        };
        read.is_some_and(|read| {
            !read.is_empty()
                && read
                    .iter()
                    .all(|child| self.never_negative(child, owner, depth + 1))
        })
    }

    fn binding(&mut self, binding: &DataBinding) -> bool {
        let name = binding.field_name.as_str();
        match binding.aggregation.as_deref().filter(|s| !s.is_empty()) {
            Some(function) => function.starts_with("count") || self.field(name, "", 0),
            None => self
                .metrics
                .get(name)
                .copied()
                .is_some_and(|m| self.never_negative(&m.expression, &m.entity, 0)),
        }
    }
}

fn starts_anywhere(intent: &str, side: &str) -> bool {
    match intent {
        "area" | "custom_visual" | "line" | "scatter" | "stacked_area" => true,
        "combo" => side == "second",
        _ => false,
    }
}

fn sides(visual: &VisualPresentation, family: &str) -> &'static [&'static str] {
    let is_value = matches!(family, "value" | "x_axis" | "y_axis");
    let is_second = matches!(family, "comparison_metric" | "target_metric");
    if visual.intent == "scatter" && family == "x_axis" {
        &["category"]
    } else if visual.intent == "custom_visual" && (is_value || is_second) {
        if custom_layers(visual)
            .iter()
            .any(|layer| layer["axis"] == "right")
        {
            &["value", "second"]
        } else {
            &["value"]
        }
    } else if is_value {
        &["value"]
    } else if is_second {
        &["second"]
    } else {
        &[]
    }
}

fn is_charted(visual: &VisualPresentation) -> bool {
    match visual.intent.as_str() {
        "area" | "bar" | "column" | "combo" | "line" | "scatter" | "stacked_area"
        | "stacked_bar" | "stacked_column" => true,
        "custom_visual" => !custom_layers(visual).is_empty(),
        _ => false,
    }
}

fn format_of<'a>(binding: &'a DataBinding, metrics: &Metrics<'a>) -> &'a str {
    let own = binding.format_string.as_deref().filter(|s| !s.is_empty());
    own.unwrap_or_else(|| {
        metrics
            .get(binding.field_name.as_str())
            .map_or("", |metric| metric.format_string.as_str())
    })
}

fn is_shortened(format: &str) -> bool {
    let mut is_quoted = false;
    let mut letters = format.chars().peekable();
    while let Some(letter) = letters.next() {
        is_quoted ^= letter == '"';
        if letter == ',' && !is_quoted && !matches!(letters.peek(), Some('#' | '0' | ',')) {
            return true;
        }
    }
    false
}

fn scaled_run(run: &str, is_last: bool) -> String {
    let body = run.trim_end_matches(',');
    let commas = &run[body.len()..];
    match body.split_once('.') {
        _ if commas.is_empty() => run.to_owned(),
        Some((whole, fraction)) => format!("{whole}{commas}.{fraction}"),
        None if is_last => run.to_owned(),
        None => format!("{run}."),
    }
}

fn scaled_format(format: &str) -> String {
    let mut written = String::with_capacity(format.len() + 1);
    let mut rest = format;
    while let Some(letter) = rest.chars().next() {
        let end = match letter {
            '"' => rest[1..].find('"').map_or(rest.len(), |end| end + 2),
            '\\' => rest.chars().take(2).map(char::len_utf8).sum(),
            '#' | '0' => {
                let end = rest
                    .find(|other| !matches!(other, '#' | '0' | ',' | '.'))
                    .unwrap_or(rest.len());
                let is_last = matches!(rest[end..].chars().next(), None | Some(';'));
                written.push_str(&scaled_run(&rest[..end], is_last));
                rest = &rest[end..];
                continue;
            }
            _ => letter.len_utf8(),
        };
        written.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    written
}

pub(crate) fn write_scaled_formats(view: &mut PresentationIR, model: &mut SemanticModel) {
    let shown = view
        .pages
        .iter_mut()
        .flat_map(|page| &mut page.visuals)
        .flat_map(|visual| &mut visual.bindings)
        .filter_map(|binding| binding.format_string.as_mut());
    let formats = model.metrics.iter_mut().map(|m| &mut m.format_string);
    for format in shown.chain(formats) {
        if is_shortened(format) {
            *format = scaled_format(format);
        }
    }
}

fn lowest_line(visual: &VisualPresentation, side: &str) -> f64 {
    let lines = visual.properties["reference_lines"].as_array();
    lines
        .into_iter()
        .flatten()
        .filter(|line| {
            let axis = match line["axis"].as_str() {
                Some("x") => "category",
                Some("second") => "second",
                _ => "value",
            };
            axis == side && line["compute"] == "constant" && line["style"] != "none"
        })
        .filter_map(|line| line["value"].as_f64())
        .fold(0.0, f64::min)
}

fn has_formats(visual: &VisualPresentation, metrics: &Metrics) -> bool {
    visual
        .bindings
        .iter()
        .filter(|binding| role_family(&binding.role) != "tooltip")
        .all(|binding| {
            let metric = metrics.get(binding.field_name.as_str());
            let is_aggregated = binding.aggregation.as_ref().is_some_and(|s| !s.is_empty());
            let is_plain = metric.is_none() && !is_aggregated;
            is_plain || !format_of(binding, metrics).is_empty()
        })
}

fn has_labels(visual: &VisualPresentation) -> bool {
    visual.properties["display_style"]["show_data_labels"] == true
        || visual
            .bindings
            .iter()
            .any(|binding| role_family(&binding.role) == "label")
}

fn shared_number(numbers: &[AxisNumber]) -> AxisNumber {
    let [first, rest @ ..] = numbers else {
        return AxisNumber::default();
    };
    if rest.iter().all(|number| number == first) {
        return first.clone();
    }
    AxisNumber {
        units: numbers.iter().find_map(|number| number.units),
        ..AxisNumber::default()
    }
}

fn average_decimals(visual: &mut VisualPresentation) {
    let lines = visual.properties["reference_lines"].as_array_mut();
    for line in lines.into_iter().flatten() {
        if matches!(line["compute"].as_str(), Some("average" | "median")) {
            line["decimals"] = json!(AVERAGE_DECIMALS);
        }
    }
}

pub(crate) fn write_axis_starts(
    view: &mut PresentationIR,
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
) {
    let names: HashSet<&str> = model.metrics.iter().map(|m| m.name.as_str()).collect();
    let mut signs = Signs {
        model,
        metrics: model.metrics.iter().map(|m| (m.name.as_str(), m)).collect(),
        datasets,
        columns: HashMap::new(),
    };
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        if is_unreadable(visual) {
            continue;
        }
        if !visual.properties.is_object() {
            visual.properties = json!({});
        }
        if shows_numbers(visual, model) {
            visual.properties[LOST_MONTHS] = json!(true);
        }
        if !is_charted(visual) {
            continue;
        }
        if has_formats(visual, &signs.metrics) {
            visual.properties[EXACT_LABELS] = json!(true);
        }
        if visual.intent != "scatter" && names_axis(visual, model) {
            visual.properties["axes"]["category"]["discrete"] = json!(true);
        }
        let is_labelled = has_labels(visual);
        let mut found = Vec::new();
        let mut formats: Vec<(String, String)> = Vec::new();
        let mut is_lost = false;
        let mut is_format_lost = false;
        let mut is_average_plain = false;
        for side in ["category", "value", "second"] {
            let shown: Vec<&DataBinding> = visual
                .bindings
                .iter()
                .filter(|binding| {
                    is_measure(binding, &names)
                        && sides(visual, role_family(&binding.role)).contains(&side)
                })
                .collect();
            if shown.is_empty() {
                continue;
            }
            let ranges = &visual.properties["axis_ranges"];
            let declared = |key: &str| {
                shown
                    .iter()
                    .map(|binding| &ranges[source_role(visual, binding)][key])
                    .find(|value| !value.is_null())
            };
            let mut start = declared("start").and_then(Value::as_f64);
            let end = declared("end").and_then(Value::as_f64);
            if start.is_none()
                && starts_anywhere(&visual.intent, side)
                && declared("include_zero").and_then(Value::as_bool) != Some(false)
            {
                if shown.iter().all(|binding| signs.binding(binding)) {
                    start = Some(lowest_line(visual, side));
                } else {
                    is_lost = true;
                }
            }
            let numbers: Vec<AxisNumber> = shown
                .iter()
                .map(|binding| {
                    let declared = ranges[source_role(visual, binding)]["format"].as_str();
                    axis_number(format_of(binding, &signs.metrics), declared, is_labelled)
                })
                .collect();
            let number = shared_number(&numbers);
            is_format_lost |= shown.iter().zip(&numbers).any(|(binding, own)| {
                own.is_lost
                    || (*own != number
                        && ranges[source_role(visual, binding)]["format"].is_string())
            });
            if let Some(format) = &number.format {
                formats.extend(shown.iter().map(|b| (b.binding_id.clone(), format.clone())));
            }
            is_average_plain |= side == "value"
                && matches!(shown.as_slice(), [binding] if format_of(binding, &signs.metrics).is_empty());
            found.extend([
                (side, "start", start.map(Value::from)),
                (side, "end", end.map(Value::from)),
                (side, "units", number.units.map(Value::from)),
                (side, "decimals", number.decimals.map(Value::from)),
            ]);
        }
        for (side, key, limit) in found {
            let Some(limit) = limit else {
                continue;
            };
            let axis = if side == "second" {
                &mut visual.properties["display_style"]["second_axis"]
            } else {
                &mut visual.properties["axes"][side]
            };
            if axis[key].is_null() {
                axis[key] = limit;
            }
        }
        for binding in &mut visual.bindings {
            if let Some((_, format)) = formats.iter().find(|(id, _)| *id == binding.binding_id) {
                binding.format_string = Some(format.clone());
            }
        }
        if is_average_plain && formats.is_empty() {
            average_decimals(visual);
        }
        if is_lost {
            visual.properties[LOST_START] = json!(true);
        }
        if is_format_lost {
            visual.properties[LOST_FORMAT] = json!(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scaled_format;

    #[test]
    fn the_scale_of_a_format_sits_before_its_decimal_point() {
        for (source, expected) in [
            (
                "\"$\"#,##0,\"K\";(\"$\"#,##0,\"K\")",
                "\"$\"#,##0,.\"K\";(\"$\"#,##0,.\"K\")",
            ),
            ("#,##0.00,,\"M\"", "#,##0,,.00\"M\""),
            ("#,##0,.0", "#,##0,.0"),
            ("#,##0,", "#,##0,"),
            ("#,##0.0,", "#,##0,.0"),
            ("\"a, 0,b\"#,##0", "\"a, 0,b\"#,##0"),
        ] {
            assert_eq!(scaled_format(source), expected);
        }
    }
}
