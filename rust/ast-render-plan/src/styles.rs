use crate::compile::role_family;
use crate::format;
use crate::py::{Py, float, lower, strip};
use crate::text::{lists_measures, logical};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const DEFAULT_BACKGROUND: &str = "#FFFFFF";
const TRANSPARENT: &str = "transparent";
const FONT_KEYS: [&str; 3] = ["font_family", "font_size_pt", "text_color"];
const TEXT_KEYS: [&str; 7] = [
    "font_family",
    "font_size_pt",
    "bold",
    "italic",
    "underline",
    "text_color",
    "text_align",
];
const RUN_KEYS: [&str; 6] = [
    "font_family",
    "font_size_pt",
    "bold",
    "italic",
    "underline",
    "color",
];

type Palette = (&'static str, &'static [&'static str]);

const CATEGORICAL: [Palette; 7] = [
    (
        "tableau-10",
        &[
            "#1F77B4", "#FF7F0E", "#2CA02C", "#D62728", "#9467BD", "#8C564B", "#E377C2", "#7F7F7F",
            "#BCBD22", "#17BECF",
        ],
    ),
    (
        "tableau-20",
        &[
            "#1F77B4", "#AEC7E8", "#FF7F0E", "#FFBB78", "#2CA02C", "#98DF8A", "#D62728", "#FF9896",
            "#9467BD", "#C5B0D5", "#8C564B", "#C49C94", "#E377C2", "#F7B6D2", "#7F7F7F", "#C7C7C7",
            "#BCBD22", "#DBDB8D", "#17BECF", "#9EDAE5",
        ],
    ),
    (
        "tableau10_10_0",
        &[
            "#4E79A7", "#F28E2B", "#E15759", "#76B7B2", "#59A14F", "#EDC948", "#B07AA1", "#FF9DA7",
            "#9C755F", "#BAB0AC",
        ],
    ),
    (
        "tableau20_10_0",
        &[
            "#4E79A7", "#A0CBE8", "#F28E2B", "#FFBE7D", "#59A14F", "#8CD17D", "#B6992D", "#F1CE63",
            "#499894", "#86BCB6", "#E15759", "#FF9D9A", "#79706E", "#BAB0AC", "#D37295", "#FABFD2",
            "#B07AA1", "#D4A6C8", "#9D7660", "#D7B5A6",
        ],
    ),
    (
        "color_blind_10_0",
        &[
            "#1170AA", "#FC7D0B", "#A3ACB9", "#57606C", "#5FA2CE", "#C85200", "#7B848F", "#A3CCE9",
            "#FFBC79", "#C8D0D9",
        ],
    ),
    (
        "seattle_grays_10_0",
        &["#767F8B", "#B3B7B8", "#5C6068", "#D3D3D3", "#989CA3"],
    ),
    (
        "superfishel_stone_10_0",
        &[
            "#6388B4", "#FFAE34", "#EF6F6A", "#8CC2CA", "#55AD89", "#C3BC3F", "#BB7693", "#BAA094",
            "#A9B5AE", "#767676",
        ],
    ),
];

const CONTINUOUS: [Palette; 26] = [
    ("blue_10_0", &["#B9DDF1", "#2A5783"]),
    ("orange_10_0", &["#FFC685", "#9E3D22"]),
    ("green_10_0", &["#B3E0A6", "#24693D"]),
    ("red_10_0", &["#FFBEB2", "#AE123A"]),
    ("purple_10_0", &["#EEC9E5", "#7C4D79"]),
    ("brown_10_0", &["#EEDBBD", "#9F3632"]),
    ("gray_10_0", &["#D5D5D5", "#49525E"]),
    ("gray_warm_10_0", &["#DCD4D0", "#59504E"]),
    ("blue_teal_10_0", &["#BCE4D8", "#2C5985"]),
    ("orange_gold_10_0", &["#F4D166", "#9E3A26"]),
    ("green_gold_10_0", &["#F4D166", "#146C36"]),
    ("red_gold_10_0", &["#F4D166", "#B71D3E"]),
    (
        "orange_blue_diverging_10_0",
        &["#9E3D22", "#D9D5C9", "#2B5C8A"],
    ),
    (
        "red_green_diverging_10_0",
        &["#A3123A", "#CED7C3", "#24693D"],
    ),
    (
        "green_blue_diverging_10_0",
        &["#24693D", "#C9DAD2", "#2A5783"],
    ),
    (
        "red_blue_diverging_10_0",
        &["#A90C38", "#DFD4D1", "#2E5A87"],
    ),
    (
        "red_black_diverging_10_0",
        &["#AE123A", "#D9D9D9", "#49525E"],
    ),
    (
        "gold_purple_diverging_10_0",
        &["#AD9024", "#E3D8CF", "#AC7299"],
    ),
    (
        "red_green_gold_diverging_10_0",
        &["#BE2A3E", "#F4D166", "#22763F"],
    ),
    (
        "sunrise_sunset_diverging_10_0",
        &["#33608C", "#F6BA57", "#B81840"],
    ),
    (
        "orange_blue_white_diverging_10_0",
        &["#9E3D22", "#FFFFFF", "#2B5C8A"],
    ),
    (
        "red_green_white_diverging_10_0",
        &["#AE123A", "#FFFFFF", "#24693D"],
    ),
    (
        "green_blue_white_diverging_10_0",
        &["#24693D", "#FFFFFF", "#2A5783"],
    ),
    (
        "red_blue_white_diverging_10_0",
        &["#A90C38", "#FFFFFF", "#2E5A87"],
    ),
    (
        "red_black_white_diverging_10_0",
        &["#AE123A", "#FFFFFF", "#49525E"],
    ),
    (
        "temperature_diverging_10_0",
        &["#529985", "#DBCF47", "#C26B51"],
    ),
];

const LOST_DIRECTION: &str =
    "reversed axes that cannot be drawn are shown in their usual direction";
const LOST_LINE_SHAPE: &str = "line types that cannot be drawn are shown as straight lines";
const REVERSIBLE_KINDS: [&str; 18] = [
    "area",
    "bar",
    "circle_view",
    "column",
    "combo",
    "custom_visual",
    "histogram",
    "line",
    "lollipop",
    "percent_stacked_area",
    "percent_stacked_bar",
    "percent_stacked_column",
    "ribbon",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "waterfall",
];
const STEPPED_KINDS: [&str; 6] = [
    "area",
    "combo",
    "custom_visual",
    "line",
    "percent_stacked_area",
    "stacked_area",
];
const SPLIT_KINDS: [&str; 6] = ["area", "bar", "column", "combo", "custom_visual", "line"];
const PANEL_KINDS: [&str; 4] = ["area", "bar", "column", "line"];
const STRAIGHT_KINDS: [&str; 2] = ["circle_view", "pareto"];

type Object = Map<String, Value>;
type Roles = [(String, String)];
type Expand<'a> = &'a dyn Fn(&str) -> String;

pub struct Look {
    pub style: Object,
    pub properties: Object,
    pub padding: Option<[f64; 4]>,
    pub margin: Option<[f64; 4]>,
    pub lost: Vec<&'static str>,
}

impl Look {
    fn show(&mut self, display: Object) {
        if display.is_empty() {
            return;
        }
        if let Some(Value::Object(shown)) = self.properties.get_mut("display_style") {
            shown.extend(display);
        } else {
            self.properties
                .insert("display_style".into(), Value::Object(display));
        }
    }
}

pub struct SheetView<'a> {
    pub worksheet: &'a Py,
    pub encodings: &'a Py,
    pub kind: &'a str,
    pub roles: &'a Roles,
    pub layers: Option<&'a Value>,
    pub pills: &'a [(String, String)],
}

impl SheetView<'_> {
    fn draws(&self, pill: &str, reference: &str) -> bool {
        logical(pill) == reference_name(reference)
            || self
                .pills
                .iter()
                .any(|(shown, drawn)| pill_name(shown) == pill_name(pill) && drawn == reference)
    }
}

