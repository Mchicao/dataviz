use crate::py::{
    Fail, Res, Tables, Work, as_float, ci_get, ci_has_key, float_value, int_of_str, int_value,
    strip,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub enum Lit {
    Missing,
    Val(Value),
}

pub struct Semantics {
    pub operator: &'static str,
    pub values: Vec<Value>,
    pub clause_target: String,
}

const AGGREGATE_WRAPPERS: [(&str, &str); 9] = [
    ("sum", "sum"),
    ("avg", "avg"),
    ("average", "avg"),
    ("count", "count_distinct"),
    ("countnonull", "count"),
    ("countnonnull", "count"),
    ("distinctcount", "count_distinct"),
    ("max", "max"),
    ("min", "min"),
];

pub fn aggregate_wrapper<'a>(
    value: &'a str,
    tables: &Tables,
) -> Res<Option<(&'static str, &'a str)>> {
    let Some((wrapper, body)) = strip(value).split_once('(') else {
        return Ok(None);
    };
    let Some(body) = body.strip_suffix(')') else {
        return Ok(None);
    };
    let folded = tables.casefold(strip(wrapper))?;
    Ok(AGGREGATE_WRAPPERS
        .iter()
        .find(|(name, _)| *name == folded)
        .map(|(_, aggregate)| (*aggregate, strip(body))))
}

pub fn queryref_column(text: &str) -> Option<(String, String)> {
    let (table, column) = match text.strip_suffix(']') {
        Some(text) => text.rsplit_once('[')?,
        None => text.rsplit_once('.')?,
    };
    let clean = |part: &str| strip(part).trim_matches('\'').to_owned();
    Some((clean(table).replace("''", "'"), clean(column)))
}

pub fn normalize_queryref(value: &str, tables: &Tables) -> Res<String> {
    let text = match aggregate_wrapper(value, tables)? {
        Some((_, body)) => body,
        None => strip(value),
    };
    if text.contains('[') && text.ends_with(']') {
        let start = text.rfind('[').map_or(0, |index| index + 1);
        return Ok(strip(&text[start..text.len() - 1])
            .trim_matches('\'')
            .to_owned());
    }
    if let Some((_, tail)) = text.rsplit_once('.') {
        return Ok(strip(tail).trim_matches('\'').to_owned());
    }
    Ok(text.trim_matches('\'').to_owned())
}

fn filter_query_payload<'a>(
    raw: &'a Map<String, Value>,
    tables: &Tables,
) -> Res<&'a Map<String, Value>> {
    Ok(ci_get(raw, "filter", tables)?.as_object().unwrap_or(raw))
}

const AGGREGATES: [&str; 6] = ["sum", "avg", "count_distinct", "min", "max", "count"];

fn filter_column(value: &Value, aliases: &HashMap<&str, &str>) -> Option<String> {
    if let Some(aggregation) = value.get("Aggregation") {
        let field = filter_column(&aggregation["Expression"], aliases)?;
        let function = *AGGREGATES.get(usize::try_from(aggregation["Function"].as_u64()?).ok()?)?;
        return (value.as_object()?.len() == 1
            && aggregation.as_object()?.len() == 2
            && !field.contains(':'))
        .then(|| {
            format!(
                "{}{function}:{field}",
                dataviz_render_plan::AGGREGATE_FILTER
            )
        });
    }
    let measure = value.get("Measure").is_some();
    let column = &value[if measure { "Measure" } else { "Column" }];
    let source = &column["Expression"]["SourceRef"];
    if value.as_object()?.len() != 1
        || column.as_object()?.len() != 2
        || column["Expression"].as_object()?.len() != 1
        || source.as_object()?.len() != 1
    {
        return None;
    }
    let entity = match source["Source"].as_str() {
        Some(alias) => *aliases.get(alias)?,
        None => source["Entity"].as_str()?,
    };
    let property = column["Property"].as_str()?;
    let prefix = if measure { "measure:" } else { "" };
    (!strip(entity).is_empty()
        && !entity.starts_with("measure:")
        && !(measure && entity.contains('.'))
        && !property.is_empty()
        && strip(property) == property)
        .then(|| format!("{prefix}{entity}.{property}"))
}

type Bindings<'a> = (HashMap<&'a str, &'a str>, Option<String>);

