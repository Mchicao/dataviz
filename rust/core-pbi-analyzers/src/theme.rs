use std::collections::HashSet;

use serde_json::{Map, Value, json};

pub const MAX_THEME_CANDIDATES: usize = 4;
const MAX_DATA_COLORS: usize = 64;
const MAX_VISUAL_STYLES: usize = 128;
const MAX_COLOR_TEXT: usize = 64;
const TEXT_BOX_SIZE_PT: f64 = 10.5;
const MAX_TRANSPARENCY_TEXT: usize = 32;
const MAX_NAME_LEN: usize = 128;
const MAX_INLINE_MEASURES: usize = 8;

const COLOR_KEYS: [&str; 12] = [
    "background",
    "foreground",
    "secondaryBackground",
    "backgroundLight",
    "backgroundNeutral",
    "backgroundDark",
    "tableAccent",
    "foregroundNeutralSecondary",
    "foregroundNeutralTertiary",
    "minimum",
    "center",
    "maximum",
];

fn unquote(raw: &str) -> String {
    raw.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(raw)
        .replace("''", "'")
}

fn bounded_text(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && trimmed.len() <= max_len).then(|| trimmed.to_owned())
}

fn color_value(color: &Value) -> Option<Value> {
    let inner = color.get("solid").and_then(|s| s.get("color"))?;
    if let Some(text) = inner.as_str() {
        return bounded_text(text, MAX_COLOR_TEXT).map(Value::String);
    }
    let expr = inner.get("expr")?;
    if let Some(raw) = expr
        .get("Literal")
        .and_then(|l| l.get("Value"))
        .and_then(Value::as_str)
    {
        return bounded_text(&unquote(raw), MAX_COLOR_TEXT).map(Value::String);
    }
    let theme = expr.get("ThemeDataColor")?;
    let id = theme.get("ColorId")?.as_u64()?;
    let percent = theme
        .get("Percent")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    Some(json!({"ColorId": id, "Percent": percent}))
}

fn raw_show(value: &Value) -> Option<Value> {
    if let Some(flag) = value.as_bool() {
        return Some(Value::Bool(flag));
    }
    value
        .pointer("/expr/Literal/Value")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "true" | "false"))
        .map(|s| Value::String(s.to_owned()))
}

fn raw_transparency(value: &Value) -> Option<Value> {
    if let Some(number) = value.as_f64().filter(|n| n.is_finite()) {
        return Some(json!(number.clamp(0.0, 100.0)));
    }
    value
        .pointer("/expr/Literal/Value")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= MAX_TRANSPARENCY_TEXT)
        .map(|s| Value::String(s.to_owned()))
}

pub fn visual_payload(config: &Value) -> Option<Value> {
    let objects = if config["singleVisual"].is_null() {
        &config["singleVisualGroup"]["objects"]
    } else {
        &config["singleVisual"]["vcObjects"]
    };
    background_payload(&objects["background"][0]["properties"], true)
}

pub fn background_payload(properties: &Value, include_show: bool) -> Option<Value> {
    let obj = properties.as_object()?;
    let mut out = Map::new();
    if include_show && let Some(show) = obj.get("show").and_then(raw_show) {
        out.insert("show".to_owned(), show);
    }
    if let Some(color) = obj.get("color").and_then(color_value) {
        out.insert("color".to_owned(), color);
    }
    if let Some(transparency) = obj.get("transparency").and_then(raw_transparency) {
        out.insert("transparency".to_owned(), transparency);
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn merge_bg_rule(rules: &mut Map<String, Value>, key: &str, entry: &Value, include_show: bool) {
    let Some(Value::Object(patch)) = background_payload(entry, include_show) else {
        return;
    };
    let target = rules
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(map) = target.as_object_mut() {
        map.extend(patch);
    }
}

fn text_properties(props: &Value, out: &mut Map<String, Value>) {
    let literal = |key: &str| {
        let value = &props[key];
        value
            .as_str()
            .or_else(|| value.pointer("/expr/Literal/Value")?.as_str())
            .filter(|s| s.len() <= 256)
            .map(|s| unquote(s).to_ascii_lowercase())
    };
    if let Some(color) = color_value(&props["fontColor"]) {
        out.insert("text_color".into(), color);
    }
    if let Some(size) = props["fontSize"]
        .as_f64()
        .or_else(|| {
            let raw = literal("fontSize")?;
            let scale = if raw.ends_with("px") { 0.75 } else { 1.0 };
            Some(
                raw.trim_end_matches("pt")
                    .trim_end_matches("px")
                    .trim_end_matches(['d', 'l', 'm'])
                    .parse::<f64>()
                    .ok()?
                    * scale,
            )
        })
        .filter(|s| (1.0..=400.0).contains(s))
    {
        out.insert("font_size_pt".into(), json!(size));
    }
    if let Some(family) = literal("fontFamily") {
        out.insert("bold".into(), json!(family.contains("bold")));
    }
    for (source, key, yes) in [
        ("fontWeight", "bold", "bold"),
        ("fontStyle", "italic", "italic"),
    ] {
        if let Some(value) = literal(source) {
            out.insert(key.into(), json!(value == yes));
        }
        if let Some(value) = raw_show(&props[key]) {
            out.insert(key.into(), json!(value == true || value == "true"));
        }
    }
    for key in [
        "alignment",
        "horizontalAlignment",
        "horizontalTextAlignment",
    ] {
        if let Some(align) =
            literal(key).filter(|s| matches!(s.as_str(), "left" | "center" | "right"))
        {
            out.insert("text_align".into(), json!(align));
        }
    }
    if let Some(align) =
        literal("verticalAlignment").filter(|s| matches!(s.as_str(), "top" | "middle" | "bottom"))
    {
        out.insert("vertical_align".into(), json!(align));
    }
}

fn container_title_properties(single: &Value) -> &Value {
    let container = single
        .get("vcObjects")
        .unwrap_or(&single["visualContainerObjects"]);
    &container["title"][0]["properties"]
}

struct InlineMeasure<'a> {
    entity: &'a str,
    property: &'a str,
    raw_format: Option<&'a str>,
}

impl InlineMeasure<'_> {
    fn to_value(&self) -> Value {
        let mut inline = json!({"entity": self.entity, "property": self.property});
        if let Some(raw) = self.raw_format {
            inline["format_string"] = unquote(raw).into();
        }
        inline
    }
}

fn has_only_keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().all(|key| allowed.contains(&key.as_str())))
}

fn only_item(value: &Value) -> Option<&Value> {
    match value.as_array()?.as_slice() {
        [item] => Some(item),
        _ => None,
    }
}

fn filled_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

struct InlineRank<'a> {
    entity: &'a str,
    key: &'a str,
    column: Option<&'a str>,
    measure_entity: &'a str,
    measure: &'a str,
    direction: &'static str,
    raw_format: Option<&'a str>,
}

