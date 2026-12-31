use crate::conversions::{
    Calendar, NEVER_BLANK, between_to_dax, binary_to_dax, calendar, can_be_blank, date_add_to_dax,
    date_diff_to_dax, date_part_to_dax, date_trunc_to_dax, is_unavailable, round_to_even,
    text_to_dax, to_integer_to_dax, value_type, weekday_to_dax,
};
use crate::model::{
    ExportError, Expression, MAX_EXPR_DEPTH, decode_nonfinite_marker, format_number_python,
    py_repr_str, scalar_eq_python, validate_expression_tree,
};
use crate::sharing::{DECLARED, FILTERS, shared, simplified};
use serde_json::Value;
use std::collections::HashSet;

use dataviz_pbip_dax::agg_to_dax_name;
pub use dataviz_pbip_dax::quote_table;

const NO_EXACT_RESULT: &str = "This value has no exact result for blank or undefined arguments";

pub fn bracket_column(name: &str) -> String {
    let clean = if name.starts_with('[') && name.ends_with(']') {
        if name.len() >= 2 {
            &name[1..name.len() - 1]
        } else {
            ""
        }
    } else {
        name
    };
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('[');
    for ch in clean.chars() {
        if ch == ']' {
            out.push_str("]]");
        } else {
            out.push(ch);
        }
    }
    out.push(']');
    out
}

pub fn literal_to_dax(value: &Value) -> Result<String, ExportError> {
    if let Some(tag) = decode_nonfinite_marker(value) {
        return Ok(tag.to_string());
    }
    match value {
        Value::Null => Ok("BLANK()".to_string()),
        Value::Bool(true) => Ok("TRUE".to_string()),
        Value::Bool(false) => Ok("FALSE".to_string()),
        Value::Number(n) => format_number_python(n),
        Value::String(s) => {
            let escaped = s.replace('"', "\"\"");
            Ok(format!("\"{escaped}\""))
        }
        other => {
            let text = other.to_string().replace('"', "\"\"");
            Ok(format!("\"{text}\""))
        }
    }
}

fn moment_to_dax(value: &Value) -> Result<String, ExportError> {
    let parts: Option<Vec<u32>> = value.as_str().and_then(|text| {
        text.split(['-', ' ', 'T', ':'])
            .map(|part| part.parse().ok())
            .collect()
    });
    match parts.as_deref() {
        Some([year, month, day]) => Ok(format!("DATE({year}, {month}, {day})")),
        Some([year, month, day, hour, minute, second]) => Ok(format!(
            "(DATE({year}, {month}, {day}) + TIME({hour}, {minute}, {second}))"
        )),
        _ => Err(ExportError::value_error("invalid date literal")),
    }
}

fn field_ref_to_dax(entity: &str, name: &str) -> String {
    if !entity.is_empty() {
        format!("{}{}", quote_table(entity), bracket_column(name))
    } else {
        bracket_column(name)
    }
}

pub fn with_default_entity(expr: &Expression, entity: &str) -> Expression {
    if entity.is_empty() {
        return expr.clone();
    }
    let children: Vec<Expression> = expr
        .children
        .iter()
        .map(|c| with_default_entity(c, entity))
        .collect();
    let mut resolved = expr.clone();
    resolved.children = children;
    if (resolved.kind == "field_ref" || resolved.kind == "agg" || resolved.kind == "window")
        && resolved.entity.is_empty()
    {
        resolved.entity = entity.to_string();
    }
    resolved
}

fn readable(expr: &Expression, entity: &str) -> Expression {
    shared(simplified(&with_default_entity(expr, entity)))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fidelity {
    #[default]
    Exact,
    Approximate,
    Blank,
}

#[derive(Debug, Default)]
pub struct Notes {
    window_axis: String,
    pub texts: Vec<String>,
    pub fidelity: Fidelity,
}

impl Notes {
    fn push(&mut self, text: String) {
        self.texts.push(text);
    }

    fn approximate(&mut self, text: String) {
        self.texts.push(text);
        self.fidelity = self.fidelity.max(Fidelity::Approximate);
    }

    pub(crate) fn blank(&mut self, text: String) -> String {
        self.texts.push(text);
        self.fidelity = Fidelity::Blank;
        "BLANK()".to_string()
    }
}

pub fn expression_to_dax(
    expr: &Expression,
    default_entity: &str,
) -> Result<(String, Vec<String>), ExportError> {
    let (dax, notes) = formula_to_dax(expr, default_entity, "")?;
    Ok((dax, notes.texts))
}

pub(crate) fn formula_to_dax(
    expr: &Expression,
    default_entity: &str,
    window_axis: &str,
) -> Result<(String, Notes), ExportError> {
    validate_expression_tree(expr)?;
    let resolved = readable(expr, default_entity);
    let mut notes = Notes {
        window_axis: window_axis.to_owned(),
        ..Notes::default()
    };
    let dax = translate(&resolved, &mut notes, 0)?;
    Ok((dax, notes))
}

pub(crate) fn fragment_to_dax(
    expr: &Expression,
    entity: &str,
) -> Result<(String, Notes), ExportError> {
    let mut notes = Notes::default();
    let dax = translate(&readable(expr, entity), &mut notes, 0)?;
    Ok((dax, notes))
}

pub(crate) fn scalar_func_to_dax(name: &str) -> Option<&'static str> {
    match name {
        "hour" => Some("HOUR"),
        "minute" => Some("MINUTE"),
        "second" => Some("SECOND"),
        "contains" => Some("CONTAINSSTRINGEXACT"),
        _ => dataviz_pbip_dax::scalar_func_to_dax(name),
    }
}

fn walk_entities<'a>(expr: &'a Expression, out: &mut HashSet<&'a str>, include_agg: bool) {
    if ((expr.kind == "field_ref") || (include_agg && expr.kind == "agg"))
        && !expr.entity.is_empty()
    {
        out.insert(expr.entity.as_str());
    }
    for child in &expr.children {
        walk_entities(child, out, include_agg);
    }
}