fn filter_bindings<'a>(
    raw: &Map<String, Value>,
    payload: &'a Map<String, Value>,
) -> Option<Bindings<'a>> {
    let mut aliases = HashMap::new();
    if let Some(sources) = payload
        .get("From")
        .or_else(|| payload.get("from"))
        .and_then(Value::as_array)
    {
        for source in sources {
            let name = source["Name"].as_str()?;
            let entity = source["Entity"].as_str()?;
            if strip(name).is_empty()
                || strip(entity).is_empty()
                || source.get("Type").is_some_and(|v| !v.is_null() && v != 0)
                || aliases.insert(name, entity).is_some()
            {
                return None;
            }
        }
    }
    let mut card = None;
    for value in ["field", "expression"]
        .iter()
        .filter_map(|key| raw.get(*key))
    {
        let target = filter_column(value, &aliases)?;
        if card.is_some_and(|other| other != target) {
            return None;
        }
        card = Some(target);
    }
    if let Some(target) = payload.get("target") {
        let table = target["table"].as_str()?;
        let column = target["column"].as_str()?;
        let name = format!("{table}.{column}");
        if target.as_object()?.len() != 2
            || strip(table).is_empty()
            || strip(column).is_empty()
            || card.is_some_and(|other| other != name)
        {
            return None;
        }
        card = Some(name);
    }
    Some((aliases, card))
}

pub fn unapplied_filter_card(raw: &Map<String, Value>, tables: &Tables) -> Res<bool> {
    Ok(raw.get("type").is_some_and(Value::is_string)
        && raw
            .get("field")
            .or_else(|| raw.get("expression"))
            .is_some_and(Value::is_object)
        && raw.get("filter").is_none_or(Value::is_null)
        && !raw.contains_key("operator")
        && !raw.contains_key("conditions")
        && ci_get(raw, "Where", tables)?.is_null())
}

pub fn decode_literal(value: &Value, tables: &Tables) -> Res<Value> {
    let Value::String(raw) = value else {
        check_finite(value)?;
        return Ok(value.clone());
    };
    let token = strip(raw);
    let lowered = tables.casefold(token)?;
    match lowered.as_str() {
        "null" => return Ok(Value::Null),
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        _ => {}
    }
    if let Some(moment) = datetime_text(token) {
        return Ok(Value::String(moment.to_owned()));
    }
    if let Some(inner) = token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Ok(Value::String(inner.replace("''", "'")));
    }
    if let Some(head) = token.strip_suffix(['L', 'l'])
        && !head.is_empty()
    {
        return Ok(match int_of_str(head)? {
            Some(text) => int_value(&text),
            None => Value::String(token.to_owned()),
        });
    }
    if let Some(head) = token.strip_suffix(['D', 'd', 'M', 'm'])
        && !head.is_empty()
    {
        return Ok(match crate::py::float_of_str(head)? {
            Some(parsed) => float_value(parsed),
            None => Value::String(token.to_owned()),
        });
    }
    Ok(Value::String(token.to_owned()))
}

fn datetime_text(token: &str) -> Option<&str> {
    let text = token.strip_prefix("datetime'")?.strip_suffix('\'')?;
    let text = text
        .split_once('.')
        .filter(|(_, fraction)| fraction.bytes().all(|byte| byte == b'0'))
        .map_or(text, |(seconds, _)| seconds);
    (text.len() >= 19
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"-:T.".contains(&byte)))
    .then_some(text)
}

fn second_span(value: &Value) -> Option<String> {
    let span = &value["DateSpan"];
    let literal = &span["Expression"]["Literal"];
    (value.as_object()?.len() == 1
        && span.as_object()?.len() == 2
        && span["TimeUnit"] == 5
        && literal.as_object()?.len() == 1)
        .then(|| datetime_text(literal["Value"].as_str()?))
        .flatten()
        .filter(|text| text.len() == 19)
        .map(str::to_owned)
}

fn check_finite(value: &Value) -> Res<()> {
    if let Value::Number(_) = value
        && as_float(value)?.is_none()
    {
        return Err(Fail::Reject("non_finite_number"));
    }
    Ok(())
}

pub fn literal_of(entry: &Value, tables: &Tables) -> Res<Lit> {
    let mut entry = entry;
    loop {
        match entry {
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {
                return Ok(Lit::Val(decode_literal(entry, tables)?));
            }
            Value::Array(items) => {
                if items.len() != 1 {
                    return Ok(Lit::Missing);
                }
                entry = &items[0];
            }
            Value::Object(map) => {
                if map.len() != 1 {
                    return Ok(Lit::Missing);
                }
                if let Some(literal) = ci_get(map, "Literal", tables)?.as_object()
                    && literal.len() == 1
                {
                    let value = ci_get(literal, "Value", tables)?;
                    if !value.is_null() || ci_has_key(literal, "value", tables)? {
                        return Ok(Lit::Val(decode_literal(value, tables)?));
                    }
                }
                if let Some(expr) = ci_get(map, "expr", tables)?.as_object()
                    && let Some(literal) = ci_get(expr, "literal", tables)?.as_object()
                {
                    let value = ci_get(literal, "value", tables)?;
                    if !value.is_null() {
                        return Ok(Lit::Val(decode_literal(value, tables)?));
                    }
                }
                return Ok(Lit::Missing);
            }
        }
    }
}