enum InlineValue<'a> {
    Measure(InlineMeasure<'a>),
    Ranked(InlineRank<'a>),
}

impl InlineValue<'_> {
    fn to_value(&self) -> Value {
        match self {
            Self::Measure(measure) => measure.to_value(),
            Self::Ranked(rank) => {
                let mut value = json!({"entity": rank.entity, "key": rank.key,
                    "measure_entity": rank.measure_entity, "measure": rank.measure,
                    "direction": rank.direction});
                if let Some(column) = rank.column {
                    value["column"] = json!(column);
                }
                if let Some(raw) = rank.raw_format {
                    value["format_string"] = json!(unquote(raw));
                }
                value
            }
        }
    }

    fn reference(&self, position: usize) -> (String, Value) {
        match self {
            Self::Measure(measure) => (
                "measure_ref".into(),
                json!(format!("measure:{}", measure.property)),
            ),
            Self::Ranked(_) => (
                "value_ref".into(),
                json!(format!("field:__inline_{position}")),
            ),
        }
    }
}

fn inline_values(single: &Value) -> Option<Vec<InlineValue<'_>>> {
    if single["visualType"] != "textbox" {
        return None;
    }
    let objects = &single["objects"];
    only_item(&objects["general"])?;
    let text = crate::pbix::text_box(single)?;
    let mut runs = Vec::new();
    for line in &text.lines {
        for run in line.paragraph["textRuns"].as_array().into_iter().flatten() {
            if run.get("cases").is_some() {
                return None;
            }
            if !run["value"].is_string() {
                runs.push(run);
            }
        }
    }
    let entries = objects["values"].as_array()?;
    if runs.len() > MAX_INLINE_MEASURES
        || runs.len() > entries.len()
        || (runs.len() != entries.len() && !text.omits_lines)
    {
        return None;
    }
    let mut values = Vec::<InlineValue<'_>>::new();
    for run in runs {
        let selector = &run["value"]["selector"];
        let mut matching = entries
            .iter()
            .filter(|entry| entry["selector"] == *selector);
        let entry = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let value = inline_value(run, entry)?;
        if let InlineValue::Measure(measure) = &value
            && values.iter().any(|known| {
                matches!(known, InlineValue::Measure(known)
                    if known.property.eq_ignore_ascii_case(measure.property))
            })
        {
            return None;
        }
        values.push(value);
    }
    Some(values)
}

fn inline_value<'a>(run: &Value, entry: &'a Value) -> Option<InlineValue<'a>> {
    let shown = &run["value"];
    let selector = &shown["selector"];
    filled_text(&selector["id"])?;
    let properties = &entry["properties"];
    let expr = &properties["expr"]["expr"];
    let aggregation = &expr["Aggregation"];
    let column = &aggregation["Expression"]["Column"];
    let subquery = &column["Expression"]["Subquery"];
    let query = &subquery["Query"];
    let has_known_shape = has_only_keys(run, &["value", "textStyle"])
        && has_only_keys(shown, &["propertyIdentifier", "selector"])
        && shown["propertyIdentifier"] == json!({"objectName": "values", "propertyName": "expr"})
        && has_only_keys(selector, &["id"])
        && has_only_keys(entry, &["properties", "selector"])
        && entry["selector"] == *selector
        && has_only_keys(properties, &["expr", "formatString"])
        && properties.get("formatString").is_none_or(|format| {
            format
                .pointer("/expr/Literal/Value")
                .is_some_and(Value::is_string)
        })
        && has_only_keys(&properties["expr"], &["expr"])
        && has_only_keys(expr, &["Aggregation", "Annotations"])
        && has_only_keys(aggregation, &["Expression", "Function"])
        && aggregation["Function"].as_u64() == Some(3)
        && has_only_keys(&aggregation["Expression"], &["Column"])
        && has_only_keys(column, &["Expression", "Property"])
        && has_only_keys(&column["Expression"], &["Subquery"])
        && has_only_keys(subquery, &["Query"])
        && query["Version"].as_u64() == Some(2);
    if !has_known_shape {
        return None;
    }
    let shown = filled_text(&column["Property"])?;
    let raw_format = properties
        .pointer("/formatString/expr/Literal/Value")
        .and_then(Value::as_str)
        .filter(|raw| raw.len() <= 256);
    if has_only_keys(query, &["Version", "From", "Select"]) {
        return inline_measure(query, shown, raw_format).map(InlineValue::Measure);
    }
    let rank = inline_rank(query, shown, raw_format)?;
    (rank.column.is_none() || properties.get("formatString").is_none())
        .then_some(InlineValue::Ranked(rank))
}

fn inline_measure<'a>(
    query: &'a Value,
    shown: &str,
    raw_format: Option<&'a str>,
) -> Option<InlineMeasure<'a>> {
    let source = only_item(&query["From"])?;
    let selected = only_item(&query["Select"])?;
    let measure = &selected["Measure"];
    let alias = crate::pbix::alias(&source["Name"])?;
    let is_direct = has_only_keys(source, &["Name", "Entity", "Type"])
        && source
            .get("Type")
            .is_none_or(|kind| kind.as_u64() == Some(0))
        && has_only_keys(selected, &["Measure", "Name", "NativeReferenceName"])
        && filled_text(&selected["Name"])? == shown
        && has_only_keys(measure, &["Expression", "Property"])
        && measure["Expression"] == json!({"SourceRef": {"Source": alias}});
    if !is_direct {
        return None;
    }
    Some(InlineMeasure {
        entity: filled_text(&source["Entity"])?,
        property: filled_text(&measure["Property"])?,
        raw_format,
    })
}

type Property<'a> = (&'a str, &'a str);

#[derive(Default)]
struct Sources<'a> {
    entities: Vec<(&'a str, &'a str, bool)>,
    subquery: Option<(&'a str, &'a Value)>,
}

impl<'a> Sources<'a> {
    fn read(from: &'a Value) -> Option<Self> {
        let mut sources = Self::default();
        for source in from.as_array()? {
            let alias = crate::pbix::alias(&source["Name"])?;
            let is_repeated = sources.entities.iter().any(|(known, ..)| *known == alias)
                || sources.subquery.is_some_and(|(known, _)| known == alias);
            if is_repeated {
                return None;
            }
            if source.get("Entity").is_some() {
                let is_table = has_only_keys(source, &["Name", "Entity", "Type"])
                    && source
                        .get("Type")
                        .is_none_or(|kind| kind.as_u64() == Some(0));
                if !is_table {
                    return None;
                }
                let entity = filled_text(&source["Entity"])?;
                sources.entities.push((alias, entity, false));
            } else {
                let subquery = &source["Expression"]["Subquery"];
                let is_subquery = has_only_keys(source, &["Name", "Expression", "Type"])
                    && source["Type"].as_u64() == Some(2)
                    && has_only_keys(&source["Expression"], &["Subquery"])
                    && has_only_keys(subquery, &["Query"])
                    && sources.subquery.is_none();
                if !is_subquery {
                    return None;
                }
                sources.subquery = Some((alias, &subquery["Query"]));
            }
        }
        Some(sources)
    }