fn translate(expr: &Expression, notes: &mut Notes, depth: usize) -> Result<String, ExportError> {
    if depth > MAX_EXPR_DEPTH {
        return Err(ExportError::bounds("expression depth budget exceeded"));
    }
    if let Some(found) = calendar(expr) {
        return calendar_to_dax(&found, notes, depth);
    }
    match expr.kind.as_str() {
        "literal" if matches!(expr.data_type.as_str(), "date" | "timestamp") => {
            moment_to_dax(&expr.value)
        }
        "literal" => literal_to_dax(&expr.value),
        "bound" => Ok(expr.name.clone()),
        DECLARED => declared_to_dax(expr, notes, depth),
        "opaque" => Ok(expr
            .value
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| expr.value.to_string())),
        "field_ref" => Ok(field_ref_to_dax(&expr.entity, &expr.name)),
        "parameter_ref" | "measure_ref" => Ok(bracket_column(&expr.name)),
        "principal" => Ok("USERPRINCIPALNAME()".to_string()),
        "unary" => {
            let child = expr
                .children
                .first()
                .ok_or_else(|| ExportError::value_error("unary requires exactly one child"))?;
            let operand = translate(child, notes, depth + 1)?;
            if expr.op == "neg" && operand.starts_with('-') {
                Ok(format!("-({operand})"))
            } else if expr.op == "neg" {
                Ok(format!("-{operand}"))
            } else {
                Ok(format!("NOT {operand}"))
            }
        }
        "binary" => {
            if expr.children.len() != 2 {
                return Err(ExportError::value_error(
                    "binary requires exactly two children",
                ));
            }
            let left_expr = &expr.children[0];
            let right_expr = &expr.children[1];
            let left_blank = left_expr.kind == "literal" && left_expr.value.is_null();
            let right_blank = right_expr.kind == "literal" && right_expr.value.is_null();
            if (expr.op == "eq" || expr.op == "ne") && (left_blank || right_blank) {
                let tested = if left_blank { right_expr } else { left_expr };
                let inner = translate(tested, notes, depth + 1)?;
                let test = format!("ISBLANK({inner})");
                return Ok(if expr.op == "eq" {
                    test
                } else {
                    format!("NOT {test}")
                });
            }
            let mut left = translate(left_expr, notes, depth + 1)?;
            let mut right = translate(right_expr, notes, depth + 1)?;
            let mut is_coerced = false;
            if matches!(expr.op.as_str(), "eq" | "ne" | "lt" | "le" | "gt" | "ge") {
                let left_num = matches!(left_expr.data_type.as_str(), "integer" | "decimal");
                let right_num = matches!(right_expr.data_type.as_str(), "integer" | "decimal");
                if left_num && right_expr.data_type == "string" {
                    let fmt = if left_expr.data_type == "integer" {
                        "0"
                    } else {
                        "0.################"
                    };
                    left = format!("FORMAT({left}, \"{fmt}\")");
                    is_coerced = true;
                    notes.push(
                        "integer/string comparison coerced by formatting numeric left operand"
                            .to_string(),
                    );
                } else if right_num && left_expr.data_type == "string" {
                    let fmt = if right_expr.data_type == "integer" {
                        "0"
                    } else {
                        "0.################"
                    };
                    right = format!("FORMAT({right}, \"{fmt}\")");
                    is_coerced = true;
                    notes.push(
                        "integer/string comparison coerced by formatting numeric right operand"
                            .to_string(),
                    );
                }
            }
            let joined = if is_coerced {
                dataviz_pbip_dax::binary(&expr.op, &left, &right)
            } else {
                binary_to_dax(expr, [&left, &right], depth)
            };
            joined.ok_or_else(|| {
                ExportError::value_error(format!(
                    "binary op not allowed: {}",
                    py_repr_str(&expr.op)
                ))
            })
        }
        "func" => func_to_dax(expr, notes, depth),
        "agg" => agg_to_dax(expr, notes, depth),
        "modify" => modify_to_dax(expr, notes, depth),
        "conditional" => {
            if expr.children.len() != 3 {
                return Err(ExportError::value_error(
                    "conditional requires condition, true and false expressions",
                ));
            }
            let cond = translate(&expr.children[0], notes, depth + 1)?;
            let when_true = translate(&expr.children[1], notes, depth + 1)?;
            let when_false = translate(&expr.children[2], notes, depth + 1)?;
            Ok(format!("IF({cond}, {when_true}, {when_false})"))
        }
        "lookup_map" => {
            let source = bracket_column(&expr.name);
            let mut pairs = Vec::new();
            let obj = expr.value.as_object().ok_or_else(|| {
                ExportError::value_error(
                    "lookup_map requires a source field name and mapping value",
                )
            })?;
            if obj.len() == 1
                && let Some(Value::Array(entries)) = obj.get("__typed_entries__")
            {
                for entry in entries {
                    let Some(pair) = entry.as_array() else {
                        return Err(ExportError::invalid("invalid lookup_map typed entry"));
                    };
                    if pair.len() != 2 {
                        return Err(ExportError::invalid("invalid lookup_map typed pair"));
                    }
                    pairs.push(literal_to_dax(&pair[0])?);
                    pairs.push(literal_to_dax(&pair[1])?);
                }
            } else {
                for (key, value) in obj {
                    pairs.push(literal_to_dax(&Value::String(key.clone()))?);
                    pairs.push(literal_to_dax(value)?);
                }
            }
            pairs.push(source.clone());
            Ok(format!("SWITCH({source}, {})", pairs.join(", ")))
        }
        "set_membership" => {
            if let Value::Array(members) = &expr.value {
                notes.approximate(format!(
                    "initial set membership {} materialized; interactive mutation is not preserved",
                    py_repr_str(&expr.name)
                ));
                if members.is_empty() {
                    return Ok("FALSE()".to_string());
                }
                let mut formatted = Vec::with_capacity(members.len());
                for m in members {
                    formatted.push(literal_to_dax(m)?);
                }
                return Ok(format!(
                    "IF({} IN {{{}}}, TRUE(), FALSE())",
                    bracket_column(&expr.entity),
                    formatted.join(", ")
                ));
            }
            notes.approximate(format!(
                "set din?mico {}: PBIP no conserva la selecci?n interactiva inicial",
                py_repr_str(&expr.name)
            ));
            Ok("FALSE()".to_string())
        }
        "window" => window_to_dax(expr, notes, depth),
        "lod" => lod_to_dax(expr, notes, depth),
        other => Err(ExportError::invalid(format!(
            "expression kind no cubierto: {}",
            py_repr_str(other)
        ))),
    }
}

