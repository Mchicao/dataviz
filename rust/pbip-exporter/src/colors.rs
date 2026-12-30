use crate::adapter::{contains_window, measures_read, resolve_bindings};
use crate::dax::{bracket_column, formula_to_dax, quote_table};
use crate::model::{
    Dataset, Expression, Metric, PresentationIR, SemanticModel, VisualPresentation, casefold_str,
};
use crate::pbir::{Shaded, has_middle_color, has_scale, is_unreadable, role_family, shaded};
use dataviz_powerbi_compiler::pbir_format::parse_hex_color;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const COLOR_MEASURE: &str = "color_measure";
pub(crate) const SHADE_MEASURE: &str = "shade_measure";
pub(crate) const LOST_SCALE: &str = "lost_scale";
const CENTERED: &[&str] = &[
    "VAR __share = IF(__min < 0 && __max > 0, 0.5 + DIVIDE(__own, 2 * MAX(-__min, __max)), DIVIDE(__own - __min, __max - __min))",
    "RETURN IF(ISBLANK(__own) || __max <= __min, BLANK(), __share)",
];
const DIVERGING: &[&str] = &[
    "VAR __share = IF(__min < 0, DIVIDE(ABS(__own), MAX(-__min, ABS(__max))), DIVIDE(__own - __min, __max - __min))",
    "VAR __red = ROUND(SWITCH(TRUE(), __min >= 0, 185 - 147 * __share, __own < 0, 217 - 33 * __share, 217 - 179 * __share), 0)",
    "VAR __green = ROUND(SWITCH(TRUE(), __min >= 0, 221 - 133 * __share, __own < 0, 217 - 127 * __share, 217 - 129 * __share), 0)",
    "VAR __blue = ROUND(SWITCH(TRUE(), __min >= 0, 241 - 98 * __share, __own < 0, 217 - 204 * __share, 217 - 74 * __share), 0)",
    "RETURN IF(ISBLANK(__own) || __max <= __min, BLANK(), \"rgb(\" & __red & \", \" & __green & \", \" & __blue & \")\")",
];

type Surrogates = HashMap<(String, String), String>;
type Datasets = HashMap<String, Dataset>;

struct Extra {
    metric: usize,
    dax: String,
    property: &'static str,
    suffix: &'static str,
    data_type: &'static str,
}

pub(crate) fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

fn color_cases(metric: &Metric, visual: &VisualPresentation) -> Option<String> {
    let members = ["series_colors", "category_colors"]
        .into_iter()
        .find_map(|key| visual.properties[key].as_object())?;
    let is_flag = match metric.data_type.as_str() {
        "string" => false,
        "boolean" => true,
        _ => return None,
    };
    let cases: Vec<String> = members
        .iter()
        .filter_map(|(member, color)| {
            let (color, _) = parse_hex_color(color.as_str()?)?;
            let member = match (is_flag, member.to_ascii_lowercase().as_str()) {
                (false, _) => quoted(member),
                (true, "true") => "TRUE()".to_owned(),
                (true, "false") => "FALSE()".to_owned(),
                _ => return None,
            };
            Some(format!("__shown == {member}, {}", quoted(&color)))
        })
        .collect();
    (!cases.is_empty()).then(|| {
        format!(
            "VAR __shown = {}\nRETURN SWITCH(TRUE(), {})",
            bracket_column(&metric.name),
            cases.join(", ")
        )
    })
}

fn is_blank(metric: &Metric) -> bool {
    match &metric.written {
        Some(written) => written.is_err(),
        None => formula_to_dax(&metric.expression, &metric.entity, "")
            .map_or(true, |(dax, _)| dax == "BLANK()"),
    }
}

pub(crate) fn unused_name(name: &str, taken: &mut HashSet<String>) -> String {
    let mut number = 2;
    loop {
        let candidate = format!("{name} {number}");
        if taken.insert(casefold_str(&candidate)) {
            return candidate;
        }
        number += 1;
    }
}

pub(crate) fn taken_names(model: &SemanticModel) -> HashSet<String> {
    let fields = model
        .entities
        .iter()
        .flat_map(|entity| entity.fields.iter().map(|field| &field.name));
    model
        .metrics
        .iter()
        .map(|metric| &metric.name)
        .chain(fields)
        .map(|name| casefold_str(name))
        .collect()
}

