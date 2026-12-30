use super::{Compiler, Roles, instance, role_family};
use crate::py::{EMPTY_LIST, Py, as_list, float, lower, strip};
use crate::styles::{Look, items_at};
use crate::text::{self, lists_measures};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const LOST_BAND: &str = "reference bands and distributions are not shown";
const LOST_SHADE: &str = "the shading between two reference lines is not shown";
const LOST_LINE: &str = "reference lines that cannot be calculated exactly are not shown";
const MAX_LINES: usize = 16;
const KINDS: [&str; 11] = [
    "area",
    "bar",
    "circle_view",
    "column",
    "combo",
    "line",
    "lollipop",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
];

pub(super) struct Drawn<'a> {
    pub(super) attrs: &'a Py,
    pub(super) kind: &'a str,
    pub(super) roles: &'a Roles,
    pub(super) pills: &'a [(String, String)],
    pub(super) datasource: Option<&'a str>,
    pub(super) is_forecast: bool,
}

struct Place<'a> {
    axis: &'static str,
    reference: &'a str,
    shelf: &'static str,
}

fn text_of<'a>(line: &'a Py, key: &str) -> &'a str {
    match line.attr(key) {
        Py::Str(text) => text,
        _ => "",
    }
}

impl<'a> Drawn<'a> {
    fn reference(&self, pill: &str) -> Option<&'a str> {
        let (_, reference) = self
            .pills
            .iter()
            .find(|(known, _)| instance(known) == instance(pill))?;
        self.roles
            .iter()
            .any(|(_, shown)| shown == reference)
            .then_some(reference)
    }

    fn shelf(&self, name: &str) -> Vec<String> {
        as_list(self.attrs.attr(name).or(&EMPTY_LIST)).unwrap_or_default()
    }

    fn place(&self, pill: &str) -> Option<Place<'a>> {
        let reference = self.reference(pill)?;
        let is_shelved = |shelf: &str| {
            self.shelf(shelf)
                .iter()
                .any(|shown| instance(shown) == instance(pill))
        };
        let shelf = ["rows", "columns"]
            .into_iter()
            .find(|name| is_shelved(name))?;
        let families: Vec<&str> = self
            .roles
            .iter()
            .filter(|(_, shown)| shown == reference)
            .map(|(role, _)| role_family(role))
            .collect();
        let has = |family: &str| families.contains(&family);
        let axis = match self.kind {
            "scatter" if has("x_axis") && has("y_axis") => return None,
            "scatter" if has("x_axis") => "x",
            "scatter" | "combo" if has("y_axis") => "value",
            "combo" if has("comparison_metric") => "second",
            "circle_view" if has("value") => "value",
            "scatter" | "combo" | "circle_view" => return None,
            _ if has("x_axis") || has("y_axis") => "value",
            _ => return None,
        };
        reference.starts_with("measure:").then_some(Place {
            axis,
            reference,
            shelf,
        })
    }
}

