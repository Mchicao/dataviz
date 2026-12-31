use super::context::{
    ScalarType, aggregate, balanced, children, distinct_values, is_field, is_literal, is_predicate,
    is_true, modified, named, negative, numeric, one, scalar_type, shaped, supported_scope,
    unwrap_outer,
};
use super::filters::child;
use super::*;
use crate::calculated_columns::value::{Pattern, calendar_day, moved as moved_day};
use chrono::{Datelike, NaiveDate, NaiveDateTime};

const ORIGIN: (i32, u32, u32) = (1899, 12, 30);
const MOMENT: &str = "%Y-%m-%dT%H:%M:%S";
const FIRST_YEAR: i64 = 1900;
const LAST_YEAR: i64 = 9999;
const MAX_SHIFT: i64 = 100_000;
const GROUPS: usize = 6;
const MAX_DIGITS: i64 = 14;
const ABBREVIATED: usize = 3;
const LONGEST: i64 = i32::MAX as i64;
const LANGUAGES: [(&str, Names); 6] = [
    (
        "en",
        Names {
            days: "Sunday Monday Tuesday Wednesday Thursday Friday Saturday",
            months: "January February March April May June July August September October November December",
        },
    ),
    (
        "es",
        Names {
            days: "domingo lunes martes miércoles jueves viernes sábado",
            months: "enero febrero marzo abril mayo junio julio agosto septiembre octubre noviembre diciembre",
        },
    ),
    (
        "pt",
        Names {
            days: "domingo segunda-feira terça-feira quarta-feira quinta-feira sexta-feira sábado",
            months: "janeiro fevereiro março abril maio junho julho agosto setembro outubro novembro dezembro",
        },
    ),
    (
        "fr",
        Names {
            days: "dimanche lundi mardi mercredi jeudi vendredi samedi",
            months: "janvier février mars avril mai juin juillet août septembre octobre novembre décembre",
        },
    ),
    (
        "it",
        Names {
            days: "domenica lunedì martedì mercoledì giovedì venerdì sabato",
            months: "gennaio febbraio marzo aprile maggio giugno luglio agosto settembre ottobre novembre dicembre",
        },
    ),
    (
        "de",
        Names {
            days: "Sonntag Montag Dienstag Mittwoch Donnerstag Freitag Samstag",
            months: "Januar Februar März April Mai Juni Juli August September Oktober November Dezember",
        },
    ),
];
const SHORT_MONTHS: [&str; 2] = ["es-es", "pt-br"];

#[derive(Clone, Copy)]
pub(super) struct Names {
    days: &'static str,
    months: &'static str,
}

#[derive(Clone, Copy)]
pub(super) struct Speech {
    names: Names,
    english: bool,
    short_months: bool,
}

pub(super) fn speech(culture: &str) -> Option<Speech> {
    let culture = culture.to_ascii_lowercase();
    let language = culture.split('-').next().unwrap_or_default();
    let (_, names) = LANGUAGES.iter().find(|(name, _)| *name == language)?;
    let english = language == "en";
    Some(Speech {
        names: *names,
        english,
        short_months: english || SHORT_MONTHS.contains(&culture.as_str()),
    })
}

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

pub(super) fn unavailable() -> Lowered<Node> {
    modified("unavailable", "", vec![blank()?])
}