fn text_at<'a>(value: &'a Py, key: &str) -> &'a str {
    match value.attr(key) {
        Py::Str(text) => text,
        _ => "",
    }
}

pub fn items_at<'a>(value: &'a Py, key: &str) -> &'a [Py] {
    match value.attr(key) {
        Py::List(items) => items,
        _ => &[],
    }
}

fn texts_at(value: &Py, key: &str) -> Vec<String> {
    items_at(value, key)
        .iter()
        .filter_map(|item| match item {
            Py::Str(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn colors_at<'a>(value: &'a Py, key: &str) -> Vec<(&'a str, &'a str)> {
    let Py::Map(pairs) = value.attr(key) else {
        return Vec::new();
    };
    pairs
        .iter()
        .filter_map(|pair| match pair {
            (Py::Str(name), Py::Str(color)) => Some((name.as_str(), color.as_str())),
            _ => None,
        })
        .collect()
}

fn sides_at(value: &Py, key: &str) -> Option<[f64; 4]> {
    let sides: Vec<f64> = items_at(value, key)
        .iter()
        .filter_map(|side| float(side).ok())
        .collect();
    sides.try_into().ok()
}

fn overlay(target: &mut Object, source: &Py, keys: &[&str]) {
    for key in keys {
        let value = match source.attr(key) {
            Py::Str(text) => json!(text),
            Py::Bool(flag) => json!(flag),
            Py::Float(number, _) => json!(number),
            _ => continue,
        };
        target.insert((*key).to_owned(), value);
    }
}

fn overlay_all(sections: &[&Py], keys: &[&str]) -> Object {
    let mut merged = Object::new();
    for section in sections {
        overlay(&mut merged, section, keys);
    }
    merged
}

fn section<'a>(attrs: &'a Py, name: &str) -> &'a Py {
    attrs.attr("style").attr(name)
}

fn page_background(dashboard: &Py) -> Option<&str> {
    ["dashboard", "worksheet"]
        .into_iter()
        .map(|name| text_at(section(dashboard, name), "background_color"))
        .find(|color| !color.is_empty())
        .filter(|color| *color != DEFAULT_BACKGROUND && *color != TRANSPARENT)
}

pub fn page_properties(dashboard: &Py) -> Object {
    let mut properties = Object::new();
    if let Some(color) = page_background(dashboard) {
        properties.insert("background_color".into(), json!(color));
    }
    properties
}

fn paragraphs(runs: &[Py], align: Option<&Value>, expand: Expand) -> (Vec<Value>, Object) {
    let mut lines: Vec<(Option<&str>, Vec<Value>)> = vec![(None, Vec::new())];
    let mut lead: Option<Object> = None;
    for run in runs {
        let mut style = Object::new();
        overlay(&mut style, run, &RUN_KEYS);
        let side = Some(text_at(run, "align")).filter(|side| !side.is_empty());
        let body = expand(text_at(run, "text"));
        for (index, part) in body.split('\n').enumerate() {
            if index > 0 {
                lines.push((None, Vec::new()));
            }
            if part.is_empty() {
                continue;
            }
            let line = lines.last_mut().expect("paragraph");
            line.0 = line.0.or(side);
            if lead.is_none() && !strip(part).is_empty() {
                let mut found = style.clone();
                if let Some(color) = found.remove("color") {
                    found.insert("text_color".into(), color);
                }
                if let Some(side) = side {
                    found.insert("text_align".into(), json!(side));
                }
                lead = Some(found);
            }
            let mut shown = style.clone();
            shown.insert("text".into(), json!(part));
            line.1.push(Value::Object(shown));
        }
    }
    let Some(lead) = lead else {
        return (Vec::new(), Object::new());
    };
    while lines.last().is_some_and(|(_, runs)| runs.is_empty()) {
        lines.pop();
    }
    let shown = lines
        .into_iter()
        .skip_while(|(_, runs)| runs.is_empty())
        .map(|(side, mut runs)| {
            if runs.is_empty() {
                runs.push(json!({"text": ""}));
            }
            let mut paragraph = json!({"runs": runs});
            if let Some(side) = side.map(Value::from).or_else(|| align.cloned()) {
                paragraph["align"] = side;
            }
            paragraph
        })
        .collect();
    (shown, lead)
}

fn surface(sections: &[&Py], zone: &Py, dashboard: &Py) -> Look {
    let mut style = overlay_all(sections, &["background_color"]);
    overlay(
        &mut style,
        zone,
        &["background_color", "border_width_px", "border_color"],
    );
    let mut look = Look {
        style,
        properties: Object::new(),
        padding: sides_at(zone, "padding"),
        margin: sides_at(zone, "margin"),
        lost: Vec::new(),
    };
    if let Some(color) = look.style.remove("background_color")
        && color != TRANSPARENT
        && (color != DEFAULT_BACKGROUND || page_background(dashboard).is_some())
    {
        for key in ["background_color", "card_background_color"] {
            look.style.insert(key.into(), color.clone());
        }
        look.show(Object::from_iter([("background_color".to_owned(), color)]));
    }
    look
}

fn pill_name(pill: &str) -> &str {
    pill.rsplit("].[")
        .next()
        .unwrap_or(pill)
        .trim_matches(['[', ']'])
}

fn reference_name(reference: &str) -> &str {
    reference.split_once(':').map_or("", |(_, name)| name)
}

fn control_style(control: &Py) -> Option<Object> {
    let field = text_at(control, "field");
    let is_discrete = field.ends_with(":nk") || field.ends_with(":ok");
    let (style, selection) = match strip(text_at(control, "mode")) {
        "dropdown" => ("dropdown", "single"),
        "radiolist" => ("list", "single"),
        "checkdropdown" => ("dropdown", "multi"),
        "" if is_discrete && text_at(control, "type") == "filter" => ("list", "multi"),
        _ => return None,
    };
    Some(Object::from_iter([
        ("slicer_style".to_owned(), json!(style)),
        ("selection_mode".to_owned(), json!(selection)),
    ]))
}

#[derive(Default)]
struct Directions {
    category: bool,
    value: bool,
    second: bool,
    is_lost: bool,
}

fn shelved(sheet: &SheetView) -> Vec<String> {
    ["rows", "columns"]
        .into_iter()
        .flat_map(|shelf| texts_at(sheet.worksheet, shelf))
        .collect()
}

fn is_listed(sheet: &SheetView, shelved: &[String], reference: &str) -> bool {
    reference.starts_with("measure:") && !shelved.iter().any(|shown| sheet.draws(shown, reference))
}

fn drawn_measures<'a>(sheet: &'a SheetView) -> impl Iterator<Item = (&'a str, &'a str)> {
    sheet
        .roles
        .iter()
        .filter(|(role, reference)| {
            reference.starts_with("measure:")
                && matches!(
                    role_family(role),
                    "x_axis" | "y_axis" | "value" | "comparison_metric" | "target_metric"
                )
        })
        .map(|(role, reference)| (role.as_str(), reference.as_str()))
}

