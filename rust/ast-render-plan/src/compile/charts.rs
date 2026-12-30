use super::{
    Bindings, Compiler, Projections, Roles, VIRTUAL, add_role, instance, pill_operation,
    role_family,
};
use crate::Result;
use crate::py::{EMPTY, Py, as_list, fold, lower, strip, upper};
use crate::text::{self, lists_measures, logical};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const DATE_LABELS: [&str; 9] = [
    "date",
    "day",
    "month",
    "month start",
    "quarter",
    "quarter start",
    "week start",
    "year",
    "year start",
];
const MARKS: [&str; 12] = [
    "area",
    "automatic",
    "bar",
    "circle",
    "ganttbar",
    "heatmap",
    "line",
    "pie",
    "polygon",
    "shape",
    "square",
    "text",
];
const LAYER_ROLES: [&str; 4] = ["y_axis", "comparison_metric", "target_metric", "value"];
const LAYER_POINTS: usize = 5000;

#[derive(Clone)]
pub(super) struct Shelved {
    pill: String,
    pub(super) name: String,
    pub(super) is_measure: bool,
    pub(super) is_continuous: bool,
    is_date: bool,
    is_bin: bool,
}

impl Shelved {
    fn is_value(&self) -> bool {
        self.is_measure && self.is_continuous
    }

    fn is_number(&self) -> bool {
        self.is_continuous && !self.is_date
    }

    fn lists_measures(&self) -> bool {
        lists_measures(&self.name)
    }
}

struct Layer {
    mark: String,
    axis: Option<String>,
    channels: Vec<(String, Vec<Shelved>)>,
}

#[derive(Default)]
struct Marks {
    rows: Vec<Shelved>,
    columns: Vec<Shelved>,
    channels: Vec<(String, Vec<Shelved>)>,
    layers: Vec<Layer>,
    unread: Vec<Shelved>,
    shares: Vec<(String, String)>,
    target: Option<String>,
    extension: Option<String>,
    has_boxes: bool,
    is_apart: bool,
    is_dual: bool,
    is_synchronized: bool,
}

pub(super) struct Chart {
    pub(super) kind: Option<&'static str>,
    pub(super) attrs: Py,
    pub(super) map_style: Option<&'static str>,
    pub(super) spec: Option<Value>,
    target: Option<String>,
    second: Option<String>,
    drawn: Vec<(&'static str, String)>,
    panel: Option<String>,
    connector: Option<String>,
    has_split_lines: bool,
    additive: Vec<String>,
    has_second_axis: bool,
    is_horizontal: bool,
}

pub(super) struct Drawing {
    pub(super) has_second_axis: bool,
    pub(super) is_horizontal: bool,
    pub(super) connect_by: Option<String>,
    pub(super) kind: Option<&'static str>,
    pub(super) map_style: Option<&'static str>,
    pub(super) spec: Option<Value>,
}

pub(super) struct Sheet {
    pub(super) chart: Chart,
    pub(super) bindings: Bindings,
    pub(super) is_bar: bool,
}

fn is_continuous(pill: &str) -> bool {
    let clean = pill.rsplit("].[").next().unwrap_or(pill);
    clean
        .trim_matches(['[', ']'])
        .split(':')
        .skip(1)
        .any(|part| lower(part) == "qk")
}

fn pills_of<'a>(channels: &'a [(String, Vec<Shelved>)], names: &[&str]) -> Vec<&'a Shelved> {
    channels
        .iter()
        .filter(|(name, _)| names.contains(&name.as_str()))
        .flat_map(|(_, pills)| pills)
        .collect()
}

fn with_pills(attrs: &Py, key: &str, change: &impl Fn(&str) -> Option<String>) -> Py {
    let Py::Map(pairs) = attrs else {
        return attrs.clone();
    };
    Py::Map(
        pairs
            .iter()
            .map(|(name, value)| match (name, value) {
                (Py::Str(name), Py::List(pills)) if name == key => {
                    let pills = pills.iter().filter_map(|pill| match pill {
                        Py::Str(pill) => change(pill).map(Py::Str),
                        other => Some(other.clone()),
                    });
                    (Py::Str(name.clone()), Py::List(pills.collect()))
                }
                _ => (name.clone(), value.clone()),
            })
            .collect(),
    )
}

fn with_key(attrs: &Py, key: &str, value: Py) -> Py {
    let Py::Map(pairs) = attrs else {
        return attrs.clone();
    };
    let mut pairs: Vec<_> = pairs
        .iter()
        .filter(|(name, _)| !matches!(name, Py::Str(name) if name == key))
        .cloned()
        .collect();
    pairs.push((Py::Str(key.to_owned()), value));
    Py::Map(pairs)
}

fn measure_pill(text: &str, own_prefix: &str) -> Option<String> {
    let field = |text: &str| {
        let name = text.strip_prefix('[')?.strip_suffix(']')?;
        (!name.is_empty() && !name.contains(['[', ']'])).then(|| name.to_owned())
    };
    let text = strip(text);
    if let Some(name) = field(text) {
        return Some(format!("{own_prefix}:{name}:qk"));
    }
    let (function, inner) = text.strip_suffix(')')?.split_once('(')?;
    let prefix = lower(strip(function));
    pill_operation(&prefix)?;
    Some(format!("{prefix}:{}:qk", field(strip(inner))?))
}

fn total_of(function: &str, formula: &str) -> Option<String> {
    let (name, body) = strip(formula).strip_suffix(')')?.split_once('(')?;
    if upper(strip(name)) != function {
        return None;
    }
    measure_pill(body, "usr")
}