fn declared_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    let (Some((body, values)), Some(names)) = (expr.children.split_last(), expr.value.as_array())
    else {
        return Err(ExportError::invalid("a declaration needs a result"));
    };
    let mut known = Vec::with_capacity(values.len());
    for (name, value) in names.iter().zip(values) {
        let name = name.as_str().unwrap_or_default().to_owned();
        known.push((name, translate(value, notes, depth)?));
    }
    let body = translate(body, notes, depth)?;
    Ok(declared(known, body))
}

fn literal_count(expr: &Expression) -> Option<u64> {
    if expr.kind == "literal" {
        expr.value.as_u64()
    } else {
        None
    }
}

fn substring_to_dax(expr: &Expression, text: &str, start: &str, length: &str) -> String {
    if literal_count(&expr.children[2]).is_some() {
        if start == format!("(LEN({text}) - {length})") {
            return format!("RIGHT({text}, {length})");
        }
        if let Some(position) =
            literal_count(&expr.children[1]).and_then(|start| start.checked_add(1))
        {
            return format!("MID({text}, {position}, {length})");
        }
    }
    format!("MID({text}, MAX({start}, 0) + 1, MAX({length} + MIN({start}, 0), 0))")
}

fn contains_to_dax(expr: &Expression, text: &str, pattern: &str) -> String {
    let needle = &expr.children[1];
    dataviz_pbip_dax::contains(
        text,
        pattern,
        needle.kind == "literal" && needle.value.as_str().is_some_and(|s| !s.is_empty()),
    )
}

fn without_equivalent(name: &str, notes: &mut Notes) -> String {
    notes.blank(format!(
        "{name} no tiene equivalente DAX nativo; se emite BLANK explícito"
    ))
}

fn calendar_to_dax(
    found: &Calendar<'_>,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    match *found {
        Calendar::Weekday(date) if value_type(date) == "text" => {
            Ok(without_equivalent("date_diff", notes))
        }
        Calendar::Weekday(date) => {
            let dax = translate(date, notes, depth + 1)?;
            Ok(weekday_to_dax(date, &dax, depth))
        }
        Calendar::Between(_, start, end)
            if value_type(start) == "text" || value_type(end) == "text" =>
        {
            Ok(without_equivalent("date_diff", notes))
        }
        Calendar::Between(unit, start, end) => {
            let first = translate(start, notes, depth + 1)?;
            let last = translate(end, notes, depth + 1)?;
            Ok(between_to_dax(unit, [start, end], [&first, &last], depth))
        }
    }
}

