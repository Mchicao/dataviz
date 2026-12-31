use crate::{
    dataset::scalar,
    errors::*,
    model::*,
    relationships::{Plan, Source},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType as T};
use dataviz_query_runtime::scalar::{Scalar, parse_iso_datetime, parse_wire_date};
use dataviz_service_core::{ServiceError, ServiceResult};
use duckdb::types::Value as Param;
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) fn mapped_text(expr: &str, operation: &str) -> ServiceResult<String> {
    use dataviz_query_runtime::text::{python_casefold, python_lower, python_upper};
    let (function, exceptions, excluded) = match operation {
        "lower" => ("lower", "İ", "|Σ"),
        "upper" => ("upper", "ßŉƛǰɤΐΰ", ""),
        "casefold" => ("lower", "µßİŉſǰͅΐΰςϐϑϕϖϰϱϵ", ""),
        _ => return Err(unsupported()),
    };
    let mut body = "__snapshot_text".to_owned();
    for ch in exceptions.chars() {
        let raw = ch.to_string();
        let mapped = match operation {
            "lower" => python_lower(&raw),
            "upper" => python_upper(&raw),
            _ => python_casefold(&raw),
        }
        .ok_or_else(unsupported)?;
        body = format!("replace({body},'{ch}','{mapped}')");
    }
    Ok(format!(
        r"list_extract(list_transform([{expr}], lambda __snapshot_text: CASE WHEN regexp_matches(__snapshot_text,'[^\x00-\x{{052F}}]{excluded}') THEN error('Unsupported Unicode text mapping') ELSE {function}({body}) END),1)"
    ))
}

const MAX_STATEMENT_BYTES: usize = 8 * 1024 * 1024;

fn shortened(value: &str) -> String {
    format!("CAST(format('{{:.14e}}',{value}) AS DECIMAL(38,15))")
}
pub(crate) fn trimmed(expr: &str) -> String {
    const SPACES: [u32; 28] = [
        9, 10, 11, 12, 13, 28, 29, 30, 31, 32, 133, 160, 5760, 8192, 8193, 8194, 8195, 8196, 8197,
        8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287,
    ];
    let spaces = SPACES.map(|code| format!("chr({code})")).join("||");
    format!("trim({expr}, {spaces}||chr(12288))")
}

pub(crate) fn ident(s: &str) -> ServiceResult<String> {
    if s.is_empty() || s.contains('\0') {
        return Err(unsupported());
    }
    Ok(format!("\"{}\"", s.replace('"', "\"\"")))
}
pub(crate) fn arguments(
    e: &Expression,
    mut render: impl FnMut(&Expression) -> ServiceResult<String>,
) -> ServiceResult<Vec<String>> {
    let constant = |i: usize, child: &Expression| {
        e.kind == "func"
            && child.kind == "literal"
            && matches!(
                (e.name.as_str(), i),
                (
                    "parse_date" | "parse_datetime" | "date_trunc" | "date_add" | "round",
                    1
                ) | ("split" | "regexp_extract", 2)
            )
    };
    e.children
        .iter()
        .enumerate()
        .map(|(i, child)| {
            if constant(i, child) {
                Ok(String::new())
            } else {
                render(child)
            }
        })
        .collect()
}
#[derive(Default)]
pub(crate) struct Bindings(pub Vec<Param>);
impl Bindings {
    pub fn bind(&mut self, s: &Scalar) -> ServiceResult<String> {
        let v = match s {
            Scalar::Null => return Ok("NULL".into()),
            Scalar::String(s) => Param::Text(s.clone()),
            Scalar::Bool(b) => Param::Boolean(*b),
            Scalar::Int(i) => {
                if let Ok(n) = i64::try_from(i) {
                    Param::BigInt(n)
                } else {
                    Param::HugeInt(i128::try_from(i).map_err(|_| unsupported())?)
                }
            }
            Scalar::Float(f) if f.is_finite() => Param::Double(*f),
            _ => return Err(unsupported()),
        };
        self.0.push(v);
        Ok(format!("${}", self.0.len()))
    }
    pub fn keep_used(&mut self, statement: &str) -> String {
        let mut given: Vec<_> = std::mem::take(&mut self.0).into_iter().map(Some).collect();
        let mut places = vec![0; given.len()];
        let mut kept = String::with_capacity(statement.len());
        let mut quote = None;
        let mut rest = statement;
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            kept.push(c);
            match quote {
                Some(open) if open == c => quote = None,
                None if matches!(c, '"' | '\'') => quote = Some(c),
                None if c == '$' => {
                    let digits =
                        rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                    let index = rest[..digits].parse::<usize>().unwrap_or(0).wrapping_sub(1);
                    let Some(place) = places.get_mut(index) else {
                        continue;
                    };
                    if let Some(value) = given[index].take() {
                        self.0.push(value);
                        *place = self.0.len();
                    }
                    kept += &place.to_string();
                    rest = &rest[digits..];
                }
                _ => {}
            }
        }
        kept
    }
}
const LONG_RELABEL: usize = 16;
const SEPARATOR: char = '\u{1f}';

pub(crate) fn relabeled(x: &str, [keys, labels]: &[String; 2]) -> String {
    format!("coalesce(list_extract({labels},list_position({keys},{x})),{x})")
}

const WRITTEN_DATES: &str = "['%d-%b-%Y','%d-%b, %Y','%d %b %Y','%d %b, %Y','%b %d, %Y','%b %d %Y','%d-%B-%Y','%d-%B, %Y','%d %B %Y','%d %B, %Y','%B %d, %Y','%B %d %Y']";

fn written_moment(x: &str) -> String {
    format!(
        "CASE WHEN {x} IS NULL OR trim({x})='' THEN NULL ELSE coalesce(TRY_CAST({x} AS TIMESTAMP),CASE WHEN regexp_matches({x},'(^|[^0-9])[0-9]{{4}}([^0-9]|$)') THEN try_strptime(trim({x}),{WRITTEN_DATES}) END,error('text is not an unambiguous date')) END"
    )
}