    fn property(&mut self, expression: &'a Value, kind: &str) -> Option<Property<'a>> {
        let found = &expression[kind];
        let source = &found["Expression"]["SourceRef"];
        if !has_only_keys(found, &["Expression", "Property"])
            || !has_only_keys(&found["Expression"], &["SourceRef"])
            || !has_only_keys(source, &["Source"])
        {
            return None;
        }
        let alias = crate::pbix::alias(&source["Source"])?;
        let (_, entity, is_used) = self
            .entities
            .iter_mut()
            .find(|(known, ..)| *known == alias)?;
        *is_used = true;
        Some((entity, filled_text(&found["Property"])?))
    }

    fn order(&mut self, orders: &'a Value) -> Option<(Property<'a>, &'static str)> {
        let order = only_item(orders)?;
        if !has_only_keys(order, &["Direction", "Expression"])
            || !has_only_keys(&order["Expression"], &["Measure"])
        {
            return None;
        }
        let direction = match order["Direction"].as_u64()? {
            1 => "asc",
            2 => "desc",
            _ => return None,
        };
        Some((self.property(&order["Expression"], "Measure")?, direction))
    }

    fn are_all_used(&self) -> bool {
        self.entities.iter().all(|(_, _, is_used)| *is_used)
    }
}

fn first_group(query: &Value) -> Option<(Property<'_>, Property<'_>, &'static str)> {
    let has_known_shape = has_only_keys(query, &["Version", "From", "Select", "OrderBy", "Top"])
        && query["Version"].as_u64() == Some(2)
        && query["Top"].as_u64() == Some(1);
    if !has_known_shape {
        return None;
    }
    let mut sources = Sources::read(&query["From"])?;
    let selected = only_item(&query["Select"])?;
    filled_text(&selected["Name"])?;
    if sources.subquery.is_some()
        || !has_only_keys(selected, &["Column", "Name", "NativeReferenceName"])
    {
        return None;
    }
    let key = sources.property(selected, "Column")?;
    let (measure, direction) = sources.order(&query["OrderBy"])?;
    sources.are_all_used().then_some((key, measure, direction))
}

fn inline_rank<'a>(
    query: &'a Value,
    shown: &str,
    raw_format: Option<&'a str>,
) -> Option<InlineRank<'a>> {
    if !has_only_keys(query, &["Version", "From", "Select", "Where", "OrderBy"]) {
        return None;
    }
    let mut sources = Sources::read(&query["From"])?;
    let (subquery, inner) = sources.subquery?;
    let (key, measure, direction) = first_group(inner)?;
    let filter = only_item(&query["Where"])?;
    let condition = &filter["Condition"]["In"];
    let filtered = only_item(&condition["Expressions"])?;
    let is_member_filter = has_only_keys(filter, &["Condition"])
        && has_only_keys(&filter["Condition"], &["In"])
        && has_only_keys(condition, &["Expressions", "Table"])
        && condition["Table"] == json!({"SourceRef": {"Source": subquery}})
        && has_only_keys(filtered, &["Column"])
        && sources.property(filtered, "Column")? == key;
    let is_ordered = query.get("OrderBy").is_some();
    if !is_member_filter
        || (is_ordered && sources.order(&query["OrderBy"])? != (measure, direction))
    {
        return None;
    }
    let mut names = Vec::new();
    let mut target = None;
    let (mut other_columns, mut other_measures) = (false, false);
    for selected in query["Select"].as_array()? {
        let name = filled_text(&selected["Name"])?;
        let kind = ["Column", "Measure"]
            .into_iter()
            .find(|kind| selected.get(kind).is_some())?;
        if names.contains(&name) || !has_only_keys(selected, &[kind, "Name", "NativeReferenceName"])
        {
            return None;
        }
        names.push(name);
        let property = sources.property(selected, kind)?;
        if kind == "Column" && property.0 != key.0 {
            return None;
        }
        if name == shown {
            target = Some((kind, property));
        } else if kind == "Column" {
            other_columns = true;
        } else {
            other_measures = true;
        }
    }
    let column = match target? {
        ("Column", (_, column)) => {
            if (other_columns && column == key.1) || (other_measures && !is_ordered) {
                return None;
            }
            Some(column)
        }
        (_, property) => {
            if property != measure || other_columns {
                return None;
            }
            None
        }
    };
    sources.are_all_used().then_some(InlineRank {
        entity: key.0,
        key: key.1,
        column,
        measure_entity: measure.0,
        measure: measure.1,
        direction,
        raw_format,
    })
}