fn native_filter_clauses<'a>(
    raw: &'a Map<String, Value>,
    tables: &Tables,
    work: &mut Work,
) -> Res<Option<Vec<&'a Map<String, Value>>>> {
    let payload = filter_query_payload(raw, tables)?;
    let Some(clauses) = ci_get(payload, "Where", tables)?.as_array() else {
        return Ok(None);
    };
    if clauses.is_empty() {
        return Ok(None);
    }
    let mut atoms = Vec::new();
    for clause in clauses {
        work.tick()?;
        let Some(clause) = clause.as_object() else {
            return Ok(None);
        };
        let Some(condition) = ci_get(clause, "Condition", tables)?.as_object() else {
            return Ok(None);
        };
        let mut pending = vec![condition];
        while let Some(current) = pending.pop() {
            work.tick()?;
            if current.len() != 1 || pending.len() > 32 || atoms.len() >= 256 {
                return Ok(None);
            }
            if let Some(and_body) = ci_get(current, "And", tables)?.as_object() {
                if and_body.len() != 2 {
                    return Ok(None);
                }
                let Some(left) = ci_get(and_body, "Left", tables)?.as_object() else {
                    return Ok(None);
                };
                let Some(right) = ci_get(and_body, "Right", tables)?.as_object() else {
                    return Ok(None);
                };
                pending.push(right);
                pending.push(left);
            } else {
                atoms.push(current);
            }
        }
    }
    Ok((!atoms.is_empty()).then_some(atoms))
}

const UNITS: [&str; 4] = ["day", "week", "month", "year"];
const EMBEDDED: [&str; 7] = [
    "day",
    "week",
    "calendar_week",
    "month",
    "calendar_month",
    "year",
    "calendar_year",
];

fn date_span(value: &Value) -> Option<(usize, Vec<(i64, usize)>)> {
    let span = &value["DateSpan"];
    let unit = span["TimeUnit"].as_u64().filter(|n| *n < 4)? as usize;
    if value.as_object()?.len() != 1 || span.as_object()?.len() != 2 {
        return None;
    }
    let mut expr = &span["Expression"];
    let mut shifts = Vec::new();
    while let Some(add) = expr.get("DateAdd") {
        if shifts.len() >= 3 || expr.as_object()?.len() != 1 || add.as_object()?.len() != 3 {
            return None;
        }
        let step = add["TimeUnit"].as_u64().filter(|n| *n < 4)? as usize;
        shifts.push((add["Amount"].as_i64()?, step));
        expr = &add["Expression"];
    }
    (expr == &json!({"Now":{}})).then_some((unit, shifts))
}

fn relative(direction: &str, count: i64, unit: &str, today: bool) -> Option<Vec<Value>> {
    if !(1..=1000).contains(&count)
        || (direction == "this"
            && (count != 1 || !today || (unit != "day" && !unit.starts_with("calendar_"))))
        || (direction != "this" && unit.starts_with("calendar_") && today)
    {
        return None;
    }
    Some(vec![
        json!(direction),
        json!(count),
        json!(unit),
        json!(today),
    ])
}

fn relative_bounds(low: &Value, high: &Value) -> Option<Vec<Value>> {
    let (span, left) = date_span(low)?;
    let (end, right) = date_span(high)?;
    if span != end {
        return None;
    }
    let unit = ["day", "calendar_week", "calendar_month", "calendar_year"][span];
    match (left.as_slice(), right.as_slice()) {
        ([], []) => relative("this", 1, unit, true),
        ([(n, u)], [(-1, v)]) if span != 0 && *u == span && *v == span => {
            relative("last", n.checked_neg()?, unit, false)
        }
        ([(1, u)], [(n, v)]) if span != 0 && *u == span && *v == span => {
            relative("next", *n, unit, false)
        }
        _ if span != 0 => None,
        ([(n, u), (1, 0)], []) => relative("last", n.checked_neg()?, UNITS[*u], true),
        ([(n, u)], [(-1, 0)]) => relative("last", n.checked_neg()?, UNITS[*u], false),
        ([], [(-1, 0), (n, u)]) => relative("next", *n, UNITS[*u], true),
        ([(1, 0)], [(-1, 0), (n, u), (1, 0)]) => relative("next", *n, UNITS[*u], false),
        ([(n, 0)], []) if *n < 0 => relative("last", 1i64.checked_sub(*n)?, "day", true),
        ([], [(n, 0)]) if *n > 0 => relative("next", n.checked_add(1)?, "day", true),
        ([(1, 0)], [(n, 0)]) if *n > 0 => relative("next", *n, "day", false),
        _ => None,
    }
}

