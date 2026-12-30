use super::{Tokens, pbir_aggregate};
use crate::pbir_format::{bool_literal, integer_literal, solid_color};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const RULES: [(&str, &str, &str); 3] = [
    ("bars", "columnFormatting", "dataBars"),
    ("scale", "values", "backColor"),
    ("icons", "values", "icon"),
];

fn only<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    map.get(key)
}

fn input_reference(
    field: &Value,
    tokens: &Tokens,
    measures: &HashMap<&str, &str>,
) -> Option<(String, Option<&'static str>)> {
    let aggregate = pbir_aggregate(field).ok()?;
    let body = if aggregate.is_some() {
        let agg = only(field, "Aggregation")?;
        if agg.as_object()?.len() != 2 {
            return None;
        }
        only(&agg["Expression"], "Column")?
    } else {
        only(field, "Measure")?
    };
    let name = body["Property"].as_str()?;
    let entity = only(only(&body["Expression"], "SourceRef")?, "Entity")?.as_str()?;
    if body.as_object()?.len() != 2 || entity.is_empty() || name.is_empty() {
        return None;
    }
    let key = if aggregate.is_some() {
        format!("field:{}", tokens.resolve(entity, name, true).ok()?)
    } else {
        if measures.get(name).copied() != Some(entity) {
            return None;
        }
        format!("measure:{name}")
    };
    (!key.contains(['\r', '\n'])).then_some((key, aggregate))
}

fn reference(
    field: &Value,
    tokens: &Tokens,
    measures: &HashMap<&str, &str>,
    roles: &[(String, String)],
    aggregates: &[Option<&str>],
) -> Option<String> {
    let (key, aggregate) = input_reference(field, tokens, measures)?;
    let mut matches = roles
        .iter()
        .enumerate()
        .filter(|(_, (_, candidate))| candidate == &key);
    let (index, (role, _)) = matches.next()?;
    (matches.next().is_none()
        && (role == "value" || role.starts_with("value_"))
        && *aggregates.get(index)? == aggregate)
        .then_some(key)
}

fn quoted(expr: &Value) -> Option<&str> {
    let token = only(only(expr, "Literal")?, "Value")?.as_str()?;
    token.strip_prefix('\'')?.strip_suffix('\'')
}

fn is_own(expr: &Value, field: &Value) -> bool {
    expr == field || *expr == json!({"SelectRef":{"Field":field}})
}

fn color(expr: &Value) -> Option<&str> {
    let hex = quoted(expr)?;
    (hex.len() == 7 && hex.starts_with('#') && hex[1..].bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hex)
}

fn solid_expr(value: &Value) -> Option<&Value> {
    only(only(only(value, "solid")?, "color")?, "expr")
}

fn bars(value: &Value) -> Option<Value> {
    let mut out = json!({"positive":color(solid_expr(&value["positiveColor"])?)?});
    for (key, option) in value.as_object()? {
        match key.as_str() {
            "positiveColor" => {}
            "negativeColor" => out["negative"] = json!(color(solid_expr(option)?)?),
            "reverseDirection" if *option == bool_literal(true) => out["reverse"] = json!(true),
            "reverseDirection" | "hideText" if *option == bool_literal(false) => {}
            "totalMatchingOption" if *option == integer_literal(1) => {}
            "axisColor"
                if color(solid_expr(option)?).is_some() || *option == solid_color("foreground") => {
            }
            _ => return None,
        }
    }
    Some(out)
}

fn scale(value: &Value, field: &Value) -> Option<Value> {
    let rule = only(solid_expr(value)?, "FillRule")?;
    if rule.as_object()?.len() != 2 || !is_own(&rule["Input"], field) {
        return None;
    }
    let gradient = only(&rule["FillRule"], "linearGradient2")?;
    gradient_colors(gradient, false, "")
}

fn gradient_colors(gradient: &Value, middle: bool, suffix: &str) -> Option<Value> {
    let mut out = json!({});
    for key in ["min", "max"].into_iter().chain(middle.then_some("mid")) {
        out[format!("{key}{suffix}")] = json!(color(only(&gradient[key], "color")?)?);
    }
    if let Some(strategy) = gradient.get("nullColoringStrategy") {
        if *strategy != json!({"strategy":{"Literal":{"Value":"'asZero'"}}}) {
            return None;
        }
        out["null_as_zero"] = json!(true);
    }
    (gradient.as_object()?.len() == out.as_object()?.len()).then_some(out)
}

pub(super) fn chart_scale(
    entries: &[Value],
    tokens: &Tokens,
    measures: &HashMap<&str, &str>,
    shown: &super::reference_lines::Shown<'_>,
) -> Option<Value> {
    let mut points = entries.iter().filter(|entry| entry["card"] == "dataPoint");
    let entry = points.next()?;
    let selector = &entry["selector"];
    if points.next().is_some()
        || !(selector.is_null()
            || *selector == json!({"data":[{"dataViewWildcard":{"matchingOption":1}}]})
            || *selector == json!({"data":[{"roles":["Category"]}]}))
        || !matches!(
            shown.kind,
            "bar" | "column" | "line" | "treemap" | "scatter" | "map"
        )
        || shown.roles.is_empty()
        || shown.roles.iter().any(|(role, _)| {
            matches!(
                super::role_base(role),
                "series" | "color" | "small_multiple"
            ) || (role == "detail" && shown.kind == "treemap")
        })
    {
        return None;
    }
    let rule = only(solid_expr(&entry["properties"]["fill"])?, "FillRule")?;
    if rule.as_object()?.len() != 2 {
        return None;
    }
    let (key, aggregate) = input_reference(&rule["Input"], tokens, measures)?;
    let mut bound = false;
    for ((_, reference), op) in shown.roles.iter().zip(shown.aggregates) {
        if reference == &key {
            if *op != aggregate {
                return None;
            }
            bound = true;
        }
    }
    if !bound && aggregate.is_some() {
        return None;
    }
    let fill = &rule["FillRule"];
    let middle = fill.get("linearGradient3").is_some();
    let gradient = only(
        fill,
        if middle {
            "linearGradient3"
        } else {
            "linearGradient2"
        },
    )?;
    let mut out = gradient_colors(gradient, middle, "_color")?;
    out["input"] = json!(key);
    if !bound {
        out["supplemental"] = json!(true);
    }
    Some(out)
}