fn shared_axis(sheet: &SheetView) -> Vec<Value> {
    let shelved = shelved(sheet);
    let is_dual = sheet.worksheet.attr("panes").attr("dual").truthy();
    let has_values = shelved.iter().any(|pill| lists_measures(&logical(pill)));
    if !PANEL_KINDS.contains(&sheet.kind) || !(is_dual || has_values) {
        return Vec::new();
    }
    let roles: Vec<Value> = drawn_measures(sheet)
        .filter(|(role, reference)| {
            matches!(role_family(role), "x_axis" | "y_axis")
                && (is_dual || is_listed(sheet, &shelved, reference))
        })
        .map(|(role, _)| json!(role))
        .collect();
    if roles.len() > 1 { roles } else { Vec::new() }
}

fn panel_marks(sheet: &SheetView) -> Object {
    let mut marks = Object::new();
    let panes = sheet.worksheet.attr("panes");
    let Py::List(layers) = panes.attr("layers") else {
        return marks;
    };
    if panes.attr("dual").truthy() || !matches!(sheet.kind, "area" | "column" | "line") {
        return marks;
    }
    for (role, reference) in drawn_measures(sheet) {
        if role_family(role) != "y_axis" {
            continue;
        }
        let drawn = layers
            .iter()
            .filter(|layer| {
                let axis = text_at(layer, "axis");
                !axis.is_empty() && sheet.draws(axis, reference)
            })
            .find_map(|layer| match lower(text_at(layer, "mark")).as_str() {
                "area" => Some("area"),
                "bar" => Some("column"),
                "line" => Some("line"),
                _ => None,
            });
        if let Some(kind) = drawn.filter(|kind| *kind != sheet.kind) {
            marks.insert(role.into(), json!(kind));
        }
    }
    marks
}