fn embedded_filter(payload: &Map<String, Value>, target: String) -> Option<Semantics> {
    if ["Where", "where", "anchor", "anchorDate"]
        .iter()
        .any(|key| payload.contains_key(*key))
    {
        return None;
    }
    let kind = payload.get("filterType").or_else(|| payload.get("type"))?;
    let schema = match payload.get("$schema") {
        Some(value) => Some(value.as_str()?),
        None => None,
    };
    if kind == 0 || kind == "Advanced" || kind == "advanced" {
        if schema.is_some_and(|s| !s.ends_with("#advanced"))
            || ["value", "includeToday", "timeUnitType", "timeUnitsCount"]
                .iter()
                .any(|key| payload.contains_key(*key))
        {
            return None;
        }
        match payload.get("conditions") {
            Some(conditions)
                if !payload.contains_key("operator")
                    && conditions == &json!([{"operator":"IsNotBlank"}]) => {}
            None if payload.get("operator")? == "IsNotBlank" && !payload.contains_key("value") => {}
            _ => return None,
        }
        return Some(Semantics {
            operator: "is_not_null",
            values: vec![],
            clause_target: target,
        });
    }
    if (kind != 4 && kind != "RelativeDate")
        || schema.is_some_and(|s| !s.ends_with("#relativeDate"))
        || payload.contains_key("conditions")
    {
        return None;
    }
    let op = payload.get("operator")?;
    let direction = if op == 0 || op == "InLast" {
        "last"
    } else if op == 1 || op == "InThis" {
        "this"
    } else if op == 2 || op == "InNext" {
        "next"
    } else {
        return None;
    };
    let unit = EMBEDDED.get(usize::try_from(payload.get("timeUnitType")?.as_u64()?).ok()?)?;
    let values = relative(
        direction,
        payload.get("timeUnitsCount")?.as_i64()?,
        unit,
        payload.get("includeToday")?.as_bool()?,
    )?;
    Some(Semantics {
        operator: "relative_date",
        values,
        clause_target: target,
    })
}

fn either_semantics(
    either: &Map<String, Value>,
    aliases: &HashMap<&str, &str>,
    card: Option<&str>,
    tables: &Tables,
    depth: usize,
) -> Res<Option<Semantics>> {
    if depth > 16 || either.len() != 2 {
        return Ok(None);
    }
    let mut sides = Vec::with_capacity(2);
    for key in ["Left", "Right"] {
        let Some(condition) = ci_get(either, key, tables)?.as_object() else {
            return Ok(None);
        };
        let Some(side) = native_condition_semantics(condition, aliases, card, tables, depth + 1)?
        else {
            return Ok(None);
        };
        sides.push(side);
    }
    let (Some(right), Some(left)) = (sides.pop(), sides.pop()) else {
        return Ok(None);
    };
    if left.clause_target != right.clause_target {
        return Ok(None);
    }
    let calculated = left.clause_target.starts_with("measure:") || left.clause_target.contains(':');
    let present = |side: &Semantics| side.operator == "is_not_null";
    let drops_blank = |side: &Semantics| {
        present(side)
            || (calculated
                && side.operator == "not_equals"
                && side.values.first().and_then(Value::as_f64) == Some(0.0))
    };
    if (present(&left) && drops_blank(&right)) || (present(&right) && drops_blank(&left)) {
        return Ok(Some(Semantics {
            operator: "is_not_null",
            values: vec![],
            clause_target: left.clause_target,
        }));
    }
    let listed = |side: &Semantics| matches!(side.operator, "equals" | "in");
    if calculated || !listed(&left) || !listed(&right) {
        return Ok(None);
    }
    let mut values = left.values;
    for value in right.values {
        if !values.contains(&value) {
            values.push(value);
        }
    }
    Ok(Some(Semantics {
        operator: "in",
        values,
        clause_target: left.clause_target,
    }))
}