fn running_total(formula: &str) -> Option<String> {
    total_of("RUNNING_SUM", formula)
}

fn negated(formula: &str) -> Option<&str> {
    let formula = strip(formula);
    if let Some((value, factor)) = formula.rsplit_once('*')
        && strip(factor) == "-1"
    {
        return Some(value);
    }
    let value = strip(formula.strip_prefix('-')?);
    let factored = value
        .strip_prefix('1')
        .and_then(|rest| strip(rest).strip_prefix('*'));
    Some(factored.unwrap_or(value))
}

fn is_value(projections: &Projections, reference: &str) -> bool {
    match projections.get(reference) {
        Some((_, Some(operation))) => *operation != "year",
        _ => reference.starts_with("measure:"),
    }
}

fn renamed(roles: &Roles, change: impl Fn(&str, &str) -> Option<&'static str>) -> Roles {
    let mut result = Roles::new();
    for (role, reference) in roles {
        let family = role_family(role);
        let name = change(family, reference).unwrap_or(family);
        if !name.is_empty() {
            add_role(&mut result, name, reference.clone());
        }
    }
    result
}

fn swapped(roles: &Roles) -> Roles {
    renamed(roles, |family, _| match family {
        "x_axis" => Some("y_axis"),
        "y_axis" => Some("x_axis"),
        _ => None,
    })
}

fn flattened(
    roles: &Roles,
    projections: &Projections,
    value: &'static str,
    is_horizontal: bool,
) -> Roles {
    let (near, far) = if is_horizontal {
        ("y_axis", "x_axis")
    } else {
        ("x_axis", "y_axis")
    };
    let mut result = Roles::new();
    for shelf in [near, far] {
        for (role, reference) in roles {
            if role_family(role) == shelf && !is_value(projections, reference) {
                add_role(&mut result, "x_axis", reference.clone());
            }
        }
    }
    for (role, reference) in roles {
        let family = role_family(role);
        if !matches!(family, "x_axis" | "y_axis") {
            add_role(&mut result, family, reference.clone());
        } else if is_value(projections, reference) {
            add_role(&mut result, value, reference.clone());
        }
    }
    result
}

fn named_first(roles: &Roles, projections: &Projections) -> Roles {
    let mut result = Roles::new();
    let name = ["label", "detail", "color"].iter().find_map(|family| {
        roles.iter().find(|(role, reference)| {
            role_family(role) == *family && !is_value(projections, reference)
        })
    });
    if let Some((_, reference)) = name {
        add_role(&mut result, "label", reference.clone());
    }
    for (role, reference) in roles {
        let family = role_family(role);
        let is_text = family == "label" && is_value(projections, reference);
        add_role(
            &mut result,
            if is_text { "tooltip" } else { family },
            reference.clone(),
        );
    }
    result
}

impl Marks {
    fn is_placed(&self) -> bool {
        !self.rows.is_empty() || !self.columns.is_empty()
    }

    fn values(&self, is_vertical: bool) -> Vec<&Shelved> {
        let shelf = if is_vertical {
            &self.rows
        } else {
            &self.columns
        };
        shelf.iter().filter(|pill| pill.is_value()).collect()
    }

    fn is_horizontal(&self) -> bool {
        self.values(true).is_empty() && !self.values(false).is_empty()
    }

    fn headers(&self, is_vertical: bool) -> Vec<&Shelved> {
        let shelf = if is_vertical {
            &self.rows
        } else {
            &self.columns
        };
        shelf.iter().filter(|pill| !pill.is_continuous).collect()
    }

    fn encoded(&self, names: &[&str]) -> Vec<&Shelved> {
        pills_of(&self.channels, names)
    }

    fn has_value(&self, names: &[&str]) -> bool {
        self.encoded(names).iter().any(|pill| pill.is_value())
    }

    fn has_dimension(&self, names: &[&str]) -> bool {
        self.encoded(names).iter().any(|pill| !pill.is_measure)
    }

    fn is_shelved(&self, pill: &Shelved) -> bool {
        self.rows
            .iter()
            .chain(&self.columns)
            .any(|other| other.name == pill.name)
    }

    fn split_color(&self) -> Option<&Shelved> {
        self.encoded(&["color"])
            .into_iter()
            .find(|pill| !pill.is_measure && pill.name != "Measure Names" && !self.is_shelved(pill))
    }

    fn is_grid(&self) -> bool {
        self.rows.len() == 1
            && self.columns.len() == 1
            && [&self.rows[0], &self.columns[0]]
                .iter()
                .all(|pill| !pill.is_continuous && !pill.is_measure && pill.name != "Measure Names")
    }

    fn is_geographic(&self) -> bool {
        let names = |shelf: &[Shelved]| {
            let names: Vec<_> = shelf.iter().map(|pill| pill.name.as_str()).collect();
            fold(&names.join(" "))
        };
        let (rows, columns) = (names(&self.rows), names(&self.columns));
        (rows.contains("latitude") && columns.contains("longitude"))
            || (rows.contains("longitude") && columns.contains("latitude"))
    }

    fn is_map(&self, mark: &str) -> bool {
        let has_shape = mark == "multipolygon" || !self.encoded(&["geometry"]).is_empty();
        let has_one_value_axis = self.values(true).is_empty() != self.values(false).is_empty();
        self.is_geographic() || (has_shape && !has_one_value_axis)
    }