fn axis_ranges(sheet: &SheetView) -> Object {
    let mut ranges = Object::new();
    let Py::Map(rules) = sheet.worksheet.attr("style").attr("axis") else {
        return ranges;
    };
    if !REVERSIBLE_KINDS.contains(&sheet.kind) {
        return ranges;
    }
    let shelved = shelved(sheet);
    let is_crossed = is_crossed(sheet);
    for (role, reference) in drawn_measures(sheet) {
        let mut range = Object::new();
        for (pill, rule) in rules {
            let Py::Str(pill) = pill else {
                continue;
            };
            let is_shared = lists_measures(&logical(pill)) && is_listed(sheet, &shelved, reference);
            if is_shared || sheet.draws(pill, reference) {
                overlay(
                    &mut range,
                    rule,
                    &["start", "end", "include_zero", "missing"],
                );
                if is_crossed {
                    overlay(&mut range, rule, &["independent", "show"]);
                }
                if let Py::Str(raw) = rule.attr("format") {
                    let format = format::tableau(raw).unwrap_or_default();
                    range.insert("format".into(), json!(format));
                }
            }
        }
        if !range.is_empty() {
            ranges.insert(role.into(), Value::Object(range));
        }
    }
    ranges
}

fn is_crossed(sheet: &SheetView) -> bool {
    ["x_axis", "y_axis"].iter().all(|axis| {
        sheet
            .roles
            .iter()
            .any(|(role, reference)| role_family(role) == *axis && reference.starts_with("field:"))
    })
}