fn native_condition_semantics(
    mut condition: &Map<String, Value>,
    aliases: &HashMap<&str, &str>,
    card: Option<&str>,
    tables: &Tables,
    depth: usize,
) -> Res<Option<Semantics>> {
    if let Some(either) = ci_get(condition, "Or", tables)?.as_object() {
        return either_semantics(either, aliases, card, tables, depth);
    }
    let mut negated = false;
    if let Some(not) = ci_get(condition, "Not", tables)?.as_object() {
        let Some(expression) = ci_get(not, "Expression", tables)?.as_object() else {
            return Ok(None);
        };
        if not.len() != 1 || expression.len() != 1 {
            return Ok(None);
        }
        condition = expression;
        negated = true;
    }
    let Some((kind, Value::Object(body))) = condition.iter().next() else {
        return Ok(None);
    };
    let kind = kind.to_ascii_lowercase();
    let key = match kind.as_str() {
        "in" => "expressions",
        "between" => "expression",
        _ => "left",
    };
    let explicit = ci_has_key(body, key, tables)?;
    let operand = ci_get(body, key, tables)?;
    let target = if !explicit {
        card.map(str::to_owned)
    } else if kind == "in" {
        let Some([column]) = operand.as_array().map(Vec::as_slice) else {
            return Ok(None);
        };
        filter_column(column, aliases)
    } else {
        filter_column(operand, aliases)
    };
    let Some(target) = target else {
        return Ok(None);
    };
    if card.is_some_and(|name| name != target) {
        return Ok(None);
    }
    let result = |operator, values| {
        Ok(Some(Semantics {
            operator,
            values,
            clause_target: target,
        }))
    };
    match (kind.as_str(), body.len() - usize::from(explicit)) {
        ("in", 1) => {
            let Some(rows) = ci_get(body, "Values", tables)?
                .as_array()
                .filter(|rows| !rows.is_empty())
            else {
                return Ok(None);
            };
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                match literal_of(row, tables)? {
                    Lit::Val(value) if !value.is_array() && !value.is_object() => {
                        values.push(value)
                    }
                    _ => return Ok(None),
                }
            }
            if negated && values == [Value::Null] {
                if !explicit {
                    return Ok(None);
                }
                return result("is_not_null", vec![]);
            }
            result(if negated { "not_in" } else { "in" }, values)
        }
        ("between", 2) if !negated => {
            let low = ci_get(body, "LowerBound", tables)?;
            let high = ci_get(body, "UpperBound", tables)?;
            if let Some(bounds) = relative_bounds(low, high) {
                if !explicit {
                    return Ok(None);
                }
                return result("relative_date", bounds);
            }
            match (literal_of(low, tables)?, literal_of(high, tables)?) {
                (Lit::Val(l), Lit::Val(h))
                    if [&l, &h]
                        .iter()
                        .all(|v| !v.is_null() && !v.is_array() && !v.is_object()) =>
                {
                    result("between", vec![l, h])
                }
                _ => Ok(None),
            }
        }
        ("comparison", 2) | ("contains" | "startswith", 1) => {
            let raw = ci_get(body, "Right", tables)?;
            if let Some(start) = second_span(raw) {
                let last = json!(format!("{start}.999999"));
                let start = json!(start);
                let compared = ci_get(body, "ComparisonKind", tables)?.as_i64();
                return match (kind.as_str(), compared) {
                    ("comparison", Some(0)) if !negated => result("between", vec![start, last]),
                    ("comparison", Some(1)) if !negated => result("greater_than", vec![last]),
                    ("comparison", Some(2)) if !negated => {
                        result("greater_than_or_equals", vec![start])
                    }
                    ("comparison", Some(3)) if !negated => result("less_than", vec![start]),
                    ("comparison", Some(4)) if !negated => {
                        result("less_than_or_equals", vec![last])
                    }
                    _ => Ok(None),
                };
            }
            let Lit::Val(right) = literal_of(raw, tables)? else {
                return Ok(None);
            };
            if right.is_array() || right.is_object() {
                return Ok(None);
            }
            let operator = match kind.as_str() {
                "comparison" => match ci_get(body, "ComparisonKind", tables)?.as_i64() {
                    Some(0) if negated && right.is_null() && explicit => {
                        if let Some(map) = raw.as_object()
                            && map.len() == 1
                            && ci_get(map, "Literal", tables)?.is_object()
                        {
                            return result("is_not_null", vec![]);
                        }
                        return Ok(None);
                    }
                    Some(0) if negated => "not_equals",
                    Some(0) => "equals",
                    Some(1) if !negated => "greater_than",
                    Some(2) if !negated => "greater_than_or_equals",
                    Some(3) if !negated => "less_than",
                    Some(4) if !negated => "less_than_or_equals",
                    _ => return Ok(None),
                },
                "contains" if negated => "not_contains",
                "contains" => "contains",
                _ if negated => "not_starts_with",
                _ => "starts_with",
            };
            if right.is_null() {
                return Ok(None);
            }
            result(operator, vec![right])
        }
        _ => Ok(None),
    }
}