pub(super) fn piece(part: Node, context: &Context) -> Lowered<Node> {
    if let Some(shown) = chosen_or_text(&part)? {
        return Ok(shown);
    }
    let part = match scalar_type(&part.value) {
        Some(ScalarType::Date) if context.style.american => general_date(&part)?,
        Some(ScalarType::Blank | ScalarType::Text) => part,
        Some(ScalarType::Integer) => match whole_literal(&part) {
            Some(value) => word(&value.to_string())?,
            None => text(part)?,
        },
        Some(ScalarType::Number) => {
            let args = vec![part];
            let shown = node(
                "func",
                Value::Null,
                "unknown",
                "to_string",
                "",
                "general",
                args,
            )?;
            match context.style.separators.0 {
                '.' => shown,
                decimal => replaced(shown, r"\.", &decimal.to_string())?,
            }
        }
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

pub(super) fn joined(parts: Vec<Node>, context: &Context) -> Lowered<Node> {
    let certain = parts.iter().any(|part| solid(&part.value));
    let mut given = Vec::new();
    let mut shown = Vec::new();
    for part in parts {
        if is_blank(&part.value) {
            continue;
        }
        shown.push(piece(part.clone(), context)?);
        if !certain {
            let present = binary("ne", part, blank()?)?;
            given.push(when(present, one()?, blank()?)?);
        }
    }
    let whole = balanced("concat", shown)?;
    if certain {
        return Ok(whole);
    }
    let nothing = binary("eq", func("coalesce", given)?, blank()?)?;
    when(nothing, blank()?, whole)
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

fn steady(operand: Node) -> Lowered<Node> {
    if is_whole(&operand) || is_literal(&operand) {
        return Ok(operand);
    }
    func("steady", vec![operand])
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
    if !(-9..=9).contains(&digits) {
        return Err(Fail::Unsupported);
    }
    let round = |operand: Node| {
        let operand = steady(operand)?;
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
    if digits > 0 {
        return binary("div", round(binary("mul", operand, unit.clone())?)?, unit);
    }
    binary("mul", round(binary("div", operand, unit.clone())?)?, unit)
}

fn floor(operand: Node) -> Lowered<Node> {
    if is_whole(&operand) {
        return Ok(operand);
    }
    let operand = steady(operand)?;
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

fn place_of(operand: &Node, sought: &Node, folded: bool) -> Lowered<Node> {
    let wanted = sought.value["value"].as_str().unwrap_or_default();
    if !is_literal(sought) || wanted.is_empty() || folded && wanted.contains(['?', '*', '~']) {
        return Err(Fail::Unsupported);
    }
    let shape = if folded { "folded" } else { "" };
    let args = vec![text(operand.clone())?, sought.clone()];
    let place = node("func", Value::Null, "unknown", "position", "", shape, args)?;
    coalesced(place, number(0)?)
}

fn fallible(ratio: &Value) -> bool {
    fn risky(value: &Value) -> bool {
        match kind(value) {
            "measure_ref" => true,
            "binary" if value["op"] == "div" => true,
            "func" => value["name"] != "coalesce" || children(value).iter().any(risky),
            _ => children(value).iter().any(risky),
        }
    }
    children(ratio).iter().any(risky)
}

pub(super) fn elapsed(start: Node, end: Node) -> Lowered<Node> {
    let certain = solid(&start.value) || solid(&end.value);
    let either = func("coalesce", vec![end.clone(), start.clone()])?;
    let days = func("date_span", vec![dated(start)?, dated(end)?])?;
    if certain {
        return Ok(days);
    }
    when(binary("eq", either, blank()?)?, blank()?, days)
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
    let open: Vec<Node> = [&start, &end]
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
    open.into_iter().try_fold(passed, |passed, date| {
        when(binary("eq", date, blank()?)?, blank()?, passed)
    })
}

fn time_literal(node: &Node) -> Option<NaiveDateTime> {
    if !is_literal(node) || node.value["data_type"] != "timestamp" {
        return None;
    }
    NaiveDateTime::parse_from_str(node.value["value"].as_str()?, MOMENT).ok()
}

fn time_of(parts: [&Node; 3]) -> Lowered<Node> {
    let mut seconds = 0_i64;
    for (part, size) in parts.into_iter().zip([3600, 60, 1]) {
        let count = whole_literal(part)
            .filter(|count| (0..=32767).contains(count))
            .ok_or(Fail::Unsupported)?;
        seconds += count * size;
    }
    let start = origin()?.and_time(chrono::NaiveTime::MIN);
    let found = start + chrono::Duration::seconds(seconds % 86_400);
    literal(json!(found.format(MOMENT).to_string()), "timestamp")
}

pub(super) fn timed(date: &Node, time: &Node) -> Lowered<Option<Node>> {
    let Some(time) = time_literal(time) else {
        return Ok(None);
    };
    let start = origin()?.and_time(chrono::NaiveTime::MIN);
    let given = date.value["value"].as_str().unwrap_or_default();
    let given = match date.value["data_type"].as_str() {
        Some("date") if is_literal(date) => given
            .parse::<NaiveDate>()
            .map_err(|_| Fail::Unsupported)?
            .and_time(chrono::NaiveTime::MIN),
        _ => time_literal(date).ok_or(Fail::Unsupported)?,
    };
    let found = given
        .checked_add_signed(time - start)
        .ok_or(Fail::Unsupported)?;
    literal(json!(found.format(MOMENT).to_string()), "timestamp").map(Some)
}

pub(super) fn advanced(operand: Node, unit: &str, count: Node, given: &[Node]) -> Lowered<Node> {
    if !is_date(&operand) || !given.iter().all(is_whole) {
        return Err(Fail::Unsupported);
    }
    let certain = solid(&operand.value) || given.iter().any(|part| solid(&part.value));
    let count = func("to_integer", vec![coalesced(count, number(0)?)?])?;
    let args = vec![dated(operand.clone())?, word(unit)?, count];
    let found = func("date_add", args)?;
    if certain {
        return Ok(found);
    }
    let mut missing = vec![binary("eq", operand, blank()?)?];
    for part in given {
        missing.push(binary("eq", part.clone(), blank()?)?);
    }
    when(balanced("and", missing)?, blank()?, found)
}

fn padded(part: Node) -> Lowered<Node> {
    let shown = func("to_string", vec![part.clone()])?;
    when(
        below(&part, 10)?,
        binary("concat", word("0")?, shown.clone())?,
        shown,
    )
}

fn named_part(names: &str, place: Node, first: i64, short: bool) -> Lowered<Node> {
    let lengths = names.split(' ').map(|name| name.chars().count());
    let width = if short {
        ABBREVIATED
    } else {
        lengths.max().unwrap_or_default()
    };
    let names: String = names
        .split(' ')
        .map(|name| {
            let name: String = name.chars().take(width).collect();
            format!("{name:<width$}")
        })
        .collect();
    let width = i64::try_from(width).map_err(|_| Fail::Unsupported)?;
    let place = if first == 0 {
        place
    } else {
        binary("sub", place, number(first)?)?
    };
    let start = binary("mul", place, number(width)?)?;
    let shown = func("substring", vec![word(&names)?, start, number(width)?])?;
    if short {
        return Ok(shown);
    }
    replaced(shown, " +$", "")
}

enum Mark {
    Field(char, usize),
    Fixed(char),
    Half,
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
            'A' | 'a' => {
                for expected in "M/PM".chars() {
                    characters
                        .next_if(|next| next.eq_ignore_ascii_case(&expected))
                        .ok_or(Fail::Unsupported)?;
                }
                marks.push(Mark::Half);
            }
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

fn weekday(date: Node, week: &str) -> Lowered<Node> {
    let args = vec![start_of(date.clone(), week)?, start_of(date, "day")?];
    func("date_diff", args)
}

fn date_text(date: &Node, pattern: &str, speech: Option<Speech>) -> Lowered<Node> {
    let english = speech.is_some_and(|speech| speech.english);
    let months = speech.filter(|speech| speech.short_months);
    let marks = date_marks(pattern)?;
    let halved = marks.iter().any(|mark| matches!(mark, Mark::Half));
    let fields: Vec<char> = marks
        .iter()
        .filter_map(|mark| match mark {
            Mark::Field(name, _) => Some(*name),
            Mark::Fixed(_) | Mark::Half => None,
        })
        .collect();
    if fields.is_empty() || (halved && !english) {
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
            Mark::Half => {
                if !fixed.is_empty() {
                    parts.push(word(&std::mem::take(&mut fixed))?);
                }
                let hour = func("hour", vec![date.clone()])?;
                parts.push(when(below(&hour, 12)?, word("AM")?, word("PM")?)?);
                continue;
            }
            Mark::Field(name, count) => (name, count),
        };
        let timed = place > 0 && matches!(fields[place - 1], 'H' | 'h')
            || fields.get(place + 1) == Some(&'s');
        place += 1;
        let part = match name {
            'y' | 'Y' => "year",
            'q' | 'Q' => "quarter",
            'd' | 'D' => "day",
            'm' if timed => "minute",
            'm' | 'M' if !timed => "month",
            'H' | 'h' => "hour",
            'n' | 'N' => "minute",
            's' => "second",
            _ => return Err(Fail::Unsupported),
        };
        let value = if part == "hour" && halved {
            let hour = func(part, vec![date.clone()])?;
            let late = binary("sub", hour.clone(), number(12)?)?;
            let hour = when(below(&hour, 13)?, hour, late)?;
            when(below(&hour, 1)?, number(12)?, hour)?
        } else {
            func(part, vec![date.clone()])?
        };
        let shown = match (part, count) {
            ("year", 4) | ("quarter", 1) => func("to_string", vec![value])?,
            ("year", 2) => {
                let year = func("to_string", vec![value])?;
                func("substring", vec![year, number(2)?, number(2)?])?
            }
            ("year" | "quarter", _) => return Err(Fail::Unsupported),
            ("month", 3) => {
                let speech = months.ok_or(Fail::Unsupported)?;
                named_part(speech.names.months, value, 1, true)?
            }
            ("month", 4) => {
                let speech = speech.ok_or(Fail::Unsupported)?;
                named_part(speech.names.months, value, 1, false)?
            }
            ("day", 3 | 4) if english || count == 4 => {
                let speech = speech.ok_or(Fail::Unsupported)?;
                let place = weekday(date.clone(), "week_sunday")?;
                named_part(speech.names.days, place, 0, count == 3)?
            }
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

fn general_date(date: &Node) -> Lowered<Node> {
    let day = date_text(date, "m/d/yyyy", speech("en"))?;
    let time = date_text(date, " h:mm:ss AM/PM", speech("en"))?;
    let whole = binary("eq", date.clone(), start_of(date.clone(), "day")?)?;
    when(whole, day.clone(), binary("concat", day, time)?)
}

fn chosen_or_text(part: &Node) -> Lowered<Option<Node>> {
    let [field, other] = children(&part.value) else {
        return Ok(None);
    };
    if part.value["name"] != "selected_value"
        || scalar_type(field) != Some(ScalarType::Integer)
        || scalar_type(other) != Some(ScalarType::Text)
    {
        return Ok(None);
    }
    let field = child(&part.value, 0)?;
    let single = binary("eq", distinct_values(field.clone())?, one()?)?;
    let found = modified("selected_value", "", vec![field, blank()?])?;
    let shown = coalesced(text(found)?, word("")?)?;
    when(single, shown, child(&part.value, 1)?).map(Some)
}

fn number_text(
    amount: Node,
    layout: &Layout,
    tail: &str,
    (decimal, group): (char, char),
) -> Lowered<Node> {
    let whole = is_whole(&amount);
    let scale = layout.scale + layout.optional;
    let digits = i64::try_from(scale).map_err(|_| Fail::Unsupported)?;
    if digits > MAX_DIGITS || layout.whole > GROUPS {
        return Err(Fail::Unsupported);
    }
    let mut shown = if whole {
        let amount = if layout.percent {
            binary("mul", amount, number(100)?)?
        } else {
            amount
        };
        func("to_string", vec![func("to_integer", vec![amount])?])?
    } else {
        let factor = if layout.percent { 100 } else { 1 };
        let args = vec![amount, number(digits)?, number(factor)?];
        let shown = modified("fixed_text", "", args)?;
        if scale > 0 && decimal != '.' {
            replaced(shown, r"\.", &decimal.to_string())?
        } else {
            shown
        }
    };
    let point = regex::escape(&decimal.to_string());
    if layout.whole == 0 {
        shown = replaced(shown, &format!("^(-?)0({point}|$)"), r"\1\2")?;
    }
    for given in 1..layout.whole {
        let zeros = "0".repeat(layout.whole - given);
        let found = format!(r"^(-?)(\d{{{given}}})({point}|$)");
        shown = replaced(shown, &found, &format!(r"\1{zeros}\2\3"))?;
    }
    if !whole && layout.optional > 0 {
        shown = replaced(shown, &format!("0{{1,{}}}$", layout.optional), "")?;
    }
    if layout.grouped {
        let split = format!(r"\1{group}\2");
        for _ in 0..GROUPS {
            shown = replaced(shown, r"^(-?\d+)(\d{3})", &split)?;
        }
    }
    let mut suffix = String::new();
    if whole && scale > 0 {
        suffix.push(decimal);
        suffix.push_str(&"0".repeat(layout.scale));
    }
    suffix.push_str(tail);
    if suffix.is_empty() {
        return Ok(shown);
    }
    binary("concat", shown, word(&suffix)?)
}

#[derive(Default)]
struct Layout {
    before: String,
    after: String,
    whole: usize,
    scale: usize,
    optional: usize,
    thousands: u32,
    grouped: bool,
    percent: bool,
    literal: bool,
}

impl Layout {
    fn parse(text: &str) -> Lowered<Self> {
        let mut layout = Self {
            literal: true,
            ..Self::default()
        };
        let mut places = String::new();
        let mut ended = false;
        let mut characters = text.chars();
        while let Some(character) = characters.next() {
            if matches!(character, '#' | '0' | '.' | ',') {
                if ended || (places.is_empty() && character == ',') {
                    return Err(Fail::Unsupported);
                }
                places.push(character);
                continue;
            }
            ended = !places.is_empty();
            let shown = if ended {
                &mut layout.after
            } else {
                &mut layout.before
            };
            match character {
                '\\' => shown.push(characters.next().ok_or(Fail::Unsupported)?),
                '"' => loop {
                    match characters.next().ok_or(Fail::Unsupported)? {
                        '"' => break,
                        quoted => shown.push(quoted),
                    }
                },
                '%' if layout.percent => return Err(Fail::Unsupported),
                '%' => {
                    layout.percent = true;
                    shown.push('%');
                }
                'E' | 'e' | '@' | '*' | '_' | '?' | '[' => return Err(Fail::Unsupported),
                _ => shown.push(character),
            }
        }
        if places.is_empty() {
            return Ok(layout);
        }
        layout.literal = false;
        let (integer, fraction) = places.split_once('.').unwrap_or((&places, ""));
        let digits = integer.trim_end_matches(',');
        let scaled = integer.len() - digits.len();
        layout.thousands = u32::try_from(scaled).map_err(|_| Fail::Unsupported)?;
        layout.grouped = digits.contains(',');
        let digits = digits.replace(',', "");
        let zeros = digits.trim_start_matches('#');
        let fraction = fraction.trim_end_matches(',');
        let fixed = fraction.trim_end_matches('#');
        if digits.is_empty()
            || layout.thousands > 4
            || (places.contains('.') && fraction.is_empty())
            || [zeros, fixed]
                .iter()
                .any(|part| part.bytes().any(|byte| byte != b'0'))
        {
            return Err(Fail::Unsupported);
        }
        layout.whole = zeros.len();
        layout.scale = fixed.len();
        layout.optional = fraction.len() - fixed.len();
        Ok(layout)
    }

    fn digits_of_zero(&self, (decimal, group): (char, char)) -> String {
        let mut shown = String::new();
        for place in (0..self.whole).rev() {
            shown.push('0');
            if self.grouped && place > 0 && place.is_multiple_of(3) {
                shown.push(group);
            }
        }
        if self.scale + self.optional > 0 {
            shown.push(decimal);
            shown.push_str(&"0".repeat(self.scale));
        }
        shown
    }

    fn zero(&self, separators: (char, char)) -> String {
        let digits = if self.literal {
            String::new()
        } else {
            self.digits_of_zero(separators)
        };
        format!("{}{digits}{}", self.before, self.after)
    }

    fn scaled(&self, amount: Node) -> Lowered<Node> {
        if self.thousands == 0 {
            return Ok(amount);
        }
        binary("div", amount, number(1000_i64.pow(self.thousands))?)
    }

    fn shown(&self, amount: Node, separators: (char, char)) -> Lowered<Node> {
        if self.literal {
            return word(&self.before);
        }
        let amount = self.scaled(amount)?;
        if self.before.is_empty() {
            return number_text(amount, self, &self.after, separators);
        }
        let shown = number_text(amount, self, "", separators)?;
        let [before, after] = [&self.before, &self.after].map(|fixed| fixed.replace('\\', r"\\"));
        replaced(shown, "^(-?)(.*)$", &format!(r"\1{before}\2{after}"))
    }

    fn vanishes(&self, amount: &Node, separators: (char, char)) -> Lowered<Node> {
        if self.literal {
            return binary("eq", amount.clone(), number(0)?);
        }
        let plain = Self {
            whole: 1,
            scale: self.scale,
            percent: self.percent,
            optional: 0,
            ..Self::default()
        };
        let digits = Self {
            scale: self.scale + self.optional,
            ..plain
        };
        let shown = number_text(self.scaled(amount.clone())?, &digits, "", separators)?;
        binary("eq", shown, word(&digits.digits_of_zero(separators))?)
    }
}

fn sections(pattern: &str) -> Lowered<Vec<Layout>> {
    let mut texts = vec![String::new()];
    let mut quoted = false;
    let mut characters = pattern.chars();
    while let Some(character) = characters.next() {
        if character == ';' && !quoted {
            texts.push(String::new());
            continue;
        }
        let text = texts.last_mut().ok_or(Fail::Unsupported)?;
        text.push(character);
        match character {
            '"' => quoted = !quoted,
            '\\' if !quoted => text.push(characters.next().ok_or(Fail::Unsupported)?),
            _ => {}
        }
    }
    if texts.len() > 3 {
        return Err(Fail::Unsupported);
    }
    if texts.len() == 3 && texts[2].is_empty() {
        texts.pop();
    }
    if texts.iter().any(String::is_empty) {
        return Err(Fail::Unsupported);
    }
    texts.iter().map(|text| Layout::parse(text)).collect()
}

fn sectioned(amount: &Node, pattern: &str, separators: (char, char)) -> Lowered<Node> {
    let sections = sections(pattern)?;
    let positive = &sections[0];
    let Some(negative_part) = sections.get(1) else {
        if positive.literal {
            return Err(Fail::Unsupported);
        }
        return positive.shown(amount.clone(), separators);
    };
    let zero = word(&sections.get(2).unwrap_or(positive).zero(separators))?;
    let below_zero = negative(amount.clone())?;
    let present = binary("ne", amount.clone(), blank()?)?;
    let shown = when(
        below(amount, 0)?,
        when(
            negative_part.vanishes(&below_zero, separators)?,
            zero.clone(),
            negative_part.shown(below_zero, separators)?,
        )?,
        when(
            positive.vanishes(amount, separators)?,
            zero,
            positive.shown(amount.clone(), separators)?,
        )?,
    )?;
    when(present, shown, blank()?)
}

fn named_format(pattern: &str, american: bool) -> Option<&'static str> {
    let given = pattern.to_ascii_lowercase();
    Some(match given.as_str() {
        "percent" => "0.00%",
        "fixed" => "0.00",
        "standard" => "#,0.00",
        "currency" if american => "$#,0.00;($#,0.00)",
        "short date" if american => "m/d/yyyy",
        "long date" if american => "dddd, mmmm d, yyyy",
        "short time" if american => "hh:mm",
        "long time" if american => "h:mm:ss AM/PM",
        _ => return None,
    })
}

fn patterned(operand: &Node, pattern: &Node, style: Style) -> Lowered<Node> {
    if let ("conditional", [_, _, _]) = (kind(&pattern.value), children(&pattern.value)) {
        let test = child(&pattern.value, 0)?;
        let [yes, no] = [child(&pattern.value, 1)?, child(&pattern.value, 2)?];
        let [yes, no] = [
            patterned(operand, &yes, style)?,
            patterned(operand, &no, style)?,
        ];
        return when(test, yes, no);
    }
    let text = pattern.value["value"]
        .as_str()
        .filter(|_| is_literal(pattern));
    formatted(operand.clone(), text.ok_or(Fail::Unsupported)?, style)
}

fn formatted(operand: Node, pattern: &str, context: Style) -> Lowered<Node> {
    if pattern.eq_ignore_ascii_case("general date")
        && context.american
        && scalar_type(&operand.value) == Some(ScalarType::Date)
    {
        return func("coalesce", vec![general_date(&operand)?, word("")?]);
    }
    let pattern = named_format(pattern, context.american).unwrap_or(pattern);
    let shown = match Pattern::parse(pattern) {
        Ok(Pattern::Number {
            whole: 1,
            scale,
            grouped,
            percent,
        }) if numeric(&operand) => {
            let layout = Layout {
                whole: 1,
                scale,
                grouped,
                percent,
                ..Layout::default()
            };
            let tail = if percent { "%" } else { "" };
            number_text(operand, &layout, tail, context.separators)?
        }
        _ if pattern.contains(['0', '#']) && numeric(&operand) => {
            sectioned(&operand, pattern, context.separators)?
        }
        _ if pattern.chars().count() > 1 && is_date(&operand) => {
            date_text(&operand, pattern, context.speech)?
        }
        _ => return Err(Fail::Unsupported),
    };
    func("coalesce", vec![shown, word("")?])
}

pub(super) fn power(base: Node, exponent: Node) -> Lowered<Node> {
    if !numeric(&base) || !numeric(&exponent) {
        return Err(Fail::Unsupported);
    }
    if is_blank(&base.value) {
        return if whole_literal(&exponent).is_some_and(|exponent| exponent > 0) {
            blank()
        } else {
            Err(Fail::Unsupported)
        };
    }
    func("power", vec![base, coalesced(exponent, number(0)?)?])
}

fn remainder(amount: Node, divisor: Node) -> Lowered<Node> {
    let rest = binary("mod", amount, divisor.clone())?;
    let rest = binary(
        "mod",
        binary("add", rest, divisor.clone())?,
        divisor.clone(),
    )?;
    match whole_literal(&divisor) {
        Some(0) => Err(Fail::Unsupported),
        Some(_) => Ok(rest),
        None => {
            let empty = binary("eq", coalesced(divisor, number(0)?)?, number(0)?)?;
            when(empty, unavailable()?, rest)
        }
    }
}

pub(super) fn statistic(name: &str, field: Node, place: &str) -> Lowered<Node> {
    let name = match name {
        "MEDIAN" => "median",
        "STDEV.S" => "stddev_samp",
        "STDEV.P" => "stddev_pop",
        "VAR.S" => "var_samp",
        "VAR.P" => "var_pop",
        _ => "percentile",
    };
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    let mut found = aggregate(name, entity, vec![field.clone()])?;
    found.value["op"] = json!(place);
    Ok(found)
}

fn unit_size(unit: &str) -> Lowered<(&'static str, i64)> {
    Ok(match unit {
        "DAY" => ("days", 1),
        "MONTH" => ("months", 1),
        "QUARTER" => ("months", 3),
        "YEAR" => ("months", 12),
        _ => return Err(Fail::Unsupported),
    })
}

pub(super) fn opening(unit: &str, field: &Node) -> Lowered<Node> {
    let start = boundary(&format!("STARTOF{unit}"), field)?;
    let before = moved(start, "days", -1)?;
    dates(field, binary("eq", field.clone(), before)?)
}

fn year_end(text: &str) -> Lowered<i64> {
    let mut parts = text.split(['/', '-']).map(|part| part.parse::<u32>().ok());
    let (Some(Some(month)), Some(Some(day)), None) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(Fail::Unsupported);
    };
    let last = match month {
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return Err(Fail::Unsupported),
    };
    if day != last {
        return Err(Fail::Unsupported);
    }
    Ok(12 - i64::from(month))
}

fn fiscal_year(field: &Node, end: &Node) -> Lowered<Node> {
    let end = end.value["value"].as_str().ok_or(Fail::Unsupported)?;
    let ahead = year_end(end)?;
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    let last = aggregate("max", entity, vec![field.clone()])?;
    let start = if ahead == 0 {
        start_of(last.clone(), "year")?
    } else {
        let start = start_of(moved(last.clone(), "months", ahead)?, "year")?;
        moved(start, "months", -ahead)?
    };
    let range = binary(
        "and",
        binary("ge", field.clone(), start)?,
        binary("le", field.clone(), last)?,
    )?;
    dates(field, range)
}

pub(super) fn boundary(name: &str, field: &Node) -> Lowered<Node> {
    if !is_field(field) || scalar_type(&field.value) != Some(ScalarType::Date) {
        return Err(Fail::Unsupported);
    }
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    let edge = |name: &str| aggregate(name, entity, vec![field.clone()]);
    let (found, unit) = match name {
        "FIRSTDATE" => return edge("min"),
        "LASTDATE" => return edge("max"),
        _ => match name.strip_prefix("STARTOF") {
            Some(unit) => (edge("min")?, unit),
            None => (
                edge("max")?,
                name.strip_prefix("ENDOF").ok_or(Fail::Unsupported)?,
            ),
        },
    };
    let (span, size) = unit_size(unit)?;
    let start = start_of(found.clone(), &unit.to_ascii_lowercase())?;
    let range = binary(
        "and",
        binary("ge", field.clone(), start.clone())?,
        binary("lt", field.clone(), moved(start, span, size)?)?,
    )?;
    shaped("reset_filter", entity, "calendar", vec![found, range])
}

fn dates(field: &Node, test: Node) -> Lowered<Node> {
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    node(
        "reset_rows",
        Value::Null,
        "unknown",
        entity,
        "",
        "calendar",
        vec![test],
    )
}

fn fixed_date(value: &Node) -> bool {
    let shown = unwrap_outer(&value.value);
    scalar_type(&shown) == Some(ScalarType::Date) && supported_scope(&shown, None)
}

fn between(field: &Node, start: &Node, end: &Node) -> Lowered<Node> {
    let mut tests = Vec::new();
    for (op, limit) in [("ge", start), ("le", end)] {
        if is_blank(&limit.value) {
            continue;
        }
        if !fixed_date(limit) {
            return Err(Fail::Unsupported);
        }
        let test = binary(op, field.clone(), limit.clone())?;
        tests.push(if solid(&limit.value) {
            test
        } else {
            binary("or", binary("eq", limit.clone(), blank()?)?, test)?
        });
    }
    if tests.is_empty() {
        return Err(Fail::Unsupported);
    }
    dates(field, balanced("and", tests)?)
}

fn ending_at(field: &Node, start: &Node, count: &Node, unit: &Node) -> Lowered<Node> {
    let count = whole_literal(count)
        .filter(|count| *count != 0 && (-1000..=1000).contains(count))
        .ok_or(Fail::Unsupported)?;
    let (span, size) = unit_size(unit.value["name"].as_str().unwrap_or_default())?;
    if !fixed_date(start) {
        return Err(Fail::Unsupported);
    }
    let day = start_of(start.clone(), "day")?;
    let far = moved(day.clone(), span, count * size)?;
    let far = if span == "months" {
        let closing = binary("eq", day.clone(), month_end(day.clone(), 0)?)?;
        when(closing, month_end(far.clone(), 0)?, far)?
    } else {
        far
    };
    let next = |day: Node| moved(day, "days", 1);
    let (low, high) = if count < 0 {
        (next(far)?, next(day)?)
    } else {
        (day, far)
    };
    let range = binary(
        "and",
        binary("ge", field.clone(), low)?,
        binary("lt", field.clone(), high)?,
    )?;
    dates(field, range)
}

pub(super) fn period(name: &str, args: &[Node]) -> Lowered<Node> {
    let field = args.first().ok_or(Fail::Unsupported)?;
    if !is_field(field) || !is_date(field) {
        return Err(Fail::Unsupported);
    }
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
        [_, end] if name == "DATESYTD" => return fiscal_year(field, end),
        [_, start, end] if name == "DATESBETWEEN" => return between(field, start, end),
        [_, start, count, unit] if name == "DATESINPERIOD" => {
            return ending_at(field, start, count, unit);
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
        ("POWER", [Some(x), Some(y), None, _]) => power(x, y),
        ("SQRT", [Some(x), None, ..]) if numeric(&x) => func("sqrt", vec![x]),
        ("EXP", [Some(x), None, ..]) if numeric(&x) => func("exp", vec![coalesced(x, number(0)?)?]),
        ("LN", [Some(x), None, ..]) if numeric(&x) => func("ln", vec![coalesced(x, number(0)?)?]),
        ("LOG10", [Some(x), None, ..]) if numeric(&x) => {
            func("log10", vec![coalesced(x, number(0)?)?])
        }
        ("LOG", [Some(x), base, None, _])
            if numeric(&x)
                && base
                    .as_ref()
                    .is_none_or(|base| whole_literal(base) == Some(10)) =>
        {
            func("log10", vec![coalesced(x, number(0)?)?])
        }
        ("MOD", [Some(x), Some(y), None, _]) if numeric(&x) && numeric(&y) => remainder(x, y),
        ("WEEKDAY", [Some(x), kind, None, _]) => {
            let kind = kind.as_ref().map_or(Some(1), whole_literal);
            let (week, first) = match kind {
                Some(1) => ("week_sunday", 1),
                Some(2) => ("week_monday", 1),
                Some(3) => ("week_monday", 0),
                _ => return Err(Fail::Unsupported),
            };
            if !is_date(&x) {
                return Err(Fail::Unsupported);
            }
            let place = weekday(x, week)?;
            if first == 0 {
                return Ok(place);
            }
            binary("add", place, one()?)
        }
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
            func("to_integer", vec![steady(x)?])
        }
        ("PI", [None, ..]) => literal(json!(std::f64::consts::PI), "decimal"),
        ("SIGN", [Some(x), None, ..]) if numeric(&x) => {
            let above = binary("gt", x.clone(), number(0)?)?;
            when(below(&x, 0)?, number(-1)?, when(above, one()?, x)?)
        }
        ("QUOTIENT", [Some(x), Some(y), None, _])
            if numeric(&x) && whole_literal(&y).is_some_and(|y| y != 0) =>
        {
            func("to_integer", vec![steady(binary("div", x, y)?)?])
        }
        ("CEILING" | "FLOOR", [Some(x), Some(step), None, _])
            if numeric(&x)
                && is_literal(&step)
                && step.value["value"].as_f64().is_some_and(|step| step > 0.0) =>
        {
            let ratio = binary("div", x, step.clone())?;
            let whole = if name == "FLOOR" {
                floor(ratio)?
            } else {
                negative(floor(negative(ratio)?)?)?
            };
            binary("mul", whole, step)
        }
        ("CURRENCY", [Some(x), None, ..]) => scalar("ROUND", vec![x, number(4)?], context),
        ("CONVERT", [Some(x), Some(unit), None, _]) if numeric(&x) => {
            match unit.value["name"].as_str() {
                Some("INTEGER") => func("to_integer", vec![nearest(x)?]),
                Some("DOUBLE") => Ok(x),
                _ => Err(Fail::Unsupported),
            }
        }
        ("UPPER" | "LOWER", [Some(x), None, ..]) => {
            func(&name.to_ascii_lowercase(), vec![text(x)?])
        }
        ("REPT", [Some(x), Some(count), None, _]) => {
            let count = coalesced(count, number(0)?)?;
            let shown = func("repeat", vec![text(x)?, count.clone()])?;
            at_least(&[(&count, 0)], shown)
        }
        ("SEARCH" | "FIND", [Some(sought), Some(x), start, other])
            if start
                .as_ref()
                .is_none_or(|start| whole_literal(start) == Some(1)) =>
        {
            let found = place_of(&x, &sought, name == "SEARCH")?;
            let missing = binary("eq", found.clone(), number(0)?)?;
            let other = match other {
                Some(other) if numeric(&other) => other,
                Some(_) => return Err(Fail::Unsupported),
                None => unavailable()?,
            };
            when(missing, other, found)
        }
        ("CONTAINSSTRING" | "CONTAINSSTRINGEXACT", [Some(x), Some(sought), None, _]) => {
            let found = place_of(&x, &sought, name == "CONTAINSSTRING")?;
            binary("gt", found, number(0)?)
        }
        ("WEEKNUM", [Some(x), kind, None, _]) if is_date(&x) => {
            let week = match kind.as_ref().map_or(Some(1), whole_literal) {
                Some(1) => "week_sunday",
                Some(2) => "week_monday",
                _ => return Err(Fail::Unsupported),
            };
            let first = start_of(start_of(x.clone(), "year")?, week)?;
            let days = func("date_diff", vec![first, start_of(x, week)?])?;
            let weeks = func("to_integer", vec![binary("div", days, number(7)?)?])?;
            binary("add", weeks, one()?)
        }
        ("IFERROR", [Some(x), Some(other), None, _])
            if x.value["op"] == "div" && numeric(&other) && !fallible(&x.value) =>
        {
            let [above, under] = [child(&x.value, 0)?, child(&x.value, 1)?];
            let present = binary("ne", above, blank()?)?;
            let nothing = binary("eq", coalesced(under, number(0)?)?, number(0)?)?;
            when(binary("and", present, nothing)?, other, x)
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
        ("FORMAT", [Some(x), Some(pattern), culture, None]) => {
            let style = match culture.filter(|culture| kind(&culture.value) != "omitted") {
                Some(culture) if is_literal(&culture) => {
                    Style::new(culture.value["value"].as_str().ok_or(Fail::Unsupported)?)
                }
                Some(_) => return Err(Fail::Unsupported),
                None => context.style,
            };
            patterned(&x, &pattern, style)
        }
        ("LEFT", [Some(x), count, None, _]) => {
            let count = coalesced(count.map_or_else(|| number(1), Ok)?, number(0)?)?;
            at_least(&[(&count, 0)], cut(x, number(0)?, count.clone())?)
        }
        ("RIGHT", [Some(x), count, None, _]) => {
            let count = coalesced(count.map_or_else(|| number(1), Ok)?, number(0)?)?;
            ending(x, &count)
        }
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
        ("TIME", [Some(hours), Some(minutes), Some(seconds), None]) => {
            time_of([&hours, &minutes, &seconds])
        }
        ("DATEVALUE", [Some(x), None, ..]) if is_literal(&x) => {
            let written = x.value["value"].as_str().and_then(written_date);
            day(written.ok_or(Fail::Unsupported)?)
        }
        ("EOMONTH", [Some(x), Some(months), None, _]) => match whole_literal(&months) {
            Some(months) => month_end(dated(x)?, months),
            None if is_whole(&months) => {
                let start = start_of(dated(x)?, "month")?;
                let months = binary("add", coalesced(months, number(0)?)?, one()?)?;
                let next = vec![start, word("months")?, func("to_integer", vec![months])?];
                moved(func("date_add", next)?, "days", -1)
            }
            None => Err(Fail::Unsupported),
        },
        ("EDATE", [Some(x), Some(months), None, _]) => match whole_literal(&months) {
            Some(months) => shifted(x, "months", months),
            None => {
                let start = dated(x)?;
                advanced(start, "months", months.clone(), &[months])
            }
        },
        ("DATEDIFF", [Some(start), Some(end), Some(unit), None]) if kind(&unit.value) == "unit" => {
            let unit = unit.value["name"].as_str().unwrap_or_default();
            date_difference(start, end, &unit.to_ascii_lowercase())
        }
        _ => Err(Fail::Unsupported),
    }
}
