use roxmltree::Node;
use serde_json::{Value, json};

use crate::{MAX_LAYERS, MAX_SCALAR_BYTES, Object, attr, child, elements, spoken, tag, text};

const MAX_RUNS: usize = 512;
const MAX_PALETTE_COLORS: usize = 64;
const MAX_MAP_ENTRIES: usize = 512;
const MAX_FONT_BYTES: usize = 128;

pub(crate) fn clean_opaque_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{}", hex.to_ascii_uppercase())),
        8 => {
            if hex[6..8].eq_ignore_ascii_case("00") {
                None
            } else {
                Some(format!("#{}", hex[0..6].to_ascii_uppercase()))
            }
        }
        _ => None,
    }
}

fn clean_bg_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some("transparent".to_owned());
    }
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{}", hex.to_ascii_uppercase())),
        8 => {
            if hex[6..8].eq_ignore_ascii_case("00") {
                Some("transparent".to_owned())
            } else if hex[6..8].eq_ignore_ascii_case("ff") {
                Some(format!("#{}", hex[0..6].to_ascii_uppercase()))
            } else {
                Some(format!("#{}", hex.to_ascii_uppercase()))
            }
        }
        _ => None,
    }
}

fn parse_pt(raw: &str) -> Option<f64> {
    let value = raw.trim().parse::<f64>().ok()?;
    (value.is_finite() && (1.0..=400.0).contains(&value)).then_some(value)
}

fn parse_px(raw: &str) -> Option<f64> {
    let value = raw.trim().parse::<f64>().ok()?;
    (value.is_finite() && (0.0..=400.0).contains(&value)).then_some(value)
}

fn parse_bool(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_align(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "left" => Some("left"),
        "1" | "center" => Some("center"),
        "2" | "right" => Some("right"),
        _ => None,
    }
}

fn clean_font(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && trimmed.len() <= MAX_FONT_BYTES).then(|| trimmed.to_owned())
}

