use super::context::{
    ScalarType, aggregate, balanced, children, is_field, is_literal, is_predicate, is_true,
    modified, named, negative, numeric, one, scalar_type,
};
use super::filters::child;
use super::*;
use crate::calculated_columns::value::{Pattern, calendar_day, moved as moved_day};
use chrono::{Datelike, NaiveDate};

const ORIGIN: (i32, u32, u32) = (1899, 12, 30);
const FIRST_YEAR: i64 = 1900;
const LAST_YEAR: i64 = 9999;
const MAX_SHIFT: i64 = 100_000;
const GROUPS: usize = 6;
const MAX_DIGITS: i64 = 14;
const ABBREVIATED: i64 = 3;
const LONGEST: i64 = i32::MAX as i64;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub(super) fn func(name: &str, args: Vec<Node>) -> Lowered<Node> {
    named("func", name, args)
}

pub(super) fn whole_literal(node: &Node) -> Option<i64> {
    (is_literal(node) && node.value["data_type"] == "integer")
        .then(|| node.value["value"].as_i64())
        .flatten()
}

fn word(text: &str) -> Lowered<Node> {
    literal(json!(text), "string")
}

fn number(value: i64) -> Lowered<Node> {
    literal(json!(value), "integer")
}

fn day(value: NaiveDate) -> Lowered<Node> {
    if !(1..=LAST_YEAR).contains(&i64::from(value.year())) {
        return Err(Fail::Unsupported);
    }
    literal(json!(value.to_string()), "date")
}

fn origin() -> Lowered<NaiveDate> {
    NaiveDate::from_ymd_opt(ORIGIN.0, ORIGIN.1, ORIGIN.2).ok_or(Fail::Unsupported)
}

pub(super) fn zero_of(kind: ScalarType) -> Lowered<Option<Node>> {
    Ok(Some(match kind {
        ScalarType::Number | ScalarType::Integer => number(0)?,
        ScalarType::Text => word("")?,
        ScalarType::Boolean => literal(json!(false), "boolean")?,
        ScalarType::Date => day(origin()?)?,
        ScalarType::Blank | ScalarType::Unknown => return Ok(None),
    }))
}

pub(super) fn when(test: Node, yes: Node, no: Node) -> Lowered<Node> {
    named("conditional", "", vec![test, yes, no])
}

pub(super) fn coalesced(operand: Node, fallback: Node) -> Lowered<Node> {
    if solid(&operand.value) {
        return Ok(operand);
    }
    func("coalesce", vec![operand, fallback])
}

pub(super) fn solid(value: &Value) -> bool {
    let args = children(value);
    match kind(value) {
        "literal" => !value["value"].is_null(),
        "modify" => match value["name"].as_str() {
            Some("unavailable" | "rank_values" | "rank_listed") => true,
            Some("total" | "largest" | "smallest" | "mean") => args.iter().any(solid),
            _ => false,
        },
        "func" if value["name"] == "coalesce" => args.iter().any(solid),
        "func" => {
            let whole = args.first().and_then(scalar_type) == Some(ScalarType::Integer);
            (whole || value["name"] != "to_integer") && args.iter().all(solid)
        }
        "unary" => value["op"] == "not" || args.iter().all(solid),
        "binary" => match value["op"].as_str() {
            Some("eq" | "ne") => true,
            Some("div") => false,
            _ => args.iter().all(solid),
        },
        "conditional" => args.iter().skip(1).all(solid),
        _ => false,
    }
}

pub(super) fn unsettled(value: &Value) -> bool {
    let args = children(value);
    match kind(value) {
        "func" => {
            matches!(value["name"].as_str(), Some("substring" | "regexp_replace"))
                && args.first().is_some_and(|text| !solid(text))
        }
        "conditional" => args.iter().skip(1).any(unsettled),
        "modify" => args.first().is_some_and(unsettled),
        _ => false,
    }
}

