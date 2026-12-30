use super::{Tokens, pbir_aggregate};
use crate::pbir_format::{bool_literal, integer_literal, solid_color};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

fn only<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    map.get(key)
}

fn reference(
    field: &Value,
    tokens: &Tokens,
    measures: &HashMap<&str, &str>,
    roles: &[(String, String)],
    aggregates: &[Option<&str>],
) -> Option<String> {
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
    let mut matches = roles
        .iter()
        .enumerate()
        .filter(|(_, (_, candidate))| candidate == &key);
    let (index, (role, _)) = matches.next()?;
    (matches.next().is_none()
        && !key.contains(['\r', '\n'])
        && (role == "value" || role.starts_with("value_"))
        && *aggregates.get(index)? == aggregate)
        .then_some(key)
}

fn color(expr: &Value) -> Option<&str> {
    let token = only(only(expr, "Literal")?, "Value")?.as_str()?;
    let hex = token.strip_prefix('\'')?.strip_suffix('\'')?;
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
    let input = &rule["Input"];
    if rule.as_object()?.len() != 2
        || (input != field && only(only(input, "SelectRef")?, "Field")? != field)
    {
        return None;
    }
    let gradient = only(&rule["FillRule"], "linearGradient2")?;
    let min = color(only(&gradient["min"], "color")?)?;
    let max = color(only(&gradient["max"], "color")?)?;
    let mut out = json!({"min":min,"max":max});
    match gradient.as_object()?.len() {
        2 => {}
        3 if gradient["nullColoringStrategy"]
            == json!({"strategy":{"Literal":{"Value":"'asZero'"}}}) =>
        {
            out["null_as_zero"] = json!(true)
        }
        _ => return None,
    }
    Some(out)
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
    for entry in entries {
        let properties = &entry["properties"];
        let (kind, value) = match entry["card"].as_str() {
            Some("columnFormatting") => ("bars", &properties["dataBars"]),
            Some("values") if properties.get("backColor").is_some() => {
                ("scale", &properties["backColor"])
            }
            _ => continue,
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
        let format = if kind == "bars" {
            bars(value)
        } else {
            scale(value, field)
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