fn parse_text_date(mode: &str, input: &str, date_only: bool) -> Option<String> {
    let mut cases = Vec::new();
    let patterns = dataviz_relative_date::written::patterns(mode);
    let mut bindings = if mode.starts_with("auto") {
        format!(
            "VAR __source = {input} VAR __clean = TRIM(__source) VAR __raw = IF(CONTAINSSTRINGEXACT(__source, __clean), __clean)"
        )
    } else {
        format!("VAR __raw = {input}")
    };
    if patterns.iter().any(|p| p.tableau.contains("MMM")) {
        bindings.push_str(r#" VAR __pos = IF(MID(__raw, 2, 1) IN {"-", " "}, 3, IF(MID(__raw, 3, 1) IN {"-", " "}, 4, 1)) VAR __mon = INT((FIND(LOWER(MID(__raw, __pos, 3)), "janfebmaraprmayjunjulaugsepoctnovdec", 1, 0) + 2) / 3)"#);
    }
    for group in patterns.chunk_by(|a, b| {
        a.order == b.order
            && a.separator == b.separator
            && a.last == b.last
            && a.tableau.contains("HH") == b.tableau.contains("HH")
    }) {
        let p = group[0];
        let (year, month, day) = match p.order {
            "ymd" => ("__a", "__b", "__c"),
            "mdy" => ("__c", "__a", "__b"),
            _ => ("__c", "__b", "__a"),
        };
        let month = if p.tableau.contains("MMM") {
            "__mon".to_owned()
        } else {
            format!("VALUE({month})")
        };
        let clock = p.tableau.contains("HH");
        let time = if clock {
            " + TIME(VALUE(MID(__raw, 12, 2)), VALUE(MID(__raw, 15, 2)), VALUE(RIGHT(__raw, 2)))"
        } else {
            ""
        };
        let checks = group
            .iter()
            .map(|item| {
                let mask = item.tableau.replace("mm:", "nn:");
                format!(r#"EXACT(LOWER(FORMAT(__dt, "{mask}", "en-US")), LOWER(__raw))"#)
            })
            .collect::<Vec<_>>()
            .join(" || ");
        let value = if date_only && clock {
            "DATE(YEAR(__dt), MONTH(__dt), DAY(__dt))"
        } else {
            "__dt"
        };
        let sep = p.separator;
        let last = p.last;
        let skip = last.len();
        let size = if clock { 2 } else { 4 };
        let order = if mode == "auto" && sep == "/" {
            "(DAY(__dt) > 12 || DAY(__dt) = MONTH(__dt)) && "
        } else {
            ""
        };
        cases.push(format!(r#"(VAR __i = FIND("{sep}", __raw, 1, 0) VAR __j = IFERROR(FIND("{last}", __raw, __i + 1, 0), 0) VAR __a = LEFT(__raw, MAX(__i - 1, 0)) VAR __b = MID(__raw, __i + 1, MAX(__j - __i - 1, 0)) VAR __c = MID(__raw, __j + {skip}, {size}) VAR __dt = IFERROR(DATE(VALUE({year}), {month}, VALUE({day})){time}, BLANK()) RETURN IF({order}__dt >= DATE(1900, 3, 1) && ({checks}), {value}))"#));
    }
    if cases.is_empty() {
        return None;
    }
    let body = if cases.len() == 1 {
        cases.pop()?
    } else {
        format!("COALESCE({})", cases.join(", "))
    };
    Some(format!("({bindings} RETURN {body})"))
}

fn func_to_dax(expr: &Expression, notes: &mut Notes, depth: usize) -> Result<String, ExportError> {
    let name = expr.name.as_str();
    let mut args = Vec::with_capacity(expr.children.len());
    for child in &expr.children {
        args.push(translate(child, notes, depth + 1)?);
    }
    if matches!(name, "parse_date" | "parse_datetime") {
        let [source, format] = expr.children.as_slice() else {
            return Err(ExportError::value_error(
                "date conversion requires a literal format",
            ));
        };
        let mode = format
            .value
            .as_str()
            .filter(|_| format.kind == "literal")
            .unwrap_or("");
        let result = match value_type(source) {
            "date" | "moment" if matches!(mode, "auto" | "auto_mdy" | "auto_dmy") => {
                if name == "parse_date" {
                    date_trunc_to_dax(source, &args[0], "day", depth)
                } else {
                    Some(args[0].clone())
                }
            }
            "text" | "" => parse_text_date(mode, &args[0], name == "parse_date"),
            _ => None,
        };
        return Ok(result.unwrap_or_else(|| without_equivalent(name, notes)));
    }
    if matches!(
        name,
        "year" | "quarter" | "month" | "day" | "hour" | "minute" | "second" | "date_trunc"
    ) && expr
        .children
        .first()
        .is_some_and(|source| matches!(value_type(source), "text" | "number" | "truth"))
    {
        return Ok(without_equivalent(name, notes));
    }
    if name == "date_trunc" {
        let (Some(date), Some(unit)) = (
            args.first(),
            expr.children.get(1).and_then(|unit| unit.value.as_str()),
        ) else {
            return Err(ExportError::value_error(
                "date_trunc requires a date and a literal unit",
            ));
        };
        return Ok(date_trunc_to_dax(&expr.children[0], date, unit, depth)
            .unwrap_or_else(|| without_equivalent(name, notes)));
    }
    if matches!(name, "date_add" | "date_diff" | "to_integer") {
        let converted = match (name, args.as_slice()) {
            ("date_add", _) => date_add_to_dax(expr, &args, depth),
            ("date_diff", _) => date_diff_to_dax(expr, &args, depth),
            (_, [value]) => to_integer_to_dax(&expr.children[0], value, depth),
            _ => None,
        };
        let is_text = name == "to_integer" && value_type(&expr.children[0]) == "text";
        if is_text && converted.is_some() {
            notes.approximate(
                "to_integer de texto: la notación exponencial se exporta como BLANK".into(),
            );
        }
        return Ok(converted.unwrap_or_else(|| without_equivalent(name, notes)));
    }
    match (name, args.as_slice()) {
        ("is_blank", [text]) if value_type(&expr.children[0]) == "text" => {
            return Ok(format!("({text} = \"\")"));
        }
        ("substring", [text, start, length]) => {
            return Ok(substring_to_dax(expr, text, start, length));
        }
        ("contains", [text, pattern]) => return Ok(contains_to_dax(expr, text, pattern)),
        ("steady", [value]) => return Ok(value.clone()),
        ("date_span", [start, end]) => return Ok(format!("CONVERT({end} - {start}, DOUBLE)")),
        ("position", [text, sought]) => {
            let function = if expr.op == "folded" {
                "SEARCH"
            } else {
                "FIND"
            };
            return Ok(format!("{function}({sought}, {text}, 1, 0)"));
        }
        ("round", [value, ..]) => {
            if let Some(rounded) = round_to_even(expr, value, depth) {
                return Ok(rounded);
            }
        }
        ("year" | "quarter" | "month" | "day" | "hour" | "minute" | "second", [date]) => {
            let function = name.to_ascii_uppercase();
            return Ok(date_part_to_dax(&function, &expr.children[0], date, depth));
        }
        _ => {}
    }
    let dax_name = match scalar_func_to_dax(name) {
        Some(mapped) => mapped.to_string(),
        None => {
            if name == "to_string" {
                let first = args.first().ok_or_else(|| {
                    ExportError::value_error("to_string requires at least one argument")
                })?;
                return Ok(text_to_dax(&expr.children[0], first, depth));
            }
            if matches!(name, "cast" | "split" | "regexp_extract" | "regexp_replace") {
                let literal = |i: usize| {
                    expr.children
                        .get(i)
                        .filter(|e| e.kind == "literal")
                        .map(|e| &e.value)
                };
                let pattern = literal(1).and_then(Value::as_str);
                let index = literal(2).and_then(Value::as_i64);
                let converted = match (name, args.as_slice(), pattern, index) {
                    ("cast", _, _, _) => dataviz_pbip_dax::identity_cast(name, &args),
                    ("split", [text, _, _], Some(delimiter), Some(n)) => {
                        dataviz_pbip_dax::split_part(text, delimiter, n, 1, depth)
                    }
                    ("regexp_extract", [text, _], Some(p), _) => {
                        dataviz_pbip_dax::regex_text(text, p, Some(1), depth)
                    }
                    ("regexp_extract", [text, _, _], Some(p), Some(n)) => {
                        dataviz_pbip_dax::regex_text(text, p, Some(n), depth)
                    }
                    ("regexp_replace", [text, _, _], Some(p), _)
                        if literal(2).and_then(Value::as_str) == Some("") =>
                    {
                        dataviz_pbip_dax::regex_text(text, p, None, depth)
                    }
                    _ => None,
                };
                return Ok(converted.unwrap_or_else(|| without_equivalent(name, notes)));
            }
            notes.approximate(format!(
                "función escalar sin equivalente DAX directo: {}",
                py_repr_str(name)
            ));
            dataviz_pycompat::py_upper(name)
        }
    };
    if name == "round" {
        if args.len() < 2 {
            args.push("0".to_string());
            notes.push("round sin decimales: se asume ROUND(x, 0)".to_string());
        }
    } else if matches!(name, "floor" | "ceil") && args.len() < 2 {
        args.push("1".to_string());
        notes.push(format!(
            "{name} sin significancia: se asume significancia 1"
        ));
    }
    Ok(format!("{dax_name}({})", args.join(", ")))
}

fn window_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    if !expr.op.is_empty() {
        return Ok(notes.blank(
            "a table calculation needs the visual that shows it; emitted BLANK".to_string(),
        ));
    }
    let mut entities: HashSet<&str> = HashSet::new();
    walk_entities(expr, &mut entities, true);
    if !expr.entity.is_empty() {
        entities.insert(expr.entity.as_str());
    }
    let selected_table = if entities.len() == 1 {
        quote_table(entities.into_iter().next().unwrap_or_default())
    } else {
        String::new()
    };

    if expr.name == "size" {
        if !selected_table.is_empty() {
            if let Some(meta) = expr.value.as_object()
                && let Some(Value::Array(order_fields)) = meta.get("order_fields")
                && !order_fields.is_empty()
            {
                let mut fields = Vec::with_capacity(order_fields.len());
                for field in order_fields {
                    let text = match field {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => format_number_python(n)?,
                        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
                        Value::Null => "None".to_string(),
                        other => other.to_string(),
                    };
                    fields.push(format!("{selected_table}{}", bracket_column(&text)));
                }
                return Ok(format!(
                    "COUNTROWS(SUMMARIZE(ALLSELECTED({selected_table}), {}))",
                    fields.join(", ")
                ));
            }
            if !notes.window_axis.is_empty() {
                return Ok(format!(
                    "COUNTROWS(CALCULATETABLE(SUMMARIZE({selected_table}, {}), ALLSELECTED()))",
                    notes.window_axis
                ));
            }
        }
        return Ok(
            notes.blank("SIZE Tableau sin entidad de grano; se emite BLANK expl?cito".to_string())
        );
    }

    if expr.name == "lookup" && expr.children.len() == 1 {
        return translate(&expr.children[0], notes, depth + 1);
    }
    if expr.name == "lookup" && expr.children.len() == 2 {
        let offset = &expr.children[1];
        if offset.kind == "literal" && scalar_eq_python(&offset.value, &Value::Number(0.into())) {
            return translate(&expr.children[0], notes, depth + 1);
        }
    }

    if matches!(expr.name.as_str(), "min" | "max" | "sum" | "avg") && !expr.children.is_empty() {
        let inner = translate(&expr.children[0], notes, depth + 1)?;
        let whole = expr.value.is_null()
            || expr.value.as_object().is_some_and(|meta| {
                meta.keys()
                    .all(|key| matches!(key.as_str(), "ordering_type" | "order_fields"))
                    && matches!(
                        meta.get("ordering_type").and_then(Value::as_str),
                        Some("Rows" | "Columns" | "Table" | "")
                    )
                    && meta
                        .get("order_fields")
                        .is_some_and(|v| v.as_array().is_some_and(Vec::is_empty))
            });
        if whole
            && !notes.window_axis.is_empty()
            && expr.children.len() == 1
            && expr.children[0].kind == "agg"
            && !selected_table.is_empty()
            && selected_table == quote_table(&expr.entity)
        {
            let op = if expr.name == "avg" {
                "AVERAGE".to_owned()
            } else {
                expr.name.to_ascii_uppercase()
            };
            return Ok(format!(
                "{op}X(ALLSELECTED({}), CALCULATE({inner}))",
                notes.window_axis
            ));
        }
        return Ok(notes.blank(format!(
            "WINDOW_{} has no unambiguous visual partition; emitted BLANK",
            expr.name.to_ascii_uppercase()
        )));
    }

    Ok(notes.blank(format!(
        "window {} sin equivalente DAX exacto",
        py_repr_str(&expr.name)
    )))
}

fn lod_to_dax(expr: &Expression, notes: &mut Notes, depth: usize) -> Result<String, ExportError> {
    let dimension_nodes = &expr.children[1..];
    if dimension_nodes
        .iter()
        .any(|child| child.kind != "field_ref")
    {
        return Ok(notes.blank(format!(
            "LOD {} has a non-column dimension; emitted BLANK instead of dropping semantics",
            py_repr_str(&expr.name)
        )));
    }

    let body = translate(&expr.children[0], notes, depth + 1)?;
    let mut dimensions = Vec::with_capacity(dimension_nodes.len());
    for child in dimension_nodes {
        dimensions.push(translate(child, notes, depth + 1)?);
    }

    if expr.name == "fixed" {
        if dimensions.is_empty() {
            return Ok(format!("CALCULATE({body}, REMOVEFILTERS())"));
        }
        let mut entities: HashSet<&str> = HashSet::new();
        for child in dimension_nodes {
            if !child.entity.is_empty() {
                entities.insert(child.entity.as_str());
            }
        }
        if entities.len() == 1 {
            let table = quote_table(entities.into_iter().next().unwrap_or_default());
            return Ok(format!(
                "CALCULATE({body}, ALLEXCEPT({table}, {}))",
                dimensions.join(", ")
            ));
        }
        notes.approximate(
            "LOD 'fixed' con dimensiones sin una tabla ?nica; aproximaci?n expl?cita".to_string(),
        );
        return Ok(body);
    }
    if expr.name == "exclude" && dimensions.is_empty() {
        return Ok(body);
    }
    if expr.name == "exclude" {
        let filters: Vec<String> = dimensions
            .iter()
            .map(|d| format!("ALLSELECTED({d})"))
            .collect();
        return Ok(format!("CALCULATE({body}, {})", filters.join(", ")));
    }
    if expr.name == "include" && !dimensions.is_empty() {
        if expr.children[0].kind == "agg"
            && let Some(members) = level_members(expr, notes, depth)?
        {
            return Ok(dataviz_pbip_dax::include("SUMX", &members, &body));
        }
        return Ok(
            notes.blank("LOD 'include' has no exact PBIP grain mapping; emitted BLANK".to_string())
        );
    }
    notes.approximate(format!(
        "LOD {} requiere contexto de grano PBIP; aproximaci?n expl?cita",
        py_repr_str(&expr.name)
    ));
    Ok(body)
}

fn iterator(aggregate: &str) -> Option<&'static str> {
    match aggregate {
        "sum" => Some("SUMX"),
        "avg" => Some("AVERAGEX"),
        "min" => Some("MINX"),
        "max" => Some("MAXX"),
        "median" => Some("MEDIANX"),
        "count" => Some("COUNTX"),
        _ => None,
    }
}

fn level_members(
    operand: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<Option<String>, ExportError> {
    let dimensions = &operand.children[1..];
    let entity = dimensions.first().map_or("", |first| first.entity.as_str());
    let is_single_table = !entity.is_empty()
        && dimensions
            .iter()
            .all(|dimension| dimension.kind == "field_ref" && dimension.entity == entity);
    if !is_single_table {
        return Ok(None);
    }
    let columns = dimensions
        .iter()
        .map(|dimension| translate(dimension, notes, depth + 1))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(format!(
        "SUMMARIZE({}, {})",
        quote_table(entity),
        columns.join(", ")
    )))
}

fn agg_to_dax(expr: &Expression, notes: &mut Notes, depth: usize) -> Result<String, ExportError> {
    let operand = &expr.children[0];
    let dax_name = agg_to_dax_name(&expr.name)
        .map(ToString::to_string)
        .unwrap_or_else(|| dataviz_pycompat::py_upper(&expr.name));
    if operand.kind == "lod"
        && operand.name == "include"
        && operand.children.len() > 1
        && operand.children[0].kind == "agg"
    {
        if expr.children.len() == 1
            && expr.name != "median"
            && let Some(iter) = iterator(&expr.name)
            && let Some(members) = level_members(operand, notes, depth)?
        {
            let body = translate(&operand.children[0], notes, depth + 2)?;
            return Ok(dataviz_pbip_dax::include(iter, &members, &body));
        }
        return Ok(without_equivalent("include", notes));
    }
    let inner = translate(operand, notes, depth + 1)?;

    let core = if let Some(iter_fn) = iterator(&expr.name)
        && operand.kind == "lod"
        && operand.name == "fixed"
        && let Some(members) = level_members(operand, notes, depth)?
    {
        format!("{iter_fn}({members}, {inner})")
    } else if operand.kind == "set_membership" && expr.name == "count" {
        if expr.entity.is_empty() {
            return Err(ExportError::value_error(
                "COUNT over set membership requires a grain entity",
            ));
        }
        if let Value::Array(members) = &operand.value {
            notes.push(format!(
                "COUNT over initial set membership {} materialized; interactive mutation is not preserved",
                py_repr_str(&operand.name)
            ));
            if members.is_empty() {
                "0".to_string()
            } else {
                let table = quote_table(&expr.entity);
                let mut formatted = Vec::with_capacity(members.len());
                for m in members {
                    formatted.push(literal_to_dax(m)?);
                }
                let target = format!("{table}{}", bracket_column(&operand.entity));
                format!(
                    "COUNTROWS(FILTER({table}, {target} IN {{{}}}))",
                    formatted.join(", ")
                )
            }
        } else {
            notes.approximate(
                "COUNT over dynamic set approximated with COUNTROWS; set selection is not preserved"
                    .to_string(),
            );
            format!("COUNTROWS({})", quote_table(&expr.entity))
        }
    } else if operand.kind == "field_ref" && expr.name == "percentile" {
        format!("{dax_name}({inner}, {})", expr.op)
    } else if operand.kind == "field_ref" {
        format!("{dax_name}({inner})")
    } else if matches!(
        operand.kind.as_str(),
        "measure_ref" | "agg" | "lod" | "window"
    ) {
        notes.push(format!(
            "agregación {} exterior conservada como expresión ya agregada",
            py_repr_str(&expr.name)
        ));
        inner
    } else {
        let mut entities: HashSet<&str> = HashSet::new();
        walk_entities(operand, &mut entities, false);
        if entities.is_empty() && !expr.entity.is_empty() {
            entities.insert(expr.entity.as_str());
        }
        let iterator = iterator(&expr.name);
        if entities.len() != 1 || iterator.is_none() {
            return Err(ExportError::value_error(format!(
                "agregación {} sobre expresión sin grano de entidad único",
                py_repr_str(&expr.name)
            )));
        }
        let iter_fn = iterator.unwrap_or_default();
        let entity_name = entities.into_iter().next().unwrap_or_default();
        format!("{iter_fn}({}, {inner})", quote_table(entity_name))
    };

    filtered(core, expr.children.get(1..2).unwrap_or(&[]), notes, depth)
}

fn is_constant(condition: &Expression) -> bool {
    match condition.kind.as_str() {
        "literal" | "parameter_ref" => true,
        "unary" | "binary" | "func" | "conditional" => condition.children.iter().all(is_constant),
        _ => false,
    }
}

fn filtered(
    body: String,
    conditions: &[Expression],
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    let mut constants = Vec::new();
    let mut filters = Vec::new();
    for condition in conditions {
        let written = translate(condition, notes, depth + 1)?;
        if condition.value == true && condition.kind == "literal" {
            continue;
        }
        if is_constant(condition) {
            constants.push(written);
        } else {
            filters.push(written);
        }
    }
    let mut dax = body;
    if !filters.is_empty() {
        dax = format!("CALCULATE({dax}, {})", filters.join(", "));
    }
    if !constants.is_empty() {
        dax = format!("IF({}, {dax}, BLANK())", constants.join(" && "));
    }
    Ok(dax)
}

fn compared_columns(expr: &Expression, out: &mut HashSet<String>) -> bool {
    match expr.kind.as_str() {
        "field_ref" => {
            out.insert(field_ref_to_dax(&expr.entity, &expr.name));
            !expr.entity.is_empty()
        }
        "agg" => matches!(expr.children.as_slice(), [column] if column.kind == "field_ref"),
        "bound" => true,
        "literal" | "unary" | "binary" | "func" | "conditional" => expr
            .children
            .iter()
            .all(|child| compared_columns(child, out)),
        _ => is_unavailable(expr),
    }
}

fn replaced_column(expr: &Expression) -> Option<String> {
    let [_, condition] = expr.children.as_slice() else {
        return None;
    };
    if expr.name != "replace_filter" || !matches!(condition.kind.as_str(), "binary" | "conditional")
    {
        return None;
    }
    let mut columns = HashSet::new();
    let is_readable = compared_columns(condition, &mut columns);
    let mut found = columns.into_iter();
    found
        .next()
        .filter(|_| is_readable && found.next().is_none())
}

fn compared_entities<'a>(expr: &'a Expression, out: &mut HashSet<&'a str>) {
    if expr.kind == "field_ref" {
        out.insert(expr.entity.as_str());
    }
    if expr.kind != "agg" {
        for child in &expr.children {
            compared_entities(child, out);
        }
    }
}

fn bound(expr: &Expression, name: String) -> Expression {
    Expression {
        kind: "bound".to_owned(),
        op: if can_be_blank(expr) {
            String::new()
        } else {
            NEVER_BLANK.to_owned()
        },
        data_type: match value_type(expr) {
            "text" => "string",
            "number" => "decimal",
            "truth" => "boolean",
            "date" => "date",
            "moment" => "datetime",
            _ => "unknown",
        }
        .to_owned(),
        name,
        value: Value::Null,
        entity: String::new(),
        distinct: false,
        children: Vec::new(),
    }
}

fn bind_rows(
    expr: &mut Expression,
    columns: &[&Expression],
    rows: &mut Vec<(String, String)>,
    depth: usize,
) {
    if columns.is_empty() {
        return;
    }
    let is_same = |left: &Expression, right: &Expression| {
        left.kind == "field_ref" && left.entity == right.entity && left.name == right.name
    };
    if expr.name == "row_value"
        && let [column] = expr.children.as_slice()
        && columns.iter().any(|known| is_same(column, known))
    {
        let written = field_ref_to_dax(&column.entity, &column.name);
        let name = declare(rows, "row", depth, written);
        *expr = bound(column, name);
        return;
    }
    let mut left = columns.to_vec();
    if expr.kind == "modify"
        && expr.name.ends_with("_values")
        && let [_, table, ..] = expr.children.as_slice()
    {
        let inner = || table.children.iter().chain([table]);
        left.retain(|known| !inner().any(|column| is_same(column, known)));
    }
    for child in &mut expr.children {
        bind_rows(child, &left, rows, depth);
    }
}

fn declare(
    known: &mut Vec<(String, String)>,
    prefix: &str,
    depth: usize,
    written: String,
) -> String {
    if let Some((name, _)) = known.iter().find(|(_, value)| *value == written) {
        return name.clone();
    }
    let name = format!("__{prefix}{depth}x{}", known.len());
    known.push((name.clone(), written));
    name
}

fn declared(known: Vec<(String, String)>, written: String) -> String {
    if known.is_empty() {
        return written;
    }
    let known: Vec<String> = known
        .into_iter()
        .map(|(name, value)| format!("VAR {name} = {value}"))
        .collect();
    format!("({} RETURN {written})", known.join(" "))
}

fn reads_context(expr: &Expression) -> bool {
    match expr.kind.as_str() {
        "agg" | "measure_ref" | "lod" | "window" => true,
        "modify" => !matches!(
            expr.name.as_str(),
            "multiple_round" | "selected_value" | "in_scope" | "unavailable"
        ),
        _ => false,
    }
}

fn takes_the_row(expr: &Expression) -> bool {
    let is_aggregate = expr.kind == "agg" && expr.children.len() == 1;
    (reads_context(expr) && !is_aggregate) || expr.children.iter().any(takes_the_row)
}

fn settle(
    expr: &mut Expression,
    outer: &mut Vec<(String, String)>,
    notes: &mut Notes,
    depth: usize,
) -> Result<(), ExportError> {
    if !reads_context(expr) {
        for child in &mut expr.children {
            settle(child, outer, notes, depth)?;
        }
        return Ok(());
    }
    if !takes_the_row(expr) {
        return Ok(());
    }
    let value = translate(expr, notes, depth + 1)?;
    let name = declare(outer, "outer", depth, value);
    *expr = bound(expr, name);
    Ok(())
}

fn among_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<Option<String>, ExportError> {
    let [body, condition] = expr.children.as_slice() else {
        return Ok(None);
    };
    let [column, given] = condition.children.as_slice() else {
        return Ok(None);
    };
    let is_found = expr.name == "replace_filter"
        && condition.kind == "modify"
        && condition.name == "among_values"
        && column.kind == "field_ref"
        && given.kind == "field_ref";
    if !is_found {
        return Ok(None);
    }
    let body = translate(body, notes, depth + 1)?;
    let column = translate(column, notes, depth + 1)?;
    let given = translate(given, notes, depth + 1)?;
    Ok(Some(format!(
        "CALCULATE({body}, TREATAS(VALUES({given}), {column}))"
    )))
}

fn filter_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    if let Some(dax) = among_to_dax(expr, notes, depth)? {
        return Ok(dax);
    }
    let mut settled = expr.clone();
    let mut outer = Vec::new();
    settle(&mut settled.children[1], &mut outer, notes, depth)?;
    let written = settled_filter_to_dax(&settled, notes, depth)?;
    Ok(declared(outer, written))
}