fn row_values(sheet: &SheetView) -> Vec<Value> {
    if !matches!(sheet.kind, "area" | "column" | "combo" | "line") || !is_crossed(sheet) {
        return Vec::new();
    }
    let shelved = shelved(sheet);
    let (printed, drawn): (Vec<_>, Vec<_>) = drawn_measures(sheet)
        .filter(|(role, _)| role_family(role) == "y_axis")
        .partition(|(_, reference)| {
            let mut pills = shelved
                .iter()
                .filter(|pill| sheet.draws(pill, reference))
                .peekable();
            pills.peek().is_some()
                && pills.all(|pill| {
                    let kind = pill.trim_end_matches(']').rsplit(':').next();
                    matches!(kind, Some("nk" | "ok"))
                })
        });
    if drawn.is_empty() {
        return Vec::new();
    }
    printed.into_iter().map(|(role, _)| json!(role)).collect()
}

fn mark_labels(sheet: &SheetView) -> Option<bool> {
    let has_field = sheet
        .roles
        .iter()
        .any(|(role, _)| role_family(role) == "label");
    if has_field || !REVERSIBLE_KINDS.contains(&sheet.kind) {
        return None;
    }
    match text_at(sheet.worksheet.attr("style"), "mark_labels") {
        "all" => Some(true),
        "some" => Some(false),
        _ => None,
    }
}

fn directions(sheet: &SheetView, category: &str, value: &str) -> Directions {
    let shelved = shelved(sheet);
    let rules: Vec<(&str, &Py)> = match sheet.worksheet.attr("style").attr("axis") {
        Py::Map(rules) => rules
            .iter()
            .filter_map(|(pill, rule)| match pill {
                Py::Str(pill) => Some((pill.as_str(), rule)),
                _ => None,
            })
            .filter(|(pill, rule)| {
                let is_reversed = ["reversed", "reversed_second"]
                    .iter()
                    .any(|key| !matches!(rule.attr(key), Py::None));
                is_reversed && shelved.iter().any(|shown| logical(shown) == logical(pill))
            })
            .collect(),
        _ => Vec::new(),
    };
    if rules.is_empty() || !REVERSIBLE_KINDS.contains(&sheet.kind) {
        return Directions {
            is_lost: !rules.is_empty(),
            ..Directions::default()
        };
    }
    let is_shared = reference_name(category) == reference_name(value);
    let turns = |pill: &str, reference: &str| {
        sheet.draws(pill, reference)
            || (lists_measures(&logical(pill)) && is_listed(sheet, &shelved, reference))
    };
    let is_reversed = |reference: &str, scope: &str| {
        rules.iter().any(|(pill, rule)| {
            let is_scoped = matches!(rule.attr("reversed"), Py::Str(own) if !is_shared || own.is_empty() || own == scope);
            is_scoped && turns(pill, reference)
        })
    };
    let main = sheet
        .roles
        .iter()
        .find(|(role, reference)| {
            reference == value && matches!(role.as_str(), "x_axis" | "y_axis" | "value")
        })
        .map_or("", |(role, _)| role.as_str());
    let others: Vec<(&str, &str)> = sheet
        .roles
        .iter()
        .filter(|(role, reference)| {
            let family = role_family(role);
            role != main
                && reference.starts_with("measure:")
                && (family == main
                    || family == "comparison_metric"
                    || (sheet.layers.is_some() && matches!(family, "target_metric" | "value")))
        })
        .map(|(role, reference)| (role.as_str(), reference.as_str()))
        .collect();
    let right = sheet
        .layers
        .and_then(|spec| spec["layers"].as_array())
        .into_iter()
        .flatten()
        .find(|layer| layer["axis"] == "right")
        .and_then(|layer| layer["y_role"].as_str());
    let is_second = |other: &str| {
        if other != value {
            return is_reversed(other, "rows");
        }
        rules
            .iter()
            .any(|(pill, rule)| sheet.draws(pill, value) && rule.attr("reversed_second").truthy())
    };
    let mut first = is_reversed(value, "rows");
    let mut second = others
        .iter()
        .find(|(role, _)| right.is_none_or(|right| *role == right))
        .map_or(first, |(_, reference)| is_second(reference));
    let is_synchronized = sheet.worksheet.attr("panes").attr("synchronized").truthy();
    if is_synchronized {
        first |= second;
        second = first;
    }
    let rest = if right.is_some() { first } else { second };
    let is_mixed = !is_synchronized
        && others.iter().any(|(role, reference)| {
            Some(*role) != right && *reference != value && is_reversed(reference, "rows") != rest
        });
    let is_split = others.iter().any(|(_, reference)| *reference == value);
    let is_unplaced = rules.iter().any(|(pill, rule)| {
        let is_own = matches!(rule.attr("reversed"), Py::Str(_));
        let is_drawn = [category, value]
            .into_iter()
            .chain(others.iter().map(|(_, reference)| *reference))
            .any(|reference| turns(pill, reference));
        !is_drawn || (!is_own && !is_split)
    });
    let is_apart = SPLIT_KINDS.contains(&sheet.kind);
    Directions {
        category: is_reversed(category, "cols"),
        value: first,
        second: if is_apart { second } else { first },
        is_lost: is_mixed || is_unplaced || (!is_apart && first != second),
    }
}