fn top_n_semantics(raw: &Map<String, Value>) -> Option<Vec<Semantics>> {
    let payload = raw.get("filter")?;
    let [sub, outer] = payload["From"].as_array()?.as_slice() else {
        return None;
    };
    let q = &sub["Expression"]["Subquery"]["Query"];
    let [select] = q["Select"].as_array()?.as_slice() else {
        return None;
    };
    let [order] = q["OrderBy"].as_array()?.as_slice() else {
        return None;
    };
    let count = q["Top"].as_u64()?;
    let name = sub["Name"].as_str()?;
    let alias = outer["Name"].as_str()?;
    let entity = outer["Entity"].as_str()?;
    if [name, alias, entity].iter().any(|v| strip(v).is_empty())
        || name == alias
        || !(1..=10000).contains(&count)
        || order["Direction"] != 2
        || order.as_object()?.len() != 2
        || q.as_object()?.len() != 5
        || q["Version"] != 2
        || select.as_object()?.len() != 2
        || select["Name"].as_str()?.is_empty()
        || q["From"].as_array()?.iter().any(|s| {
            s.as_object()
                .is_none_or(|obj| obj.len() != 3 || s["Type"] != 0)
        })
    {
        return None;
    }
    let (bindings, _) = filter_bindings(&Map::new(), q.as_object()?)?;
    let target = filter_column(raw.get("field")?, &HashMap::new())?;
    let metric = filter_column(&order["Expression"], &bindings)?;
    let column = json!({"Column":{"Expression":{"SourceRef":{"Source":alias}},"Property":raw["field"]["Column"]["Property"]}});
    if target != filter_column(&json!({"Column":select["Column"]}), &bindings)?
        || target != filter_column(&column, &HashMap::from([(alias, entity)]))?
        || !(metric.starts_with("measure:")
            || dataviz_render_plan::aggregate_filter(&metric)
                .is_some_and(|(function, _)| dataviz_render_plan::ranks_by_aggregate(function)))
        || payload
            != &json!({
               "Version":2,
               "From":[{"Name":name,"Expression":{"Subquery":{"Query":q}},"Type":2},{"Name":alias,"Entity":entity,"Type":0}],
               "Where":[{"Condition":{"In":{"Expressions":[column],"Table":{"SourceRef":{"Source":name}}}}}]
            })
    {
        return None;
    }
    Some(vec![Semantics {
        operator: "top_n",
        values: vec![json!(count), json!(metric)],
        clause_target: target,
    }])
}

pub fn existence_semantics(
    raw: &Map<String, Value>,
    row_links: &Value,
    groups_only_by: impl Fn(&str, &str) -> bool,
) -> Option<Vec<Semantics>> {
    let payload = raw.get("filter")?.as_object()?;
    let (aliases, None) = filter_bindings(raw, payload)? else {
        return None;
    };
    let [clause] = payload.get("Where")?.as_array()?.as_slice() else {
        return None;
    };
    let rows = clause["Condition"]["Exists"]["Expression"]["SourceRef"]["Source"].as_str()?;
    let kept = clause["Target"][0]["SourceRef"]["Source"].as_str()?;
    if *clause
        != json!({
            "Condition":{"Exists":{"Expression":{"SourceRef":{"Source":rows}}}},
            "Target":[{"SourceRef":{"Source":kept}}]
        })
    {
        return None;
    }
    let (rows, kept) = (*aliases.get(rows)?, *aliases.get(kept)?);
    let link = row_links
        .as_array()?
        .iter()
        .find(|link| link[0] == rows && link[2] == kept)?;
    let (row_key, key) = (link[1].as_str()?, link[3].as_str()?);
    groups_only_by(kept, key).then(|| {
        vec![
            Semantics {
                operator: "is_not_null",
                values: vec![],
                clause_target: format!("{kept}.{key}"),
            },
            Semantics {
                operator: "greater_than",
                values: vec![json!(0)],
                clause_target: format!(
                    "{}count:{rows}.{row_key}",
                    dataviz_render_plan::AGGREGATE_FILTER
                ),
            },
        ]
    })
}

pub fn native_filter_semantics(
    raw: &Map<String, Value>,
    tables: &Tables,
    work: &mut Work,
) -> Res<Option<Vec<Semantics>>> {
    if raw.get("type").is_some_and(|kind| kind == "TopN") {
        return Ok(top_n_semantics(raw));
    }
    let payload = filter_query_payload(raw, tables)?;
    let Some((aliases, card)) = filter_bindings(raw, payload) else {
        return Ok(None);
    };
    if raw.get("type").is_some_and(|value| value == "RelativeTime")
        || raw
            .get("filterType")
            .is_some_and(|v| v == 7 || v == "RelativeTime")
        || raw.contains_key("anchor")
        || raw.contains_key("anchorDate")
    {
        return Ok(None);
    }
    if [
        "timeUnitType",
        "conditions",
        "includeToday",
        "operator",
        "anchor",
        "anchorDate",
    ]
    .iter()
    .any(|key| payload.contains_key(*key))
    {
        return Ok(card
            .and_then(|target| embedded_filter(payload, target))
            .map(|item| vec![item]));
    }
    let Some(clauses) = native_filter_clauses(raw, tables, work)? else {
        return Ok(None);
    };
    let mut resolved = Vec::with_capacity(clauses.len());
    for condition in clauses {
        let Some(semantics) =
            native_condition_semantics(condition, &aliases, card.as_deref(), tables, 0)?
        else {
            return Ok(None);
        };
        resolved.push(semantics);
    }
    Ok(Some(resolved))
}