fn unquote_bucket(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "%null%" {
        return None;
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let unescaped = inner.replace("\\\"", "\"").replace("\"\"", "\"");
        return (!unescaped.is_empty()).then_some(unescaped);
    }
    Some(trimmed.to_owned())
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn spacing(key: &str, name: &str, raw: &str, sides: &mut [f64; 4]) {
    let Some(value) = parse_px(raw) else {
        return;
    };
    let Some(side) = key.strip_prefix(name) else {
        return;
    };
    if side.is_empty() {
        *sides = [value; 4];
    } else if let Some(index) = SIDES
        .iter()
        .position(|name| side.strip_prefix('-') == Some(name))
    {
        sides[index] = value;
    }
}

pub(crate) fn zone_style(zone: Node<'_, '_>) -> Option<Object> {
    let node = child(zone, "zone-style")?;
    let mut out = Object::new();
    let mut is_bordered = false;
    let mut border_width = None;
    let mut border_color = None;
    let mut padding = [0.0; 4];
    let mut margin = [0.0; 4];
    for fmt in elements(node).filter(|n| tag(*n) == "format") {
        let key = attr(fmt, "attr");
        let value = attr(fmt, "value");
        match key {
            "background-color" => {
                if let Some(color) = clean_bg_hex(value) {
                    out.insert("background_color".into(), json!(color));
                }
            }
            "border-style" => is_bordered = !matches!(value.trim(), "" | "none"),
            "border-width" => border_width = parse_px(value).filter(|width| *width > 0.0),
            "border-color" => border_color = clean_opaque_hex(value),
            _ => {
                spacing(key, "padding", value, &mut padding);
                spacing(key, "margin", value, &mut margin);
            }
        }
    }
    if let Some(width) = border_width.filter(|_| is_bordered) {
        out.insert("border_width_px".into(), json!(width));
        if let Some(color) = border_color {
            out.insert("border_color".into(), json!(color));
        }
    }
    for (key, sides) in [("padding", padding), ("margin", margin)] {
        if sides.iter().any(|side| *side > 0.0) {
            out.insert(key.into(), json!(sides));
        }
    }
    (!out.is_empty()).then_some(out)
}

fn run_style(run: Node<'_, '_>) -> Object {
    let mut style = Object::new();
    if let Some(font) = clean_font(attr(run, "fontname")) {
        style.insert("font_family".into(), json!(font));
    }
    if let Some(size) = parse_pt(attr(run, "fontsize")) {
        style.insert("font_size_pt".into(), json!(size));
    }
    if let Some(bold) = parse_bool(attr(run, "bold")) {
        style.insert("bold".into(), json!(bold));
    }
    if let Some(italic) = parse_bool(attr(run, "italic")) {
        style.insert("italic".into(), json!(italic));
    }
    if let Some(underline) = parse_bool(attr(run, "underline")) {
        style.insert("underline".into(), json!(underline));
    }
    if let Some(color) = clean_opaque_hex(attr(run, "fontcolor")) {
        style.insert("color".into(), json!(color));
    }
    if let Some(align) = parse_align(attr(run, "fontalignment")) {
        style.insert("align".into(), json!(align));
    }
    style
}

pub(crate) fn formatted_runs(formatted: Node<'_, '_>) -> Vec<Value> {
    let mut raw_runs: Vec<(String, Object)> = Vec::new();
    let mut total_bytes = 0usize;
    for node in formatted
        .descendants()
        .filter(|n| n.is_element() && tag(*n) == "run")
    {
        if raw_runs.len() >= MAX_RUNS {
            break;
        }
        let body = text(node);
        let cleaned = spoken(&body)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\u{fffc}', "");
        total_bytes = total_bytes.saturating_add(cleaned.len());
        if total_bytes > MAX_SCALAR_BYTES {
            break;
        }
        let style = run_style(node);
        if cleaned.is_empty() && style.is_empty() {
            continue;
        }
        if let Some((last_text, last_style)) = raw_runs.last_mut()
            && *last_style == style
        {
            last_text.push_str(&cleaned);
        } else {
            raw_runs.push((cleaned, style));
        }
    }
    raw_runs
        .into_iter()
        .map(|(body, mut style)| {
            style.insert("text".into(), json!(body));
            Value::Object(style)
        })
        .collect()
}

pub(crate) fn expand_runs(runs: &mut [Value], sheet_name: &str, page_name: &str) {
    for (mark, name) in [("<Sheet Name>", sheet_name), ("<Page Name>", page_name)] {
        let mut left = MAX_LAYERS;
        for run in runs.iter_mut() {
            let body = run["text"].as_str().unwrap_or("");
            let found = body.matches(mark).count();
            let expanded = body.replacen(mark, name, left);
            run["text"] = json!(expanded);
            left = left.saturating_sub(found);
        }
    }
}

fn is_scoped(format: Node<'_, '_>) -> bool {
    format
        .attributes()
        .any(|attribute| !matches!(attribute.name(), "attr" | "value"))
}

fn apply_rule_formats(rule: Node<'_, '_>, out: &mut Object) {
    for fmt in elements(rule).filter(|n| tag(*n) == "format" && !is_scoped(*n)) {
        let raw = attr(fmt, "value");
        let word = raw.trim().to_ascii_lowercase();
        let switch = |on: &str, off: &str| match word.as_str() {
            word if word == on => Some(json!(true)),
            word if word == off => Some(json!(false)),
            _ => None,
        };
        let (key, value) = match attr(fmt, "attr") {
            "background-color" => ("background_color", clean_bg_hex(raw).map(Value::from)),
            "color" => ("text_color", clean_opaque_hex(raw).map(Value::from)),
            "font-family" => ("font_family", clean_font(raw).map(Value::from)),
            "font-size" => ("font_size_pt", parse_pt(raw).map(Value::from)),
            "font-weight" => ("bold", switch("bold", "normal")),
            "font-style" => ("italic", switch("italic", "normal")),
            "text-decoration" => ("underline", switch("underline", "none")),
            "text-align" => ("text_align", parse_align(raw).map(Value::from)),
            _ => continue,
        };
        if let Some(value) = value {
            out.insert(key.into(), value);
        }
    }
}

fn palette_colors(palette: Node<'_, '_>) -> Vec<String> {
    elements(palette)
        .filter(|n| tag(*n) == "color")
        .filter_map(|color| clean_opaque_hex(&text(color)))
        .take(MAX_PALETTE_COLORS)
        .collect()
}

pub(crate) fn color_encodings(style: Node<'_, '_>) -> Vec<Value> {
    let marks =
        elements(style).filter(|n| tag(*n) == "style-rule" && attr(*n, "element") == "mark");
    let mut encodings = Vec::new();
    for encoding in marks
        .flat_map(elements)
        .filter(|n| tag(*n) == "encoding" && attr(*n, "attr") == "color")
    {
        let field = attr(encoding, "field").trim();
        if field.is_empty() {
            continue;
        }
        let palette = attr(encoding, "palette").trim();
        let mut members = Object::new();
        for map in elements(encoding).filter(|n| tag(*n) == "map") {
            let Some(color) = clean_opaque_hex(attr(map, "to")) else {
                continue;
            };
            for bucket in elements(map).filter(|n| tag(*n) == "bucket") {
                if members.len() >= MAX_MAP_ENTRIES {
                    break;
                }
                if let Some(member) = unquote_bucket(&text(bucket)) {
                    members.entry(member).or_insert_with(|| json!(color));
                }
            }
        }
        let colors = child(encoding, "color-palette").map_or_else(Vec::new, palette_colors);
        if members.is_empty() && colors.is_empty() && palette.is_empty() {
            continue;
        }
        let mut item = Object::new();
        item.insert("field".into(), json!(field));
        item.insert("type".into(), json!(attr(encoding, "type").trim()));
        if !palette.is_empty() {
            item.insert("palette".into(), json!(palette));
        }
        if !members.is_empty() {
            item.insert("map".into(), Value::Object(members));
        }
        if !colors.is_empty() {
            item.insert("colors".into(), json!(colors));
        }
        encodings.push(Value::Object(item));
    }
    encodings
}

fn axis_style<'a>(axis: &'a mut Object, field: &str) -> &'a mut Object {
    axis.entry(field)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("axis style")
}

