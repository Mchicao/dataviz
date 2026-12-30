use crate::along::is_alike;
use crate::model::Expression;
use crate::sharing::DECLARED;
use std::borrow::Cow;
use std::cmp::Ordering;

pub(crate) const MONTH_NAME: &str = "month_name";

fn date_parts(format: &str) -> Option<Vec<(usize, &str)>> {
    let mut parts: Vec<(usize, &str)> = Vec::new();
    let mut letters = format.char_indices().peekable();
    while let Some((start, letter)) = letters.next() {
        match letter {
            '"' | '\'' => {
                letters.by_ref().find(|(_, other)| *other == letter)?;
            }
            '\\' => {
                letters.next();
            }
            '[' if format[start..].starts_with("[$") => {
                letters.by_ref().find(|(_, other)| *other == ']')?;
            }
            '#' | '0'..='9' => return None,
            _ if letter.is_alphabetic() || !letter.is_ascii() => {
                if !"dmyhstapDMYHSTAP".contains(letter) {
                    return None;
                }
                let mut end = start + 1;
                while letters.next_if(|(_, other)| *other == letter).is_some() {
                    end += 1;
                }
                parts.push((start, &format[start..end]));
            }
            _ => {}
        }
    }
    Some(parts)
}

pub(crate) fn power_bi_format(format: &str) -> Cow<'_, str> {
    let parts = date_parts(format).unwrap_or_default();
    let mut written = Cow::Borrowed(format);
    for (place, (start, part)) in parts.iter().enumerate() {
        if !part.starts_with('m') {
            continue;
        }
        let near = |other: Option<usize>, letters: [char; 2]| {
            other
                .and_then(|other| parts.get(other))
                .is_some_and(|(_, part)| part.starts_with(letters))
        };
        let follows = place
            .checked_sub(1)
            .filter(|before| parts[*before].0 + parts[*before].1.len() == *start);
        let is_minute = part.len() <= 2
            && (near(place.checked_sub(1), ['h', 'H']) || near(Some(place + 1), ['s', 'S']));
        if !is_minute && !near(follows, ['a', 'p']) {
            written
                .to_mut()
                .replace_range(*start..start + part.len(), &part.to_uppercase());
        }
    }
    written
}

pub enum Calendar<'a> {
    Weekday(&'a Expression),
    Between(&'static str, &'a Expression, &'a Expression),
}

fn truncated<'a>(expr: &'a Expression, unit: &str) -> Option<&'a Expression> {
    match expr.children.as_slice() {
        [date, by]
            if expr.kind == "func"
                && expr.name == "date_trunc"
                && by.value.as_str() == Some(unit) =>
        {
            Some(date)
        }
        _ => None,
    }
}

fn part_difference<'a>(
    expr: &'a Expression,
    part: &str,
) -> Option<(&'a Expression, &'a Expression)> {
    let [end, start] = expr.children.as_slice() else {
        return None;
    };
    let date_of = |side: &'a Expression| match side.children.as_slice() {
        [date] if side.kind == "func" && side.name == part => Some(date),
        _ => None,
    };
    if expr.kind != "binary" || expr.op != "sub" {
        return None;
    }
    Some((date_of(start)?, date_of(end)?))
}

fn literal_number(expr: &Expression) -> Option<i64> {
    if expr.kind == "literal" {
        expr.value.as_i64()
    } else {
        None
    }
}

fn weekday(days: &Expression) -> Option<Calendar<'_>> {
    let [start, end] = days.children.as_slice() else {
        return None;
    };
    if days.kind != "func" || days.name != "date_diff" {
        return None;
    }
    let date = truncated(start, "week_sunday")?;
    (truncated(end, "day")? == date).then_some(Calendar::Weekday(date))
}