fn readable(model: &SemanticModel, name: &str) -> Option<usize> {
    let index = model
        .metrics
        .iter()
        .position(|metric| metric.name == name)?;
    let metric = &model.metrics[index];
    let is_shadowed = model
        .entities
        .iter()
        .flat_map(|entity| &entity.fields)
        .any(|field| field.name == metric.name);
    (!is_shadowed && !is_blank(metric)).then_some(index)
}

fn colored(model: &SemanticModel, visual: &VisualPresentation) -> Option<Extra> {
    let binding = visual
        .bindings
        .iter()
        .find(|binding| binding.role == "color")?;
    let metric = readable(model, &binding.field_name)?;
    Some(Extra {
        metric,
        dax: color_cases(&model.metrics[metric], visual)?,
        property: COLOR_MEASURE,
        suffix: "color",
        data_type: "string",
    })
}

fn reads_neighbours(model: &SemanticModel, name: &str) -> bool {
    let mut pending = vec![name];
    let mut seen = HashSet::new();
    while let Some(name) = pending.pop() {
        if !seen.insert(name) {
            continue;
        }
        for metric in model.metrics.iter().filter(|metric| metric.name == name) {
            if metric.written.is_some() || contains_window(&metric.expression) {
                return true;
            }
            measures_read(&metric.expression, &mut pending);
        }
    }
    false
}

fn is_below_zero(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Number(number) => number.as_f64().is_none_or(|number| number < 0.0),
        Value::String(text) => text.trim_start().starts_with('-'),
        _ => true,
    }
}

struct Signs<'a> {
    model: &'a SemanticModel,
    datasets: &'a Datasets,
    seen: HashSet<&'a str>,
}

impl<'a> Signs<'a> {
    fn column_can_be_negative(&self, table: &str, name: &str) -> bool {
        let Some(dataset) = self
            .datasets
            .get(table)
            .filter(|data| !data.rows.is_empty())
        else {
            return true;
        };
        let Some(place) = dataset.columns.iter().position(|column| column == name) else {
            return true;
        };
        let mut is_negative = false;
        let read = dataset.each_row(Some(&[place]), |row| {
            is_negative = row.get(place).is_none_or(is_below_zero);
            !is_negative
        });
        read.is_err() || is_negative
    }

    fn can_be_negative(&mut self, expression: &'a Expression, table: &'a str) -> bool {
        let children = expression.children.as_slice();
        match (
            expression.kind.as_str(),
            expression.name.as_str(),
            expression.op.as_str(),
        ) {
            ("literal", _, _) => is_below_zero(&expression.value),
            ("field_ref", name, _) if expression.entity.is_empty() => {
                self.column_can_be_negative(table, name)
            }
            ("field_ref", name, _) => self.column_can_be_negative(&expression.entity, name),
            ("measure_ref", name, _) => {
                if !self.seen.insert(name) {
                    return false;
                }
                let model = self.model;
                model
                    .metrics
                    .iter()
                    .find(|metric| metric.name == name)
                    .is_none_or(|metric| self.can_be_negative(&metric.expression, &metric.entity))
            }
            ("agg", "count" | "count_distinct", _) => false,
            ("agg", "sum" | "avg" | "min" | "max" | "median", _)
            | ("binary", _, "add" | "mul" | "div") => {
                children.is_empty()
                    || children
                        .iter()
                        .any(|child| self.can_be_negative(child, table))
            }
            _ => true,
        }
    }
}

fn shows_negatives(model: &SemanticModel, shaded: &Shaded, datasets: &Datasets) -> bool {
    let mut signs = Signs {
        model,
        datasets,
        seen: HashSet::new(),
    };
    if !shaded.is_measure {
        return !shaded.aggregation.starts_with("count")
            && signs.column_can_be_negative(&shaded.table, &shaded.name);
    }
    model
        .metrics
        .iter()
        .find(|metric| metric.name == shaded.name)
        .is_none_or(|metric| signs.can_be_negative(&metric.expression, &metric.entity))
}