fn styled_paragraphs(single: &Value, values: &[InlineValue<'_>]) -> Option<Vec<Value>> {
    crate::pbix::text_box_title(single)?;
    let title_props = container_title_properties(single);
    let mut styles = Vec::<Map<String, Value>>::new();
    let mut lines = Vec::new();
    let mut remaining = (1..).zip(values);
    for source in crate::pbix::text_box(single)?.lines {
        let heading = source.paragraph.is_null();
        let line_props = if heading {
            title_props
        } else {
            source.paragraph
        };
        let mut line = Map::new();
        text_properties(line_props, &mut line);
        let mut runs = Vec::new();
        for (run, text) in source.runs {
            let visible = !text.trim().is_empty();
            let is_heading_run = heading && run.is_null();
            let run_props = if is_heading_run {
                title_props
            } else {
                &run["textStyle"]
            };
            let mut style = Map::new();
            text_properties(run_props, &mut style);
            let heading_color = is_heading_run.then(|| style.remove("text_color")).flatten();
            style.retain(|key, _| matches!(key.as_str(), "font_size_pt" | "bold" | "italic"));
            style
                .entry("font_size_pt")
                .or_insert_with(|| json!(TEXT_BOX_SIZE_PT));
            if run["textStyle"]["textDecoration"] == "underline" {
                style.insert("underline".into(), json!(true));
            }
            if let Some(color) = heading_color {
                style.insert("color".into(), color);
            } else if !is_heading_run
                && let Some(color) = run["textStyle"]["color"]
                    .as_str()
                    .and_then(|color| bounded_text(color, MAX_COLOR_TEXT))
            {
                style.insert("color".into(), json!(color));
            }
            if visible && !styles.contains(&style) {
                styles.push(style.clone());
            }
            style.insert("text".into(), Value::String(text.into_owned()));
            if run["value"].is_object()
                && let Some((position, value)) = remaining.next()
            {
                style.extend([value.reference(position)]);
            }
            runs.push(Value::Object(style));
        }
        let mut shown = Map::from_iter([("runs".to_owned(), Value::Array(runs))]);
        if let Some(align) = line.remove("text_align") {
            shown.insert("align".into(), align);
        }
        lines.push(Value::Object(shown));
    }
    (!values.is_empty() || styles.len() > 1).then_some(lines)
}

pub fn text_style(single: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let objects = &single["objects"];
    let kind = single["visualType"].as_str();
    if kind == Some("textbox")
        || (kind == Some("aiNarratives") && crate::pbix::text_box(single).is_some())
    {
        let mut weights = std::collections::HashMap::<String, usize>::new();
        let (mut longest, mut most) = (0, 0);
        let mut color = None;
        for paragraph in objects["general"][0]["properties"]["paragraphs"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for run in paragraph["textRuns"].as_array().into_iter().flatten() {
                let text = crate::pbix::clean_run_text(run["value"].as_str().unwrap_or_default());
                let len = text.trim().chars().count();
                if len == 0 {
                    continue;
                }
                let style = &run["textStyle"];
                if len > longest {
                    longest = len;
                    out.clear();
                    text_properties(style, &mut out);
                    text_properties(paragraph, &mut out);
                }
                if let Some(hex) = style["color"]
                    .as_str()
                    .and_then(|s| bounded_text(s, MAX_COLOR_TEXT))
                {
                    let weight = weights.entry(hex.to_ascii_uppercase()).or_default();
                    *weight += len;
                    if *weight > most {
                        most = *weight;
                        color = Some(hex);
                    }
                }
            }
        }
        if let Some(hex) = color {
            out.insert("text_color".into(), json!(hex));
        }
        let values = inline_values(single).unwrap_or_default();
        if let Some(paragraphs) = styled_paragraphs(single, &values) {
            let first = paragraphs
                .iter()
                .filter_map(|paragraph| paragraph["runs"].as_array())
                .flatten()
                .find(|run| {
                    run["text"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                });
            for (key, source) in [
                ("text_color", "color"),
                ("font_size_pt", "font_size_pt"),
                ("bold", "bold"),
                ("italic", "italic"),
            ] {
                out.remove(key);
                if let Some(value) = first.and_then(|run| run.get(source)) {
                    out.insert(key.into(), value.clone());
                }
            }
            out.insert("paragraphs".into(), Value::Array(paragraphs));
            let is_ranked = values
                .iter()
                .any(|value| matches!(value, InlineValue::Ranked(_)));
            match values.as_slice() {
                [] => {}
                [measure] if !is_ranked => {
                    out.insert("inline_measure".into(), measure.to_value());
                }
                several => {
                    let inline = several.iter().map(InlineValue::to_value).collect();
                    let key = if is_ranked {
                        "inline_values"
                    } else {
                        "inline_measures"
                    };
                    out.insert(key.into(), Value::Array(inline));
                }
            }
            if !values.is_empty()
                && crate::pbix::text_box(single).is_some_and(|text| text.omits_lines)
            {
                out.insert("omitted_text".into(), json!(true));
            }
        }
    } else if kind == Some("actionButton") {
        for entry in objects["text"].as_array().into_iter().flatten() {
            if entry.get("selector").is_none() || entry["selector"]["id"] == "default" {
                text_properties(&entry["properties"], &mut out);
            }
        }
    } else {
        let props = container_title_properties(single);
        if props.is_object() && props["show"]["expr"]["Literal"]["Value"] != "false" {
            text_properties(props, &mut out);
        }
    }
    if matches!(kind, Some("textbox" | "aiNarratives"))
        && crate::pbix::text_box(single).is_some_and(|text| text.has_calculated_values)
    {
        out.insert("calculated_text".into(), json!(true));
    }
    out
}

fn apply_theme_doc(
    doc: &Value,
    colors: &mut Map<String, Value>,
    data_colors: &mut Vec<Value>,
    rules: &mut Map<String, Value>,
    text_rules: &mut Map<String, Value>,
) {
    let Some(obj) = doc.as_object() else {
        return;
    };
    for key in COLOR_KEYS {
        if let Some(raw) = obj
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| bounded_text(s, MAX_COLOR_TEXT))
        {
            colors.insert(key.to_owned(), Value::String(raw));
        }
    }
    if let Some(items) = obj.get("dataColors").and_then(Value::as_array) {
        data_colors.resize(
            data_colors.len().max(items.len().min(MAX_DATA_COLORS)),
            Value::Null,
        );
        for (slot, item) in data_colors.iter_mut().zip(items) {
            *slot = item
                .as_str()
                .and_then(|s| bounded_text(s, MAX_COLOR_TEXT))
                .map_or(Value::Null, Value::String);
        }
    }
    if let Some(styles) = obj.get("visualStyles").and_then(Value::as_object) {
        for (visual_type, presets) in styles.iter().take(MAX_VISUAL_STYLES) {
            if visual_type.is_empty() || visual_type.len() > MAX_NAME_LEN {
                continue;
            }
            let Some(star) = presets.get("*").and_then(Value::as_object) else {
                continue;
            };
            if let Some(entry) = star.get("background").and_then(|v| v.get(0)) {
                merge_bg_rule(rules, visual_type, entry, visual_type != "page");
            }
            let key = if visual_type == "actionButton" {
                "text"
            } else {
                "title"
            };
            if let Some(entry) = star.get(key).and_then(|v| v.get(0)) {
                let mut patch = Map::new();
                text_properties(entry, &mut patch);
                if !patch.is_empty()
                    && let Value::Object(target) =
                        text_rules.entry(visual_type).or_insert_with(|| json!({}))
                {
                    target.extend(patch);
                }
            }
            if visual_type == "page"
                && let Some(entry) = star.get("outspace").and_then(|v| v.get(0))
            {
                merge_bg_rule(rules, "page_outspace", entry, false);
            }
        }
    }
}

fn safe_relative(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains(':')
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn theme_candidates(resource_packages: &Value, ref_obj: &Value) -> Vec<String> {
    let Some(ref_name) = ref_obj.get("name").and_then(Value::as_str) else {
        return Vec::new();
    };
    if ref_name.is_empty() || ref_name.len() > MAX_NAME_LEN {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |candidates: &mut Vec<String>, raw: &str| {
        if candidates.len() >= MAX_THEME_CANDIDATES {
            return;
        }
        if let Some(rel) = safe_relative(raw)
            && seen.insert(rel.to_ascii_lowercase())
        {
            candidates.push(rel);
        }
    };
    let suffix = format!("/{ref_name}.json");
    let exact_json = format!("{ref_name}.json");
    if let Some(packages) = resource_packages.as_array() {
        for entry in packages {
            if candidates.len() >= MAX_THEME_CANDIDATES {
                break;
            }
            let pkg = entry.get("resourcePackage").unwrap_or(entry);
            let Some(pkg_name) = pkg.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(items) = pkg.get("items").and_then(Value::as_array) else {
                continue;
            };
            for item in items {
                if candidates.len() >= MAX_THEME_CANDIDATES {
                    break;
                }
                let item_name = item.get("name").and_then(Value::as_str).unwrap_or("");
                let Some(item_path) = item.get("path").and_then(Value::as_str) else {
                    continue;
                };
                if pkg_name.len() <= 128
                    && item_path.len() <= 1024
                    && (item_name == ref_name
                        || item_path == ref_name
                        || item_path == exact_json
                        || item_path.ends_with(&suffix))
                {
                    push_unique(&mut candidates, &format!("{pkg_name}/{item_path}"));
                }
            }
        }
    }
    let ref_type = ref_obj.get("type");
    if ref_type.is_some_and(|v| v == 2 || v.as_str() == Some("SharedResources")) {
        push_unique(
            &mut candidates,
            &format!("SharedResources/BaseThemes/{ref_name}.json"),
        );
        push_unique(
            &mut candidates,
            &format!("SharedResources/BuiltInThemes/{ref_name}.json"),
        );
    } else if ref_type.is_some_and(|v| v == 1 || v.as_str() == Some("RegisteredResources")) {
        push_unique(&mut candidates, &format!("RegisteredResources/{ref_name}"));
        if !ref_name.to_ascii_lowercase().ends_with(".json") {
            push_unique(
                &mut candidates,
                &format!("RegisteredResources/{ref_name}.json"),
            );
        }
    }
    candidates
}

pub fn merge_report_theme(
    base_name: Option<&str>,
    base_doc: Option<&Value>,
    custom_doc: Option<&Value>,
) -> Option<Value> {
    if base_name.is_none() && base_doc.is_none() && custom_doc.is_none() {
        return None;
    }
    let mut colors = Map::new();
    let mut data_colors = Vec::new();
    let mut rules = Map::new();
    let mut text_rules = Map::new();
    if let Some(doc) = base_doc {
        apply_theme_doc(
            doc,
            &mut colors,
            &mut data_colors,
            &mut rules,
            &mut text_rules,
        );
    }
    if let Some(doc) = custom_doc {
        apply_theme_doc(
            doc,
            &mut colors,
            &mut data_colors,
            &mut rules,
            &mut text_rules,
        );
    }
    let mut out = Map::new();
    if !text_rules.is_empty() {
        out.insert("visual_text".into(), Value::Object(text_rules));
    }
    if let Some(name) = base_name.filter(|s| !s.is_empty() && s.len() <= MAX_NAME_LEN) {
        out.insert("base_name".to_owned(), Value::String(name.to_owned()));
    }
    if !colors.is_empty() {
        out.insert("colors".to_owned(), Value::Object(colors));
    }
    if !data_colors.is_empty() {
        out.insert("data_colors".to_owned(), Value::Array(data_colors));
    }
    if !rules.is_empty() {
        out.insert("visual_backgrounds".to_owned(), Value::Object(rules));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

pub fn read_report_theme<F>(
    collection: &Value,
    resource_packages: &Value,
    require_doc: bool,
    mut load_path: F,
) -> Option<Value>
where
    F: FnMut(&str) -> Option<Value>,
{
    if !collection.is_object() {
        return None;
    }
    let base_ref = collection.get("baseTheme");
    let custom_ref = collection.get("customTheme");
    let base_name = base_ref.and_then(|v| v.get("name")).and_then(Value::as_str);
    let mut seen = HashSet::new();
    let mut paths = |reference: Option<&Value>| {
        let remaining = MAX_THEME_CANDIDATES - seen.len();
        reference
            .into_iter()
            .flat_map(|r| theme_candidates(resource_packages, r))
            .filter(|path| seen.insert(path.to_ascii_lowercase()))
            .take(remaining)
            .collect::<Vec<_>>()
    };
    let mut read = |paths: Vec<String>| {
        paths
            .into_iter()
            .find_map(|path| load_path(&path).filter(Value::is_object))
    };
    let base_doc = read(paths(base_ref));
    let custom_doc = read(paths(custom_ref));
    if require_doc && base_doc.is_none() && custom_doc.is_none() {
        return None;
    }
    merge_report_theme(base_name, base_doc.as_ref(), custom_doc.as_ref())
}

#[cfg(test)]
mod ranked_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_with_several_styles_starts_from_its_first_run() {
        let single = json!({"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":[{
            "horizontalTextAlignment":"right","textRuns":[
                {"value":"abc","textStyle":{"color":"#AABBCC"}},
                {"value":"12345","textStyle":{"color":"#112233","fontSize":"16px","fontWeight":"bold","fontStyle":"italic","textDecoration":"underline"}},
                {"value":"def","textStyle":{"color":"#aabbcc"}}
            ]
        }]}}]}});
        assert_eq!(
            Value::Object(text_style(&single)),
            json!({"text_color":"#AABBCC","font_size_pt":10.5,"text_align":"right","paragraphs":[{"align":"right","runs":[
                {"text":"abc","color":"#AABBCC","font_size_pt":10.5},
                {"text":"12345","color":"#112233","font_size_pt":12.0,"bold":true,"italic":true,"underline":true},
                {"text":"def","color":"#aabbcc","font_size_pt":10.5}
            ]}]})
        );
        assert_eq!(
            crate::visual_title(&single, "textbox").as_deref(),
            Some("abc12345def")
        );
    }

    #[test]
    fn a_text_box_keeps_its_words_around_calculated_values() {
        let value = json!({"value":{"propertyIdentifier":{"objectName":"values","propertyName":"expr"},"selector":{"id":"Value"}}});
        let choice =
            json!({"cases":[{"textRuns":[{"value":"At "}]}],"defaultCase":{"textRuns":[]}});
        let boxed = |paragraphs: Value| json!({"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":paragraphs}}]}});
        let single = boxed(json!([
            {"textRuns":[choice]},
            {"textRuns":[value, {"value":" had the highest rate at "}, value]},
            {"textRuns":[]},
            {"textRuns":[{"value":"Last month","textStyle":{"fontWeight":"bold"}}]}
        ]));
        assert_eq!(
            crate::visual_title(&single, "textbox").as_deref(),
            Some("… had the highest rate at …\n\nLast month")
        );
        let style = text_style(&single);
        assert_eq!(style["calculated_text"], true);
        assert_eq!(style["paragraphs"].as_array().unwrap().len(), 3);
        let mut titled = single.clone();
        titled["vcObjects"] = json!({"title":[{"properties":{
            "show":{"expr":{"Literal":{"Value":"true"}}},"text":{"expr":{"Literal":{"Value":"'Rates'"}}}
        }}]});
        assert_eq!(
            crate::visual_title(&titled, "textbox").as_deref(),
            Some("Rates\n… had the highest rate at …\n\nLast month")
        );
        for only_values in [
            json!([{"textRuns":[value]}]),
            json!([{"textRuns":[choice]}]),
        ] {
            let single = boxed(only_values);
            assert_eq!(crate::visual_title(&single, "textbox"), None);
            assert!(text_style(&single).get("calculated_text").is_none());
        }
        let plain = boxed(json!([{"textRuns":[{"value":"Plain"}]}]));
        assert!(text_style(&plain).get("calculated_text").is_none());
    }

    #[test]
    fn calculated_text_keeps_heading_style_and_strips_editor_anchors() {
        let value = json!({"value":{"propertyIdentifier":{"objectName":"values","propertyName":"expr"},"selector":{"id":"Value"}}});
        let choice =
            json!({"cases":[{"textRuns":[{"value":"At "}]}],"defaultCase":{"textRuns":[]}});
        let single = json!({
            "visualType": "textbox",
            "vcObjects": {"title": [{"properties": {
                "show": {"expr": {"Literal": {"Value": "true"}}},
                "text": {"expr": {"Literal": {"Value": "'Rates'"}}},
                "fontColor": {"solid": {"color": {"expr": {"ThemeDataColor": {"ColorId": 3, "Percent": 0}}}}},
                "fontSize": {"expr": {"Literal": {"Value": "10D"}}},
                "alignment": {"expr": {"Literal": {"Value": "'Center'"}}}
            }}]},
            "objects": {"general": [{"properties": {"paragraphs": [
                {"textRuns": [choice, {"value": "\u{feff}\u{feff}"}]},
                {"textRuns": [value, {"value": " led at "}, value]},
                {"textRuns": [{"value": "\u{feff}\u{feff}", "textStyle": {"fontWeight": "bold", "color": "#252423"}}]},
                {"textRuns": [
                    {"value": "Top group was \u{feff}\u{feff}", "textStyle": {"fontFamily": "Segoe UI Semibold", "fontSize": "13.3333px", "color": "#252423"}},
                    value
                ]}
            ]}}]}
        });
        assert_eq!(
            crate::visual_title(&single, "textbox").as_deref(),
            Some("Rates\n… led at …\n\nTop group was …")
        );
        let style = text_style(&single);
        assert_eq!(style["calculated_text"], true);
        assert_eq!(style["text_color"], json!({"ColorId": 3, "Percent": 0.0}));
        assert_eq!(style["font_size_pt"], json!(10.0));
        assert!(style.get("bold").is_none());
        let paragraphs = style["paragraphs"].as_array().unwrap();
        assert_eq!(paragraphs.len(), 4);
        assert_eq!(
            paragraphs[0],
            json!({"align": "center", "runs": [{"text": "Rates", "font_size_pt": 10.0, "color": {"ColorId": 3, "Percent": 0.0}}]})
        );
        assert_eq!(
            paragraphs[1]["runs"],
            json!([
                {"text": "…", "font_size_pt": 10.5},
                {"text": " led at ", "font_size_pt": 10.5},
                {"text": "…", "font_size_pt": 10.5}
            ])
        );
        assert_eq!(paragraphs[2]["runs"][0]["text"], json!(""));
        assert_eq!(paragraphs[3]["runs"][0]["text"], json!("Top group was "));
        assert_eq!(paragraphs[3]["runs"][0]["bold"], json!(true));
        assert_eq!(paragraphs[3]["runs"][0]["color"], json!("#252423"));

        let mut narrative = single;
        narrative["visualType"] = json!("aiNarratives");
        assert_eq!(
            crate::visual_title(&narrative, "aiNarratives").as_deref(),
            Some("Rates\n… led at …\n\nTop group was …")
        );
        let narrative_style = text_style(&narrative);
        assert_eq!(narrative_style["calculated_text"], true);
        assert_eq!(narrative_style["paragraphs"].as_array().unwrap().len(), 4);

        let anchor_only = json!({"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":[
            {"textRuns":[{"value":"Plain"}]},
            {"textRuns":[{"value":"\u{feff}\u{feff}","textStyle":{"fontWeight":"bold","color":"#252423"}}]}
        ]}}]}});
        assert_eq!(
            crate::visual_title(&anchor_only, "textbox").as_deref(),
            Some("Plain")
        );
        assert_eq!(Value::Object(text_style(&anchor_only)), json!({}));

        for only_anchors in [
            json!([{"textRuns":[choice, {"value":"\u{feff}\u{feff}"}]}]),
            json!([{"textRuns":[value, {"value":"\u{feff}\u{feff}"}]}]),
        ] {
            let empty = json!({"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":only_anchors}}]}});
            assert_eq!(crate::visual_title(&empty, "textbox"), None);
            assert!(text_style(&empty).get("calculated_text").is_none());
        }
    }

    fn measure_text_box() -> Value {
        json!({"visualType": "textbox", "objects": {
            "general": [{"properties": {"paragraphs": [{"textRuns": [
                {"value": "Literal … adjusted by "},
                {"value": {
                    "propertyIdentifier": {"objectName": "values", "propertyName": "expr"},
                    "selector": {"id": "Value"}
                }},
                {"value": " % ?"}
            ]}]}}],
            "values": [{
                "properties": {
                    "expr": {"expr": {
                        "Aggregation": {
                            "Expression": {"Column": {
                                "Expression": {"Subquery": {"Query": {
                                    "Version": 2,
                                    "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
                                    "Select": [{
                                        "Measure": {
                                            "Expression": {"SourceRef": {"Source": "s"}},
                                            "Property": "Total"
                                        },
                                        "Name": "Sales.Total"
                                    }]
                                }}},
                                "Property": "Sales.Total"
                            }},
                            "Function": 3
                        },
                        "Annotations": {"NaturalLanguage": {"version": 1}}
                    }},
                    "formatString": {"expr": {"Literal": {"Value": "'0'"}}}
                },
                "selector": {"id": "Value"}
            }]
        }})
    }

    #[test]
    fn a_text_box_names_its_only_direct_measure() {
        let mut single = measure_text_box();
        assert_eq!(
            Value::Object(text_style(&single)),
            json!({
                "font_size_pt": 10.5,
                "calculated_text": true,
                "inline_measure": {"entity": "Sales", "property": "Total", "format_string": "0"},
                "paragraphs": [{"runs": [
                    {"text": "Literal … adjusted by ", "font_size_pt": 10.5},
                    {"text": "…", "font_size_pt": 10.5, "measure_ref": "measure:Total"},
                    {"text": " % ?", "font_size_pt": 10.5}
                ]}]
            })
        );
        assert_eq!(
            crate::visual_title(&single, "textbox").as_deref(),
            Some("Literal … adjusted by … % ?")
        );
        single["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][1]["textStyle"] =
            json!({"fontWeight": "bold", "color": "#112233", "fontSize": "16px"});
        assert_eq!(
            text_style(&single)["paragraphs"][0]["runs"][1],
            json!({"text": "…", "font_size_pt": 12.0, "bold": true, "color": "#112233", "measure_ref": "measure:Total"})
        );
    }

    #[test]
    fn a_text_box_with_any_other_calculation_names_no_measure() {
        const RUNS: &str = "/objects/general/0/properties/paragraphs/0/textRuns";
        const AGGREGATION: &str = "/objects/values/0/properties/expr/expr/Aggregation";
        const QUERY: &str = "/objects/values/0/properties/expr/expr/Aggregation/Expression/Column/Expression/Subquery/Query";
        let single = measure_text_box();
        let at = |path: &str| single.pointer(path).unwrap().clone();
        let twice = |path: &str| {
            let mut items = at(path);
            let last = items[items.as_array().unwrap().len() - 1].clone();
            items.as_array_mut().unwrap().push(last);
            items
        };
        let with = |path: &str, key: &str, value: Value| {
            let mut changed = at(path);
            changed[key] = value;
            changed
        };
        let query = |suffix: &str| format!("{QUERY}{suffix}");
        let run = |suffix: &str| format!("{RUNS}{suffix}");
        let general = "/objects/general".to_owned();
        let values = "/objects/values".to_owned();
        let changes = [
            (general.clone(), twice(&general)),
            (values.clone(), twice(&values)),
            (values.clone(), json!([])),
            (run("/2"), at(&run("/1"))),
            (
                run("/2"),
                json!({"cases": [], "defaultCase": {"textRuns": []}}),
            ),
            (run("/1"), with(&run("/1"), "cases", json!([]))),
            (run("/1/value/selector/id"), json!("Other")),
            (
                run("/1/value/propertyIdentifier/propertyName"),
                json!("other"),
            ),
            (
                run("/1/value/propertyIdentifier/objectName"),
                json!("other"),
            ),
            (
                "/objects/values/0/properties/formatString".into(),
                json!({"expr": {"Measure": {}}}),
            ),
            (format!("{AGGREGATION}/Function"), json!(0)),
            (
                format!("{AGGREGATION}/Expression/Column/Property"),
                json!("Sales.Other"),
            ),
            (query(""), with(QUERY, "Where", json!([]))),
            (query(""), with(QUERY, "OrderBy", json!([]))),
            (query(""), with(QUERY, "Top", json!(1))),
            (query("/From"), twice(&query("/From"))),
            (query("/From/0/Type"), json!(2)),
            (
                query("/From/0"),
                with(&query("/From/0"), "Schema", json!("extension")),
            ),
            (query("/Select"), twice(&query("/Select"))),
            (
                query("/Select/0"),
                json!({"Column": at(&query("/Select/0/Measure")), "Name": "Sales.Total"}),
            ),
            (
                query("/Select/0/Measure/Expression/SourceRef/Source"),
                json!("t"),
            ),
            (query("/Select/0/Measure/Property"), json!("")),
        ];
        for (path, value) in changes {
            let mut changed = single.clone();
            *changed.pointer_mut(&path).unwrap() = value;
            let style = text_style(&changed);
            assert!(style.get("inline_measure").is_none(), "{path}");
            assert!(style.get("inline_measures").is_none(), "{path}");
            assert!(style.get("paragraphs").is_none(), "{path}");
            assert_eq!(style["calculated_text"], true, "{path}");
        }
    }

    fn several_measures_text_box(count: usize) -> Value {
        const COLUMN: &str = "/properties/expr/expr/Aggregation/Expression/Column";
        let template = measure_text_box();
        let run = &template["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][1];
        let entry = &template["objects"]["values"][0];
        let (mut paragraphs, mut values) = (Vec::new(), Vec::new());
        for index in 1..=count {
            let mut run = run.clone();
            run["value"]["selector"]["id"] = json!(format!("Value{index}"));
            paragraphs.push(json!({"textRuns": [{"value": format!("Part {index}: ")}, run]}));
            let mut entry = entry.clone();
            entry["selector"]["id"] = json!(format!("Value{index}"));
            entry["properties"]["formatString"]["expr"]["Literal"]["Value"] =
                json!(format!("'0.{}'", "0".repeat(index)));
            let column = entry.pointer_mut(COLUMN).unwrap();
            column["Property"] = json!(format!("Sales.Total {index}"));
            let selected = &mut column["Expression"]["Subquery"]["Query"]["Select"][0];
            selected["Name"] = json!(format!("Sales.Total {index}"));
            selected["Measure"]["Property"] = json!(format!("Total {index}"));
            values.push(entry);
        }
        values.reverse();
        json!({"visualType": "textbox", "objects": {
            "general": [{"properties": {"paragraphs": paragraphs}}],
            "values": values
        }})
    }

    #[test]
    fn a_text_box_names_several_measures_in_run_order() {
        let mut single = several_measures_text_box(2);
        single["objects"]["values"][0]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("formatString");
        assert_eq!(
            Value::Object(text_style(&single)),
            json!({
                "font_size_pt": 10.5,
                "calculated_text": true,
                "inline_measures": [
                    {"entity": "Sales", "property": "Total 1", "format_string": "0.0"},
                    {"entity": "Sales", "property": "Total 2"}
                ],
                "paragraphs": [
                    {"runs": [
                        {"text": "Part 1: ", "font_size_pt": 10.5},
                        {"text": "…", "font_size_pt": 10.5, "measure_ref": "measure:Total 1"}
                    ]},
                    {"runs": [
                        {"text": "Part 2: ", "font_size_pt": 10.5},
                        {"text": "…", "font_size_pt": 10.5, "measure_ref": "measure:Total 2"}
                    ]}
                ]
            })
        );
        for count in 1..=9 {
            let style = text_style(&several_measures_text_box(count));
            let named = style.get("inline_measures").and_then(Value::as_array);
            assert_eq!(style.contains_key("inline_measure"), count == 1, "{count}");
            assert_eq!(style.contains_key("paragraphs"), count <= 8, "{count}");
            assert_eq!(
                named.map(Vec::len),
                (2..=8).contains(&count).then_some(count)
            );
            for (index, measure) in named.into_iter().flatten().enumerate() {
                let name = format!("Total {}", index + 1);
                assert_eq!(measure["property"], name);
                assert_eq!(
                    style["paragraphs"][index]["runs"][1]["measure_ref"],
                    format!("measure:{name}")
                );
            }
        }
    }

    #[test]
    fn a_text_box_names_several_measures_only_when_all_are_distinct_and_direct() {
        const RUN: &str = "/objects/general/0/properties/paragraphs/1/textRuns/1";
        const VALUES: &str = "/objects/values";
        const COLUMN: &str = "/objects/values/0/properties/expr/expr/Aggregation/Expression/Column";
        let single = several_measures_text_box(3);
        let at = |path: &str| single.pointer(path).unwrap().clone();
        let measure = format!("{COLUMN}/Expression/Subquery/Query/Select/0/Measure/Property");
        let values = at(VALUES);
        let mut repeated = at(RUN);
        repeated["value"]["selector"]["id"] = json!("Value1");
        let changes = [
            (RUN.to_owned(), json!({"value": "plain"})),
            (RUN.to_owned(), repeated),
            (RUN.to_owned(), json!({"cases": []})),
            (format!("{RUN}/value/selector/id"), json!("value2")),
            (VALUES.to_owned(), json!([values[0], values[1]])),
            (
                VALUES.to_owned(),
                json!([values[0], values[1], values[2], values[2]]),
            ),
            (VALUES.to_owned(), json!([values[0], values[2], values[2]])),
            (measure.clone(), json!("Total 1")),
            (measure, json!("TOTAL 1")),
            (format!("{COLUMN}/Property"), json!("Sales.Other")),
            (
                format!("{COLUMN}/Expression/Subquery/Query/Select/0"),
                json!({"Column": {}, "Name": "Sales.Total 3"}),
            ),
        ];
        for (index, (path, value)) in changes.into_iter().enumerate() {
            let mut changed = single.clone();
            *changed.pointer_mut(&path).unwrap() = value;
            let style = text_style(&changed);
            for key in ["inline_measure", "inline_measures", "paragraphs"] {
                assert!(!style.contains_key(key), "{index} {path} {key}");
            }
            assert_eq!(style["calculated_text"], true, "{index} {path}");
        }
    }

    #[test]
    fn text_with_one_style_keeps_no_separate_runs() {
        let single = json!({"visualType":"textbox","objects":{"general":[{"properties":{"paragraphs":[
            {"textRuns":[{"value":"One","textStyle":{"fontSize":"14px"}},{"value":" ","textStyle":{"fontSize":"30px"}}]},
            {"textRuns":[{"value":"Two","textStyle":{}}]}
        ]}}]}});
        assert_eq!(
            Value::Object(text_style(&single)),
            json!({"font_size_pt":10.5})
        );
    }

    #[test]
    fn imported_text_uses_default_button_state_and_both_title_shapes() {
        let button = json!({"visualType":"actionButton","objects":{"text":[
            {"properties":{"show":{"expr":{"Literal":{"Value":"true"}}}}},
            {"selector":{"id":"default"},"properties":{"text":{"expr":{"Literal":{"Value":"'Go'"}}},"fontSize":{"expr":{"Literal":{"Value":"'13'"}}},"fontColor":{"solid":{"color":{"expr":{"ThemeDataColor":{"ColorId":2,"Percent":0.5}}}}}}},
            {"selector":{"id":"hover"},"properties":{"fontSize":32}}
        ]}});
        assert_eq!(
            crate::visual_title(&button, "actionButton").as_deref(),
            Some("Go")
        );
        assert_eq!(
            Value::Object(text_style(&button)),
            json!({"font_size_pt":13.0,"text_color":{"ColorId":2,"Percent":0.5}})
        );
        let props = json!({"fontFamily":"Segoe (Bold)","alignment":{"expr":{"Literal":{"Value":"'Center'"}}},"fontColor":{"solid":{"color":{"expr":{"Measure":{}}}}}});
        for key in ["vcObjects", "visualContainerObjects"] {
            let visual = json!({"visualType":"card", (key):{"title":[{"properties":props}]}});
            assert_eq!(
                Value::Object(text_style(&visual)),
                json!({"bold":true,"text_align":"center"})
            );
        }
        let doc = json!({"visualStyles":{"card":{"*":{"title":[props]}}}});
        let theme = merge_report_theme(None, Some(&doc), None).unwrap();
        assert_eq!(
            theme["visual_text"]["card"],
            json!({"bold":true,"text_align":"center"})
        );
    }

    #[test]
    fn group_background_uses_group_objects() {
        let config = json!({"singleVisualGroup":{"objects":{"background":[{"properties":{"show":true,"color":{"solid":{"color":"#123456"}}}}]}}});
        assert_eq!(
            visual_payload(&config),
            Some(json!({"show":true,"color":"#123456"}))
        );
    }

    #[test]
    fn candidates_are_deduplicated_safe_and_capped_at_four() {
        let packages = json!([{
            "resourcePackage": {
                "name": "SharedResources",
                "items": [
                    {"name": "T", "path": "BaseThemes/T.json"},
                    {"name": "T", "path": "basethemes/t.json"},
                    {"name": "T", "path": "../escape/T.json"},
                    {"name": "T", "path": "Alt1/T.json"},
                    {"name": "T", "path": "Alt2/T.json"},
                    {"name": "T", "path": "Alt3/T.json"},
                    {"name": "T", "path": "Alt4/T.json"},
                ]
            }
        }]);
        let found = theme_candidates(&packages, &json!({"name": "T", "type": 2}));
        assert_eq!(
            found,
            vec![
                "SharedResources/BaseThemes/T.json",
                "SharedResources/Alt1/T.json",
                "SharedResources/Alt2/T.json",
                "SharedResources/Alt3/T.json",
            ]
        );
    }

    #[test]
    fn custom_wildcard_preserves_base_type_rules() {
        let base = json!({"visualStyles":{"actionButton":{"*":{"background":[{"show":false}]}}}});
        let custom = json!({"visualStyles":{"*":{"*":{"background":[{"show":true}]}}}});
        let theme = merge_report_theme(None, Some(&base), Some(&custom)).unwrap();
        assert_eq!(
            theme["visual_backgrounds"],
            json!({"actionButton":{"show":false},"*":{"show":true}})
        );
    }

    #[test]
    fn invalid_data_colors_keep_slots_without_shifting_later_ids() {
        let base = json!({"dataColors": ["#118DFF", "#12239E", "#E66C37"]});
        let custom = json!({"dataColors": [42, "   ", "#BBBBBB"]});
        let merged = merge_report_theme(Some("CY23SU04"), Some(&base), Some(&custom)).unwrap();
        assert_eq!(merged["data_colors"], json!([null, null, "#BBBBBB"]));
    }

    #[test]
    fn read_report_theme_stops_after_deduplicated_candidates_and_skips_malformed() {
        let packages = json!([{
            "name": "RegisteredResources",
            "items": [
                {"name": "C", "path": "C.json"},
                {"name": "C", "path": "c.json"},
                {"name": "C", "path": "Alt/C.json"},
            ]
        }]);
        let collection = json!({"customTheme": {"name": "C", "type": 1}});
        let mut seen = Vec::new();
        let theme = read_report_theme(&collection, &packages, true, |path| {
            seen.push(path.to_owned());
            if path.ends_with("Alt/C.json") {
                Some(json!({"background": "#202020"}))
            } else {
                Some(json!([]))
            }
        })
        .unwrap();
        assert_eq!(
            seen,
            vec![
                "RegisteredResources/C.json",
                "RegisteredResources/Alt/C.json",
            ]
        );
        assert_eq!(theme["colors"]["background"], "#202020");
    }
}