    fn automatic(&self) -> &'static str {
        let is_vertical = !self.values(true).is_empty();
        if is_vertical && !self.values(false).is_empty() {
            return "shape";
        }
        if is_vertical || self.is_horizontal() {
            let across = if is_vertical {
                &self.columns
            } else {
                &self.rows
            };
            let is_trend = across
                .last()
                .is_some_and(|pill| pill.is_date || (pill.is_continuous && !pill.is_bin));
            return if is_trend { "line" } else { "bar" };
        }
        let has_span = self
            .rows
            .iter()
            .chain(&self.columns)
            .any(|pill| pill.is_continuous);
        if has_span && self.has_value(&["size"]) {
            return "ganttbar";
        }
        if self.is_grid() && self.has_value(&["color"]) {
            return "square";
        }
        "automatic"
    }

    fn resolved<'a>(&self, mark: &'a str) -> &'a str {
        match mark {
            "automatic" => self.automatic(),
            "multipolygon" => "circle",
            _ => mark,
        }
    }
}

impl Chart {
    fn new(attrs: &Py) -> Chart {
        Chart {
            kind: None,
            attrs: attrs.clone(),
            map_style: None,
            spec: None,
            target: None,
            second: None,
            drawn: Vec::new(),
            panel: None,
            connector: None,
            has_split_lines: false,
            additive: Vec::new(),
            has_second_axis: false,
            is_horizontal: false,
        }
    }

    fn change_shelves(&mut self, change: impl Fn(&str) -> Option<String>) {
        for key in ["rows", "columns"] {
            self.attrs = with_pills(&self.attrs, key, &change);
        }
    }

    fn change_channels(&mut self, change: impl Fn(&str, &str) -> Option<String>) {
        let Py::Map(channels) = self.attrs.attr("encodings").clone() else {
            return;
        };
        let mut encodings = Py::Map(channels.clone());
        for (channel, _) in &channels {
            if let Py::Str(channel) = channel {
                let name = lower(channel);
                encodings = with_pills(&encodings, channel, &|pill| change(&name, pill));
            }
        }
        self.attrs = with_key(&self.attrs, "encodings", encodings);
    }

    pub(super) fn draw(mut self, bindings: &mut Bindings) -> Drawing {
        let kind = self.arranged(bindings);
        if matches!(kind, Some("line" | "area")) {
            bindings.roles = renamed(&bindings.roles, |family, reference| {
                (family == "label"
                    && reference.starts_with("field:")
                    && !bindings.roles.iter().any(|(role, other)| {
                        other == reference
                            && matches!(
                                role_family(role),
                                "x_axis" | "y_axis" | "color" | "series" | "detail"
                            )
                    }))
                .then_some("detail")
            });
        }
        let is_circles = kind == Some("circle_view");
        let connect_by = self
            .connector
            .as_ref()
            .filter(|_| is_circles)
            .and_then(|path| bindings.pills.iter().find(|(pill, _)| pill == path))
            .map(|(_, reference)| reference.clone())
            .filter(|reference| reference.starts_with("field:"));
        Drawing {
            has_second_axis: kind == Some("combo") && self.has_second_axis,
            is_horizontal: is_circles && self.is_horizontal,
            connect_by,
            kind,
            map_style: self.map_style,
            spec: self.spec,
        }
    }