fn is_column_edge(value: &Value, field: &Value, function: u64) -> bool {
    let rows = &value["ScopedEval"]["Expression"]["Aggregation"]["Expression"];
    let input = &rows["ScopedEval"]["Expression"];
    let expected = json!({"ScopedEval":{
        "Expression":{"Aggregation":{
            "Expression":{"ScopedEval":{"Expression":input,"Scope":[{"AllRolesRef":{}}]}},
            "Function":function
        }},
        "Scope":[]
    }});
    is_own(input, field) && *value == expected
}

fn icon_limit(value: &Value, field: &Value) -> Option<Value> {
    if let Some(range) = only(value, "RangePercent") {
        return (range.as_object()?.len() == 3
            && is_column_edge(&range["Min"], field, 3)
            && is_column_edge(&range["Max"], field, 4))
        .then(|| json!({"percent":range["Percent"]}));
    }
    let number = only(only(value, "Literal")?, "Value")?
        .as_str()?
        .strip_suffix(['D', 'L', 'M'])?
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())?;
    Some(json!({"value":number}))
}

fn icon_bound(condition: &Value, field: &Value) -> Option<(&'static str, Value)> {
    let comparison = only(condition, "Comparison")?;
    if comparison.as_object()?.len() != 3 || !is_own(&comparison["Left"], field) {
        return None;
    }
    let bound = match comparison["ComparisonKind"].as_u64()? {
        1 => "gt",
        2 => "gte",
        3 => "lt",
        4 => "lte",
        _ => return None,
    };
    Some((bound, icon_limit(&comparison["Right"], field)?))
}

fn icon_rule(case: &Value, field: &Value) -> Option<Value> {
    let condition = &case["Condition"];
    if case.as_object()?.len() != 2 {
        return None;
    }
    let mut rule = Map::from_iter([("icon".to_owned(), json!(quoted(&case["Value"])?))]);
    let parts = match only(condition, "And") {
        Some(both) if both.as_object()?.len() == 2 => vec![&both["Left"], &both["Right"]],
        Some(_) => return None,
        None => vec![condition],
    };
    for part in parts {
        let (bound, limit) = icon_bound(part, field)?;
        if rule.insert(bound.to_owned(), limit).is_some() {
            return None;
        }
    }
    Some(Value::Object(rule))
}

fn icons(value: &Value, field: &Value) -> Option<Value> {
    let mut layout = "before";
    for (key, option) in value.as_object()? {
        match key.as_str() {
            "kind" if option == "Icon" => {}
            "layout" => {
                layout = match quoted(only(option, "expr")?)? {
                    "Before" => "before",
                    "After" => "after",
                    "IconOnly" => "only",
                    _ => return None,
                }
            }
            "verticalAlignment"
                if matches!(quoted(only(option, "expr")?)?, "Top" | "Middle" | "Bottom") => {}
            "value" => {}
            _ => return None,
        }
    }
    let rules = only(
        only(only(&value["value"], "expr")?, "Conditional")?,
        "Cases",
    )?
    .as_array()?
    .iter()
    .map(|case| icon_rule(case, field))
    .collect::<Option<Vec<_>>>()?;
    let icons = json!({"layout":layout,"rules":rules});
    (value["kind"] == "Icon" && dataviz_render_plan::fits_cell_icons(&icons)).then_some(icons)
}

pub(super) fn cell_formats(
    entries: &[Value],
    tokens: &Tokens,
    measures: &HashMap<&str, &str>,
    roles: &[(String, String)],
    aggregates: &[Option<&str>],
) -> Option<Value> {
    let mut cells = Map::new();
    let mut seen = HashSet::new();
    for (entry, (kind, card, name)) in entries
        .iter()
        .flat_map(|entry| RULES.map(|rule| (entry, rule)))
    {
        let Some(value) = entry["properties"]
            .get(name)
            .filter(|_| entry["card"] == card)
        else {
            continue;
        };
        let selector = &entry["selector"];
        if selector["data"] == json!([{"dataViewWildcard":{"matchingOption":2}}]) {
            continue;
        }
        let field = &selector["field"];
        let Some(key) = reference(field, tokens, measures, roles, aggregates) else {
            continue;
        };
        if !seen.insert((key.clone(), kind)) {
            if let Some(Value::Object(cell)) = cells.get_mut(&key) {
                cell.remove(kind);
            }
            continue;
        }
        let detail = selector.as_object()?.len() == 1
            || (selector.as_object()?.len() == 2
                && selector["data"] == json!([{"dataViewWildcard":{"matchingOption":1}}]));
        if !detail {
            continue;
        }
        let format = match kind {
            "bars" => bars(value),
            "scale" => scale(value, field),
            _ => icons(value, field),
        };
        if let Some(format) = format {
            cells.entry(key).or_insert_with(|| json!({}))[kind] = format;
        }
    }
    cells.retain(|_, cell| cell.as_object().is_some_and(|map| !map.is_empty()));
    (!cells.is_empty()).then_some(Value::Object(cells))
}

#[cfg(test)]
mod tests;