#[test]
fn relative_and_null_filters_require_exact_operands_and_bindings() {
    let parse = |raw: Value| {
        let mut work = Work::new(10000, std::time::Instant::now() + crate::DEADLINE);
        native_filter_semantics(raw.as_object().unwrap(), &Tables::default(), &mut work).unwrap()
    };
    let column = json!({"Column":{"Expression":{"SourceRef":{"Source":"c"}},"Property":"Day"}});
    let card = |condition: Value| {
        json!({
        "field":{"Column":{"Expression":{"SourceRef":{"Entity":"Calendar"}},"Property":"Day"}},
        "filter":{"From":[{"Name":"c","Entity":"Calendar","Type":0}],"Where":[{"Condition":condition}]}})
    };
    let add = |amount: i64, unit: i64, expr: Value| json!({"DateAdd":{"Amount":amount,"TimeUnit":unit,"Expression":expr}});
    let span = |expr: Value| json!({"DateSpan":{"TimeUnit":0,"Expression":expr}});
    let now = json!({"Now":{}});
    let between = |expr: Value| json!({"Between":{"Expression":column,"LowerBound":span(expr),"UpperBound":span(now.clone())}});
    let bounds = between(add(-10, 3, add(1, 0, now.clone())));
    let blank = json!({"Not":{"Expression":{"Comparison":{"ComparisonKind":0,"Left":column,"Right":{"Literal":{"Value":"null"}}}}}});
    let both = parse(card(json!({"And":{"Left":bounds,"Right":blank}}))).unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].clause_target, "Calendar.Day");
    assert_eq!(both[0].operator, "relative_date");
    assert_eq!(json!(both[0].values), json!(["last", 10, "year", true]));
    assert_eq!(both[1].operator, "is_not_null");
    assert!(both[1].values.is_empty());
    let descriptor = json!({"filterType":4,"target":{"table":"Calendar","column":"Day"},
        "operator":0,"timeUnitsCount":2,"timeUnitType":3,"includeToday":true});
    assert_eq!(
        json!(parse(descriptor).unwrap()[0].values),
        json!(["last", 2, "month", true])
    );
    assert!(parse(card(between(add(1, 0, add(-10, 3, now.clone()))))).is_none());
    let mut mismatch = card(blank.clone());
    mismatch["field"]["Column"]["Property"] = json!("Other");
    assert!(parse(mismatch).is_none());
    let missing = json!({"Not":{"Expression":{"Comparison":{"ComparisonKind":0,"Left":column}}}});
    assert!(parse(card(json!({"And":{"Left":bounds,"Right":missing}}))).is_none());
    let mut negated = blank;
    for (raw, expected) in [
        (json!("'null'"), json!("null")),
        (json!("''"), json!("")),
        (json!(0), json!(0)),
        (json!(false), json!(false)),
    ] {
        negated["Not"]["Expression"]["Comparison"]["Right"]["Literal"]["Value"] = raw;
        let result = parse(card(negated.clone())).unwrap();
        assert_eq!(result[0].operator, "not_equals");
        assert_eq!(result[0].values, vec![expected]);
    }
    let mixed = json!({"Not":{"Expression":{"In":{"Expressions":[column],"Values":[[{"Literal":{"Value":"null"}}],[{"Literal":{"Value":"0L"}}]]}}}});
    let result = parse(card(mixed)).unwrap();
    assert_eq!(result[0].operator, "not_in");
    assert_eq!(json!(result[0].values), json!([null, 0]));
    let null = json!({"Not":{"Expression":{"In":{"Expressions":[column],"Values":[[{"Literal":{"Value":"null"}}]]}}}});
    assert_eq!(parse(card(null)).unwrap()[0].operator, "is_not_null");
    let mut advanced = json!({"filterType":0,"target":{"table":"Calendar","column":"Day"},
        "logicalOperator":"And","conditions":[{"operator":"IsNotBlank"}]});
    assert_eq!(parse(advanced.clone()).unwrap()[0].operator, "is_not_null");
    advanced["conditions"][0]["operator"] = json!("IsNotEmptyString");
    assert!(parse(advanced).is_none());
    for (key, value) in [
        ("timeUnitsCount", json!(false)),
        ("timeUnitsCount", json!(1001)),
        ("includeToday", json!(1)),
        ("filterType", json!(7)),
        ("anchor", json!("LastDataDate")),
    ] {
        let mut invalid = json!({"filterType":4,"target":{"table":"Calendar","column":"Day"},
            "operator":"InNext","timeUnitsCount":1,"timeUnitType":2,"includeToday":false});
        invalid[key] = value;
        assert!(parse(invalid).is_none());
    }
}