fn cleared_filter(expr: &Expression) -> Option<String> {
    let mut columns = HashSet::new();
    let mut entities = HashSet::new();
    compared_entities(&expr.children[1], &mut entities);
    if !compared_columns(&expr.children[1], &mut columns) || entities.len() != 1 {
        return None;
    }
    let mut columns: Vec<String> = columns.into_iter().collect();
    columns.sort_unstable();
    Some(columns.join(", "))
}

fn settled_filter_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    let function = dataviz_pbip_dax::modifier(&expr.name, &expr.entity, &expr.children, |e| {
        (&e.kind, &e.op, &e.children)
    });
    let clears_all = expr.name == "reset_filter" && expr.entity.is_empty();
    let columns = match function {
        None if clears_all => cleared_filter(expr),
        None => replaced_column(expr),
        _ => None,
    };
    if function.is_none() && columns.is_none() {
        return Err(ExportError::value_error(format!(
            "unsupported named modify in DAX: {}",
            expr.name
        )));
    }
    let body = translate(&expr.children[0], notes, depth + 1)?;
    let condition = translate(&expr.children[1], notes, depth + 1)?;
    let cleared = if clears_all { "REMOVEFILTERS(), " } else { "" };
    Ok(match (columns, function) {
        (Some(columns), _) => {
            format!("CALCULATE({body}, {cleared}FILTER(ALL({columns}), {condition}))")
        }
        (None, function) => dataviz_pbip_dax::binary_modifier(
            function.unwrap_or_default(),
            &expr.entity,
            &body,
            &condition,
        ),
    })
}