fn scaled(
    model: &SemanticModel,
    shaded: &Shaded,
    result: &[&str],
    property: &'static str,
    suffix: &'static str,
    data_type: &'static str,
) -> Option<Extra> {
    let table = &shaded.columns.first()?.0;
    if !shaded.is_measure
        || shaded.columns.iter().any(|(owner, _)| owner != table)
        || reads_neighbours(model, &shaded.name)
    {
        return None;
    }
    let metric = readable(model, &shaded.name)?;
    let table = quote_table(table);
    let mut keys: Vec<String> = Vec::new();
    for (_, column) in &shaded.columns {
        let key = format!("{table}{}", bracket_column(column));
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let own = bracket_column(&shaded.name);
    let mut lines = vec![
        format!("VAR __own = {own}"),
        format!(
            "VAR __rows = CALCULATETABLE(ADDCOLUMNS(SUMMARIZE({table}, {}), \"@v\", {own}), ALLSELECTED())",
            keys.join(", ")
        ),
        "VAR __min = MINX(__rows, [@v])".to_owned(),
        "VAR __max = MAXX(__rows, [@v])".to_owned(),
    ];
    lines.extend(result.iter().map(|line| (*line).to_owned()));
    Some(Extra {
        metric,
        dax: lines.join("\n"),
        property,
        suffix,
        data_type,
    })
}

enum Painted {
    Measure(Extra),
    Lost,
}

fn painted(
    model: &SemanticModel,
    visual: &VisualPresentation,
    surrogates: &Surrogates,
    datasets: &Datasets,
) -> Option<Painted> {
    if let Some(extra) = colored(model, visual) {
        return Some(Painted::Measure(extra));
    }
    let is_default = !has_scale(visual);
    let has_color = || {
        visual
            .bindings
            .iter()
            .any(|binding| role_family(&binding.role) == "color")
    };
    if is_unreadable(visual) || !(has_middle_color(visual) || is_default && has_color()) {
        return None;
    }
    let (bindings, _) = resolve_bindings(&visual.bindings, model, surrogates);
    let shaded = shaded(visual, &bindings)?;
    if !is_default {
        return scaled(model, &shaded, CENTERED, SHADE_MEASURE, "shade", "decimal")
            .map(Painted::Measure);
    }
    if !shows_negatives(model, &shaded, datasets) {
        return None;
    }
    let extra = scaled(model, &shaded, DIVERGING, COLOR_MEASURE, "color", "string");
    Some(extra.map_or(Painted::Lost, Painted::Measure))
}

pub(crate) fn has_measure_colors(
    model: &SemanticModel,
    view: &PresentationIR,
    surrogates: &Surrogates,
    datasets: &Datasets,
) -> bool {
    view.pages
        .iter()
        .flat_map(|page| &page.visuals)
        .any(|visual| painted(model, visual, surrogates, datasets).is_some())
}

fn set_property(visual: &mut VisualPresentation, property: &str, value: &str) {
    if !visual.properties.is_object() {
        visual.properties = json!({});
    }
    visual.properties[property] = json!(value);
}

pub(crate) fn write_measure_colors(
    model: &mut SemanticModel,
    view: &mut PresentationIR,
    surrogates: &Surrogates,
    datasets: &Datasets,
) {
    let mut taken = taken_names(model);
    let mut known: HashMap<String, String> = HashMap::new();
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let extra = match painted(model, visual, surrogates, datasets) {
            Some(Painted::Measure(extra)) => extra,
            Some(Painted::Lost) => {
                set_property(visual, LOST_SCALE, "default");
                continue;
            }
            None => continue,
        };
        let name = match known.get(&extra.dax) {
            Some(name) => name.clone(),
            None => {
                let mut metric = model.metrics[extra.metric].clone();
                let color = format!("{} {}", metric.name, extra.suffix);
                metric.name = if taken.insert(casefold_str(&color)) {
                    color
                } else {
                    unused_name(&color, &mut taken)
                };
                metric.data_type = extra.data_type.into();
                metric.format_string = String::new();
                metric.description = String::new();
                metric.hidden = true;
                metric.window_axis = String::new();
                metric.written = Some(Ok(extra.dax.clone()));
                let name = metric.name.clone();
                model.metrics.push(metric);
                known.insert(extra.dax, name.clone());
                name
            }
        };
        set_property(visual, extra.property, &name);
    }
}