#[test]
fn a_ranking_uses_a_measure_or_a_numeric_column_aggregate() {
    let field = |kind: &str, name: &str| json!({(kind):{"Expression":{"SourceRef":{"Source":"s"}},"Property":name}});
    let column = field("Column", "Region");
    let ranked = |value: Value| {
        let inner = json!({"Version":2,"From":[{"Name":"s","Entity":"Sales","Type":0}],
            "Select":[{"Column":column["Column"],"Name":"any"}],
            "OrderBy":[{"Direction":2,"Expression":value}],"Top":5});
        let raw = json!({"type":"TopN",
            "field":{"Column":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Region"}},
            "filter":{"Version":2,"From":[{"Name":"r","Expression":{"Subquery":{"Query":inner}},"Type":2},
                {"Name":"s","Entity":"Sales","Type":0}],
                "Where":[{"Condition":{"In":{"Expressions":[column],"Table":{"SourceRef":{"Source":"r"}}}}}]}});
        top_n_semantics(raw.as_object().unwrap()).map(|items| json!(items[0].values))
    };
    let total = |function: u64| json!({"Aggregation":{"Expression":field("Column", "Units"),"Function":function}});
    assert_eq!(
        ranked(field("Measure", "Units")),
        Some(json!([5, "measure:Sales.Units"]))
    );
    assert_eq!(
        ranked(total(0)),
        Some(json!([5, "aggregate:sum:Sales.Units"]))
    );
    assert!(ranked(total(3)).is_none());
    assert!(ranked(field("Column", "Units")).is_none());
}

#[test]
fn measure_moment_and_alternative_filters_have_exact_operators() {
    let parse = |condition: Value| {
        let raw = json!({"filter":{"From":[{"Name":"s","Entity":"Sales","Type":0}],
            "Where":[{"Condition":condition}]}});
        let mut work = Work::new(10000, std::time::Instant::now() + crate::DEADLINE);
        native_filter_semantics(raw.as_object().unwrap(), &Tables::default(), &mut work)
            .unwrap()
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| (item.clause_target, item.operator, json!(item.values)))
                    .collect::<Vec<_>>()
            })
    };
    let field = |kind: &str, name: &str| json!({(kind):{"Expression":{"SourceRef":{"Source":"s"}},"Property":name}});
    let literal = |value: &str| json!({"Literal":{"Value":value}});
    let compare = |left: &Value, op: i64, right: Value| json!({"Comparison":{"ComparisonKind":op,"Left":left,"Right":right}});
    let not = |inner: Value| json!({"Not":{"Expression":inner}});
    let measure = field("Measure", "Revenue");
    let column = field("Column", "Day");
    let either = |left: Value, right: Value| json!({"Or":{"Left":left,"Right":right}});
    let target = "measure:Sales.Revenue".to_owned();
    assert_eq!(
        parse(either(
            not(compare(&measure, 0, literal("null"))),
            not(compare(&measure, 0, literal("0L")))
        )),
        Some(vec![(target.clone(), "is_not_null", json!([]))])
    );
    assert_eq!(
        parse(compare(&measure, 2, literal("5L"))),
        Some(vec![(target, "greater_than_or_equals", json!([5]))])
    );
    let total = json!({"Aggregation":{"Expression":column,"Function":0}});
    assert_eq!(
        parse(compare(&total, 4, literal("5L"))),
        Some(vec![(
            "aggregate:sum:Sales.Day".into(),
            "less_than_or_equals",
            json!([5])
        )])
    );
    let moment = json!({"DateSpan":{"Expression":literal("datetime'2024-01-02T03:04:05.0000000'"),"TimeUnit":5}});
    for (op, operator, value) in [
        (1, "greater_than", "2024-01-02T03:04:05.999999"),
        (2, "greater_than_or_equals", "2024-01-02T03:04:05"),
        (3, "less_than", "2024-01-02T03:04:05"),
        (4, "less_than_or_equals", "2024-01-02T03:04:05.999999"),
    ] {
        assert_eq!(
            parse(compare(&column, op, moment.clone())),
            Some(vec![("Sales.Day".into(), operator, json!([value]))])
        );
    }
    assert_eq!(
        parse(either(
            compare(&column, 0, literal("'a'")),
            compare(&column, 0, literal("'b'"))
        )),
        Some(vec![("Sales.Day".into(), "in", json!(["a", "b"]))])
    );
    assert!(
        parse(either(
            compare(&column, 1, literal("3L")),
            compare(&column, 0, literal("'b'"))
        ))
        .is_none()
    );
}