pub(super) fn settle(value: Node) -> Lowered<Node> {
    if !unsettled(&value.value) {
        return Ok(value);
    }
    match (kind(&value.value), children(&value.value).len()) {
        ("func", _) => known(vec![child(&value.value, 0)?], value),
        ("conditional", 3) => when(
            child(&value.value, 0)?,
            settle(child(&value.value, 1)?)?,
            settle(child(&value.value, 2)?)?,
        ),
        _ => Err(Fail::Unsupported),
    }
}

pub(super) fn unavailable() -> Lowered<Node> {
    modified("unavailable", "", vec![blank()?])
}

fn known(tested: Vec<Node>, value: Node) -> Lowered<Node> {
    let mut missing: Option<Node> = None;
    for operand in tested {
        let empty = binary("eq", operand, blank()?)?;
        missing = Some(match missing {
            Some(others) => binary("or", others, empty)?,
            None => empty,
        });
    }
    match missing {
        Some(missing) => when(missing, unavailable()?, value),
        None => Ok(value),
    }
}

pub(super) fn piece(part: Node) -> Lowered<Node> {
    let part = match scalar_type(&part.value) {
        Some(ScalarType::Blank | ScalarType::Text) => part,
        Some(ScalarType::Integer) => match whole_literal(&part) {
            Some(value) => word(&value.to_string())?,
            None => text(part)?,
        },
        _ => return Err(Fail::Unsupported),
    };
    coalesced(part, word("")?)
}

pub(super) fn separated(
    rows: Vec<(Node, Node)>,
    tests: Vec<Node>,
    separator: &str,
) -> Lowered<Node> {
    let mut parts = Vec::with_capacity(rows.len());
    for (test, part) in rows {
        let part = binary("concat", word(separator)?, part)?;
        parts.push(if is_true(&test) {
            part
        } else {
            when(test, part, word("")?)?
        });
    }
    let skipped = i64::try_from(separator.chars().count()).map_err(|_| Fail::Unsupported)?;
    let shown = func(
        "substring",
        vec![
            balanced("concat", parts)?,
            number(skipped)?,
            number(LONGEST)?,
        ],
    )?;
    if tests.iter().any(is_true) {
        return Ok(shown);
    }
    when(balanced("or", tests)?, shown, blank()?)
}

pub(super) fn joined(parts: Vec<Node>) -> Lowered<Node> {
    let certain = parts.iter().any(|part| solid(&part.value));
    let mut given = Vec::new();
    let mut shown = Vec::new();
    for part in parts {
        if is_blank(&part.value) {
            continue;
        }
        shown.push(piece(part.clone())?);
        if !certain {
            let present = binary("ne", part, blank()?)?;
            given.push(when(present, one()?, blank()?)?);
        }
    }
    let whole = balanced("concat", shown)?;
    if certain {
        return Ok(whole);
    }
    known(vec![func("coalesce", given)?], whole)
}

pub(super) fn extreme(name: &str, op: &str, mut values: Vec<Node>) -> Lowered<Node> {
    if values.len() > 2 {
        return modified(name, "", values);
    }
    let right = values.pop().ok_or(Fail::Unsupported)?;
    let Some(left) = values.pop() else {
        return Ok(right);
    };
    let alone = binary("eq", right.clone(), blank()?)?;
    let ahead = binary(op, left.clone(), right.clone())?;
    when(binary("or", alone, ahead)?, left, right)
}

fn below(operand: &Node, limit: i64) -> Lowered<Node> {
    binary("lt", operand.clone(), number(limit)?)
}

fn is_whole(operand: &Node) -> bool {
    scalar_type(&operand.value) == Some(ScalarType::Integer)
}

fn nearest(operand: Node) -> Lowered<Node> {
    if is_whole(&operand) {
        return Ok(operand);
    }
    let round = |operand: Node| modified("multiple_round", "", vec![operand, one()?]);
    when(
        below(&operand, 0)?,
        negative(round(negative(operand.clone())?)?)?,
        round(operand)?,
    )
}