fn axis_spaces<'a, 'input>(rule: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    elements(rule).filter(|n| tag(*n) == "encoding" && attr(*n, "attr") == "space")
}

fn axis_ranges(rule: Node<'_, '_>, axis: &mut Object) {
    for encoding in axis_spaces(rule).filter(|n| matches!(attr(*n, "class"), "" | "0")) {
        let field = attr(encoding, "field").trim();
        if field.is_empty() {
            continue;
        }
        if parse_bool(attr(encoding, "include-zero")) == Some(false) {
            axis_style(axis, field).insert("include_zero".into(), json!(false));
        }
        if attr(encoding, "range-type") == "independent" {
            axis_style(axis, field).insert("independent".into(), json!(true));
        }
        if attr(encoding, "range-type") != "fixed" {
            continue;
        }
        for (key, name) in [("start", "min"), ("end", "max")] {
            let limit = attr(encoding, name).trim().parse::<f64>();
            if let Some(limit) = limit.ok().filter(|limit| limit.is_finite()) {
                axis_style(axis, field).insert(key.into(), json!(limit));
            }
        }
    }
}

fn missing_values(rule: Node<'_, '_>, axis: &mut Object) {
    let shown = |field: &str, name: &str| {
        elements(rule)
            .filter(|n| tag(*n) == "format" && attr(*n, "attr") == name)
            .filter(|n| attr(*n, "field").trim() == field)
            .find_map(|n| parse_bool(attr(n, "value")))
    };
    let fields: Vec<&str> = elements(rule)
        .filter(|n| tag(*n) == "format" && attr(*n, "attr") == "omit-on-special")
        .map(|n| attr(n, "field").trim())
        .filter(|field| !field.is_empty())
        .collect();
    for field in fields {
        let Some(is_omitted) = shown(field, "omit-on-special") else {
            continue;
        };
        let missing = if !is_omitted {
            "zero"
        } else if shown(field, "break-on-special") == Some(false) {
            "connect"
        } else if shown(field, "show-null-value-warning") == Some(false) {
            "break"
        } else {
            "count"
        };
        axis_style(axis, field).insert("missing".into(), json!(missing));
    }
}