fn shows_row(expr: &Expression, column: &Expression) -> bool {
    (expr.name == "row_value" && expr.children.first().is_some_and(|row| row == column))
        || expr.children.iter().any(|child| shows_row(child, column))
}

fn groups_to_dax<'a>(
    body: &Expression,
    table: &'a Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<Option<(Vec<&'a Expression>, String)>, ExportError> {
    if table.kind == "field_ref" {
        if !shows_row(body, table) {
            return Ok(None);
        }
        let column = translate(table, notes, depth + 1)?;
        return Ok(Some((vec![table], format!("VALUES({column})"))));
    }
    if table.kind == "modify" && table.name == "table_rows" {
        let rows = quote_table(&table.entity);
        let rows = match table.op.as_str() {
            "all" => format!("ALL({rows})"),
            "selected" => format!("ALLSELECTED({rows})"),
            _ => rows,
        };
        return Ok(Some((Vec::new(), rows)));
    }
    let columns: Vec<&Expression> = table.children.iter().collect();
    if table.kind != "modify"
        || table.name != "table_values"
        || columns.iter().any(|column| column.kind != "field_ref")
    {
        return Ok(None);
    }
    let function = match (table.entity.as_str(), table.op.as_str(), table.distinct) {
        ("", "all", false) if columns.len() == 1 => "ALL",
        ("", "", false) if columns.len() == 1 => "VALUES",
        ("", "", true) if columns.len() == 1 => "DISTINCT",
        (entity, "", _) if !entity.is_empty() => "SUMMARIZE",
        _ => return Ok(None),
    };
    let mut parts = Vec::with_capacity(columns.len() + 1);
    if !table.entity.is_empty() {
        parts.push(quote_table(&table.entity));
    }
    for column in &columns {
        parts.push(translate(column, notes, depth + 1)?);
    }
    Ok(Some((columns, format!("{function}({})", parts.join(", ")))))
}