fn away_from_zero(operand: Node) -> Lowered<Node> {
    let whole = func("to_integer", vec![operand.clone()])?;
    let below = binary("lt", operand.clone(), whole.clone())?;
    let above = binary("gt", operand, whole.clone())?;
    let under = binary("sub", whole.clone(), one()?)?;
    let over = binary("add", whole.clone(), one()?)?;
    when(below, under, when(above, over, whole)?)
}

fn directed(operand: Node, digits: i64, up: bool) -> Lowered<Node> {
    if digits >= 0 && is_whole(&operand) {
        return Ok(operand);
    }
    if !(-9..=0).contains(&digits) {
        return Err(Fail::Unsupported);
    }
    let round = |operand: Node| {
        if up {
            away_from_zero(operand)
        } else {
            func("to_integer", vec![operand])
        }
    };
    if digits == 0 {
        return round(operand);
    }
    let unit = number(10_i64.pow(digits.unsigned_abs() as u32))?;
    binary("mul", round(binary("div", operand, unit.clone())?)?, unit)
}

fn floor(operand: Node) -> Lowered<Node> {
    if is_whole(&operand) {
        return Ok(operand);
    }
    let whole = func("to_integer", vec![operand.clone()])?;
    when(
        binary("lt", operand, whole.clone())?,
        binary("sub", whole.clone(), one()?)?,
        whole,
    )
}

fn text(operand: Node) -> Lowered<Node> {
    let shown = match scalar_type(&operand.value) {
        Some(ScalarType::Text) => operand,
        Some(ScalarType::Integer) => func("to_integer", vec![operand])?,
        _ => return Err(Fail::Unsupported),
    };
    func("to_string", vec![shown])
}

fn length_of(operand: &Node) -> Lowered<Node> {
    let length = func("length", vec![text(operand.clone())?])?;
    coalesced(length, number(0)?)
}

fn cut(operand: Node, start: Node, count: Node) -> Lowered<Node> {
    let shape = if whole_literal(&count).is_some() {
        ""
    } else {
        "counted"
    };
    let args = vec![text(operand)?, start, count];
    node("func", Value::Null, "unknown", "substring", "", shape, args)
}

fn at_least(counts: &[(&Node, i64)], value: Node) -> Lowered<Node> {
    let mut wrong = Vec::new();
    for (count, least) in counts {
        if let Some(count) = whole_literal(count) {
            if !(*least..=LONGEST).contains(&count) {
                return Err(Fail::Unsupported);
            }
            continue;
        }
        if !is_whole(count) {
            return Err(Fail::Unsupported);
        }
        if !solid(&count.value) {
            wrong.push(binary("eq", (*count).clone(), blank()?)?);
        }
        wrong.push(below(count, *least)?);
    }
    if wrong.is_empty() {
        return Ok(value);
    }
    when(balanced("or", wrong)?, unavailable()?, value)
}

fn ending(operand: Node, count: &Node) -> Lowered<Node> {
    let size = length_of(&operand)?;
    if let [whole, skipped] = children(&count.value)
        && count.value["op"] == "sub"
        && *whole == size.value
        && let Some(skipped) = skipped["value"].as_i64().filter(|skipped| *skipped >= 0)
    {
        let shown = cut(operand, number(skipped)?, number(LONGEST)?)?;
        return when(below(&size, skipped)?, unavailable()?, shown);
    }
    let start = when(
        binary("lt", size.clone(), count.clone())?,
        number(0)?,
        binary("sub", size, count.clone())?,
    )?;
    at_least(&[(count, 0)], cut(operand, start, number(LONGEST)?)?)
}

fn replaced(operand: Node, pattern: &str, replacement: &str) -> Lowered<Node> {
    func(
        "regexp_replace",
        vec![operand, word(pattern)?, word(replacement)?],
    )
}

fn is_date(operand: &Node) -> bool {
    matches!(
        scalar_type(&operand.value),
        Some(ScalarType::Date | ScalarType::Unknown)
    )
}