fn axes(sheet: &SheetView) -> (Object, bool) {
    let rules = sheet.worksheet.attr("style").attr("axis");
    let Py::Map(rules) = rules else {
        return (Object::new(), false);
    };
    let [x, y, circle] = ["x_axis", "y_axis", "value"].map(|name| {
        sheet
            .roles
            .iter()
            .find(|(role, _)| role == name)
            .map_or("", |(_, reference)| reference.as_str())
    });
    let is_horizontal = x.starts_with("measure:") && y.starts_with("field:");
    let (category, value) = if is_horizontal { (y, x) } else { (x, y) };
    let mut axes = Object::new();
    for (pill, rule) in rules {
        let Py::Str(pill) = pill else {
            continue;
        };
        let side = if sheet.draws(pill, category) {
            "category"
        } else if sheet.draws(pill, value) {
            "value"
        } else {
            continue;
        };
        let mut axis = Object::new();
        overlay(&mut axis, rule, &["show"]);
        if let Py::Str(title) = rule.attr("title") {
            axis.insert("show_title".into(), json!(!title.is_empty()));
            if !title.is_empty() {
                axis.insert("title".into(), json!(title));
            }
        }
        if !axis.is_empty() {
            axes.insert(side.into(), Value::Object(axis));
        }
    }
    let is_circle = sheet.kind == "circle_view";
    let found = directions(sheet, category, if is_circle { circle } else { value });
    for (side, is_reversed, is_told) in [
        ("category", true, found.category),
        ("value", true, found.value),
        ("second", found.second, found.second != found.value),
    ] {
        if is_told {
            axes.entry(side).or_insert_with(|| json!({}))["reversed"] = json!(is_reversed);
        }
    }
    (axes, found.is_lost)
}

fn line_type(sheet: &SheetView) -> (Option<&'static str>, bool) {
    let is_stepped = STEPPED_KINDS.contains(&sheet.kind);
    match text_at(sheet.worksheet.attr("style"), "line_interpolation") {
        "" => (None, false),
        "step" if is_stepped => (Some("step_after"), false),
        _ => (None, is_stepped || STRAIGHT_KINDS.contains(&sheet.kind)),
    }
}

pub fn paint_layers(
    custom_spec: &mut Option<Value>,
    roles: &Roles,
    colors: &HashMap<String, String>,
) {
    let layers = custom_spec
        .as_mut()
        .and_then(|spec| spec.get_mut("layers"))
        .and_then(Value::as_array_mut);
    for layer in layers.into_iter().flatten() {
        let color = ["y_role", "x_role"].into_iter().find_map(|key| {
            let drawn = layer[key].as_str()?;
            let (_, reference) = roles.iter().find(|(role, _)| role == drawn)?;
            colors.get(reference_name(reference))
        });
        if let Some(color) = color
            && layer["color"].is_null()
            && layer["color_role"].is_null()
        {
            layer["color"] = json!(color);
        }
    }
}

pub struct Styles {
    workbook: Py,
}

impl Styles {
    pub fn new(workbook: Py) -> Styles {
        Styles { workbook }
    }

    fn section(&self, name: &str) -> &Py {
        section(&self.workbook, name)
    }

    fn palette(&self, name: &str, known: &[Palette]) -> Option<Vec<String>> {
        let own = items_at(&self.workbook, "palettes")
            .iter()
            .find(|palette| text_at(palette, "name") == name)
            .map(|palette| texts_at(palette, "colors"));
        own.or_else(|| {
            known
                .iter()
                .find(|(palette, _)| *palette == name)
                .map(|(_, colors)| colors.iter().map(|color| (*color).to_owned()).collect())
        })
    }

    fn color_scale(&self, encoding: &Py) -> Option<Value> {
        let mut colors = texts_at(encoding, "colors");
        if colors.is_empty() {
            colors = self.palette(text_at(encoding, "palette"), &CONTINUOUS)?;
        }
        let mut scale = json!({"min_color": colors.first()?, "max_color": colors.last()?});
        if colors.len() > 2 {
            scale["mid_color"] = json!(colors[colors.len() / 2]);
        }
        Some(scale)
    }