fn months_or_quarters<'a>(scaled: &'a Expression, rest: &'a Expression) -> Option<Calendar<'a>> {
    let [years, count] = scaled.children.as_slice() else {
        return None;
    };
    if scaled.kind != "binary" || scaled.op != "mul" {
        return None;
    }
    let (part, unit) = match literal_number(count)? {
        12 => ("month", "MONTH"),
        4 => ("quarter", "QUARTER"),
        _ => return None,
    };
    let (start, end) = part_difference(years, "year")?;
    (part_difference(rest, part)? == (start, end)).then_some(Calendar::Between(unit, start, end))
}

pub fn calendar(expr: &Expression) -> Option<Calendar<'_>> {
    let [left, right] = expr.children.as_slice() else {
        return None;
    };
    match (expr.kind.as_str(), expr.op.as_str()) {
        ("func", _) if expr.name == "date_diff" => Some(Calendar::Between(
            "DAY",
            truncated(left, "day")?,
            truncated(right, "day")?,
        )),
        ("binary", "sub") => {
            part_difference(expr, "year").map(|(start, end)| Calendar::Between("YEAR", start, end))
        }
        ("binary", "add") if literal_number(right) == Some(1) => weekday(left),
        ("binary", "add") => months_or_quarters(left, right),
        _ => None,
    }
}

pub(crate) fn is_unavailable(expr: &Expression) -> bool {
    expr.kind == "modify" && expr.name == "unavailable"
}

fn shared_type<'a>(exprs: impl IntoIterator<Item = &'a Expression>) -> &'static str {
    let mut found = "";
    for expr in exprs {
        if (expr.kind == "literal" && expr.value.is_null()) || is_unavailable(expr) {
            continue;
        }
        let kind = value_type(expr);
        if kind.is_empty() || (!found.is_empty() && found != kind) {
            return "";
        }
        found = kind;
    }
    found
}

pub fn value_type(expr: &Expression) -> &'static str {
    match expr.data_type.as_str() {
        "string" => return "text",
        "integer" | "decimal" => return "number",
        "boolean" => return "truth",
        "date" => return "date",
        "datetime" | "timestamp" | "time" => return "moment",
        _ => {}
    }
    let children = expr.children.as_slice();
    match (expr.kind.as_str(), expr.name.as_str(), expr.op.as_str()) {
        ("literal", _, _) if expr.value.is_boolean() => "truth",
        ("literal", _, _) if expr.value.is_number() => "number",
        ("literal", _, _) if expr.value.is_string() => "text",
        ("unary", _, "neg") | ("binary", _, "mul" | "div" | "mod") => "number",
        ("unary", _, _) | ("set_membership", _, _) => "truth",
        ("binary", _, "concat") => "text",
        ("binary", _, "add" | "sub") => {
            let types: Vec<&str> = children.iter().map(value_type).collect();
            match (types.as_slice(), expr.op.as_str()) {
                (["number", "number"], _) | (["date" | "moment", "date" | "moment"], "sub") => {
                    "number"
                }
                (["date" | "moment", "number"], _) | (["number", "date" | "moment"], "add") => {
                    "moment"
                }
                _ => "",
            }
        }
        ("binary", _, _) => "truth",
        (
            "func",
            "abs" | "round" | "floor" | "ceil" | "length" | "year" | "month" | "day" | "quarter"
            | "hour" | "minute" | "second" | "date_diff" | "to_integer",
            _,
        )
        | ("agg", "sum" | "avg" | "median" | "count" | "count_distinct" | "DISTINCTCOUNT", _)
        | ("window", "sum" | "size", _) => "number",
        (
            "func",
            "lower" | "upper" | "substring" | "trim" | "to_string" | "split" | "regexp_extract"
            | "regexp_replace",
            _,
        ) => "text",
        ("func", "contains" | "is_blank", _) => "truth",
        ("func", "parse_datetime", _) => "moment",
        ("func", "parse_date" | "date_trunc" | "today", _) => "date",
        ("func", "now", _) => "moment",
        ("func", "coalesce", _) => shared_type(children),
        (DECLARED, _, _) => children.last().map_or("", value_type),
        ("modify", "in_scope" | "is_filtered" | "is_cross_filtered" | "among_values", _) => "truth",
        ("func", "date_add" | "cast", _) | ("agg" | "window" | "lod" | "modify", _, _) => {
            children.first().map_or("", value_type)
        }
        ("conditional", _, _) => shared_type(children.iter().skip(1)),
        _ => "",
    }
}