fn over_groups_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<Option<String>, ExportError> {
    let iterator = match expr.name.as_str() {
        "sum_values" => "SUMX",
        "avg_values" => "AVERAGEX",
        "min_values" => "MINX",
        "max_values" => "MAXX",
        _ => return Ok(None),
    };
    let [body, table] = expr.children.as_slice() else {
        return Ok(None);
    };
    let Some((columns, table)) = groups_to_dax(body, table, notes, depth)? else {
        return Ok(None);
    };
    let mut body = body.clone();
    let mut rows = Vec::new();
    bind_rows(&mut body, &columns, &mut rows, depth);
    let body = translate(&body, notes, depth + 1)?;
    Ok(Some(format!(
        "{iterator}({table}, {})",
        declared(rows, format!("CALCULATE({body})"))
    )))
}

fn changed_scope_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<Option<String>, ExportError> {
    let Some((body, columns)) = expr.children.split_first() else {
        return Ok(None);
    };
    let table = (!expr.entity.is_empty()).then(|| quote_table(&expr.entity));
    let function = match (expr.name.as_str(), expr.op.as_str(), &table, columns) {
        ("use_relationship", "", None, [_, _]) => "USERELATIONSHIP",
        ("remove_filter", "except", Some(_), [_, ..]) => "ALLEXCEPT",
        ("remove_filter", "", None, _) => "REMOVEFILTERS",
        ("all_selected", "", None, []) => "ALLSELECTED",
        _ => return Ok(None),
    };
    if columns.iter().any(|column| column.kind != "field_ref") {
        return Ok(None);
    }
    let mut parts: Vec<String> = table.into_iter().collect();
    for column in columns {
        parts.push(translate(column, notes, depth + 1)?);
    }
    let body = translate(body, notes, depth + 1)?;
    let given = parts.join(", ");
    Ok(Some(format!("CALCULATE({body}, {function}({given}))")))
}