    pub fn container(&self, dashboard: &Py, zone: &Py) -> Look {
        surface(&[], zone.attr("zone_style"), dashboard)
    }

    pub fn shape(&self, dashboard: &Py, zone: &Py) -> Option<Look> {
        let mut look = self.container(dashboard, zone);
        let style = std::mem::take(&mut look.style);
        let fill = style.get("background_color");
        let width = style.get("border_width_px");
        if fill.is_none() && width.is_none() {
            return None;
        }
        let mut shape = json!({
            "form": "rectangle",
            "fill_opacity": if fill.is_some() { 1.0 } else { 0.0 },
            "stroke_width": width.cloned().unwrap_or(json!(0.0)),
        });
        for (key, color) in [("fill", fill), ("stroke", style.get("border_color"))] {
            if let Some(color) = color {
                shape[key] = color.clone();
            }
        }
        look.properties = Object::from_iter([("shape".to_owned(), shape)]);
        Some(look)
    }

    pub fn text_box(
        &self,
        dashboard: &Py,
        zone: &Py,
        name: &str,
        runs: &[Py],
        expand: Expand,
    ) -> Look {
        let sections = [
            self.section("all"),
            self.section(name),
            section(dashboard, name),
        ];
        let mut look = surface(&sections, zone.attr("zone_style"), dashboard);
        let mut display = overlay_all(&sections, &TEXT_KEYS);
        let (paragraphs, lead) = paragraphs(runs, display.get("text_align"), expand);
        display.extend(lead);
        for key in FONT_KEYS {
            if let Some(value) = display.get(key) {
                look.style.insert(key.into(), value.clone());
            }
        }
        look.show(display);
        if !paragraphs.is_empty() {
            look.properties
                .insert("paragraphs".into(), paragraphs.into());
        }
        look
    }

    pub fn title_box(&self, dashboard: &Py, zone: &Py, expand: Expand) -> Look {
        let own = items_at(zone, "text_runs");
        let runs = if own.is_empty() {
            items_at(dashboard, "title_runs")
        } else {
            own
        };
        self.text_box(dashboard, zone, "dash_title", runs, expand)
    }

    pub fn control(&self, dashboard: &Py, control: &Py, expand: Expand) -> Look {
        let runs = items_at(control, "text_runs");
        let mut look = self.text_box(dashboard, control, "control", runs, expand);
        look.properties.remove("paragraphs");
        if control.attr("field").truthy()
            && let Some(shown) = control_style(control)
        {
            look.show(shown);
        }
        look
    }

    pub fn worksheet(&self, dashboard: &Py, zone: &Py, sheet: &SheetView, expand: Expand) -> Look {
        let own = sheet.worksheet.attr("style");
        let mut look = surface(
            &[self.section("worksheet"), own.attr("worksheet")],
            zone.attr("zone_style"),
            dashboard,
        );
        look.style.extend(overlay_all(
            &[
                self.section("all"),
                self.section("worksheet"),
                own.attr("worksheet"),
                own.attr("cell"),
            ],
            &FONT_KEYS,
        ));
        let labels = [
            self.section("all"),
            self.section("worksheet"),
            own.attr("worksheet"),
        ];
        if let Some(color) = overlay_all(&labels, &["text_color"]).remove("text_color") {
            look.properties.insert("label_color".into(), color);
        }
        self.sheet_title(&mut look, dashboard, zone, sheet, expand);
        self.mark_colors(&mut look, sheet);
        let (axes, has_lost_direction) = axes(sheet);
        if !axes.is_empty() {
            look.properties.insert("axes".into(), Value::Object(axes));
        }
        let ranges = axis_ranges(sheet);
        if !ranges.is_empty() {
            look.properties
                .insert("axis_ranges".into(), Value::Object(ranges));
        }
        let printed = row_values(sheet);
        if !printed.is_empty() {
            look.properties.insert("row_values".into(), printed.into());
        }
        let shared = shared_axis(sheet);
        if !shared.is_empty() {
            look.properties.insert("shared_axis".into(), shared.into());
        }
        let marks = panel_marks(sheet);
        if !marks.is_empty() {
            look.properties
                .insert("panel_marks".into(), Value::Object(marks));
        }
        match mark_labels(sheet) {
            Some(true) => look.show(Object::from_iter([(
                "show_data_labels".to_owned(),
                json!(true),
            )])),
            Some(false) => {
                look.properties.insert("partial_labels".into(), json!(true));
            }
            None => {}
        }
        let (shape, has_lost_shape) = line_type(sheet);
        if let Some(shape) = shape {
            look.properties.insert("line_type".into(), json!(shape));
        }
        for (is_lost, reason) in [
            (has_lost_direction, LOST_DIRECTION),
            (has_lost_shape, LOST_LINE_SHAPE),
        ] {
            if is_lost {
                look.lost.push(reason);
            }
        }
        look
    }