    fn arranged(&mut self, bindings: &mut Bindings) -> Option<&'static str> {
        let kind = self.kind?;
        let projections = &bindings.projections;
        let is_measured = |reference: &str| is_value(projections, reference);
        let roles = &bindings.roles;
        let references = |pills: &[String]| -> Vec<String> {
            bindings
                .pills
                .iter()
                .filter(|(pill, _)| pills.contains(pill))
                .map(|(_, reference)| reference.clone())
                .collect()
        };
        let arranged = match kind {
            "line" | "area" | "stacked_area" | "percent_stacked_area" if self.is_horizontal => {
                swapped(roles)
            }
            "combo" if self.has_split_lines => {
                let is_added_up = |reference: &String| match projections.get(reference) {
                    Some((_, Some(operation))) => matches!(*operation, "sum" | "count"),
                    _ => self.additive.contains(reference),
                };
                let mut flat = flattened(roles, projections, "y_axis", false);
                let totals: Vec<String> = flat
                    .iter()
                    .filter(|(role, _)| role_family(role) == "y_axis")
                    .map(|(_, reference)| reference.clone())
                    .collect();
                let [total] = totals.as_slice() else {
                    return Some("line");
                };
                if !is_added_up(total) {
                    return Some("line");
                }
                add_role(&mut flat, "comparison_metric", total.clone());
                flat
            }
            "combo" => {
                let seconds = references(self.second.as_slice());
                let flat = flattened(roles, projections, "y_axis", self.is_horizontal);
                renamed(&flat, |family, reference| {
                    (family == "y_axis" && seconds.iter().any(|second| second == reference))
                        .then_some("comparison_metric")
                })
            }
            "pareto" | "waterfall" | "box_plot" | "histogram" | "lollipop" => {
                flattened(roles, projections, "y_axis", self.is_horizontal)
            }
            "circle_view" => flattened(roles, projections, "value", self.is_horizontal),
            "scatter" => {
                let panels = references(self.panel.as_slice());
                renamed(roles, |family, reference| {
                    (matches!(family, "x_axis" | "y_axis")
                        && panels.iter().any(|panel| panel == reference))
                    .then_some("row")
                })
            }
            "bullet" => {
                let targets = references(self.target.as_slice());
                let flat = flattened(roles, projections, "y_axis", self.is_horizontal);
                let mut marked = renamed(&flat, |family, reference| {
                    (family == "detail" && targets.iter().any(|target| target == reference))
                        .then_some("target_metric")
                });
                for target in targets {
                    add_role(&mut marked, "target_metric", target);
                }
                marked
            }
            "gantt" => {
                let upright = if self.is_horizontal {
                    roles.clone()
                } else {
                    swapped(roles)
                };
                renamed(&upright, |family, _| (family == "y_axis").then_some("row"))
            }
            "heatmap" => {
                let has_tint = roles.iter().any(|(role, reference)| {
                    role_family(role) == "color" && is_measured(reference)
                });
                let source = if has_tint { "color" } else { "size" };
                renamed(roles, |family, reference| match family {
                    "y_axis" => Some("row"),
                    "x_axis" => Some("column"),
                    _ if family == source && is_measured(reference) => Some("value"),
                    _ => None,
                })
            }
            "pie" | "donut" => {
                let has_angle = roles.iter().any(|(role, _)| role_family(role) == "value");
                renamed(roles, |family, reference| {
                    (has_angle && matches!(family, "x_axis" | "y_axis") && is_measured(reference))
                        .then_some("")
                })
            }
            "packed_bubbles" => {
                let named = named_first(roles, projections);
                let has_size = named.iter().any(|(role, _)| role_family(role) == "size");
                let tint = named
                    .iter()
                    .find(|(role, reference)| {
                        role_family(role) == "color" && is_measured(reference)
                    })
                    .map(|(_, reference)| reference.clone());
                let mut named = named;
                if let Some(reference) = tint.filter(|_| !has_size) {
                    add_role(&mut named, "size", reference);
                }
                named
            }
            "word_cloud" => {
                let has_text = roles.iter().any(|(role, reference)| {
                    role_family(role) == "label" && !is_measured(reference)
                });
                renamed(roles, |family, reference| match family {
                    "size" if is_measured(reference) => Some("value"),
                    "label" | "detail" if !is_measured(reference) => {
                        Some(if has_text == (family == "label") {
                            "x_axis"
                        } else {
                            "detail"
                        })
                    }
                    "label" => Some("tooltip"),
                    _ => None,
                })
            }
            "polygon" => renamed(roles, |family, _| match family {
                "series" => Some("path"),
                "detail" => Some("series"),
                _ => None,
            }),
            "sankey" | "sunburst" | "radar" => return self.flow(kind, bindings),
            "custom_visual" => return self.layered(bindings),
            _ => return Some(kind),
        };
        bindings.roles = arranged;
        Some(kind)
    }

    fn flow(&self, kind: &'static str, bindings: &mut Bindings) -> Option<&'static str> {
        let (values, names): (Vec<String>, Vec<String>) = bindings
            .roles
            .iter()
            .map(|(_, reference)| reference.clone())
            .filter(|reference| !reference.starts_with("parameter:"))
            .partition(|reference| is_value(&bindings.projections, reference));
        if values.is_empty() || names.len() < if kind == "sankey" { 2 } else { 1 } {
            return Some("table");
        }
        let mut roles = Roles::new();
        for (index, name) in names.into_iter().enumerate() {
            let role = match (kind, index) {
                ("sankey", 0) | ("sunburst", _) => "row",
                ("sankey", 1) => "column",
                ("radar", 0) => "x_axis",
                ("radar", 1) => "series",
                _ => "detail",
            };
            add_role(&mut roles, role, name);
        }
        for (index, value) in values.into_iter().enumerate() {
            let is_shown = index == 0 || kind == "radar";
            add_role(
                &mut roles,
                if is_shown { "value" } else { "tooltip" },
                value,
            );
        }
        bindings.roles = roles;
        Some(kind)
    }

    fn layered(&mut self, bindings: &mut Bindings) -> Option<&'static str> {
        let mut measures: Vec<String> = Vec::new();
        let mut marks: Vec<(&'static str, usize, usize)> = Vec::new();
        for (side, (mark, pill)) in self.drawn.iter().enumerate() {
            let found: Vec<&String> = if lists_measures(&logical(pill)) {
                bindings.listed.iter().collect()
            } else {
                bindings
                    .pills
                    .iter()
                    .filter(|(known, _)| known == pill)
                    .map(|(_, reference)| reference)
                    .take(1)
                    .collect()
            };
            for reference in found {
                let index = measures
                    .iter()
                    .position(|known| known == reference)
                    .unwrap_or(measures.len());
                if index == measures.len() {
                    measures.push(reference.clone());
                }
                marks.push((*mark, index, side));
            }
        }
        if measures.len() < 2 || measures.len() > LAYER_ROLES.len() || marks.len() > 6 {
            return Some("line");
        }
        let flat = flattened(&bindings.roles, &bindings.projections, "y_axis", false);
        let mut roles = renamed(&flat, |family, _| (family == "y_axis").then_some(""));
        for (reference, role) in measures.iter().zip(LAYER_ROLES) {
            add_role(&mut roles, role, reference.clone());
        }
        let is_split = roles.iter().any(|(role, reference)| {
            role == "color" && !is_value(&bindings.projections, reference)
        });
        let layers: Vec<Value> = marks
            .iter()
            .map(|(mark, index, side)| {
                let mut layer = json!({
                    "mark": mark,
                    "x_role": "x_axis",
                    "y_role": LAYER_ROLES[*index],
                    "axis": if *side == 0 { "left" } else { "right" },
                });
                if is_split {
                    layer["color_role"] = json!("color");
                }
                layer
            })
            .collect();
        self.spec = Some(json!({
            "schema_version": "2.0.0",
            "max_data_points": LAYER_POINTS / layers.len(),
            "layers": layers,
        }));
        bindings.roles = roles;
        Some("custom_visual")
    }
}