fn parsed_moment(x: &str, mode: &str) -> ServiceResult<String> {
    let mut cases = Vec::new();
    for pattern in dataviz_relative_date::written::patterns(mode) {
        let format = pattern.format;
        let input = format.replace("%-", "%");
        let parsed = format!("try_strptime(v,'{input}')");
        let order = if mode == "auto" && pattern.separator == "/" {
            format!("(day({parsed})>12 OR day({parsed})=month({parsed})) AND ")
        } else {
            String::new()
        };
        cases.push(format!("WHEN {order}{parsed} >= DATE '1900-03-01' AND year({parsed}) <= 9999 AND lower(strftime({parsed},'{format}'))=lower(v) THEN {parsed}"));
    }
    if cases.is_empty() {
        return Err(unsupported());
    }
    let x = if mode.starts_with("auto") {
        format!("trim({x},' ')")
    } else {
        x.to_owned()
    };
    Ok(format!(
        "list_extract(list_transform([{x}],lambda v: CASE {} END),1)",
        cases.join(" ")
    ))
}

pub(crate) struct Sql<'a> {
    pub fields: &'a BTreeMap<String, PhysicalField>,
    pub params: &'a mut Bindings,
    pub query: &'a QuerySpec,
}
impl Sql<'_> {
    pub fn kind(&self, e: &Expression) -> Option<T> {
        let of = |value: &Value| match value {
            Value::Bool(_) => Some(T::Boolean),
            Value::String(_) => Some(T::String),
            Value::Number(n) if n.is_f64() => Some(T::Float64),
            Value::Number(_) => Some(T::Int64),
            _ => None,
        };
        match e.kind.as_str() {
            "field_ref" => self.fields.get(&e.name).map(|f| f.physical_type),
            "literal" => match e.data_type.as_str() {
                "date" => Some(T::Date),
                "timestamp" => Some(T::Timestamp),
                _ => of(&e.value),
            },
            "parameter_ref" => of(self.query.parameters.get(&e.name)?),
            "agg" => match e.name.as_str() {
                "count" | "count_distinct" => Some(T::Int64),
                "avg" | "median" | "stddev_samp" | "stddev_pop" | "var_samp" | "var_pop"
                | "percentile" => Some(T::Float64),
                _ => self.kind(e.children.first()?),
            },
            "modify" => match e.name.as_str() {
                "in_scope" | "is_filtered" | "is_cross_filtered" => Some(T::Boolean),
                "rank_values" | "rank_listed" => Some(T::Int64),
                "join_values" | "fixed_text" => Some(T::String),
                "total" | "largest" | "smallest" => self.common(&e.children),
                "avg_values" | "multiple_round" | "mean" => Some(T::Float64),
                _ => self.kind(e.children.first()?),
            },
            "lod" => self.kind(e.children.first()?),
            "conditional" => self.common(e.children.get(1..)?),
            "unary" if e.op == "not" => Some(T::Boolean),
            "unary" => self.kind(e.children.first()?),
            "binary" => match e.op.as_str() {
                "concat" => Some(T::String),
                "div" => Some(T::Float64),
                "add" | "sub" | "mul" | "mod" => self
                    .common(&e.children)
                    .filter(|kind| matches!(kind, T::Int64 | T::Float64 | T::Decimal)),
                _ => Some(T::Boolean),
            },
            "func" => match e.name.as_str() {
                "coalesce" => self.common(&e.children),
                "relabel" | "cast" | "abs" | "round" => self.kind(e.children.first()?),
                "date_add" => self.kind(e.children.first()?).map(|kind| match kind {
                    T::String => T::Timestamp,
                    kind => kind,
                }),
                "hour" | "minute" | "second" => Some(T::Int64),
                "is_blank" | "contains" | "is_listed" => Some(T::Boolean),
                "day" | "month" | "quarter" | "year" | "length" | "to_integer" | "date_diff"
                | "floor" | "ceil" => Some(T::Int64),
                "parse_date" | "date_trunc" => Some(T::Date),
                "parse_datetime" => Some(T::Timestamp),
                "power" | "sqrt" | "exp" | "ln" | "log10" | "steady" | "date_span" => {
                    Some(T::Float64)
                }
                "position" => Some(T::Int64),
                "lower" | "upper" | "trim" | "substring" | "split" | "to_string" | "repeat"
                | "regexp_replace" | "regexp_extract" => Some(T::String),
                _ => None,
            },
            _ => None,
        }
    }
    fn common(&self, values: &[Expression]) -> Option<T> {
        let mut found = None;
        for value in values {
            let empty = value.kind == "literal" && value.value.is_null();
            if empty || (value.kind == "modify" && value.name == "unavailable") {
                continue;
            }
            found = Some(match (found, self.kind(value)?) {
                (None, kind) => kind,
                (Some(seen), kind) if seen == kind => kind,
                (Some(T::Int64 | T::Float64), T::Int64 | T::Float64) => T::Float64,
                (Some(T::Int64 | T::Decimal), T::Int64 | T::Decimal) => T::Decimal,
                (Some(T::String | T::Date | T::Timestamp), T::String | T::Date | T::Timestamp) => {
                    T::Timestamp
                }
                _ => return None,
            });
        }
        found
    }
    fn dated(&self, e: &Expression, args: &[String]) -> Option<Vec<String>> {
        let name = e.name.as_str();
        let compared =
            e.kind == "binary" && matches!(e.op.as_str(), "eq" | "ne" | "lt" | "gt" | "le" | "ge");
        let values = match e.kind.as_str() {
            "binary" if compared => 0..args.len(),
            "conditional" => 1..args.len(),
            "func" if name == "coalesce" => 0..args.len(),
            "func"
                if matches!(
                    name,
                    "day"
                        | "month"
                        | "quarter"
                        | "year"
                        | "date_trunc"
                        | "date_add"
                        | "hour"
                        | "minute"
                        | "second"
                ) =>
            {
                0..1
            }
            "func" if name == "date_span" => 0..args.len(),
            _ => return None,
        };
        let kinds: Vec<_> = e.children.iter().map(|child| self.kind(child)).collect();
        let is_date = |kind: &Option<T>| matches!(kind, Some(T::Date | T::Timestamp));
        if values.len() > 1 && !kinds.get(values.clone())?.iter().any(is_date) {
            return None;
        }
        let is_text = |index: usize| {
            values.contains(&index)
                && kinds[index] == Some(T::String)
                && !matches!(e.children[index].kind.as_str(), "literal" | "parameter_ref")
        };
        (0..args.len()).any(is_text).then(|| {
            args.iter()
                .enumerate()
                .map(|(index, arg)| {
                    if is_text(index) {
                        written_moment(arg)
                    } else {
                        arg.clone()
                    }
                })
                .collect()
        })
    }
    fn is_text(&self, e: &Expression) -> bool {
        self.kind(e) == Some(T::String)
    }
    fn is_number(&self, e: &Expression) -> bool {
        matches!(self.kind(e), Some(T::Int64 | T::Float64 | T::Decimal))
    }
    pub fn fixed_text(&self, e: &Expression, x: &str) -> ServiceResult<String> {
        let whole = |i: usize| {
            let given = e.children.get(i).filter(|v| v.kind == "literal");
            given.and_then(|v| v.value.as_i64())
        };
        let (Some(digits @ 0..=14), Some(factor @ (1 | 100))) = (whole(1), whole(2)) else {
            return Err(unsupported());
        };
        let amount = match self.kind(&e.children[0]) {
            Some(T::Float64) => shortened("v"),
            Some(T::Int64 | T::Decimal) => "CAST(v AS DECIMAL(38,15))".to_owned(),
            _ => return Err(unsupported()),
        };
        Ok(format!(
            "list_extract(list_transform([{x}],lambda v: CASE WHEN v IS NOT NULL THEN CAST(CAST(round({amount}*{factor},{digits}) AS DECIMAL(38,{digits})) AS VARCHAR) END),1)"
        ))
    }
    pub fn collated(&mut self, x: &str) -> ServiceResult<[String; 2]> {
        const LETTERS: [&str; 2] = ["áàâéèêíìîóòôúùûñçü", "aaaeeeiiiooouuuncu"];
        const MARKS: &str = " !\"#$%&()*,./:;?@[\\]^_`{|}~+<=>";
        let ranks: String = (1..=MARKS.len() as u8).map(char::from).collect();
        let [given, plain] = LETTERS;
        let given = self
            .params
            .bind(&Scalar::String(format!("{given}{MARKS}-'")))?;
        let plain = self
            .params
            .bind(&Scalar::String(format!("{plain}{ranks}")))?;
        let key = |text: &str| {
            format!(
                "CASE WHEN regexp_full_match(lower({x}),'[ -~{}]*') THEN translate({text},{given},{plain}) END",
                LETTERS[0]
            )
        };
        let last = "chr(127)";
        Ok([
            key(&format!("lower({x})")),
            key(&format!(
                "replace(replace(replace(lower({x}),'ñ','n'||{last}),'ç','c'||{last}),'ü','y')"
            )),
        ])
    }
    fn calculated(&mut self, e: &Expression, args: &[String]) -> ServiceResult<String> {
        let given = &e.children;
        let text = |i: usize| {
            given
                .get(i)
                .filter(|v| v.kind == "literal")
                .and_then(|v| v.value.as_str())
        };
        let whole = |i: usize| {
            given
                .get(i)
                .filter(|v| v.kind == "literal")
                .and_then(|v| v.value.as_i64())
        };
        Ok(match (e.name.as_str(), args) {
            ("parse_date" | "parse_datetime", [x, _]) => {
                let mode = text(1).ok_or_else(unsupported)?;
                let value = match self.kind(&given[0]) {
                    Some(T::Timestamp)
                        if e.name == "parse_datetime"
                            && matches!(mode, "auto" | "auto_mdy" | "auto_dmy") =>
                    {
                        return Ok(x.clone());
                    }
                    Some(T::Date | T::Timestamp)
                        if matches!(mode, "auto" | "auto_mdy" | "auto_dmy") =>
                    {
                        x.clone()
                    }
                    Some(T::String) => parsed_moment(x, mode)?,
                    _ => return Err(unsupported()),
                };
                let target = if e.name == "parse_date" {
                    "DATE"
                } else {
                    "TIMESTAMP"
                };
                format!("CAST({value} AS {target})")
            }
            ("cast", [x]) => x.clone(),
            ("lower" | "upper", [x]) if self.is_text(&given[0]) => mapped_text(x, &e.name)?,
            ("trim", [x]) if self.is_text(&given[0]) => trimmed(x),
            ("length", [x]) if self.is_text(&given[0]) => format!("length({x})"),
            ("contains", [x, y]) if given.iter().all(|value| self.is_text(value)) => {
                format!("coalesce(contains({x},{y}),FALSE)")
            }
            ("split", [x, y, _])
                if self.is_text(&given[0]) && text(1).is_some_and(|s| !s.is_empty()) =>
            {
                match whole(2) {
                    Some(n @ 1..=1000) => format!("string_split({x},{y})[{n}]"),
                    Some(..=0) => "CAST(NULL AS VARCHAR)".into(),
                    _ => return Err(unsupported()),
                }
            }
            ("regexp_replace", [x, y, z])
                if self.is_text(&given[0]) && text(1).is_some() && text(2).is_some() =>
            {
                format!("regexp_replace({x},{y},{z},'g')")
            }
            ("regexp_extract", [x, y, ..]) if self.is_text(&given[0]) && text(1).is_some() => {
                let group = match args.len() {
                    2 => 1,
                    _ => whole(2)
                        .filter(|n| (0..=9).contains(n))
                        .ok_or_else(unsupported)?,
                };
                format!(
                    "CASE WHEN regexp_matches({x},{y}) THEN regexp_extract({x},{y},{group}) END"
                )
            }
            ("abs", [x]) if self.is_number(&given[0]) => format!("abs({x})"),
            ("floor" | "ceil", [x]) if self.is_number(&given[0]) => {
                format!("CAST({}({x}) AS BIGINT)", e.name)
            }
            ("round", [x, ..]) if e.op != "away" && self.is_number(&given[0]) => {
                let digits = match args.len() {
                    1 => 0,
                    _ => whole(1)
                        .filter(|n| (-15..=15).contains(n))
                        .ok_or_else(unsupported)?,
                };
                match self.kind(&given[0]) {
                    Some(T::Int64) if digits >= 0 => x.clone(),
                    Some(T::Float64) => format!("round_even({x},{digits})"),
                    _ => return Err(unsupported()),
                }
            }
            ("round", [x, _]) if e.op == "away" && self.is_number(&given[0]) => {
                let digits = whole(1)
                    .filter(|n| (-9..=14).contains(n))
                    .ok_or_else(unsupported)?;
                match self.kind(&given[0]) {
                    Some(T::Float64) => (),
                    Some(T::Int64) if digits >= 0 => return Ok(x.clone()),
                    _ => return Ok(format!("round({x},{digits})")),
                }
                let settled = if digits < 0 {
                    format!("round(v,{digits})")
                } else {
                    "v".to_owned()
                };
                format!(
                    "list_extract(list_transform([{x}],lambda v: CASE WHEN v IS NULL THEN NULL WHEN abs(v)>=1e15 THEN {settled} WHEN abs(v)>=1e{} THEN round(v,{digits}) WHEN round(v,{digits})=CAST(round({},{digits}) AS DOUBLE) THEN round(v,{digits}) ELSE error('Rounding a binary number on an ambiguous tie') END),1)",
                    14 - digits.max(0),
                    shortened("v")
                )
            }
            ("is_listed", [x, rest @ ..]) => {
                let mut tests = Vec::new();
                if given[1..].iter().any(|v| v.value.is_null()) {
                    tests.push(format!("({x}) IS NULL"));
                }
                let known: Vec<_> = rest
                    .iter()
                    .zip(&given[1..])
                    .filter(|(_, v)| !v.value.is_null())
                    .map(|(arg, _)| arg.as_str())
                    .collect();
                if !known.is_empty() {
                    tests.push(format!("coalesce(({x}) IN ({}),FALSE)", known.join(",")));
                }
                if tests.is_empty() {
                    "FALSE".into()
                } else {
                    format!("({})", tests.join(" OR "))
                }
            }
            ("relabel", [x, rest @ ..]) if self.is_text(&given[0]) => {
                if rest.is_empty() {
                    return Ok(x.clone());
                }
                if given[1..].iter().any(|v| !v.value.is_string()) {
                    return Err(unsupported());
                }
                let cases: String = rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|[key, label]| format!(" WHEN {key} THEN {label}"))
                    .collect();
                format!("CASE {x}{cases} ELSE {x} END")
            }
            ("date_add", [x, _, n]) if self.kind(&given[2]) == Some(T::Int64) => {
                let (date, unit) = (
                    self.kind(&given[0]) == Some(T::Date),
                    text(1).ok_or_else(unsupported)?,
                );
                let span = match unit {
                    "days" => format!("to_days(CAST({n} AS INTEGER))"),
                    "months" => format!("to_months(CAST({n} AS INTEGER))"),
                    "weeks" => format!("to_days(CAST(7*({n}) AS INTEGER))"),
                    "hours" if !date => format!("to_hours({n})"),
                    "minutes" if !date => format!("to_minutes({n})"),
                    "seconds" if !date => format!("to_seconds({n})"),
                    _ => return Err(unsupported()),
                };
                if date {
                    format!("CAST({x} + {span} AS DATE)")
                } else if matches!(self.kind(&given[0]), Some(T::Timestamp | T::String)) {
                    format!("({x} + {span})")
                } else {
                    return Err(unsupported());
                }
            }
            ("substring", [x, start, n])
                if self.is_text(&given[0])
                    && self.kind(&given[1]) == Some(T::Int64)
                    && (whole(2).is_some_and(|n| n >= 0)
                        || (e.op == "counted" && self.kind(&given[2]) == Some(T::Int64))) =>
            {
                format!("substr({x},greatest({start},0)+1,greatest({n}+least({start},0),0))")
            }
            _ => return self.computed(e, args),
        })
    }
    fn computed(&self, e: &Expression, args: &[String]) -> ServiceResult<String> {
        let given = &e.children;
        Ok(match (e.name.as_str(), args) {
            ("steady", [x]) if self.is_number(&given[0]) => crate::context::steady(x),
            ("date_span", [a, b]) => format!(
                "((epoch_us(CAST({b} AS TIMESTAMP))-epoch_us(CAST({a} AS TIMESTAMP)))/86400000000.0)"
            ),
            ("repeat", [x, n])
                if self.is_text(&given[0]) && self.kind(&given[1]) == Some(T::Int64) =>
            {
                format!("repeat({x},{n})")
            }
            ("position", [x, y]) if given.iter().all(|value| self.is_text(value)) => {
                if e.op == "folded" {
                    format!("strpos(lower({x}),lower({y}))")
                } else {
                    format!("strpos({x},{y})")
                }
            }
            ("sqrt" | "exp" | "ln" | "log10", [x]) if self.is_number(&given[0]) => {
                format!("{}(CAST(({x}) AS DOUBLE))", e.name)
            }
            ("power", [x, y]) if given.iter().all(|value| self.is_number(value)) => format!(
                "list_extract(list_transform([struct_pack(x:=CAST(({x}) AS DOUBLE),y:=CAST(({y}) AS DOUBLE))],lambda v: CASE WHEN v.x IS NULL OR v.y IS NULL THEN NULL WHEN (v.x=0 AND v.y<=0) OR (v.x<0 AND v.y<>trunc(v.y)) THEN error('The power is undefined for these values') ELSE power(v.x,v.y) END),1)"
            ),
            _ => return Err(unsupported()),
        })
    }
    pub fn relabel_lists(&mut self, e: &Expression) -> ServiceResult<Option<[String; 2]>> {
        let [x, pairs @ ..] = e.children.as_slice() else {
            return Ok(None);
        };
        if (e.kind.as_str(), e.name.as_str()) != ("func", "relabel")
            || pairs.len() < 2 * LONG_RELABEL
            || !self.is_text(x)
        {
            return Ok(None);
        }
        let mut lists = [String::new(), String::new()];
        for (n, value) in pairs.as_chunks::<2>().0.iter().flatten().enumerate() {
            let plain = value.kind == "literal" && self.is_text(value);
            let Some(text) = value
                .value
                .as_str()
                .filter(|text| plain && !text.contains(SEPARATOR))
            else {
                return Ok(None);
            };
            if n > 1 {
                lists[n % 2].push(SEPARATOR);
            }
            lists[n % 2].push_str(text);
        }
        let [keys, labels] = lists.map(|list| self.params.bind(&Scalar::String(list)));
        let split = |text: String| format!("string_split({text},chr({}))", u32::from(SEPARATOR));
        Ok(Some([split(keys?), split(labels?)]))
    }
    pub fn expr(&mut self, e: &Expression) -> ServiceResult<String> {
        if let Some(lists) = self.relabel_lists(e)? {
            return Ok(relabeled(&self.expr(&e.children[0])?, &lists));
        }
        if e.kind == "window" {
            return self.window(e, |sql, child| sql.expr(child));
        }
        let args = arguments(e, |child| self.expr(child))?;
        self.combine(e, &args)
    }
    pub fn window(
        &mut self,
        e: &Expression,
        render: impl FnOnce(&mut Self, &Expression) -> ServiceResult<String>,
    ) -> ServiceResult<String> {
        let one_row = self.query.group_by.is_empty();
        if e.name == "size" && !one_row {
            return Ok("COUNT(*) OVER ()".into());
        }
        let child = e.children.first().ok_or_else(unsupported)?;
        let current = e.name == "lookup"
            && e.children
                .get(1)
                .is_none_or(|v| v.kind == "literal" && v.value.as_f64() == Some(0.0));
        let total = matches!(e.name.as_str(), "min" | "max" | "sum") && child.kind == "agg";
        if !(total || current && !one_row) {
            return Err(unsupported());
        }
        let value = render(self, child)?;
        Ok(if current || one_row {
            value
        } else {
            format!("{}({value}) OVER ()", e.name)
        })
    }
    pub fn combine(&mut self, e: &Expression, args: &[String]) -> ServiceResult<String> {
        let name = e.name.as_str();
        let dated = self.dated(e, args);
        let args = dated.as_deref().unwrap_or(args);
        Ok(match (e.kind.as_str(), args) {
            ("literal", []) if matches!(e.data_type.as_str(), "date" | "timestamp") => {
                let value = self.params.bind(&scalar(&e.value)?)?;
                format!("CAST({value} AS {})", e.data_type)
            }
            ("literal", []) => self.params.bind(&scalar(&e.value)?)?,
            ("parameter_ref", []) => self.params.bind(
                &scalar(self.query.parameters.get(name).ok_or_else(unsupported)?)
                    .map_err(|_| unsupported())?,
            )?,
            ("field_ref", []) if self.fields.contains_key(name) => ident(name)?,
            ("agg", [inner] | [inner, _]) => {
                let float = self.kind(&e.children[0]) == Some(T::Float64);
                let mut agg = match name {
                    "count_distinct" => format!("COUNT(DISTINCT ({inner}))"),
                    "sum" if float => format!("fsum({inner})"),
                    "avg" if float => format!("favg({inner})"),
                    "sum" | "min" | "max" | "count" | "avg" | "median" => {
                        format!("{name}({inner})")
                    }
                    "stddev_samp" | "stddev_pop" | "var_samp" | "var_pop"
                        if self.is_number(&e.children[0]) =>
                    {
                        format!("{name}({inner})")
                    }
                    "percentile" if self.is_number(&e.children[0]) => {
                        let place = e.op.parse::<f64>().ok();
                        let place = place.filter(|place| (0.0..=1.0).contains(place));
                        let place = place.ok_or_else(unsupported)?;
                        format!("quantile_cont(CAST(({inner}) AS DOUBLE),{place:?})")
                    }
                    _ => return Err(unsupported()),
                };
                if let Some(test) = args.get(1) {
                    agg += &format!(" FILTER (WHERE {test})")
                }
                agg
            }
            ("binary", [a, b])
                if e.data_type == "string" && matches!(e.op.as_str(), "eq" | "ne") =>
            {
                let not = if e.op == "ne" { "" } else { "NOT " };
                format!("((lower({a})) IS {not}DISTINCT FROM (lower({b})))")
            }
            ("binary", [a, b]) => {
                let op = match e.op.as_str() {
                    "eq" => "IS NOT DISTINCT FROM",
                    "ne" => "IS DISTINCT FROM",
                    "add" => "+",
                    "sub" => "-",
                    "mul" => "*",
                    "lt" => "<",
                    "gt" => ">",
                    "le" => "<=",
                    "ge" => ">=",
                    "and" => "AND",
                    "or" => "OR",
                    "concat" => "||",
                    "div" => return Ok(format!("(({a}) / NULLIF(({b}),0))")),
                    "mod" => return Ok(format!("(({a}) % NULLIF(({b}),0))")),
                    _ => return Err(unsupported()),
                };
                format!("(({a}) {op} ({b}))")
            }
            ("unary", [x]) if e.op == "neg" => format!("(-({x}))"),
            ("unary", [x]) if e.op == "not" => format!("(NOT coalesce({x},FALSE))"),
            ("conditional", [c, a, b]) => format!("CASE WHEN {c} THEN {a} ELSE {b} END"),
            ("func", _) if name == "coalesce" && !args.is_empty() => {
                format!("coalesce({})", args.join(","))
            }
            ("func", [x]) => match name {
                "day" | "month" | "quarter" | "year" => format!("{name}({x})"),
                "hour" | "minute" | "second"
                    if matches!(self.kind(&e.children[0]), Some(T::Timestamp | T::String)) =>
                {
                    format!("{name}({x})")
                }
                "hour" | "minute" | "second" if self.kind(&e.children[0]) == Some(T::Date) => {
                    format!("(CASE WHEN ({x}) IS NOT NULL THEN 0 END)")
                }
                "is_blank" if self.kind(&e.children[0]) == Some(T::String) => {
                    format!("coalesce({x},'')=''")
                }
                "is_blank" => format!("({x}) IS NULL"),
                "to_string" if e.op == "general" && self.is_number(&e.children[0]) => {
                    format!("replace(format('{{:.15g}}',CAST(({x}) AS DOUBLE)+0.0),'e','E')")
                }
                "to_string" => format!("CAST({x} AS VARCHAR)"),
                "to_integer" if self.kind(&e.children[0]) == Some(T::String) => {
                    let number = format!("TRY_CAST({x} AS DECIMAL(38,12))");
                    let whole = format!("TRY_CAST(round({number}) AS BIGINT)");
                    if e.op == "exact" {
                        format!(
                            "CASE WHEN {number}<>trunc({number}) THEN error('text has a fractional part') ELSE {whole} END"
                        )
                    } else {
                        whole
                    }
                }
                "to_integer" => format!("TRY_CAST(trunc({x}) AS BIGINT)"),
                _ => self.calculated(e, args)?,
            },
            ("func", [x, _]) if name == "date_trunc" && e.children[1].kind == "literal" => {
                match e.children[1].value.as_str().ok_or_else(unsupported)? {
                    unit @ ("year" | "quarter" | "month" | "day") => {
                        format!("CAST(date_trunc('{unit}',{x}) AS DATE)")
                    }
                    "week_monday" => format!("CAST(date_trunc('week',{x}) AS DATE)"),
                    "week_sunday" => {
                        format!(
                            "CAST(date_trunc('week',{x} + INTERVAL 1 DAY) - INTERVAL 1 DAY AS DATE)"
                        )
                    }
                    _ => return Err(unsupported()),
                }
            }
            ("func", [a, b]) if name == "date_diff" => {
                match (self.kind(&e.children[0]), self.kind(&e.children[1])) {
                    (Some(T::Date), Some(T::Date)) => format!("(({b})-({a}))"),
                    (Some(T::Date | T::Timestamp), Some(T::Date | T::Timestamp)) => format!(
                        "CAST(floor((epoch_us(CAST({b} AS TIMESTAMP))-epoch_us(CAST({a} AS TIMESTAMP)))/86400000000) AS BIGINT)"
                    ),
                    (Some(T::String), Some(T::String)) => {
                        let pattern = r"^[0-9]{4}-[0-9]{2}-[0-9]{2}([T ]([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9](\.[0-9]{1,6})?)?)?$";
                        let span = format!(
                            "(epoch_us(CAST({b} AS TIMESTAMP))-epoch_us(CAST({a} AS TIMESTAMP)))"
                        );
                        format!(
                            "CASE WHEN {a} IS NULL OR {b} IS NULL THEN NULL WHEN regexp_full_match({a},'{pattern}') AND regexp_full_match({b},'{pattern}') THEN (({span}-((({span}%86400000000)+86400000000)%86400000000))//86400000000) ELSE error('date_diff requires ISO dates') END"
                        )
                    }
                    _ => return Err(unsupported()),
                }
            }
            ("func", [s, start, n])
                if name == "substring"
                    && e.children[1..].iter().all(|v| {
                        v.kind == "literal" && v.value.as_u64().is_some_and(|v| v < (1 << 31))
                    }) =>
            {
                format!("substr(CAST({s} AS VARCHAR),{start}+1,{n})")
            }
            ("func", _) => self.calculated(e, args)?,
            ("opaque", _) => {
                return Err(ServiceError::new(
                    "Opaque DAX execution is unavailable.",
                    409,
                    "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
                ));
            }
            _ => return Err(unsupported()),
        })
    }
    pub fn filter(&mut self, p: &Predicate) -> ServiceResult<String> {
        let e = &p.expression;
        let kind = self.kind(e);
        let dates = e.kind == "func"
            && matches!(
                e.name.as_str(),
                "year" | "month" | "day" | "quarter" | "date_trunc"
            );
        let typed = matches!(e.kind.as_str(), "func" | "conditional" | "binary" | "unary")
            && kind.is_some_and(|kind| !matches!(kind, T::Decimal | T::Timestamp));
        if e.kind != "field_ref" && !dates && !typed {
            return Err(unsupported());
        }
        let x = self.expr(e)?;
        let op = p.op.as_str();
        let text_op = op.strip_prefix("not_").unwrap_or(op);
        if matches!(text_op, "contains" | "starts_with" | "ends_with") && kind == Some(T::String) {
            let [Value::String(s)] = p.values.as_slice() else {
                return Err(unsupported());
            };
            let v = dataviz_query_runtime::text::python_casefold(s).ok_or_else(unsupported)?;
            let arg = self.params.bind(&Scalar::String(v))?;
            let not = if op.starts_with("not_") { "NOT " } else { "" };
            let folded = mapped_text(&x, "casefold")?;
            return Ok(format!("{not}{text_op}({folded},{arg})"));
        }
        if p.values.len() > 4096 {
            return Err(input("Query compiler operand budget exceeded."));
        }
        let mut vals = Vec::new();
        for v in &p.values {
            if !v.is_null() && (kind == Some(T::Boolean)) != v.is_boolean() {
                return Err(unsupported());
            }
            let mut value = self.params.bind(&scalar(v)?)?;
            match (kind, v) {
                (Some(T::Date), Value::String(s))
                    if s.is_ascii() && parse_wire_date(s).is_some() =>
                {
                    value = format!("CAST({value} AS DATE)")
                }
                (Some(T::Date), Value::String(s))
                    if s.is_ascii()
                        && matches!(
                            parse_iso_datetime(s),
                            Some(dataviz_query_runtime::scalar::DateTimeKind::Naive(_))
                        ) =>
                {
                    value = format!("CAST({value} AS TIMESTAMP)")
                }
                (Some(T::Timestamp), Value::String(s)) if s.is_ascii() => {
                    let field = self.fields.get(&e.name).ok_or_else(unsupported)?;
                    let aware = field.timezone.is_some();
                    let valid = match parse_iso_datetime(s) {
                        Some(dataviz_query_runtime::scalar::DateTimeKind::Fixed(_)) => aware,
                        Some(_) => !aware,
                        None => {
                            parse_wire_date(s).is_some()
                                && (!aware || matches!(op, "gte" | "ge" | "lt"))
                        }
                    };
                    if !valid {
                        return Err(unsupported());
                    }
                    let ns = field.time_unit == Some(dataviz_dataset_snapshot::TimestampUnit::Ns);
                    let ty = if aware && ns {
                        "TIMESTAMPTZ_NS"
                    } else if aware {
                        "TIMESTAMPTZ"
                    } else if ns {
                        "TIMESTAMP_NS"
                    } else {
                        "TIMESTAMP"
                    };
                    value = format!("CAST({value} AS {ty})")
                }
                (Some(T::Decimal), Value::Number(n)) if n.is_f64() => {
                    self.params.0.pop();
                    let raw = dataviz_pycompat::float_repr(n.as_f64().ok_or_else(unsupported)?);
                    let d = dataviz_query_runtime::scalar::DecimalValue::parse(&raw)
                        .map_err(|_| unsupported())?;
                    let scale = (-d.exp).max(0);
                    if scale > 38 {
                        return Err(unsupported());
                    }
                    value = format!(
                        "CAST({} AS DECIMAL(38,{scale}))",
                        self.params.bind(&Scalar::String(raw))?
                    )
                }
                (Some(T::Timestamp | T::Date), v) if !v.is_null() => return Err(unsupported()),
                _ => (),
            }
            vals.push(value)
        }
        Ok(match (op, vals.as_slice()) {
            ("is_null", []) => format!("({x}) IS NULL"),
            ("is_not_null", []) => format!("({x}) IS NOT NULL"),
            ("in" | "not_in", _) => {
                let mut tests = vec!["FALSE".to_owned()];
                tests.extend(
                    vals.iter()
                        .map(|v| format!("({x}) IS NOT DISTINCT FROM {v}")),
                );
                format!(
                    "{}({})",
                    if op == "in" { "" } else { "NOT " },
                    tests.join(" OR ")
                )
            }
            ("between", [a, b]) => format!("({x}) BETWEEN {a} AND {b}"),
            (_, [v]) => {
                let symbol = match op {
                    "eq" => "IS NOT DISTINCT FROM",
                    "ne" => "IS DISTINCT FROM",
                    "gt" => ">",
                    "gte" | "ge" => ">=",
                    "lt" => "<",
                    "lte" | "le" => "<=",
                    _ => return Err(unsupported()),
                };
                format!("({x}) {symbol} {v}")
            }
            _ => return Err(unsupported()),
        })
    }
}
pub(crate) fn output(q: &QuerySpec) -> ServiceResult<Vec<String>> {
    let mut counts = BTreeMap::new();
    let mut names = Vec::new();
    for s in &q.select {
        let n = s.name();
        ident(n)?;
        let count = counts.entry(n).or_insert(0usize);
        let alias = if *count == 0 {
            n.into()
        } else {
            format!("{n}_{count}")
        };
        *count += 1;
        if names.contains(&alias) {
            return Err(unsupported());
        }
        names.push(alias)
    }
    Ok(names)
}
fn arranged(
    sql: &Sql<'_>,
    names: &[String],
    projections: &[String],
    rows: &str,
    tie: Option<&str>,
    measures: &[usize],
) -> ServiceResult<String> {
    let q = sql.query;
    let mut inner = projections.to_vec();
    inner.extend(tie.map(str::to_owned));
    let columns: Vec<_> = (0..inner.len()).map(|i| format!("c{i}")).collect();
    let shown = names
        .iter()
        .zip(&columns)
        .map(|(name, column)| Ok(format!("{column} AS {}", ident(name)?)))
        .collect::<ServiceResult<Vec<_>>>()?;
    let mut keys = Vec::new();
    for s in &q.sort_by {
        let i = sorted_column(s, names)?;
        let (column, is_desc) = (&columns[i], s.direction == "desc");
        let dir = if is_desc { "DESC" } else { "ASC" };
        let kind = q.select.get(i).and_then(|item| sql.kind(&item.expression));
        keys.push(match (q.blanks_as_zero, kind) {
            (true, Some(T::Int64 | T::Float64 | T::Decimal)) => {
                format!("coalesce({column},0) {dir},({column} IS NOT NULL) {dir}")
            }
            (true, _) if is_desc => format!("{column} DESC NULLS LAST"),
            (true, _) => format!("{column} ASC NULLS FIRST"),
            (false, _) if is_desc => format!("{column} DESC NULLS FIRST"),
            (false, _) => format!("{column} ASC NULLS LAST"),
        });
    }
    if tie.is_some() {
        keys.push(columns[projections.len()].clone());
    }
    let mut statement = format!(
        "SELECT {} FROM (SELECT {} FROM {rows}) r({})",
        shown.join(","),
        inner.join(","),
        columns.join(",")
    );
    if !measures.is_empty() {
        let tests: Vec<_> = measures
            .iter()
            .map(|i| format!("{} IS NOT NULL", columns[*i]))
            .collect();
        statement += &format!(" WHERE {}", tests.join(" OR "));
    }
    if !keys.is_empty() {
        statement += &format!(" ORDER BY {}", keys.join(","));
    }
    Ok(statement)
}
pub(crate) fn selection(
    sql: &Sql<'_>,
    names: &[String],
    projections: &[String],
    rows: &str,
    tie: Option<&str>,
    measures: &[usize],
) -> ServiceResult<String> {
    if sql.query.blanks_as_zero || !measures.is_empty() {
        return arranged(sql, names, projections, rows, tie, measures);
    }
    Ok(format!(
        "SELECT {} FROM {rows}{}",
        projections.join(","),
        order(sql.query, names, tie)?
    ))
}
pub(crate) fn sorted_column(key: &SortKey, names: &[String]) -> ServiceResult<usize> {
    if !matches!(key.expression.kind.as_str(), "field_ref" | "measure_ref") {
        return Err(unsupported());
    }
    names
        .iter()
        .position(|n| n == &key.expression.name)
        .ok_or_else(unsupported)
}
fn order(q: &QuerySpec, names: &[String], tie: Option<&str>) -> ServiceResult<String> {
    let mut keys = Vec::new();
    for s in &q.sort_by {
        let i = sorted_column(s, names)? + 1;
        let dir = if s.direction == "desc" {
            "DESC NULLS FIRST"
        } else {
            "ASC NULLS LAST"
        };
        keys.push(format!("{i} {dir}"))
    }
    if let Some(t) = tie {
        keys.push(t.into())
    }
    Ok(if keys.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", keys.join(","))
    })
}
pub(crate) struct Statement {
    pub sql: String,
    pub names: Vec<String>,
    pub uses_lookups: bool,
}
pub(crate) fn compile(
    plan: &Plan,
    model: &SemanticModel,
    source: &mut Source,
    b: &mut Bindings,
    lookups: bool,
) -> ServiceResult<Statement> {
    let mut names = output(&plan.query)?;
    let kinds = plan.along.as_ref().map(|_| {
        let sql = Sql {
            params: &mut *b,
            fields: &source.fields,
            query: &plan.query,
        };
        let select = plan.query.select.iter();
        select
            .map(|item| sql.kind(&item.expression))
            .collect::<Vec<_>>()
    });
    let rewritten = if plan.context || !lookups {
        None
    } else {
        crate::mapped::Mapped::rewrite(plan, source, b)?
    };
    let (q, table) = match &rewritten {
        Some((query, table)) => (query, table.as_str()),
        None => (&plan.query, "__secured"),
    };
    let fixed = if plan.context {
        None
    } else {
        crate::fixed::rewrite(q, table, source, b)?
    };
    let (q, table) = match &fixed {
        Some((query, table)) => (query, table.as_str()),
        None => (q, table),
    };
    let mut sql = Sql {
        params: b,
        fields: &source.fields,
        query: q,
    };
    let statement = if plan.context {
        crate::context::compile(plan, model, &mut sql, &mut source.ctes, &names)?
    } else {
        let mut filters = Vec::new();
        for p in &q.filters {
            filters.push(format!("({})", sql.filter(p)?))
        }
        let mut data = table.to_owned();
        if !filters.is_empty() {
            data = format!("(SELECT * FROM {table} WHERE {})", filters.join(" AND "))
        }
        let mut lod = crate::lod::Derived::default();
        let mut group = Vec::new();
        for g in &q.group_by {
            group.push(lod.column(&mut sql, g)?)
        }
        let mut projections = Vec::new();
        let mut aggregate = false;
        for s in &q.select {
            if s.expression.kind != "lod" {
                s.expression.walk(&mut |e| aggregate |= e.kind == "agg");
            }
        }
        for (s, name) in q.select.iter().zip(&names) {
            let expression = if let Some(i) = q.group_by.iter().position(|g| g == &s.expression) {
                group[i].clone()
            } else {
                lod.projection(&mut sql, &s.expression, aggregate || !group.is_empty())?
            };
            projections.push(format!("({}) AS {}", expression, ident(name)?))
        }
        data = lod.source(data);
        let tie = if !group.is_empty() {
            Some("MIN(__snapshot_data.__snapshot_row)")
        } else if !aggregate {
            Some("__snapshot_data.__snapshot_row")
        } else {
            None
        };
        let grouping = if group.is_empty() {
            String::new()
        } else {
            format!(" GROUP BY {}", group.join(","))
        };
        selection(
            &sql,
            &names,
            &projections,
            &format!("{data} AS __snapshot_data{grouping}"),
            tie,
            &plan.query.omitted_when_blank(),
        )?
    };
    let statement = if let (Some(along), Some(kinds)) = (&plan.along, kinds) {
        let (layers, shown) = along.compile(&statement, kinds, &plan.query, b)?;
        names = along.names().to_vec();
        source.ctes.push(layers);
        shown
    } else {
        statement
    };
    let statement = format!("WITH {} {statement}", source.ctes.join(","));
    bounded(&statement)?;
    Ok(Statement {
        sql: statement,
        names,
        uses_lookups: rewritten.is_some(),
    })
}
pub(crate) fn bounded(statement: &str) -> ServiceResult<()> {
    if statement.len() > MAX_STATEMENT_BYTES {
        return Err(input("Query compiler output exceeds byte budget."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_parameters_a_statement_uses_are_kept() {
        let mut params = Bindings::default();
        for value in ["a", "b", "c"] {
            params.bind(&Scalar::String(value.into())).unwrap();
        }
        let kept = params.keep_used("SELECT \"Cost $1\",'$2',$3 WHERE $1=$3");
        assert_eq!(kept, "SELECT \"Cost $1\",'$2',$1 WHERE $2=$1");
        assert!(matches!(&params.0[..], [Param::Text(c), Param::Text(a)] if c == "c" && a == "a"));
    }
}