fn axis_directions(rule: Node<'_, '_>, axis: &mut Object) {
    for encoding in axis_spaces(rule) {
        let field = attr(encoding, "field").trim();
        if field.is_empty() || parse_bool(attr(encoding, "reverse")) != Some(true) {
            continue;
        }
        let (key, value) = match attr(encoding, "class") {
            "" | "0" => ("reversed", json!(attr(encoding, "scope"))),
            _ => ("reversed_second", json!(true)),
        };
        axis_style(axis, field)
            .entry(key)
            .and_modify(|known| {
                if *known != value {
                    *known = json!("");
                }
            })
            .or_insert(value);
    }
}

fn axis_formats(rule: Node<'_, '_>, axis: &mut Object) {
    for fmt in elements(rule).filter(|n| tag(*n) == "format") {
        let field = attr(fmt, "field").trim();
        if field.is_empty() || !matches!(attr(fmt, "class"), "" | "0") {
            continue;
        }
        let raw = attr(fmt, "value");
        let (key, value) = match attr(fmt, "attr") {
            "display" => ("show", parse_bool(raw).map(Value::from)),
            "title" => ("title", Some(json!(raw))),
            _ => continue,
        };
        if let Some(value) = value {
            axis_style(axis, field).insert(key.into(), value);
        }
    }
}

fn axis_numbers(rule: Node<'_, '_>, axis: &mut Object) {
    for fmt in elements(rule).filter(|n| tag(*n) == "format" && attr(*n, "attr") == "text-format") {
        let field = attr(fmt, "field").trim();
        if !field.is_empty() && matches!(attr(fmt, "class"), "" | "0") {
            axis_style(axis, field).insert("format".into(), json!(attr(fmt, "value")));
        }
    }
}

fn mark_formats<'a>(style: Node<'a, '_>, name: &str) -> impl Iterator<Item = &'a str> {
    elements(style)
        .filter(|n| tag(*n) == "style-rule" && attr(*n, "element") == "mark")
        .flat_map(elements)
        .filter(move |n| tag(*n) == "format" && attr(*n, "attr") == name)
        .map(|n| attr(n, "value"))
}

fn mark_color(style: Node<'_, '_>) -> Option<String> {
    mark_formats(style, "mark-color").find_map(clean_opaque_hex)
}

fn line_interpolation(style: Node<'_, '_>) -> Option<String> {
    mark_formats(style, "line-interpolation")
        .map(|value| value.trim().to_ascii_lowercase())
        .find(|value| !value.is_empty())
}

const SECTIONS: [(&str, &[&str]); 7] = [
    ("all", &["all"]),
    ("worksheet", &["worksheet", "table"]),
    ("dashboard", &["dashboard"]),
    ("dash_title", &["dash-title"]),
    ("dash_text", &["dash-text"]),
    ("title", &["title"]),
    ("cell", &["cell"]),
];

pub(crate) fn style_rules(style: Node<'_, '_>) -> Object {
    let mut out = Object::new();
    let rules = || elements(style).filter(|n| tag(*n) == "style-rule");
    for (name, listed) in SECTIONS {
        let mut section = Object::new();
        for rule in rules().filter(|rule| listed.contains(&attr(*rule, "element"))) {
            apply_rule_formats(rule, &mut section);
        }
        if !section.is_empty() {
            out.insert(name.into(), Value::Object(section));
        }
    }
    let mut axis = Object::new();
    for rule in rules().filter(|rule| attr(*rule, "element") == "axis") {
        axis_formats(rule, &mut axis);
        axis_directions(rule, &mut axis);
        axis_ranges(rule, &mut axis);
    }
    for rule in rules().filter(|rule| attr(*rule, "element") == "table") {
        missing_values(rule, &mut axis);
    }
    for rule in rules().filter(|rule| attr(*rule, "element") == "label") {
        axis_numbers(rule, &mut axis);
    }
    if !axis.is_empty() {
        out.insert("axis".into(), Value::Object(axis));
    }
    if let Some(color) = mark_color(style) {
        out.insert("mark_color".into(), json!(color));
    }
    let encodings = color_encodings(style);
    if !encodings.is_empty() {
        out.insert("color_encodings".into(), encodings.into());
    }
    out
}