    fn sheet_title(
        &self,
        look: &mut Look,
        dashboard: &Py,
        zone: &Py,
        sheet: &SheetView,
        expand: Expand,
    ) {
        let sections = [
            self.section("all"),
            self.section("title"),
            section(dashboard, "title"),
            section(sheet.worksheet, "title"),
        ];
        let mut display = overlay_all(&sections, &TEXT_KEYS);
        let runs = items_at(sheet.worksheet, "title_runs");
        let (paragraphs, lead) = paragraphs(runs, display.get("text_align"), expand);
        display.extend(lead);
        let band = overlay_all(&sections[1..], &["background_color"]).remove("background_color");
        if let Some(color) = band
            && color != TRANSPARENT
            && color != DEFAULT_BACKGROUND
        {
            display.insert("title_background_color".into(), color);
        }
        if sheet.kind == "kpi" {
            display.remove("font_size_pt");
        }
        if sheet.kind == "text_box" {
            if !paragraphs.is_empty() {
                look.properties
                    .insert("paragraphs".into(), paragraphs.into());
            }
        } else if text_at(zone, "show-title") == "false" {
            display.insert("show_title".into(), json!(false));
        }
        look.show(display);
    }

    fn mark_colors(&self, look: &mut Look, sheet: &SheetView) {
        let own = sheet.worksheet.attr("style");
        let pills = texts_at(sheet.worksheet.attr("encodings"), "color");
        if pills.is_empty() {
            let color = text_at(own, "mark_color");
            if !color.is_empty() {
                look.style.insert("primary_color".into(), json!(color));
                look.show(Object::from_iter([("color".to_owned(), json!(color))]));
            }
            return;
        }
        let encoded = pills
            .iter()
            .find_map(|pill| Some((pill, color_encoding(sheet, pill)?)));
        let Some((pill, encoding)) = encoded else {
            return;
        };
        if text_at(encoding, "type") != "palette" {
            if let Some(scale) = self.color_scale(encoding) {
                look.properties.insert("color_scale".into(), scale);
            }
            return;
        }
        if let Some(colors) = self.palette(text_at(encoding, "palette"), &CATEGORICAL) {
            look.style.insert("color_palette".into(), json!(colors));
        }
        let members: Object = colors_at(encoding, "map")
            .into_iter()
            .map(|(member, color)| (member.to_owned(), json!(color)))
            .collect();
        let field = logical(pill);
        if members.is_empty() || field == "Measure Names" {
            return;
        }
        let is_axis = sheet.roles.iter().any(|(role, reference)| {
            matches!(role.as_str(), "x_axis" | "y_axis") && reference_name(reference) == field
        });
        let key = if is_axis {
            "category_colors"
        } else {
            "series_colors"
        };
        look.properties.insert(key.into(), Value::Object(members));
    }
}

fn color_encoding<'a>(sheet: &SheetView<'a>, pill: &str) -> Option<&'a Py> {
    let own = items_at(sheet.worksheet.attr("style"), "color_encodings");
    let shared = match sheet.encodings {
        Py::List(shared) => shared.as_slice(),
        _ => &[],
    };
    own.iter()
        .chain(shared)
        .find(|encoding| pill_name(text_at(encoding, "field")) == pill_name(pill))
}

pub fn layer_colors(sheet: &SheetView) -> HashMap<String, String> {
    let pills = texts_at(sheet.worksheet.attr("encodings"), "color");
    let mut found = HashMap::new();
    if pills.is_empty() {
        for (pill, color) in colors_at(sheet.worksheet.attr("style"), "pane_colors") {
            found.insert(logical(pill), color.to_owned());
        }
        return found;
    }
    let names = pills.iter().find(|pill| logical(pill) == "Measure Names");
    let Some(encoding) = names.and_then(|pill| color_encoding(sheet, pill)) else {
        return found;
    };
    let shown = texts_at(sheet.worksheet, "measure_values");
    let colors = colors_at(encoding, "map");
    let is_shown = |pill: &str| shown.iter().any(|name| pill_name(name) == pill_name(pill));
    let (exact, others): (Vec<_>, Vec<_>) =
        colors.into_iter().partition(|(pill, _)| is_shown(pill));
    for (pill, color) in exact.into_iter().chain(others) {
        found
            .entry(logical(pill))
            .or_insert_with(|| color.to_owned());
    }
    found
}