impl Compiler<'_> {
    pub(super) fn sheet(
        &self,
        attrs: &Py,
        mark: &str,
        filters: &[usize],
        datasource: Option<&str>,
        forecast: Option<&Py>,
    ) -> Result<Sheet> {
        let is_forecast = forecast.is_some_and(|attrs| attrs.attr("enabled").truthy());
        let mut chart = if is_forecast {
            Chart::new(attrs)
        } else {
            self.chart(attrs, mark, datasource)?
        };
        let mut bindings = self.bindings(&chart.attrs, filters, datasource, forecast)?;
        if is_forecast && self.is_undated(&bindings.roles, datasource) {
            chart = self.chart(attrs, mark, datasource)?;
            bindings = self.bindings(&chart.attrs, filters, datasource, forecast)?;
        }
        if chart.has_split_lines {
            chart.additive = bindings
                .roles
                .iter()
                .filter_map(|(_, reference)| {
                    let metric = self
                        .request
                        .metrics
                        .get(reference.strip_prefix("measure:")?)?;
                    matches!(metric.as_str(), "sum" | "count").then(|| reference.clone())
                })
                .collect();
        }
        let is_bar = self.draw_as_bar(&chart.attrs, mark, &mut bindings)?;
        if is_bar {
            chart.kind = None;
        }
        if let Some(target) = &chart.target
            && !bindings.pills.iter().any(|(pill, _)| pill == target)
        {
            let reference = self.pill_reference(target, datasource);
            self.bind_pill(
                &mut bindings,
                "detail",
                target,
                reference,
                datasource,
                false,
            )?;
        }
        Ok(Sheet {
            chart,
            bindings,
            is_bar,
        })
    }

    pub(super) fn shelved(&self, pill: &str, datasource: Option<&str>, bins: &[String]) -> Shelved {
        let name = logical(pill);
        let prefixes = text::pill_prefixes(pill);
        let is_list = lists_measures(&name);
        let is_measure = is_list
            || (!VIRTUAL.contains(&name.as_str())
                && (self
                    .pill_reference(pill, datasource)
                    .starts_with("measure:")
                    || prefixes.len() > 1
                    || prefixes.first().is_some_and(|prefix| {
                        prefix == "usr" || pill_operation(prefix).is_some()
                    })));
        let is_dated = |name: &str| {
            datasource
                .and_then(|source| self.source_field(source, name))
                .is_some_and(|field| Self::has_datatype(field, &["date", "datetime"]))
        };
        let is_date = !is_measure
            && (is_dated(&name)
                || name
                    .strip_suffix(')')
                    .and_then(|name| name.rsplit_once(" ("))
                    .is_some_and(|(base, label)| DATE_LABELS.contains(&label) && is_dated(base)));
        Shelved {
            is_continuous: is_list
                || is_continuous(pill)
                || (is_measure && !instance(pill).contains(':')),
            is_bin: bins.contains(&name),
            pill: pill.to_owned(),
            name,
            is_measure,
            is_date,
        }
    }

    fn marks(&self, attrs: &Py, datasource: Option<&str>) -> Result<Marks> {
        let panes = attrs.attr("panes");
        let bins = as_list(panes.attr("bins"))?;
        let shelf = |pills: &Py| -> Result<Vec<Shelved>> {
            Ok(as_list(pills)?
                .iter()
                .map(|pill| self.shelved(pill, datasource, &bins))
                .collect())
        };
        let channels = |encodings: &Py| -> Result<Vec<(String, Vec<Shelved>)>> {
            let Py::Map(pairs) = encodings else {
                return Ok(Vec::new());
            };
            pairs
                .iter()
                .map(|(channel, pills)| Ok((lower(&channel.text()?), shelf(pills)?)))
                .collect()
        };
        let mut marks = Marks {
            rows: shelf(attrs.attr("rows"))?,
            columns: shelf(attrs.attr("columns"))?,
            channels: channels(attrs.attr("encodings"))?,
            unread: shelf(attrs.attr("unread_pills"))?,
            is_dual: panes.attr("dual").truthy(),
            is_synchronized: panes.attr("synchronized").truthy(),
            ..Marks::default()
        };
        if let Py::List(layers) = panes.attr("layers") {
            for layer in layers {
                self.spend(1)?;
                marks.has_boxes |= layer.attr("boxplot").truthy();
                marks.is_apart |= layer.attr("apart").truthy();
                if let Py::Str(target) = layer.attr("target") {
                    marks.target.get_or_insert_with(|| target.clone());
                }
                if let Py::Str(extension) = layer.attr("extension") {
                    marks.extension.get_or_insert_with(|| lower(extension));
                }
                let mut channels = channels(layer.attr("encodings"))?;
                channels.retain(|(channel, _)| channel != "geometry");
                marks.layers.push(Layer {
                    mark: lower(&layer.attr("mark").or(&EMPTY).text()?),
                    axis: match layer.attr("axis") {
                        Py::Str(axis) => Some(axis.clone()),
                        _ => None,
                    },
                    channels,
                });
            }
        }
        if let Py::List(shares) = panes.attr("shares") {
            for share in shares {
                marks.shares.push((
                    share.attr("pill").or(&EMPTY).text()?,
                    logical(&share.attr("field").or(&EMPTY).text()?),
                ));
            }
        }
        Ok(marks)
    }

    fn chart(&self, attrs: &Py, mark: &str, datasource: Option<&str>) -> Result<Chart> {
        let mut chart = Chart::new(attrs);
        let raw = lower(mark);
        let raw = if raw.is_empty() {
            lower(&attrs.attr("mark_type").or(&EMPTY).text()?)
        } else {
            raw
        };
        let raw = if raw.is_empty() {
            "automatic"
        } else {
            raw.as_str()
        };
        if raw != "multipolygon" && !MARKS.contains(&raw) {
            return Ok(chart);
        }
        let marks = self.marks(attrs, datasource)?;
        if marks.is_map(raw) {
            chart.kind = Some("map");
            chart.map_style = (raw == "heatmap").then_some("density");
            return Ok(chart);
        }
        if let Some(extension) = &marks.extension {
            Self::extension_chart(&mut chart, extension, &marks);
            return Ok(chart);
        }
        if !marks.is_placed() {
            chart.kind = Self::unplaced_chart(raw, &marks);
            return Ok(chart);
        }
        if raw == "text" {
            return Ok(chart);
        }
        chart.is_horizontal = marks.is_horizontal();
        if marks.has_boxes && (chart.is_horizontal || !marks.values(true).is_empty()) {
            chart.kind = Some("box_plot");
            return Ok(chart);
        }
        if !self.layered_chart(&mut chart, &marks) {
            self.single_chart(&mut chart, &marks, raw);
        }
        Ok(chart)
    }

    fn extension_chart(chart: &mut Chart, extension: &str, marks: &Marks) {
        let pills: Vec<Py> = marks
            .rows
            .iter()
            .chain(&marks.columns)
            .chain(marks.channels.iter().flat_map(|(_, pills)| pills))
            .chain(&marks.unread)
            .map(|pill| Py::Str(pill.pill.clone()))
            .collect();
        if pills.is_empty() {
            return;
        }
        let kinds = [
            ("sankey", "sankey"),
            ("sunburst", "sunburst"),
            ("radar", "radar"),
        ];
        chart.kind = kinds
            .iter()
            .find(|(name, _)| extension.contains(name))
            .map(|(_, kind)| *kind)
            .or(Some("table"));
        for key in ["rows", "columns", "unread_pills"] {
            chart.attrs = with_key(&chart.attrs, key, Py::List(Vec::new()));
        }
        let detail = vec![(Py::Str("detail".to_owned()), Py::List(pills))];
        chart.attrs = with_key(&chart.attrs, "encodings", Py::Map(detail));
    }

    fn unplaced_chart(raw: &str, marks: &Marks) -> Option<&'static str> {
        let names = ["label", "text", "detail", "lod", "color"];
        match raw {
            "circle" | "shape"
                if marks.has_dimension(&names) && marks.has_value(&["size", "color"]) =>
            {
                Some("packed_bubbles")
            }
            "text" if marks.has_value(&["size"]) && marks.has_dimension(&names[..4]) => {
                Some("word_cloud")
            }
            "pie" => Some("pie"),
            _ => None,
        }
    }

    fn single_chart(&self, chart: &mut Chart, marks: &Marks, raw: &str) {
        let has_values = !marks.values(true).is_empty() || !marks.values(false).is_empty();
        let is_numeric = |shelf: &[Shelved]| shelf.iter().any(Shelved::is_number);
        let is_plane = is_numeric(&marks.rows) && is_numeric(&marks.columns);
        let is_heated = marks.is_grid() && marks.has_value(&["color", "size"]);
        if let ([panel], true) = (
            [marks.headers(true), marks.headers(false)]
                .concat()
                .as_slice(),
            is_plane,
        ) && panel.name != "Measure Names"
        {
            chart.panel = Some(panel.pill.clone());
        }
        chart.kind = Some(match marks.resolved(raw) {
            "pie" => "pie",
            "bar" if has_values => {
                self.bar_chart(chart, marks);
                return;
            }
            "bar" if !marks.has_value(&["size"]) => "table",
            "line" => "line",
            "area" => Self::stacked_kind(
                chart,
                marks,
                ["area", "stacked_area", "percent_stacked_area"],
            ),
            "ganttbar" | "bar" => {
                self.gantt_chart(chart, marks);
                return;
            }
            "circle" | "square" | "shape" if is_plane => "scatter",
            "heatmap" if is_plane => "density",
            "circle" | "square" | "shape" | "heatmap" if has_values => "circle_view",
            "circle" | "square" | "shape" | "heatmap" if is_heated => "heatmap",
            "polygon" if is_plane => "polygon",
            "automatic" => Self::sized_bars(chart, marks),
            _ => "table",
        });
    }

    fn sized_bars(chart: &mut Chart, marks: &Marks) -> &'static str {
        let sizes: Vec<&Shelved> = marks
            .encoded(&["size"])
            .into_iter()
            .filter(|pill| pill.is_value() && !pill.lists_measures())
            .collect();
        let is_flat = marks.columns.is_empty();
        let has_span = marks
            .rows
            .iter()
            .chain(&marks.columns)
            .any(|pill| pill.is_continuous);
        let [size] = sizes.as_slice() else {
            return "table";
        };
        if is_flat == marks.rows.is_empty() || has_span {
            return "table";
        }
        chart.change_channels(|channel, pill| (channel != "size").then(|| pill.to_owned()));
        chart.attrs = with_key(
            &chart.attrs,
            if is_flat { "columns" } else { "rows" },
            Py::List(vec![Py::Str(size.pill.clone())]),
        );
        chart.is_horizontal = is_flat;
        match (is_flat, marks.split_color().is_some()) {
            (true, true) => "stacked_bar",
            (true, false) => "bar",
            (false, true) => "stacked_column",
            (false, false) => "column",
        }
    }

    fn stacked_kind(
        chart: &mut Chart,
        marks: &Marks,
        [plain, stacked, percent]: [&'static str; 3],
    ) -> &'static str {
        let values: Vec<&Shelved> = [true, false]
            .into_iter()
            .flat_map(|is_vertical| marks.values(is_vertical))
            .collect();
        let ([value], Some(color)) = (values.as_slice(), marks.split_color()) else {
            return plain;
        };
        if marks.is_apart || value.lists_measures() {
            return plain;
        }
        let is_share = marks
            .shares
            .iter()
            .any(|(pill, field)| *pill == value.pill && *field == color.name);
        if !is_share {
            return stacked;
        }
        let Some(inner) = value.pill.strip_prefix("pcto:").map(str::to_owned) else {
            return stacked;
        };
        let share = value.pill.clone();
        chart.change_shelves(|pill| {
            Some(if pill == share {
                inner.clone()
            } else {
                pill.to_owned()
            })
        });
        chart.change_channels(|_, pill| (pill != share).then(|| pill.to_owned()));
        percent
    }

    fn bar_chart(&self, chart: &mut Chart, marks: &Marks) {
        let values = marks.values(!chart.is_horizontal);
        let across = if chart.is_horizontal {
            &marks.rows
        } else {
            &marks.columns
        };
        let is_single = values.len() == 1 && !values[0].lists_measures();
        if let Some(target) = &marks.target
            && is_single
            && self.shelved(target, None, &[]).is_continuous
        {
            chart.target = Some(target.clone());
            chart.kind = Some("bullet");
            return;
        }
        let shelved = marks.rows.len() + marks.columns.len();
        if is_single
            && shelved == 2
            && marks.split_color().is_none()
            && matches!(across.as_slice(), [bin] if bin.is_bin)
        {
            chart.kind = Some("histogram");
            return;
        }
        let kinds = if chart.is_horizontal {
            ["bar", "stacked_bar", "percent_stacked_bar"]
        } else {
            ["column", "stacked_column", "percent_stacked_column"]
        };
        chart.kind = Some(if marks.has_dimension(&["size"]) {
            kinds[0]
        } else {
            Self::stacked_kind(chart, marks, kinds)
        });
    }

    fn plain_total(&self, pill: &Shelved) -> Option<String> {
        if let Some(inner) = pill.pill.strip_prefix("cum:") {
            return Some(inner.to_owned());
        }
        if text::pill_prefixes(&pill.pill) != ["usr"] {
            return None;
        }
        running_total(&self.formula(&pill.name)?)
    }

    fn measures_the_steps(&self, size: &Shelved, plain: &str) -> bool {
        if instance_name(&size.pill) == instance_name(plain) {
            return true;
        }
        let prefixes = text::pill_prefixes(&size.pill);
        let [prefix] = prefixes.as_slice() else {
            return false;
        };
        self.formula(&size.name)
            .and_then(|formula| measure_pill(negated(&formula)?, prefix))
            .is_some_and(|step| instance_name(&step) == instance_name(plain))
    }

    fn gantt_chart(&self, chart: &mut Chart, marks: &Marks) {
        let values = marks.values(!chart.is_horizontal);
        if let [value] = values.as_slice()
            && let Some(plain) = self.plain_total(value)
            && marks
                .encoded(&["size"])
                .iter()
                .all(|size| self.measures_the_steps(size, &plain))
        {
            let running = value.pill.clone();
            chart.change_shelves(|pill| {
                Some(if pill == running {
                    plain.clone()
                } else {
                    pill.to_owned()
                })
            });
            chart.change_channels(|channel, pill| {
                (channel != "size" && pill != running).then(|| pill.to_owned())
            });
            chart.kind = Some("waterfall");
            return;
        }
        let has_length = marks.has_value(&["size"]);
        let is_flat = if values.is_empty() {
            marks.columns.iter().any(|pill| pill.is_continuous)
        } else {
            chart.is_horizontal
        };
        chart.kind = Some(if has_length {
            chart.is_horizontal = is_flat;
            "gantt"
        } else if values.is_empty() {
            "table"
        } else {
            "circle_view"
        });
        if has_length && !is_flat && !marks.rows.iter().any(|pill| pill.is_continuous) {
            chart.kind = Some(if marks.is_grid() { "heatmap" } else { "table" });
        }
    }

    fn accumulates(&self, line: &Shelved, bar: &Shelved) -> bool {
        if let Some(inner) = line.pill.strip_prefix("pcto:cum:") {
            return instance_name(inner) == instance_name(&bar.pill);
        }
        let Some(formula) = self.formula(&line.name) else {
            return false;
        };
        let Some((total, whole)) = formula.split_once('/') else {
            return false;
        };
        let bar = instance_name(&bar.pill);
        let is_bar = |pill: Option<String>| pill.is_some_and(|pill| instance_name(&pill) == bar);
        ["sum:", "cnt:", "usr:"]
            .iter()
            .any(|prefix| bar.starts_with(prefix))
            && is_bar(running_total(total))
            && is_bar(total_of("TOTAL", whole))
    }

    fn ranked_chart(&self, chart: &mut Chart, marks: &Marks, axes: &[Shelved]) -> bool {
        let ([names], [first, second]) = (marks.columns.as_slice(), axes) else {
            return false;
        };
        let is_count = ["pcto:cum:ctd:", "pcto:cum:cnt:"]
            .iter()
            .any(|prefix| names.pill.starts_with(prefix));
        if !is_count
            || marks
                .split_color()
                .is_some_and(|color| color.name != names.name)
        {
            return false;
        }
        let share = if self.accumulates(first, second) {
            first.pill.clone()
        } else if self.accumulates(second, first) {
            second.pill.clone()
        } else {
            return false;
        };
        chart.change_shelves(|pill| {
            if pill == share {
                None
            } else if pill == names.pill {
                Some(format!("none:{}:nk", names.name))
            } else {
                Some(pill.to_owned())
            }
        });
        chart.change_channels(|_, pill| {
            (pill != share && pill != names.pill).then(|| pill.to_owned())
        });
        chart.kind = Some("pareto");
        true
    }

    fn layered_chart(&self, chart: &mut Chart, marks: &Marks) -> bool {
        let layers: Vec<&Layer> = marks
            .layers
            .iter()
            .filter(|layer| layer.axis.is_some())
            .collect();
        if !marks.is_dual || layers.len() < 2 {
            return false;
        }
        let kinds: Vec<&str> = layers
            .iter()
            .map(|layer| marks.resolved(&layer.mark))
            .collect();
        let set: BTreeSet<&str> = kinds.iter().copied().collect();
        if set.contains("pie") && set.iter().all(|kind| matches!(*kind, "pie" | "circle")) {
            chart.kind = Some("donut");
            return true;
        }
        let axes: Vec<Shelved> = layers
            .iter()
            .filter_map(|layer| layer.axis.as_deref())
            .map(|axis| self.shelved(axis, None, &[]))
            .collect();
        if self.ranked_chart(chart, marks, &axes) {
            return true;
        }
        let is_crossed = !marks.values(true).is_empty() && !marks.values(false).is_empty();
        if set.len() < 2 || is_crossed {
            return false;
        }
        let extras: BTreeSet<Vec<String>> = layers
            .iter()
            .map(|layer| {
                let mut names: Vec<String> = layer
                    .channels
                    .iter()
                    .flat_map(|(_, pills)| pills)
                    .filter(|pill| {
                        !pill.is_measure && !marks.is_shelved(pill) && pill.name != "Measure Names"
                    })
                    .map(|pill| pill.name.clone())
                    .collect();
                names.sort_unstable();
                names.dedup();
                names
            })
            .collect();
        let is_uniform = extras.len() == 1;
        let is_bare = is_uniform && extras.iter().all(Vec::is_empty);
        let is_same = axes.iter().all(|axis| axis.pill == axes[0].pill);
        let is_point = |kind: &str| matches!(kind, "circle" | "shape" | "square");
        let has_points = kinds.iter().any(|kind| is_point(kind));
        if let ([first, second], false) = (axes.as_slice(), is_same)
            && !chart.is_horizontal
            && !first.lists_measures()
            && !second.lists_measures()
            && is_bare
            && set.contains("bar")
            && set.contains("line")
        {
            let (bar, line) = if kinds[0] == "bar" {
                (first, second)
            } else {
                (second, first)
            };
            let is_ranked =
                matches!(marks.columns.as_slice(), [name] if !name.is_continuous && !name.is_date);
            if is_ranked && self.accumulates(line, bar) {
                let share = line.pill.clone();
                chart.change_shelves(|pill| (pill != share).then(|| pill.to_owned()));
                chart.change_channels(|_, pill| (pill != share).then(|| pill.to_owned()));
                chart.kind = Some("pareto");
                return true;
            }
            chart.second = Some(line.pill.clone());
            chart.kind = Some("combo");
            return true;
        }
        let details = |layer: &Layer| -> Vec<(String, Shelved)> {
            layer
                .channels
                .iter()
                .flat_map(|(channel, pills)| pills.iter().map(move |pill| (channel, pill)))
                .filter(|(_, pill)| {
                    !pill.is_measure && !marks.is_shelved(pill) && pill.name != "Measure Names"
                })
                .map(|(channel, pill)| (channel.clone(), pill.clone()))
                .collect()
        };
        let line = kinds.iter().position(|kind| *kind == "line");
        let lines = line.map_or_else(Vec::new, |index| details(layers[index]));
        if let (Some(line), [(channel, _)]) = (line, lines.as_slice())
            && is_same
            && layers.len() == 2
            && kinds[1 - line] == "bar"
            && channel == "color"
            && details(layers[1 - line]).is_empty()
            && !chart.is_horizontal
            && marks.headers(true).is_empty()
        {
            chart.has_split_lines = true;
            chart.has_second_axis = !marks.is_synchronized;
            chart.kind = Some("combo");
            return true;
        }
        if is_same && has_points {
            let is_trend = marks.automatic() == "line";
            if set.contains("bar") && is_bare {
                chart.kind = Some("lollipop");
                return true;
            }
            if set.contains("line") && !is_trend {
                if let [(channel, path)] = lines.as_slice()
                    && channel == "path"
                {
                    chart.connector = Some(path.pill.clone());
                }
                chart.kind = Some("circle_view");
                return true;
            }
        }
        let drawn: Option<Vec<(&'static str, String)>> = kinds
            .iter()
            .zip(&axes)
            .map(|(kind, axis)| {
                let mark = match *kind {
                    "bar" => "bar",
                    "line" => "line",
                    "area" => "area",
                    kind if is_point(kind) => "point",
                    _ => return None,
                };
                Some((mark, axis.pill.clone()))
            })
            .collect();
        let is_split = marks
            .headers(true)
            .iter()
            .any(|pill| pill.name != "Measure Names");
        if let Some(drawn) = drawn
            && is_uniform
            && !is_same
            && !is_split
            && !chart.is_horizontal
        {
            chart.drawn = drawn;
            chart.kind = Some("custom_visual");
            return true;
        }
        let Some(main) = ["bar", "area", "line"]
            .into_iter()
            .find(|kind| set.contains(kind))
        else {
            return false;
        };
        self.single_chart(chart, marks, main);
        true
    }
}

fn instance_name(pill: &str) -> String {
    let mut parts: Vec<&str> = pill.split(':').collect();
    if parts.len() > 3
        && parts[parts.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        parts.pop();
    }
    parts.pop();
    parts.join(":")
}