fn dated(operand: Node) -> Lowered<Node> {
    if !is_date(&operand) {
        return Err(Fail::Unsupported);
    }
    coalesced(operand, day(origin()?)?)
}

fn moved(operand: Node, unit: &str, count: i64) -> Lowered<Node> {
    if !(-MAX_SHIFT..=MAX_SHIFT).contains(&count) {
        return Err(Fail::Unsupported);
    }
    func("date_add", vec![operand, word(unit)?, number(count)?])
}

pub(super) fn shifted(operand: Node, unit: &str, count: i64) -> Lowered<Node> {
    if !is_date(&operand) {
        return Err(Fail::Unsupported);
    }
    let result = moved(operand.clone(), unit, count)?;
    if solid(&operand.value) {
        return Ok(result);
    }
    let (months, days) = if unit == "days" {
        (0, count)
    } else {
        (count, 0)
    };
    let empty = day(moved_day(origin()?, months, days).ok_or(Fail::Unsupported)?)?;
    when(binary("eq", operand, blank()?)?, empty, result)
}

fn start_of(operand: Node, unit: &str) -> Lowered<Node> {
    func("date_trunc", vec![operand, word(unit)?])
}

fn month_end(operand: Node, months: i64) -> Lowered<Node> {
    let next = moved(
        start_of(operand, "month")?,
        "months",
        months.checked_add(1).ok_or(Fail::Unsupported)?,
    )?;
    moved(next, "days", -1)
}

fn whole_part(part: Node) -> Lowered<Node> {
    if is_blank(&part.value) {
        return number(0);
    }
    if !numeric(&part) {
        return Err(Fail::Unsupported);
    }
    nearest(part)
}