impl Compiler<'_> {
    fn dimension(&self, pill: &str, datasource: Option<&str>) -> Option<bool> {
        let shelved = self.shelved(pill, datasource, &[]);
        (!shelved.is_measure && shelved.name != "Measure Names").then_some(shelved.is_continuous)
    }

    fn has_every_mark(&self, sheet: &Drawn) -> bool {
        let pills_in = |encodings: &Py| -> Vec<String> {
            let Py::Map(channels) = encodings else {
                return Vec::new();
            };
            channels
                .iter()
                .flat_map(|(_, pills)| as_list(pills).unwrap_or_default())
                .collect()
        };
        let is_dimension = |pill: &String| self.dimension(pill, sheet.datasource).is_some();
        let shared: BTreeSet<String> = ["rows", "columns"]
            .into_iter()
            .flat_map(|shelf| sheet.shelf(shelf))
            .collect();
        let layers = items_at(sheet.attrs.attr("panes"), "layers");
        let grains: BTreeSet<BTreeSet<String>> = layers
            .iter()
            .map(|layer| {
                pills_in(layer.attr("encodings"))
                    .into_iter()
                    .filter(|pill| is_dimension(pill) && !shared.contains(pill))
                    .collect()
            })
            .collect();
        let mut pills = sheet.shelf("unread_pills");
        pills.extend(shared.iter().cloned());
        pills.extend(pills_in(sheet.attrs.attr("encodings")));
        grains.len() < 2
            && pills
                .iter()
                .filter(|pill| is_dimension(pill))
                .all(|pill| sheet.reference(pill).is_some())
    }

    fn line_scope(&self, sheet: &Drawn, line: &Py, place: &Place) -> Option<&'static str> {
        if text_of(line, "scope") == "table" {
            return Some("table");
        }
        let dimensions = |shelf: &str| -> Vec<(String, bool)> {
            sheet
                .shelf(shelf)
                .into_iter()
                .filter_map(|pill| {
                    let is_continuous = self.dimension(&pill, sheet.datasource)?;
                    Some((pill, is_continuous))
                })
                .collect()
        };
        let other = if place.shelf == "rows" {
            "columns"
        } else {
            "rows"
        };
        let has_open_axis = sheet
            .shelf(other)
            .iter()
            .any(|pill| self.shelved(pill, sheet.datasource, &[]).is_continuous);
        let mut panes: Vec<String> = dimensions(place.shelf)
            .into_iter()
            .map(|(pill, _)| pill)
            .collect();
        let mut across: Vec<String> = dimensions(other)
            .into_iter()
            .filter(|(_, is_continuous)| !is_continuous)
            .map(|(pill, _)| pill)
            .collect();
        let cell = if has_open_axis { None } else { across.pop() };
        panes.extend(across);
        if text_of(line, "scope") == "cell" && cell.is_some() {
            return (sheet.kind == "circle_view" && panes.is_empty()).then_some("cell");
        }
        if panes.is_empty() {
            return Some("table");
        }
        let is_panel = |pill: &String| {
            let reference = sheet.reference(pill);
            !matches!(sheet.kind, "circle_view" | "lollipop")
                && sheet.roles.iter().any(|(role, shown)| {
                    role_family(role) == "row" && Some(shown.as_str()) == reference
                })
        };
        panes.iter().all(is_panel).then_some("pane")
    }

    fn total(&self, pill: &str) -> Option<&'static str> {
        let prefixes = text::pill_prefixes(pill);
        let name = text::logical(pill);
        let formula = self
            .request
            .calculations
            .iter()
            .find(|calculation| text::logical(&calculation.name) == name)
            .map_or("", |calculation| text_of(&calculation.attrs, "formula"));
        let formula = lower(strip(formula));
        let is_whole = formula
            .strip_prefix('{')
            .and_then(|body| body.strip_suffix('}'))
            .is_some_and(|body| {
                let body = strip(body);
                !body.contains('{')
                    && ["fixed", "include", "exclude"]
                        .iter()
                        .all(|word| !body.starts_with(word))
            });
        match prefixes.as_slice() {
            [_] if is_whole => Some("average"),
            [prefix] if matches!(prefix.as_str(), "sum" | "cnt") && !formula.contains('{') => {
                Some("sum")
            }
            _ => None,
        }
    }

    fn line_value(&self, sheet: &Drawn, line: &Py, place: &Place) -> Option<Value> {
        let formula = text_of(line, "formula");
        let parameter = text_of(line, "parameter");
        let constant = match line.attr("constant") {
            number @ (Py::Int(_) | Py::Float(..)) if formula == "constant" => float(number).ok(),
            _ if !parameter.is_empty() && !matches!(formula, "sum" | "total") => self
                .lookups
                .parameter_values
                .get(&text::logical(parameter))
                .and_then(|value| value.parse::<f64>().ok()),
            _ => None,
        };
        if let Some(value) = constant.filter(|value| value.is_finite()) {
            return Some(json!({"compute": "constant", "value": value, "scope": "table"}));
        }
        let pill = text_of(line, "value");
        let compute = match formula {
            "average" | "max" | "median" | "min" | "sum" => formula,
            "total" => self.total(pill)?,
            _ => return None,
        };
        let is_known = !pill.is_empty()
            && !lists_measures(&text::logical(pill))
            && !sheet.is_forecast
            && self.has_every_mark(sheet);
        let measure = sheet
            .reference(pill)
            .filter(|reference| is_known && reference.starts_with("measure:"))?;
        let scope = self.line_scope(sheet, line, place)?;
        Some(json!({"compute": compute, "measure": measure, "scope": scope}))
    }

    fn reference_line(&self, sheet: &Drawn, line: &Py) -> Option<Value> {
        let place = sheet.place(text_of(line, "axis"))?;
        let mut drawn = self.line_value(sheet, line, &place)?;
        drawn["axis"] = json!(place.axis);
        drawn["axis_measure"] = json!(place.reference);
        let label = text_of(line, "label");
        drawn["show_label"] = json!(!label.is_empty());
        if !label.is_empty() {
            let name = drawn["measure"]
                .as_str()
                .unwrap_or(place.reference)
                .split_once(':')
                .map_or("", |(_, name)| name);
            let caption = sheet
                .datasource
                .and_then(|source| self.lookups.caption(source, name))
                .unwrap_or_else(|| name.to_owned());
            drawn["label"] = json!(self.expand_text(label).replace("<Field Name>", &caption));
        }
        for key in ["color", "style"] {
            let text = text_of(line, key);
            if !text.is_empty() {
                drawn[key] = json!(text);
            }
        }
        if line.attr("hidden").truthy() {
            drawn["style"] = json!("none");
        }
        Some(drawn)
    }

    pub(super) fn draw_reference_lines(&self, look: &mut Look, own: &Py, sheet: &Drawn) {
        let mut drawn = Vec::new();
        let mut lost = BTreeSet::new();
        for line in items_at(own, "reference_lines") {
            let (axis, value) = (text_of(line, "axis"), text_of(line, "value"));
            let is_target =
                sheet.kind == "bullet" && text_of(line, "scope") == "cell" && axis != value;
            let is_unseen = line.attr("hidden").truthy() && text_of(line, "label").is_empty();
            if line.attr("boxplot").truthy() {
                if sheet.kind != "box_plot" {
                    lost.insert(LOST_BAND);
                }
                continue;
            }
            if line.attr("band").truthy() {
                lost.insert(LOST_BAND);
                continue;
            }
            if is_target || is_unseen {
                continue;
            }
            let found = Some(sheet)
                .filter(|sheet| KINDS.contains(&sheet.kind) && drawn.len() < MAX_LINES)
                .and_then(|sheet| self.reference_line(sheet, line));
            let Some(found) = found else {
                lost.insert(LOST_LINE);
                continue;
            };
            if line.attr("paired").truthy() {
                lost.insert(LOST_SHADE);
            }
            drawn.push(found);
        }
        if !drawn.is_empty() {
            look.properties
                .insert("reference_lines".into(), drawn.into());
        }
        look.lost.extend(lost);
    }
}