pub(crate) fn is_whole(expr: &Expression) -> bool {
    match (expr.kind.as_str(), expr.op.as_str()) {
        ("literal", _) => literal_number(expr).is_some(),
        _ if expr.data_type == "integer" => true,
        ("unary", "neg") | ("binary", "add" | "sub" | "mul" | "mod") => {
            expr.children.iter().all(is_whole)
        }
        ("func", _) => matches!(
            expr.name.as_str(),
            "to_integer"
                | "date_diff"
                | "length"
                | "year"
                | "quarter"
                | "month"
                | "day"
                | "hour"
                | "minute"
                | "second"
        ),
        _ => false,
    }
}

fn is_variable(expr: &Expression) -> bool {
    expr.kind == "bound"
        && expr.name.starts_with("__")
        && expr
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

const WHOLE_DOUBLES: &str = "4503599627370496";

struct Bindings {
    depth: usize,
    declared: String,
    blanks: Vec<String>,
}

impl Bindings {
    fn new(depth: usize) -> Self {
        Self {
            depth,
            declared: String::new(),
            blanks: Vec::new(),
        }
    }

    fn bind(&mut self, name: &str, expr: &Expression, dax: &str) -> String {
        let bound = if matches!(expr.kind.as_str(), "field_ref" | "literal") || is_variable(expr) {
            dax.to_string()
        } else {
            let variable = format!("__{name}{}", self.depth);
            self.declared.push_str(&format!("VAR {variable} = {dax} "));
            variable
        };
        if expr.kind != "literal" || expr.value.is_null() {
            self.blanks.push(format!("ISBLANK({bound})"));
        }
        bound
    }

    fn guard(self, body: &str) -> String {
        if self.blanks.is_empty() {
            return format!("({body})");
        }
        let guarded = format!("IF({}, BLANK(), {body})", self.blanks.join(" || "));
        if self.declared.is_empty() {
            guarded
        } else {
            format!("({}RETURN {guarded})", self.declared)
        }
    }
}

pub const NEVER_BLANK: &str = "never_blank";
pub(crate) const BLANK_AS_ZERO: &str = "blank_as_zero";

fn is_filled(expr: &Expression) -> bool {
    let [test, _, value] = expr.children.as_slice() else {
        return false;
    };
    test.kind == "binary"
        && test.op == "eq"
        && matches!(test.children.as_slice(), [tested, null]
            if null.kind == "literal" && null.value.is_null() && is_alike(tested, value))
}

pub fn can_be_blank(expr: &Expression) -> bool {
    let children = expr.children.as_slice();
    match (expr.kind.as_str(), expr.name.as_str(), expr.op.as_str()) {
        ("literal", _, _) => expr.value.is_null(),
        ("measure_ref" | "bound", _, op) => op != NEVER_BLANK,
        (DECLARED, _, _) => children.last().is_none_or(can_be_blank),
        ("binary", BLANK_AS_ZERO, "add" | "sub") => children.iter().all(can_be_blank),
        ("parameter_ref" | "principal" | "set_membership", _, _)
        | ("agg", "count" | "count_distinct" | "DISTINCTCOUNT", _)
        | ("modify", "unavailable", _)
        | ("binary", BLANK_AS_ZERO, _)
        | ("window", "size", _)
        | ("func", "is_blank" | "contains" | "length" | "today" | "now", _)
        | ("binary", _, "and" | "or" | "eq" | "ne")
        | ("unary", _, "not") => false,
        ("agg", _, _) => children.first().is_none_or(|operand| {
            !matches!(
                operand.kind.as_str(),
                "measure_ref" | "agg" | "lod" | "window"
            ) || can_be_blank(operand)
        }),
        ("lod" | "modify" | "window", _, _) => children.first().is_none_or(can_be_blank),
        ("func", "coalesce", _) => children.iter().all(can_be_blank),
        ("func", "split" | "regexp_extract" | "regexp_replace" | "to_integer", _)
        | ("binary", _, "div" | "mod") => true,
        ("conditional", _, _) if is_filled(expr) => can_be_blank(&children[1]),
        ("conditional", _, _) => children.iter().skip(1).any(can_be_blank),
        ("func" | "binary" | "unary", _, _) => children.iter().any(can_be_blank),
        _ => true,
    }
}

fn blank_against(literal: &Expression) -> Option<Ordering> {
    if literal.kind != "literal" {
        return None;
    }
    if let Some(number) = literal.value.as_f64() {
        return 0.0_f64.partial_cmp(&number);
    }
    if let Some(text) = literal.value.as_str() {
        return Some(0_usize.cmp(&text.len()));
    }
    literal.value.as_bool().map(|flag| false.cmp(&flag))
}

pub fn binary_to_dax(expr: &Expression, dax: [&str; 2], depth: usize) -> Option<String> {
    let [left, right] = expr.children.as_slice() else {
        return None;
    };
    let op = expr.op.as_str();
    if op == "mod" {
        let mut bindings = Bindings::new(depth);
        let a = bindings.bind("dividend", left, dax[0]);
        let b = bindings.bind("divisor", right, dax[1]);
        return Some(bindings.guard(&format!(
            "IF({b} = 0, BLANK(), SIGN({a}) * MOD(ABS({a}), ABS({b})))"
        )));
    }
    if expr.name == BLANK_AS_ZERO {
        return dataviz_pbip_dax::binary(op, dax[0], dax[1]);
    }
    let blank = blank_against(right).or_else(|| blank_against(left).map(Ordering::reverse));
    if matches!(op, "eq" | "ne") {
        let types = [value_type(left), value_type(right)];
        let is_text = types.contains(&"text")
            && types.iter().all(|kind| matches!(*kind, "text" | ""))
            && blank != Some(Ordering::Equal);
        let same = if is_text && expr.data_type != "string" {
            format!("EXACT({}, {})", dax[0], dax[1])
        } else if (can_be_blank(left) || can_be_blank(right)) && blank.is_none_or(Ordering::is_eq) {
            format!("({} == {})", dax[0], dax[1])
        } else {
            return dataviz_pbip_dax::binary(op, dax[0], dax[1]);
        };
        return Some(if op == "eq" {
            same
        } else {
            format!("NOT {same}")
        });
    }
    let accepts_blank = match op {
        "add" | "sub" | "concat" => true,
        "lt" => blank.is_none_or(Ordering::is_lt),
        "le" => blank.is_none_or(Ordering::is_le),
        "gt" => blank.is_none_or(Ordering::is_gt),
        "ge" => blank.is_none_or(Ordering::is_ge),
        _ => false,
    };
    if !accepts_blank {
        return dataviz_pbip_dax::binary(op, dax[0], dax[1]);
    }
    let token = dataviz_pbip_dax::binary_op_to_dax(op)?;
    let mut bindings = Bindings::new(depth);
    let mut operand = |name: &str, side: &Expression, text: &str| {
        if can_be_blank(side) {
            bindings.bind(name, side, text)
        } else {
            text.to_owned()
        }
    };
    let first = operand("left", left, dax[0]);
    let second = operand("right", right, dax[1]);
    Some(bindings.guard(&format!("{first} {token} {second}")))
}

pub fn weekday_to_dax(date: &Expression, dax: &str, depth: usize) -> String {
    let mut bindings = Bindings::new(depth);
    let day = bindings.bind("date", date, dax);
    bindings.guard(&format!("WEEKDAY({day}, 1)"))
}

pub fn between_to_dax(unit: &str, dates: [&Expression; 2], dax: [&str; 2], depth: usize) -> String {
    let mut bindings = Bindings::new(depth);
    let start = bindings.bind("start", dates[0], dax[0]);
    let end = bindings.bind("end", dates[1], dax[1]);
    bindings.guard(&format!("DATEDIFF({start}, {end}, {unit})"))
}

pub fn date_part_to_dax(function: &str, source: &Expression, dax: &str, depth: usize) -> String {
    let mut bindings = Bindings::new(depth);
    let date = bindings.bind("date", source, dax);
    if bindings.blanks.is_empty() {
        return format!("{function}({date})");
    }
    bindings.guard(&format!("{function}({date})"))
}

pub fn text_to_dax(source: &Expression, dax: &str, depth: usize) -> String {
    let mut bindings = Bindings::new(depth);
    let value = bindings.bind("value", source, dax);
    let text = format!("FORMAT({value}, \"\")");
    if bindings.blanks.is_empty() {
        return text;
    }
    bindings.guard(&text)
}

fn calendar_day(date: &str) -> String {
    format!("DATE(YEAR({date}), MONTH({date}), DAY({date}))")
}

pub fn date_trunc_to_dax(
    source: &Expression,
    dax: &str,
    unit: &str,
    depth: usize,
) -> Option<String> {
    let mut bindings = Bindings::new(depth);
    let date = bindings.bind("date", source, dax);
    let body = match unit {
        "year" => format!("DATE(YEAR({date}), 1, 1)"),
        "quarter" => format!("DATE(YEAR({date}), (QUARTER({date}) - 1) * 3 + 1, 1)"),
        "month" => format!("DATE(YEAR({date}), MONTH({date}), 1)"),
        MONTH_NAME => format!("DATE(2000, MONTH({date}), 1)"),
        "week_sunday" => format!("{} - WEEKDAY({date}, 1) + 1", calendar_day(&date)),
        "week_monday" => format!("{} - WEEKDAY({date}, 2) + 1", calendar_day(&date)),
        "day" => calendar_day(&date),
        _ => return None,
    };
    Some(bindings.guard(&body))
}

pub fn date_add_to_dax(expr: &Expression, args: &[String], depth: usize) -> Option<String> {
    let ([source, unit, count], [source_dax, _, count_dax]) = (expr.children.as_slice(), args)
    else {
        return None;
    };
    let source_type = value_type(source);
    if matches!(source_type, "text" | "number" | "truth")
        || matches!(value_type(count), "text" | "truth" | "date" | "moment")
    {
        return None;
    }
    let is_date = source_type == "date";
    let mut bindings = Bindings::new(depth);
    let date = bindings.bind("date", source, source_dax);
    let mut amount = bindings.bind("count", count, count_dax);
    if !is_whole(count) {
        amount = format!("TRUNC({amount})");
    }
    let body = match unit.value.as_str()? {
        "days" => format!("{date} + {amount}"),
        "weeks" => format!("{date} + 7 * {amount}"),
        "months" if is_date => format!("EDATE({date}, {amount})"),
        "months" => {
            let day = calendar_day(&date);
            format!("EDATE({day}, {amount}) + ({date} - {day})")
        }
        "hours" if !is_date => format!("{date} + {amount} / 24"),
        "minutes" if !is_date => format!("{date} + {amount} / 1440"),
        "seconds" if !is_date => format!("{date} + {amount} / 86400"),
        _ => return None,
    };
    Some(bindings.guard(&body))
}

pub fn date_diff_to_dax(expr: &Expression, args: &[String], depth: usize) -> Option<String> {
    let ([start, end], [start_dax, end_dax]) = (expr.children.as_slice(), args) else {
        return None;
    };
    let types = [value_type(start), value_type(end)];
    if types
        .iter()
        .any(|kind| matches!(*kind, "text" | "number" | "truth"))
    {
        return None;
    }
    if types == ["date", "date"] {
        return Some(between_to_dax(
            "DAY",
            [start, end],
            [start_dax, end_dax],
            depth,
        ));
    }
    let mut bindings = Bindings::new(depth);
    let first = bindings.bind("start", start, start_dax);
    let last = bindings.bind("end", end, end_dax);
    Some(bindings.guard(&format!("INT(ROUND({last} - {first}, 8))")))
}

fn text_to_integer(dax: &str, depth: usize) -> String {
    let [text, size, dot, whole, rest, digits] =
        ["text", "size", "dot", "whole", "rest", "digits"].map(|name| format!("__{name}{depth}"));
    let residue = ('0'..='9').fold(digits.clone(), |inner, digit| {
        format!("SUBSTITUTE({inner}, \"{digit}\", \"\")")
    });
    [
        format!("(VAR {text} = TRIM({dax})"),
        format!(
            "VAR {size} = IF(LEFT({text}, 1) IN {{\"-\", \"+\"}}, MID({text}, 2, LEN({text})), {text})"
        ),
        format!("VAR {dot} = FIND(\".\", {size} & \".\")"),
        format!("VAR {whole} = LEFT({size}, {dot} - 1)"),
        format!("VAR {rest} = MID({size}, {dot} + 1, LEN({size}) + 1)"),
        format!("VAR {digits} = {whole} & {rest}"),
        format!("RETURN IF({digits} = \"\" || {residue} <> \"\", BLANK(),"),
        format!("IF(LEFT({text}, 1) = \"-\", -1, 1) *"),
        format!("(VALUE(\"0\" & {whole}) + IF(LEFT({rest}, 1) >= \"5\", 1, 0))))"),
    ]
    .join(" ")
}

pub fn round_to_even(expr: &Expression, dax: &str, depth: usize) -> Option<String> {
    let value = expr.children.first()?;
    let digits = match expr.children.get(1) {
        None => 0,
        Some(digits) if digits.kind == "literal" => digits.value.as_i64()?,
        Some(_) => return None,
    };
    let is_whole = value.data_type == "integer" && digits >= 0;
    if expr.op == "away" || is_whole || !(-15..=15).contains(&digits) {
        return None;
    }
    let mut bindings = Bindings::new(depth);
    let bound = bindings.bind("value", value, dax);
    let power = format!("1{}", "0".repeat(digits.unsigned_abs() as usize));
    let (scaled, restored) = match digits {
        0 => (bound.clone(), String::new()),
        1.. => (format!("{bound} * {power}"), format!(" / {power}")),
        _ => (format!("{bound} / {power}"), format!(" * {power}")),
    };
    let (scale, whole, rest) = (
        format!("__scaled{depth}"),
        format!("__whole{depth}"),
        format!("__rest{depth}"),
    );
    Some(bindings.guard(&format!(
        "(VAR {scale} = {scaled} RETURN IF(ABS({scale}) >= {WHOLE_DOUBLES}, {bound}, VAR {whole} = INT({scale}) VAR {rest} = {scale} - {whole} RETURN ({whole} + IF({rest} > 0.5 || ({rest} = 0.5 && MOD({whole}, 2) = 1), 1, 0)){restored}))"
    )))
}

pub fn to_integer_to_dax(value: &Expression, dax: &str, depth: usize) -> Option<String> {
    let kind = value_type(value);
    if kind == "text" {
        return Some(text_to_integer(dax, depth));
    }
    let mut bindings = Bindings::new(depth);
    let bound = bindings.bind("value", value, dax);
    let body = match kind {
        "number" => format!("TRUNC({bound})"),
        "truth" => format!("IF({bound}, 1, 0)"),
        _ => return None,
    };
    Some(bindings.guard(&body))
}

#[cfg(test)]
mod tests {
    use super::power_bi_format;

    #[test]
    fn months_are_written_in_capitals_and_minutes_are_not() {
        for (source, expected) in [
            ("dd mmm yyyy", "dd MMM yyyy"),
            ("m/d/yyyy", "M/d/yyyy"),
            ("yyyy-mm-dd hh:mm", "yyyy-MM-dd hh:mm"),
            ("h:mm am/pm", "h:mm am/pm"),
            ("mm:ss", "mm:ss"),
            ("General Date", "General Date"),
            ("#,0 \"mm\"", "#,0 \"mm\""),
            ("mmmm 'mm' yy", "MMMM 'mm' yy"),
            ("MMM yyyy", "MMM yyyy"),
        ] {
            assert_eq!(power_bi_format(source), expected);
        }
    }
}