fn modify_to_dax(
    expr: &Expression,
    notes: &mut Notes,
    depth: usize,
) -> Result<String, ExportError> {
    if is_unavailable(expr) {
        return Ok(format!("ERROR(\"{NO_EXACT_RESULT}\")"));
    }
    if FILTERS.contains(&expr.name.as_str()) && expr.children.len() == 2 {
        return filter_to_dax(expr, notes, depth);
    }
    if let Some(dax) = over_groups_to_dax(expr, notes, depth)? {
        return Ok(dax);
    }
    if let Some(dax) = changed_scope_to_dax(expr, notes, depth)? {
        return Ok(dax);
    }
    if !expr.name.is_empty() {
        let function = dataviz_pbip_dax::modifier(&expr.name, &expr.entity, &expr.children, |e| {
            (&e.kind, &e.op, &e.children)
        });
        let function = function.ok_or_else(|| {
            ExportError::value_error(format!("unsupported named modify in DAX: {}", expr.name))
        })?;
        let body = translate(&expr.children[0], notes, depth + 1)?;
        if expr.children.len() == 1 {
            return Ok(dataviz_pbip_dax::unary_modifier(
                function,
                &expr.entity,
                &body,
            ));
        }
        let arg = translate(&expr.children[1], notes, depth + 1)?;
        if expr.children.len() == 3 {
            let order = translate(&expr.children[2], notes, depth + 1)?;
            return Ok(dataviz_pbip_dax::prior_in_partition(
                &expr.entity,
                &body,
                &arg,
                &order,
            ));
        }
        return Ok(dataviz_pbip_dax::binary_modifier(
            function,
            &expr.entity,
            &body,
            &arg,
        ));
    }
    if expr.children.is_empty() {
        return Err(ExportError::invalid("modify requiere un cuerpo"));
    }
    let body = translate(&expr.children[0], notes, depth + 1)?;
    filtered(body, &expr.children[1..], notes, depth)
}