fn written_date(text: &str) -> Option<NaiveDate> {
    let parts: Vec<&str> = text.split(['-', '/']).collect();
    let [first, second, third] = parts[..] else {
        return None;
    };
    if parts
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let number = |part: &str| part.parse::<u32>().ok();
    let (year, month, day) = match (first.len(), second.len(), third.len()) {
        (4, 1 | 2, 1 | 2) => (first, number(second)?, number(third)?),
        (1 | 2, 1 | 2, 4) => {
            let (left, right) = (number(first)?, number(second)?);
            if left == right || right > 12 {
                (third, left, right)
            } else if left > 12 {
                (third, right, left)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    NaiveDate::from_ymd_opt(year.parse().ok()?, month, day)
}

fn date_of(year: Node, month: Node, date: Node) -> Lowered<Node> {
    let [year, month, date] = [whole_part(year)?, whole_part(month)?, whole_part(date)?];
    let given = whole_literal(&year);
    if given.is_some_and(|year| !(FIRST_YEAR..=LAST_YEAR).contains(&year)) {
        return Err(Fail::Unsupported);
    }
    if let (Some(year), Some(month), Some(date)) =
        (given, whole_literal(&month), whole_literal(&date))
    {
        return day(calendar_day(year, month, date).ok_or(Fail::Unsupported)?);
    }
    let year = if given.is_some() {
        year
    } else {
        let year = coalesced(year, number(0)?)?;
        when(below(&year, FIRST_YEAR)?, unavailable()?, year)?
    };
    let months = binary(
        "add",
        binary("mul", year, number(12)?)?,
        coalesced(month, number(0)?)?,
    )?;
    let months = binary("sub", months, number(FIRST_YEAR * 12 + 1)?)?;
    let days = binary("sub", coalesced(date, number(0)?)?, one()?)?;
    let first = NaiveDate::from_ymd_opt(FIRST_YEAR as i32, 1, 1).ok_or(Fail::Unsupported)?;
    let start = func(
        "date_add",
        vec![
            day(first)?,
            word("months")?,
            func("to_integer", vec![months])?,
        ],
    )?;
    func(
        "date_add",
        vec![start, word("days")?, func("to_integer", vec![days])?],
    )
}

fn date_difference(start: Node, end: Node, unit: &str) -> Lowered<Node> {
    if ![&start, &end].into_iter().all(is_date) {
        return Err(Fail::Unsupported);
    }
    let open = [&start, &end]
        .into_iter()
        .filter(|date| !solid(&date.value))
        .cloned()
        .collect();
    let days = |unit: &str| {
        func(
            "date_diff",
            vec![start_of(start.clone(), unit)?, start_of(end.clone(), unit)?],
        )
    };
    let position = |date: &Node| {
        let year = func("year", vec![date.clone()])?;
        let (parts, name) = match unit {
            "month" => (12, "month"),
            "quarter" => (4, "quarter"),
            _ => return Ok(year),
        };
        binary(
            "add",
            binary("mul", year, number(parts)?)?,
            func(name, vec![date.clone()])?,
        )
    };
    let passed = match unit {
        "day" => days("day")?,
        "week" => func(
            "to_integer",
            vec![binary("div", days("week_sunday")?, number(7)?)?],
        )?,
        "month" | "quarter" | "year" => binary("sub", position(&end)?, position(&start)?)?,
        _ => return Err(Fail::Unsupported),
    };
    known(open, passed)
}

fn padded(part: Node) -> Lowered<Node> {
    let shown = func("to_string", vec![part.clone()])?;
    when(
        below(&part, 10)?,
        binary("concat", word("0")?, shown.clone())?,
        shown,
    )
}

fn month_name(month: Node, width: usize) -> Lowered<Node> {
    let names: String = MONTHS
        .iter()
        .map(|name| format!("{:<width$}", &name[..name.len().min(width)]))
        .collect();
    let width = i64::try_from(width).map_err(|_| Fail::Unsupported)?;
    let start = binary("mul", binary("sub", month, number(1)?)?, number(width)?)?;
    let shown = func("substring", vec![word(&names)?, start, number(width)?])?;
    if width == ABBREVIATED {
        return Ok(shown);
    }
    replaced(shown, " +$", "")
}

enum Mark {
    Field(char, usize),
    Fixed(char),
}

fn date_marks(pattern: &str) -> Lowered<Vec<Mark>> {
    let mut marks = Vec::new();
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            ' ' | '-' | '/' | '.' | ',' | ':' => marks.push(Mark::Fixed(character)),
            '\\' => marks.push(Mark::Fixed(characters.next().ok_or(Fail::Unsupported)?)),
            '"' => loop {
                match characters.next().ok_or(Fail::Unsupported)? {
                    '"' => break,
                    quoted => marks.push(Mark::Fixed(quoted)),
                }
            },
            _ => {
                let mut count = 1;
                while characters.next_if_eq(&character).is_some() {
                    count += 1;
                }
                marks.push(Mark::Field(character, count));
            }
        }
    }
    Ok(marks)
}

fn date_text(date: &Node, pattern: &str, english: bool) -> Lowered<Node> {
    let marks = date_marks(pattern)?;
    let fields: Vec<char> = marks
        .iter()
        .filter_map(|mark| match mark {
            Mark::Field(name, _) => Some(*name),
            Mark::Fixed(_) => None,
        })
        .collect();
    if fields.is_empty() {
        return Err(Fail::Unsupported);
    }
    let mut parts = Vec::new();
    let mut fixed = String::new();
    let mut place = 0;
    for mark in marks {
        let (name, count) = match mark {
            Mark::Fixed(character) => {
                fixed.push(character);
                continue;
            }
            Mark::Field(name, count) => (name, count),
        };
        let timed = place > 0 && fields[place - 1] == 'H' || fields.get(place + 1) == Some(&'s');
        place += 1;
        let part = match name {
            'y' | 'Y' => "year",
            'q' | 'Q' => "quarter",
            'd' | 'D' => "day",
            'm' if timed => "minute",
            'm' | 'M' if !timed => "month",
            'H' => "hour",
            's' => "second",
            _ => return Err(Fail::Unsupported),
        };
        let value = func(part, vec![date.clone()])?;
        let shown = match (part, count) {
            ("year", 4) | ("quarter", 1) => func("to_string", vec![value])?,
            ("year", 2) => {
                let year = func("to_string", vec![value])?;
                func("substring", vec![year, number(2)?, number(2)?])?
            }
            ("year" | "quarter", _) => return Err(Fail::Unsupported),
            ("month", 3) if english => month_name(value, 3)?,
            ("month", 4) if english => month_name(value, 9)?,
            (_, 1) => func("to_string", vec![value])?,
            (_, 2) => padded(value)?,
            _ => return Err(Fail::Unsupported),
        };
        if !fixed.is_empty() {
            parts.push(word(&std::mem::take(&mut fixed))?);
        }
        parts.push(shown);
    }
    if !fixed.is_empty() {
        parts.push(word(&fixed)?);
    }
    let mut parts = parts.into_iter();
    let first = parts.next().ok_or(Fail::Unsupported)?;
    parts.try_fold(first, |text, part| binary("concat", text, part))
}

fn number_text(
    amount: Node,
    scale: usize,
    grouped: bool,
    percent: bool,
    (decimal, group): (char, char),
) -> Lowered<Node> {
    let whole = is_whole(&amount);
    let digits = i64::try_from(scale).map_err(|_| Fail::Unsupported)?;
    if digits > MAX_DIGITS {
        return Err(Fail::Unsupported);
    }
    let mut shown = if whole {
        let amount = if percent {
            binary("mul", amount, number(100)?)?
        } else {
            amount
        };
        func("to_string", vec![func("to_integer", vec![amount])?])?
    } else {
        let factor = if percent { 100 } else { 1 };
        let args = vec![amount, number(digits)?, number(factor)?];
        let shown = modified("fixed_text", "", args)?;
        if scale > 0 && decimal != '.' {
            replaced(shown, r"\.", &decimal.to_string())?
        } else {
            shown
        }
    };
    if grouped {
        let split = format!(r"\1{group}\2");
        for _ in 0..GROUPS {
            shown = replaced(shown, r"^(-?\d+)(\d{3})", &split)?;
        }
    }
    let mut suffix = String::new();
    if whole && scale > 0 {
        suffix.push(decimal);
        suffix.push_str(&"0".repeat(scale));
    }
    if percent {
        suffix.push('%');
    }
    if suffix.is_empty() {
        return Ok(shown);
    }
    binary("concat", shown, word(&suffix)?)
}

fn formatted(operand: Node, pattern: &str, context: &Context) -> Lowered<Node> {
    let shown = match Pattern::parse(pattern) {
        Ok(Pattern::Number {
            whole: 1,
            scale,
            grouped,
            percent,
        }) if numeric(&operand) => {
            number_text(operand, scale, grouped, percent, context.separators)?
        }
        _ if pattern.chars().count() > 1 && is_date(&operand) => {
            date_text(&operand, pattern, context.english)?
        }
        _ => return Err(Fail::Unsupported),
    };
    func("coalesce", vec![shown, word("")?])
}

pub(super) fn period(name: &str, args: &[Node]) -> Lowered<Node> {
    let field = args
        .first()
        .filter(|field| is_field(field) && is_date(field))
        .ok_or(Fail::Unsupported)?;
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    let named_unit = |text: &str| match text {
        "DAY" => Ok("day"),
        "MONTH" | "MTD" => Ok("month"),
        "QUARTER" | "QTD" => Ok("quarter"),
        "YEAR" | "YTD" => Ok("year"),
        _ => Err(Fail::Unsupported),
    };
    let (family, count, unit) = match args {
        [_] if name == "SAMEPERIODLASTYEAR" => ("DATEADD", -1, "year"),
        [_] => {
            let (family, unit) = ["PREVIOUS", "NEXT", "DATES"]
                .into_iter()
                .find_map(|family| Some((family, name.strip_prefix(family)?)))
                .ok_or(Fail::Unsupported)?;
            (family, 0, named_unit(unit)?)
        }
        [_, count, unit] if kind(&unit.value) == "unit" => (
            name,
            whole_literal(count)
                .filter(|count| (-1000..=1000).contains(count))
                .ok_or(Fail::Unsupported)?,
            named_unit(unit.value["name"].as_str().unwrap_or_default())?,
        ),
        _ => return Err(Fail::Unsupported),
    };
    let (span, size) = match unit {
        "day" => ("days", 1),
        "month" => ("months", 1),
        "quarter" => ("months", 3),
        _ => ("months", 12),
    };
    let first = aggregate("min", entity, vec![field.clone()])?;
    let last = aggregate("max", entity, vec![field.clone()])?;
    let step = |operand: Node, count: i64| moved(operand, span, count * size);
    let (low, high, shape) = match family {
        "PREVIOUS" => {
            let start = start_of(first, unit)?;
            (step(start.clone(), -1)?, start, "calendar")
        }
        "NEXT" => {
            let start = start_of(last, unit)?;
            (step(start.clone(), 1)?, step(start, 2)?, "calendar")
        }
        "DATES" if unit != "day" => (
            start_of(last.clone(), unit)?,
            moved(start_of(last, "day")?, "days", 1)?,
            "calendar",
        ),
        "PARALLELPERIOD" if unit != "day" => (
            step(start_of(first, unit)?, count)?,
            step(start_of(last, unit)?, count + 1)?,
            "contiguous",
        ),
        "DATEADD" if unit == "day" => (
            step(start_of(first, unit)?, count)?,
            step(start_of(last, unit)?, count + 1)?,
            "contiguous",
        ),
        "DATEADD" => {
            let closing = start_of(last.clone(), "day")?;
            let end = step(closing.clone(), count)?;
            let several = binary("ne", first.clone(), last.clone())?;
            let complete = binary("eq", closing, month_end(last, 0)?)?;
            let end = when(
                binary("and", several, complete)?,
                month_end(end.clone(), 0)?,
                end,
            )?;
            (
                step(start_of(first, "day")?, count)?,
                moved(end, "days", 1)?,
                "shifted",
            )
        }
        _ => return Err(Fail::Unsupported),
    };
    let range = binary(
        "and",
        binary("ge", field.clone(), low)?,
        binary("lt", field.clone(), high)?,
    )?;
    node(
        "reset_rows",
        Value::Null,
        "unknown",
        entity,
        "",
        shape,
        vec![range],
    )
}

pub(super) fn scalar(name: &str, args: Vec<Node>, context: &Context) -> Lowered<Node> {
    let mut given = args.into_iter();
    let args: [Option<Node>; 4] = std::array::from_fn(|_| given.next());
    if given.next().is_some() {
        return Err(Fail::Unsupported);
    }
    match (name, args) {
        ("TODAY", [None, ..]) => func("today", Vec::new()),
        ("NOW", [None, ..]) => func("now", Vec::new()),
        ("ABS", [Some(x), None, ..]) if numeric(&x) => when(below(&x, 0)?, negative(x.clone())?, x),
        ("INT", [Some(x), None, ..]) if numeric(&x) => floor(x),
        ("INT", [Some(x), None, ..]) if is_predicate(&x) => when(x, one()?, number(0)?),
        ("UNICHAR", [Some(code), None, ..]) => {
            let shown = whole_literal(&code)
                .and_then(|code| u32::try_from(code).ok())
                .filter(|code| *code > 0)
                .and_then(char::from_u32);
            word(&shown.ok_or(Fail::Unsupported)?.to_string())
        }
        ("TRUNC", [Some(x), digits, None, _])
            if numeric(&x) && digits.as_ref().is_none_or(|digits| is_zero(&digits.value)) =>
        {
            func("to_integer", vec![x])
        }
        ("ROUND", [Some(x), Some(digits), None, _]) if numeric(&x) => {
            match whole_literal(&digits).ok_or(Fail::Unsupported)? {
                0 => nearest(x),
                1.. if is_whole(&x) => Ok(x),
                digits @ -9..=MAX_DIGITS => {
                    let args = vec![x, number(digits)?];
                    node("func", Value::Null, "unknown", "round", "", "away", args)
                }
                _ => Err(Fail::Unsupported),
            }
        }
        ("ROUNDUP" | "ROUNDDOWN", [Some(x), Some(digits), None, _]) if numeric(&x) => {
            let digits = whole_literal(&digits).ok_or(Fail::Unsupported)?;
            directed(x, digits, name == "ROUNDUP")
        }
        ("DIVIDE", [Some(x), Some(y), Some(other), None])
            if [&x, &y, &other].into_iter().all(numeric) =>
        {
            let empty = binary("eq", coalesced(y.clone(), number(0)?)?, number(0)?)?;
            when(empty, other, binary("div", x, y)?)
        }
        ("FORMAT", [Some(x), Some(pattern), None, _]) if is_literal(&pattern) => {
            let pattern = pattern.value["value"].as_str().ok_or(Fail::Unsupported)?;
            formatted(x, pattern, context)
        }
        ("LEFT", [Some(x), count, None, _]) => {
            let count = count.map_or_else(|| number(1), Ok)?;
            at_least(&[(&count, 0)], cut(x, number(0)?, count.clone())?)
        }
        ("RIGHT", [Some(x), count, None, _]) => ending(x, &count.map_or_else(|| number(1), Ok)?),
        ("MID", [Some(x), Some(start), Some(count), None]) => {
            let skipped = match whole_literal(&start) {
                Some(start) => number(start.checked_sub(1).ok_or(Fail::Unsupported)?)?,
                None => binary("sub", start.clone(), number(1)?)?,
            };
            let shown = cut(x, skipped, count.clone())?;
            at_least(&[(&start, 1), (&count, 0)], shown)
        }
        ("LEN", [Some(x), None, ..]) => length_of(&x),
        ("TRIM", [Some(x), None, ..]) => replaced(replaced(text(x)?, "^ +| +$", "")?, " +", " "),
        ("SUBSTITUTE", [Some(x), Some(old), Some(new), None])
            if is_literal(&old) && is_literal(&new) =>
        {
            let old = old.value["value"].as_str().filter(|old| !old.is_empty());
            let new = new.value["value"].as_str().ok_or(Fail::Unsupported)?;
            replaced(
                text(x)?,
                &regex::escape(old.ok_or(Fail::Unsupported)?),
                &new.replace('\\', r"\\"),
            )
        }
        ("YEAR" | "QUARTER" | "MONTH" | "DAY", [Some(x), None, ..]) => {
            func(&name.to_ascii_lowercase(), vec![dated(x)?])
        }
        ("DATE", [Some(year), Some(month), Some(date), None]) => date_of(year, month, date),
        ("DATEVALUE", [Some(x), None, ..]) if is_literal(&x) => {
            let written = x.value["value"].as_str().and_then(written_date);
            day(written.ok_or(Fail::Unsupported)?)
        }
        ("EOMONTH", [Some(x), Some(months), None, _]) => {
            month_end(dated(x)?, whole_literal(&months).ok_or(Fail::Unsupported)?)
        }
        ("EDATE", [Some(x), Some(months), None, _]) => shifted(
            x,
            "months",
            whole_literal(&months).ok_or(Fail::Unsupported)?,
        ),
        ("DATEDIFF", [Some(start), Some(end), Some(unit), None]) if kind(&unit.value) == "unit" => {
            let unit = unit.value["name"].as_str().unwrap_or_default();
            date_difference(start, end, &unit.to_ascii_lowercase())
        }
        _ => Err(Fail::Unsupported),
    }
}