fn pane_axis<'a>(pane: Node<'a, '_>) -> Option<&'a str> {
    [attr(pane, "y-axis-name"), attr(pane, "x-axis-name")]
        .into_iter()
        .map(str::trim)
        .find(|name| !name.is_empty())
}

fn drawn_panes<'a, 'input>(panes: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    let listed = move || elements(panes).filter(|n| tag(*n) == "pane");
    let has_axes = listed().any(|pane| pane_axis(pane).is_some());
    listed().filter(move |pane| pane_axis(*pane).is_some() == has_axes)
}

fn mark_labels(panes: Node<'_, '_>) -> Option<Value> {
    let shown: Vec<bool> = drawn_panes(panes)
        .map(|pane| {
            child(pane, "style").is_some_and(|style| {
                mark_formats(style, "mark-labels-show").any(|raw| parse_bool(raw) == Some(true))
            })
        })
        .collect();
    if shown.contains(&true) {
        let is_partial = shown.contains(&false);
        Some(json!(if is_partial { "some" } else { "all" }))
    } else {
        None
    }
}

fn line_type(table: Node<'_, '_>, panes: Node<'_, '_>) -> Option<Value> {
    let shared = child(table, "style").and_then(line_interpolation);
    let mut shapes: Vec<String> = Vec::new();
    for pane in drawn_panes(panes) {
        let mark = child(pane, "mark").map_or("", |n| attr(n, "class"));
        let is_automatic = mark.is_empty() || mark.eq_ignore_ascii_case("automatic");
        if !is_automatic
            && !["line", "area"]
                .iter()
                .any(|name| mark.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let shape = child(pane, "style")
            .and_then(line_interpolation)
            .or_else(|| shared.clone())
            .or_else(|| (!is_automatic).then(|| "linear".to_owned()));
        if let Some(shape) = shape
            && !shapes.contains(&shape)
        {
            shapes.push(shape);
        }
    }
    match shapes.as_slice() {
        [] => None,
        [shape] => (shape != "linear").then(|| json!(shape)),
        _ => Some(json!("mixed")),
    }
}

pub(crate) fn merge_panes(table: Node<'_, '_>, out: &mut Object) {
    let Some(panes) = child(table, "panes") else {
        return;
    };
    if let Some(shape) = line_type(table, panes) {
        out.insert("line_interpolation".into(), shape);
    }
    if let Some(shown) = mark_labels(panes) {
        out.insert("mark_labels".into(), shown);
    }
    let mut colors = Object::new();
    for pane in elements(panes).filter(|n| tag(*n) == "pane") {
        let Some(color) = child(pane, "style").and_then(mark_color) else {
            continue;
        };
        match pane_axis(pane) {
            Some(axis) => colors.insert(axis.into(), json!(color)),
            None => out.insert("mark_color".into(), json!(color)),
        };
    }
    if !colors.is_empty() {
        out.insert("pane_colors".into(), Value::Object(colors));
    }
}

pub(crate) fn palettes(preferences: Node<'_, '_>) -> Vec<Value> {
    elements(preferences)
        .filter(|n| tag(*n) == "color-palette")
        .filter_map(|palette| {
            let name = attr(palette, "name").trim();
            let colors = palette_colors(palette);
            (!name.is_empty() && !colors.is_empty())
                .then(|| json!({"name": name, "colors": colors}))
        })
        .collect()
}

pub(crate) fn root_background(dashboard: Node<'_, '_>) -> Option<Value> {
    let zones = child(dashboard, "zones")?;
    let root = elements(zones).find(|n| tag(*n) == "zone")?;
    zone_style(root)?.remove("background_color")
}
